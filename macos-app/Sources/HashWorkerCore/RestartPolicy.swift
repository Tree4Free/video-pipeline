import Foundation

/// When to start the worker again after it ended without being asked to.
public struct RestartPolicy: Equatable, Sendable {
    /// Delays in seconds for the 1st, 2nd, … restart in a row; the last one repeats.
    public let delays: [Int]
    /// A run at least this long resets the count.
    public let stableAfterSeconds: Double

    public init(delays: [Int] = [2, 5, 15, 30, 60], stableAfterSeconds: Double = 120) {
        self.delays = delays.isEmpty ? [60] : delays
        self.stableAfterSeconds = stableAfterSeconds
    }

    /// Exit codes of `vp-hash-worker` that a restart cannot fix: 2 = invalid configuration,
    /// 3 = fatal error from the server (wrong token, incompatible version, …).
    public static let permanentExitCodes: Set<Int32> = [2, 3]

    /// Delay before the next start, or `nil` for no restart.
    ///
    /// - Parameters:
    ///   - attempt: restarts in a row so far (0 for the first).
    public func restartDelay(exitCode: Int32, byUser: Bool, attempt: Int) -> Int? {
        if byUser || exitCode == 0 || RestartPolicy.permanentExitCodes.contains(exitCode) {
            return nil
        }
        return delays[min(max(attempt, 0), delays.count - 1)]
    }
}
