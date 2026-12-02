import Foundation

/// Lifecycle state of one supervised service.
public enum ServiceState: Equatable, Sendable {
    case stopped
    case starting
    case running
    case stopping
    /// The process crashed and an automatic restart is scheduled (backoff phase).
    case failed(message: String, retryInSeconds: Int?)
    /// Error, no automatic restart left ("error - start manually").
    case failedManual(message: String)

    /// No process is running and none is about to be started without user action or a pending retry.
    public var isIdle: Bool {
        switch self {
        case .stopped, .failed, .failedManual: return true
        case .starting, .running, .stopping: return false
        }
    }
}

/// How a child process ended.
public enum ExitStatus: Equatable, Sendable {
    case exited(Int32)
    case signaled(Int32)

    /// Decodes a raw `waitpid` status. Swift does not import the `WIFEXITED` family of macros, so the
    /// bit layout (identical on Darwin and Linux) is decoded here by hand.
    public init(waitStatus status: Int32) {
        let signal = status & 0x7f
        if signal == 0 {
            self = .exited((status >> 8) & 0xff)
        } else {
            self = .signaled(signal)
        }
    }

    public var description: String {
        switch self {
        case .exited(let code): return "exited with code \(code)"
        case .signaled(let signal): return "killed by signal \(signal)"
        }
    }
}

/// Automatic restart after a crash: bounded exponential backoff.
public struct RestartPolicy: Equatable, Sendable {
    /// Maximum number of automatic restarts in a row; the crash after that ends in `failedManual`.
    public var maxAttempts: Int
    public var baseDelay: TimeInterval
    public var factor: Double
    public var maxDelay: TimeInterval
    /// A run of at least this many seconds resets the attempt counter.
    public var stableAfter: TimeInterval

    public init(
        maxAttempts: Int = 5,
        baseDelay: TimeInterval = 2,
        factor: Double = 2,
        maxDelay: TimeInterval = 60,
        stableAfter: TimeInterval = 60
    ) {
        self.maxAttempts = maxAttempts
        self.baseDelay = baseDelay
        self.factor = factor
        self.maxDelay = maxDelay
        self.stableAfter = stableAfter
    }

    /// Delay before restart number `attempt` (1-based); `nil` when no attempts are left.
    public func delay(forAttempt attempt: Int) -> TimeInterval? {
        guard attempt >= 1, attempt <= maxAttempts else { return nil }
        return min(baseDelay * pow(factor, Double(attempt - 1)), maxDelay)
    }
}

/// How long a service gets to exit after SIGTERM before it is killed.
public struct StopPolicy: Equatable, Sendable {
    public var gracePeriod: TimeInterval

    public init(gracePeriod: TimeInterval) {
        self.gracePeriod = gracePeriod
    }

    /// Generous defaults: a running encode is aborted and redelivered by JetStream.
    public static func `default`(for role: ServiceRole) -> StopPolicy {
        switch role {
        case .encoder: return StopPolicy(gracePeriod: 60)
        case .hashWorker: return StopPolicy(gracePeriod: 30)
        }
    }
}
