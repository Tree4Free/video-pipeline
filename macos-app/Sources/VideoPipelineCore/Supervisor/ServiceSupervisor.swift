import Foundation

/// Supervises one service process: owns a `SupervisorMachine` and executes its effects through the
/// injected launcher and scheduler. Everything runs on one serial queue; `onChange` and stop
/// completions are delivered on `callbackQueue` (main by default).
public final class ServiceSupervisor {
    public let role: ServiceRole
    public let stopPolicy: StopPolicy

    private let launcher: ProcessLauncher
    private let scheduler: SupervisorScheduler
    private let log: ServiceLog
    private let now: () -> Date
    private let queue: DispatchQueue
    private let callbackQueue: DispatchQueue
    private let prepare: () throws -> (LaunchCommand, [String: String])
    private let onChange: (ServiceState) -> Void
    private let onStatus: ((StatusLine) -> Void)?

    private var machine: SupervisorMachine
    private var child: ChildProcess?
    private var launchID = 0
    private var splitter = LineSplitter()
    private var statusSplitter = LineSplitter()
    private var droppedStatusLines = 0
    private var lastLine: String?
    private var timers: [TimerHandle] = []
    private var stopWaiters: [() -> Void] = []

    /// - Parameter prepare: runs at every (re)start, so settings and the password are read fresh.
    ///   It returns the command and the complete environment (including `VP_EXIT_WITH_PARENT`, see
    ///   `supervisedEnvironment`). If it throws, the service goes to `failedManual` with the error text.
    public init(
        role: ServiceRole,
        launcher: ProcessLauncher,
        scheduler: SupervisorScheduler,
        log: ServiceLog,
        restart: RestartPolicy = RestartPolicy(),
        stop: StopPolicy? = nil,
        now: @escaping () -> Date = Date.init,
        callbackQueue: DispatchQueue = .main,
        prepare: @escaping () throws -> (LaunchCommand, [String: String]),
        onChange: @escaping (ServiceState) -> Void = { _ in },
        onStatus: ((StatusLine) -> Void)? = nil
    ) {
        let policy = stop ?? StopPolicy.default(for: role)
        self.role = role
        self.stopPolicy = policy
        self.launcher = launcher
        self.scheduler = scheduler
        self.log = log
        self.now = now
        self.callbackQueue = callbackQueue
        self.prepare = prepare
        self.onChange = onChange
        self.onStatus = onStatus
        self.queue = DispatchQueue(label: "videopipeline.supervisor.\(role.serviceName)")
        self.machine = SupervisorMachine(restart: restart, stop: policy)
    }

    public var state: ServiceState {
        queue.sync { machine.state }
    }

    public var logFilePath: String { log.filePath }

    public func recentLines() -> [String] {
        queue.sync { log.recentLines() }
    }

    public func start() {
        queue.async { self.dispatch(.startRequested) }
    }

    public func stop() {
        queue.async { self.dispatch(.stopRequested) }
    }

    /// Stops the service; `completion` runs on the callback queue once it is idle (stopped or failed).
    /// Stopping always ends: SIGKILL follows SIGTERM after the grace period.
    public func stop(completion: @escaping () -> Void) {
        queue.async {
            self.stopWaiters.append(completion)
            self.dispatch(.stopRequested)
        }
    }

    /// Waits until everything enqueued so far was processed (for tests).
    func flush() {
        queue.sync {}
    }

    // MARK: - Event loop (queue only)

    private func dispatch(_ event: SupervisorEvent) {
        let before = machine.state
        let effects = machine.handle(event, now: now())
        let after = machine.state
        if after != before {
            let callback = onChange
            callbackQueue.async { callback(after) }
        }
        for effect in effects {
            perform(effect)
        }
        if after.isIdle && !stopWaiters.isEmpty {
            let waiters = stopWaiters
            stopWaiters = []
            for waiter in waiters {
                callbackQueue.async { waiter() }
            }
        }
    }

    private func perform(_ effect: SupervisorEffect) {
        switch effect {
        case .spawn:
            spawn()
        case .sendTerm:
            child?.terminate()
        case .sendKillGroup:
            child?.killGroup()
        case .schedule(let timer, let delay, let generation):
            let handle = scheduler.schedule(after: delay) { [weak self] in
                self?.queue.async { self?.dispatch(.timer(timer, generation: generation)) }
            }
            timers.append(handle)
        case .cancelTimers:
            for handle in timers {
                handle.cancel()
            }
            timers.removeAll()
        case .log(let message):
            log.appendSupervisor(message)
        }
    }

