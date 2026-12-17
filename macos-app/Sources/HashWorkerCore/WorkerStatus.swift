import Foundation

/// A job the worker is hashing.
public struct RunningJob: Equatable, Sendable {
    public let id: Int64
    /// Logical path of the video on the server.
    public let file: String
    public var percent: Double

    /// The file name without its folders.
    public var name: String {
        file.split(separator: "/").last.map(String.init) ?? file
    }
}

/// What the menu shows, built from the status lines and the process state (a pure reducer).
public struct WorkerStatus: Equatable, Sendable {
    public enum Phase: Equatable, Sendable {
        /// Not running.
        case stopped
        /// Process started, no status line yet.
        case starting
        case connecting(server: String)
        case connected
        /// Waiting before the next start after the worker ended unexpectedly.
        case waitingToRestart(seconds: Int)
        /// Ended and is not restarted (for example a wrong token or an incompatible server).
        case failed(message: String)
    }

    public private(set) var phase: Phase = .stopped
    /// Running jobs in start order.
    public private(set) var jobs: [RunningJob] = []
    public private(set) var completed = 0
    public private(set) var failed = 0
    /// The last problem, also after the worker recovered.
    public private(set) var lastError: String?
    public private(set) var serverVersion: String?
    public private(set) var workerID: String?
    public private(set) var sourceAccess: String?
    /// Parallel jobs the server granted.
    public private(set) var grantedConcurrency: Int?
    /// Dispatch weight of this worker on the server (0–100).
    public private(set) var weight: Int?

    public init() {}

    public var isRunning: Bool {
        switch phase {
        case .starting, .connecting, .connected: return true
        case .stopped, .waitingToRestart, .failed: return false
        }
    }

    /// True while videos are being hashed (used to keep the Mac awake).
    public var isBusy: Bool { !jobs.isEmpty }

    public mutating func processStarted() {
        phase = .starting
        jobs = []
    }

    public mutating func apply(_ event: StatusEvent) {
        switch event {
        case .connecting(let server):
            phase = .connecting(server: server)
            jobs = []
        case .connected(let workerID, let serverVersion, _, let maxConcurrent, let sourceAccess):
            phase = .connected
            self.workerID = workerID
            self.serverVersion = serverVersion
            self.sourceAccess = sourceAccess
            grantedConcurrency = maxConcurrent
        case .settings(_, let maxConcurrent, let weight, _):
            grantedConcurrency = maxConcurrent
            self.weight = weight
        case .idle:
            if case .connected = phase {} else { phase = .connected }
        case .jobStarted(let id, let file):
            jobs.removeAll { $0.id == id }
            jobs.append(RunningJob(id: id, file: file, percent: 0))
        case .progress(let id, let percent, _):
            if let index = jobs.firstIndex(where: { $0.id == id }) {
                jobs[index].percent = min(max(percent, 0), 100)
            }
        case .jobDone(let id, _, _):
            jobs.removeAll { $0.id == id }
            completed += 1
        case .jobFailed(let id, let message, _):
            jobs.removeAll { $0.id == id }
            failed += 1
            lastError = message
        case .error(_, let message, let fatal):
            lastError = message
            if fatal {
                phase = .failed(message: message)
                jobs = []
            }
        case .stopped:
            jobs = []
        }
    }

    /// The process ended. `restartIn` is the delay before the next start, or `nil` when it is
    /// not restarted.
    public mutating func processEnded(exitCode: Int32, byUser: Bool, restartIn: Int?) {
        jobs = []
        if byUser || exitCode == 0 {
            phase = .stopped
        } else if let seconds = restartIn {
            phase = .waitingToRestart(seconds: seconds)
        } else if case .failed = phase {
            // Keep the fatal message of the worker.
        } else {
            let message = lastError ?? "The worker ended with exit code \(exitCode)."
            phase = .failed(message: message)
        }
    }

    /// The process could not be started at all.
    public mutating func launchFailed(_ message: String) {
        lastError = message
        phase = .failed(message: message)
        jobs = []
    }

    /// One line for the menu.
    public var summary: String {
        switch phase {
        case .stopped:
            return "Stopped"
        case .starting:
            return "Starting…"
        case .connecting(let server):
            return server.isEmpty ? "Connecting…" : "Connecting to \(server)…"
        case .connected:
            switch jobs.count {
            case 0: return "Connected, waiting for videos"
            case 1: return "Hashing 1 video"
            default: return "Hashing \(jobs.count) videos"
            }
        case .waitingToRestart(let seconds):
            return "Restarting in \(seconds) s"
        case .failed(let message):
            return "Stopped: \(message)"
        }
    }
}
