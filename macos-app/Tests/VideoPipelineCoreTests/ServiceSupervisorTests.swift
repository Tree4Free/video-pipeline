import XCTest

@testable import VideoPipelineCore

final class FakeChild: ChildProcess {
    let pid: Int32
    private let lock = NSLock()
    private var terminations = 0
    private var kills = 0

    init(pid: Int32) {
        self.pid = pid
    }

    var terminateCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return terminations
    }

    var killCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return kills
    }

    func terminate() {
        lock.lock()
        defer { lock.unlock() }
        terminations += 1
    }

    func killGroup() {
        lock.lock()
        defer { lock.unlock() }
        kills += 1
    }
}

final class FakeLauncher: ProcessLauncher {
    struct Launch {
        let command: LaunchCommand
        let environment: [String: String]
        let child: FakeChild
        let output: (Data) -> Void
        let status: ((Data) -> Void)?
        let exit: (ExitStatus) -> Void
    }

    private let lock = NSLock()
    private var recorded: [Launch] = []

    var launches: [Launch] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    var last: Launch? { launches.last }

    func launch(
        _ command: LaunchCommand,
        environment: [String: String],
        output: @escaping (Data) -> Void,
        status: ((Data) -> Void)?,
        exit: @escaping (ExitStatus) -> Void
    ) throws -> ChildProcess {
        lock.lock()
        defer { lock.unlock() }
        let child = FakeChild(pid: Int32(100 + recorded.count))
        recorded.append(
            Launch(
                command: command, environment: environment, child: child, output: output, status: status,
                exit: exit))
        return child
    }
}

/// Virtual clock: timers fire only through `advance(by:)`.
final class ManualScheduler: SupervisorScheduler {
    final class Entry: TimerHandle {
        let due: Date
        let block: () -> Void
        var cancelled = false

        init(due: Date, block: @escaping () -> Void) {
            self.due = due
            self.block = block
        }

        func cancel() {
            cancelled = true
        }
    }

    private let lock = NSLock()
    private var current = Date(timeIntervalSince1970: 1_000_000)
    private var entries: [Entry] = []

    var now: Date {
        lock.lock()
        defer { lock.unlock() }
        return current
    }

    func schedule(after delay: TimeInterval, _ block: @escaping () -> Void) -> TimerHandle {
        lock.lock()
        defer { lock.unlock() }
        let entry = Entry(due: current.addingTimeInterval(delay), block: block)
        entries.append(entry)
        return entry
    }

    func advance(by seconds: TimeInterval) {
        lock.lock()
        let target = current.addingTimeInterval(seconds)
        lock.unlock()
        while let next = takeNext(upTo: target) {
            next.block()
        }
        lock.lock()
        defer { lock.unlock() }
        current = target
    }

    private func takeNext(upTo target: Date) -> Entry? {
        lock.lock()
        defer { lock.unlock() }
        let due = entries.filter { !$0.cancelled && $0.due <= target }
        guard let next = due.min(by: { $0.due < $1.due }) else { return nil }
        entries.removeAll { $0 === next }
        current = max(current, next.due)
        return next
    }
}

private struct PrepareError: LocalizedError {
    var errorDescription: String? { "Missing setting: NATS URL" }
}

private final class StateRecorder {
    private let lock = NSLock()
    private var recorded: [ServiceState] = []

    func append(_ state: ServiceState) {
        lock.lock()
        defer { lock.unlock() }
        recorded.append(state)
    }

    var states: [ServiceState] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }
}

private final class StatusRecorder {
    private let lock = NSLock()
    private var recorded: [StatusLine] = []

    func append(_ line: StatusLine) {
        lock.lock()
        defer { lock.unlock() }
        recorded.append(line)
    }

    var lines: [StatusLine] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }
}

final class ServiceSupervisorTests: XCTestCase {
    private var directory = ""
    private let callbackQueue = DispatchQueue(label: "test.callbacks")

    override func setUpWithError() throws {
        directory = NSTemporaryDirectory() + "vp-supervisor-" + UUID().uuidString
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(atPath: directory)
    }

    private func makeSupervisor(
        role: ServiceRole = .encoder,
        launcher: FakeLauncher,
        scheduler: ManualScheduler,
        grace: TimeInterval = 60,
        recorder: StateRecorder? = nil,
        onStatus: ((StatusLine) -> Void)? = nil,
        prepare: @escaping () throws -> (LaunchCommand, [String: String]) = {
            (LaunchCommand(executable: "/bin/fake", arguments: ["--flag"]), ["SECRET": "hunter2"])
        }
    ) -> ServiceSupervisor {
        let log = ServiceLog(filePath: directory + "/\(role.serviceName).log")
        return ServiceSupervisor(
            role: role,
            launcher: launcher,
            scheduler: scheduler,
            log: log,
            stop: StopPolicy(gracePeriod: grace),
            now: { scheduler.now },
            callbackQueue: callbackQueue,
            prepare: prepare,
            onChange: { recorder?.append($0) },
            onStatus: onStatus)
    }