    private func spawn() {
        do {
            let (command, environment) = try prepare()
            splitter = LineSplitter()
            statusSplitter = LineSplitter()
            lastLine = nil
            launchID += 1
            let id = launchID
            // Only command and arguments are logged, never the environment (it holds the NATS password).
            log.appendSupervisor("starting: " + ([command.executable] + command.arguments).joined(separator: " "))
            var statusHandler: ((Data) -> Void)?
            if onStatus != nil {
                statusHandler = { [weak self] data in
                    self?.queue.async { self?.consumeStatus(data, launchID: id) }
                }
            }
            let process = try launcher.launch(
                command,
                environment: environment,
                output: { [weak self] data in
                    self?.queue.async { self?.consume(data) }
                },
                status: statusHandler,
                exit: { [weak self] status in
                    self?.queue.async { self?.childExited(status, launchID: id) }
                })
            child = process
            dispatch(.spawned(pid: process.pid))
        } catch {
            dispatch(.spawnFailed(ServiceSupervisor.describe(error)))
        }
    }

    private func consume(_ data: Data) {
        for line in splitter.append(data) {
            record(line)
        }
    }

    /// Status-pipe chunks: whole lines are parsed and handed to `onStatus` on the callback queue. Chunks of
    /// an earlier launch are ignored; lines that do not parse are dropped (counted in the log).
    private func consumeStatus(_ data: Data, launchID id: Int) {
        guard id == launchID, let handler = onStatus else { return }
        for line in statusSplitter.append(data) where !line.isEmpty {
            if let parsed = StatusLine.parse(line) {
                callbackQueue.async { handler(parsed) }
            } else {
                droppedStatusLines += 1
                if droppedStatusLines % 100 == 1 {
                    log.appendSupervisor("dropped unparseable status line(s): \(droppedStatusLines) so far")
                }
            }
        }
    }

    private func record(_ line: String) {
        guard !line.isEmpty else { return }
        lastLine = line
        log.appendChild(line)
    }

    private func childExited(_ status: ExitStatus, launchID id: Int) {
        guard id == launchID else { return }
        for line in splitter.flush() {
            record(line)
        }
        dispatch(.exited(status, lastLine: lastLine))
        child = nil
    }

    private static func describe(_ error: Error) -> String {
        if let localized = error as? LocalizedError, let text = localized.errorDescription {
            return text
        }
        return "\(error)"
    }
}

/// Both services of the app. #300 uses `stopAll` when the app quits.
public final class SupervisorGroup {
    private let supervisors: [ServiceSupervisor]
    private let scheduler: SupervisorScheduler
    private let callbackQueue: DispatchQueue
    private let queue = DispatchQueue(label: "videopipeline.supervisor.group")
    private let extraTime: TimeInterval

    public init(
        supervisors: [ServiceSupervisor],
        scheduler: SupervisorScheduler,
        callbackQueue: DispatchQueue = .main,
        extraTime: TimeInterval = 10
    ) {
        self.supervisors = supervisors
        self.scheduler = scheduler
        self.callbackQueue = callbackQueue
        self.extraTime = extraTime
    }

    public func supervisor(for role: ServiceRole) -> ServiceSupervisor? {
        supervisors.first { $0.role == role }
    }

    /// Stops all services in parallel. `completion` runs once on the callback queue, when all are idle
    /// or after `max(grace period) + extraTime` at the latest, so it always returns.
    public func stopAll(completion: @escaping () -> Void) {
        let cap = (supervisors.map { $0.stopPolicy.gracePeriod }.max() ?? 0) + extraTime
        let state = StopAllState(count: supervisors.count, completion: completion, callbackQueue: callbackQueue)
        queue.async {
            if state.remaining == 0 {
                state.finish()
                return
            }
            state.capTimer = self.scheduler.schedule(after: cap) {
                self.queue.async { state.finish() }
            }
            for supervisor in self.supervisors {
                supervisor.stop {
                    self.queue.async { state.oneStopped() }
                }
            }
        }
    }

    /// Bookkeeping of one `stopAll` call; touched on the group queue only.
    private final class StopAllState {
        var remaining: Int
        var finished = false
        var capTimer: TimerHandle?
        private let completion: () -> Void
        private let callbackQueue: DispatchQueue

        init(count: Int, completion: @escaping () -> Void, callbackQueue: DispatchQueue) {
            self.remaining = count
            self.completion = completion
            self.callbackQueue = callbackQueue
        }

        func oneStopped() {
            remaining -= 1
            if remaining <= 0 {
                finish()
            }
        }

        func finish() {
            guard !finished else { return }
            finished = true
            capTimer?.cancel()
            let done = completion
            callbackQueue.async { done() }
        }
    }

    /// Waits until everything enqueued so far was processed (for tests).
    func flush() {
        queue.sync {}
        for supervisor in supervisors {
            supervisor.flush()
        }
    }
}
