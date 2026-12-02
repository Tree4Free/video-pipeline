import Foundation

public enum SupervisorTimer: Equatable, Sendable {
    /// Fires shortly after spawn; a process that is still alive then counts as running.
    case startupCheck
    /// Fires when the grace period after SIGTERM is over.
    case killDeadline
    /// Fires when the backoff before an automatic restart is over.
    case retryDue
}

public enum SupervisorEvent: Equatable, Sendable {
    case startRequested
    case stopRequested
    case spawned(pid: Int32)
    case spawnFailed(String)
    case exited(ExitStatus, lastLine: String?)
    /// A timer fired. `generation` is the value of `SupervisorMachine.generation` when it was scheduled.
    case timer(SupervisorTimer, generation: Int)
}

public enum SupervisorEffect: Equatable, Sendable {
    case spawn
    /// SIGTERM to the child only (the service stops its own children).
    case sendTerm
    /// SIGKILL to the child's whole process group.
    case sendKillGroup
    case schedule(SupervisorTimer, after: TimeInterval, generation: Int)
    case cancelTimers
    /// A line for the supervisor's own log.
    case log(String)
}

/// Pure state machine of one service. It does no I/O: events go in, effects come out.
public struct SupervisorMachine {
    public private(set) var state: ServiceState = .stopped
    /// Bumped whenever timers are cancelled or replaced; timer events of older generations are ignored.
    public private(set) var generation = 0
    /// Automatic restarts used in the current series of crashes.
    public private(set) var attempts = 0

    public let restart: RestartPolicy
    public let stop: StopPolicy
    public let startupDelay: TimeInterval
    private var startedAt: Date?

    public init(restart: RestartPolicy = RestartPolicy(), stop: StopPolicy, startupDelay: TimeInterval = 3) {
        self.restart = restart
        self.stop = stop
        self.startupDelay = startupDelay
    }

    public mutating func handle(_ event: SupervisorEvent, now: Date) -> [SupervisorEffect] {
        switch event {
        case .startRequested:
            return handleStartRequested()
        case .stopRequested:
            return handleStopRequested()
        case .spawned:
            return handleSpawned(now: now)
        case .spawnFailed(let message):
            return handleSpawnFailed(message)
        case .exited(let status, let lastLine):
            return handleExited(status, lastLine: lastLine, now: now)
        case .timer(let timer, let timerGeneration):
            guard timerGeneration == generation else { return [] }
            return handleTimer(timer)
        }
    }

    private mutating func handleStartRequested() -> [SupervisorEffect] {
        switch state {
        case .stopped, .failed, .failedManual:
            attempts = 0
            generation += 1
            startedAt = nil
            state = .starting
            return [.cancelTimers, .log("start requested"), .spawn]
        case .starting, .running, .stopping:
            return []
        }
    }

    private mutating func handleStopRequested() -> [SupervisorEffect] {
        switch state {
        case .starting, .running:
            generation += 1
            state = .stopping
            return [
                .cancelTimers,
                .log("stop requested, sending SIGTERM"),
                .sendTerm,
                .schedule(.killDeadline, after: stop.gracePeriod, generation: generation),
            ]
        case .failed:
            generation += 1
            state = .stopped
            return [.cancelTimers, .log("stop requested, pending restart cancelled")]
        case .stopped, .stopping, .failedManual:
            return []
        }
    }

    private mutating func handleSpawned(now: Date) -> [SupervisorEffect] {
        guard state == .starting else { return [] }
        startedAt = now
        return [.schedule(.startupCheck, after: startupDelay, generation: generation)]
    }

    private mutating func handleSpawnFailed(_ message: String) -> [SupervisorEffect] {
        guard state == .starting else { return [] }
        generation += 1
        state = .failedManual(message: message)
        return [.cancelTimers, .log("start failed: \(message)")]
    }

    private mutating func handleExited(_ status: ExitStatus, lastLine: String?, now: Date) -> [SupervisorEffect] {
        switch state {
        case .stopping:
            generation += 1
            state = .stopped
            // Sweep leftover grandchildren (ffmpeg, SvtAv1EncApp); a missing group is ignored by the launcher.
            return [.cancelTimers, .sendKillGroup, .log("stopped (\(status.description))")]
        case .starting, .running:
            return handleCrash(status, lastLine: lastLine, now: now)
        case .stopped, .failed, .failedManual:
            return []
        }
    }

    private mutating func handleCrash(_ status: ExitStatus, lastLine: String?, now: Date) -> [SupervisorEffect] {
        if let started = startedAt, now.timeIntervalSince(started) >= restart.stableAfter {
            attempts = 0
        }
        attempts += 1
        var message = status.description
        if let line = lastLine, !line.isEmpty {
            message += ": \(line)"
        }
        generation += 1
        // Always sweep the group: an orphaned ffmpeg or SvtAv1EncApp must not outlive its service.
        var effects: [SupervisorEffect] = [.cancelTimers, .sendKillGroup]
        if let delay = restart.delay(forAttempt: attempts) {
            state = .failed(message: message, retryInSeconds: Int(delay.rounded()))
            effects.append(.log("crashed: \(message); restart \(attempts)/\(restart.maxAttempts) in \(Int(delay))s"))
            effects.append(.schedule(.retryDue, after: delay, generation: generation))
        } else {
            state = .failedManual(message: message)
            effects.append(.log("crashed: \(message); no automatic restarts left"))
        }
        return effects
    }

    private mutating func handleTimer(_ timer: SupervisorTimer) -> [SupervisorEffect] {
        switch (timer, state) {
        case (.startupCheck, .starting):
            state = .running
            return [.log("running")]
        case (.killDeadline, .stopping):
            return [
                .log("did not exit after \(Int(stop.gracePeriod))s, sending SIGKILL"),
                .sendKillGroup,
            ]
        case (.retryDue, .failed):
            generation += 1
            state = .starting
            startedAt = nil
            return [.cancelTimers, .log("restarting after crash"), .spawn]
        default:
            return []
        }
    }
}