    private func settle(_ supervisor: ServiceSupervisor) {
        supervisor.flush()
        callbackQueue.sync {}
    }

    func testStartRunStopSequence() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let recorder = StateRecorder()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: scheduler, recorder: recorder)

        supervisor.start()
        settle(supervisor)
        XCTAssertEqual(launcher.launches.count, 1)
        XCTAssertEqual(launcher.last?.command.executable, "/bin/fake")
        XCTAssertEqual(supervisor.state, .starting)

        scheduler.advance(by: 3)
        settle(supervisor)
        XCTAssertEqual(supervisor.state, .running)

        supervisor.stop()
        settle(supervisor)
        XCTAssertEqual(launcher.last?.child.terminateCount, 1)
        launcher.last?.exit(.exited(0))
        settle(supervisor)

        XCTAssertEqual(supervisor.state, .stopped)
        XCTAssertEqual(recorder.states, [.starting, .running, .stopping, .stopped])
    }

    func testPrepareFailureGoesToManualFailure() {
        let recorder = StateRecorder()
        let supervisor = makeSupervisor(
            launcher: FakeLauncher(), scheduler: ManualScheduler(), recorder: recorder,
            prepare: { throw PrepareError() })
        supervisor.start()
        settle(supervisor)
        XCTAssertEqual(supervisor.state, .failedManual(message: "Missing setting: NATS URL"))
        XCTAssertEqual(recorder.states, [.starting, .failedManual(message: "Missing setting: NATS URL")])
    }

    func testOutputGoesToRingBufferAndLogFileButEnvironmentDoesNot() throws {
        let launcher = FakeLauncher()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: ManualScheduler())
        supervisor.start()
        settle(supervisor)

        launcher.last?.output(Data("hello\nwor".utf8))
        launcher.last?.output(Data("ld\n".utf8))
        settle(supervisor)

        let lines = supervisor.recentLines()
        XCTAssertTrue(lines.contains("hello"))
        XCTAssertTrue(lines.contains("world"))
        XCTAssertTrue(lines.contains { $0.contains("[supervisor] starting: /bin/fake --flag") })
        let file = try String(contentsOfFile: supervisor.logFilePath, encoding: .utf8)
        XCTAssertTrue(file.contains("hello\nworld\n"))
        XCTAssertFalse(file.contains("hunter2"))
        XCTAssertEqual(launcher.last?.environment["SECRET"], "hunter2")
    }

    func testStatusChunksSplitMidLineArriveAsParsedLinesOnTheCallbackQueue() {
        let launcher = FakeLauncher()
        let received = StatusRecorder()
        let supervisor = makeSupervisor(
            launcher: launcher, scheduler: ManualScheduler(), onStatus: { received.append($0) })
        supervisor.start()
        settle(supervisor)

        let first = #"{"subject":"vp.video.hashed","event":{"type":"video.hashed","source":"hash-worker@m","#
        let second = #""data":{"video_id":"V1"}}}"#
        let status = launcher.last?.status
        XCTAssertNotNil(status)
        status?(Data(first.utf8))
        status?(Data((second + "\nnot json\n\n").utf8))
        status?(Data(#"{"subject":"vp.x","event":{"type":"other.thing"}}"#.utf8))
        status?(Data("\n".utf8))
        settle(supervisor)

        XCTAssertEqual(received.lines.count, 2)
        XCTAssertEqual(received.lines.first?.event, .videoHashed(videoID: "V1"))
        XCTAssertEqual(received.lines.last?.event, .other)
        // The garbage line is dropped but noted once in the supervisor log.
        XCTAssertTrue(supervisor.recentLines().contains { $0.contains("dropped unparseable status line") })
        // Child output is not affected by status chunks.
        XCTAssertFalse(supervisor.recentLines().contains { $0.contains("video.hashed") })
    }

    func testNoStatusHandlerMeansNoStatusChannel() {
        let launcher = FakeLauncher()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: ManualScheduler())
        supervisor.start()
        settle(supervisor)
        XCTAssertNil(launcher.last?.status)
    }

    func testStatusChunksOfAnEarlierLaunchAreIgnored() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let received = StatusRecorder()
        let supervisor = makeSupervisor(
            launcher: launcher, scheduler: scheduler, onStatus: { received.append($0) })
        supervisor.start()
        settle(supervisor)
        scheduler.advance(by: 3)
        settle(supervisor)
        let oldStatus = launcher.last?.status
        launcher.last?.exit(.exited(1))
        settle(supervisor)
        scheduler.advance(by: 2)
        settle(supervisor)
        XCTAssertEqual(launcher.launches.count, 2)

        oldStatus?(Data((#"{"subject":"vp.x","event":{"type":"other.thing"}}"# + "\n").utf8))
        settle(supervisor)
        XCTAssertTrue(received.lines.isEmpty)

        launcher.last?.status?(Data((#"{"subject":"vp.x","event":{"type":"other.thing"}}"# + "\n").utf8))
        settle(supervisor)
        XCTAssertEqual(received.lines.count, 1)
    }

    func testCrashShowsLastOutputLineAndRestartsAfterBackoff() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: scheduler)
        supervisor.start()
        settle(supervisor)
        scheduler.advance(by: 3)
        settle(supervisor)

        launcher.last?.output(Data("boom\n".utf8))
        launcher.last?.exit(.exited(1))
        settle(supervisor)
        XCTAssertEqual(supervisor.state, .failed(message: "exited with code 1: boom", retryInSeconds: 2))
        XCTAssertEqual(launcher.launches.count, 1)
        XCTAssertEqual(launcher.launches[0].child.killCount, 1)

        scheduler.advance(by: 1)
        settle(supervisor)
        XCTAssertEqual(launcher.launches.count, 1)
        scheduler.advance(by: 1)
        settle(supervisor)
        XCTAssertEqual(launcher.launches.count, 2)
        XCTAssertEqual(supervisor.state, .starting)
    }

    func testStopEscalatesToKillAfterGracePeriod() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: scheduler, grace: 60)
        supervisor.start()
        settle(supervisor)
        scheduler.advance(by: 3)
        settle(supervisor)

        supervisor.stop()
        settle(supervisor)
        XCTAssertEqual(launcher.last?.child.terminateCount, 1)
        XCTAssertEqual(launcher.last?.child.killCount, 0)

        scheduler.advance(by: 59)
        settle(supervisor)
        XCTAssertEqual(launcher.last?.child.killCount, 0)
        XCTAssertEqual(supervisor.state, .stopping)

        scheduler.advance(by: 1)
        settle(supervisor)
        XCTAssertEqual(launcher.last?.child.killCount, 1)

        launcher.last?.exit(.signaled(9))
        settle(supervisor)
        XCTAssertEqual(supervisor.state, .stopped)
        // One kill from the deadline plus the final sweep of the process group.
        XCTAssertEqual(launcher.last?.child.killCount, 2)
    }

    func testStopCompletionRunsWhenStopped() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let supervisor = makeSupervisor(launcher: launcher, scheduler: scheduler)
        supervisor.start()
        settle(supervisor)

        let done = expectation(description: "stopped")
        supervisor.stop { done.fulfill() }
        settle(supervisor)
        launcher.last?.exit(.exited(0))
        wait(for: [done], timeout: 2)
        XCTAssertEqual(supervisor.state, .stopped)
    }

    func testStopCompletionRunsImmediatelyWhenAlreadyStopped() {
        let supervisor = makeSupervisor(launcher: FakeLauncher(), scheduler: ManualScheduler())
        let done = expectation(description: "completed")
        supervisor.stop { done.fulfill() }
        wait(for: [done], timeout: 2)
    }

    // MARK: - Group

    private func makeGroup(
        launcher: FakeLauncher,
        scheduler: ManualScheduler
    ) -> (SupervisorGroup, [ServiceSupervisor]) {
        let encoder = makeSupervisor(role: .encoder, launcher: launcher, scheduler: scheduler, grace: 5)
        let hasher = makeSupervisor(role: .hashWorker, launcher: launcher, scheduler: scheduler, grace: 5)
        let group = SupervisorGroup(
            supervisors: [encoder, hasher], scheduler: scheduler, callbackQueue: callbackQueue)
        return (group, [encoder, hasher])
    }

    func testStopAllCompletesWhenBothStopped() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let (group, supervisors) = makeGroup(launcher: launcher, scheduler: scheduler)
        for supervisor in supervisors {
            supervisor.start()
        }
        group.flush()
        XCTAssertEqual(launcher.launches.count, 2)

        let done = expectation(description: "all stopped")
        group.stopAll { done.fulfill() }
        group.flush()
        for launch in launcher.launches {
            launch.exit(.exited(0))
        }
        wait(for: [done], timeout: 2)
        group.flush()
        XCTAssertEqual(supervisors.map { $0.state }, [.stopped, .stopped])
    }

    func testStopAllCompletesAtHardCapWhenServicesNeverExit() {
        let launcher = FakeLauncher()
        let scheduler = ManualScheduler()
        let (group, supervisors) = makeGroup(launcher: launcher, scheduler: scheduler)
        for supervisor in supervisors {
            supervisor.start()
        }
        group.flush()

        let done = expectation(description: "completed at cap")
        group.stopAll { done.fulfill() }
        group.flush()
        // Grace period 5 s plus 10 s extra time.
        scheduler.advance(by: 14)
        group.flush()
        callbackQueue.sync {}
        XCTAssertEqual(supervisors.map { $0.state }, [.stopping, .stopping])
        scheduler.advance(by: 1)
        wait(for: [done], timeout: 2)
        // SIGKILL went out at the grace deadline.
        XCTAssertTrue(launcher.launches.allSatisfy { $0.child.killCount == 1 })
    }

    func testGroupLooksUpSupervisorByRole() {
        let (group, _) = makeGroup(launcher: FakeLauncher(), scheduler: ManualScheduler())
        XCTAssertEqual(group.supervisor(for: .hashWorker)?.role, .hashWorker)
    }
}
