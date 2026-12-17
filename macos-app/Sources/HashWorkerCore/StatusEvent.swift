import Foundation

/// One status line of `vp-hash-worker --status-json` (see `crates/vp-hash-worker/src/status.rs`).
public enum StatusEvent: Equatable, Sendable {
    case connecting(server: String)
    case connected(
        workerID: String, serverVersion: String, profileID: String, maxConcurrent: Int, sourceAccess: String)
    /// The worker's settings on the server (after connecting and whenever they change there).
    case settings(name: String, maxConcurrent: Int, weight: Int, revision: Int64)
    case idle
    case jobStarted(jobID: Int64, file: String)
    case progress(jobID: Int64, percent: Double, frames: Int64)
    case jobDone(jobID: Int64, frames: Int64, elapsedSeconds: Double)
    case jobFailed(jobID: Int64, message: String, retryable: Bool)
    case error(code: String, message: String, fatal: Bool)
    case stopped

    private struct Line: Decodable {
        let event: String
        let server: String?
        let workerID: String?
        let serverVersion: String?
        let profileID: String?
        let maxConcurrent: Int?
        let sourceAccess: String?
        let jobID: Int64?
        let file: String?
        let percent: Double?
        let frames: Int64?
        let elapsedS: Double?
        let message: String?
        let retryable: Bool?
        let code: String?
        let fatal: Bool?
        let name: String?
        let weight: Int?
        let revision: Int64?

        enum CodingKeys: String, CodingKey {
            case event, server, file, percent, frames, message, retryable, code, fatal, name, weight, revision
            case workerID = "worker_id"
            case serverVersion = "server_version"
            case profileID = "profile_id"
            case maxConcurrent = "max_concurrent"
            case sourceAccess = "source_access"
            case jobID = "job_id"
            case elapsedS = "elapsed_s"
        }
    }

    /// Parses one line; `nil` for anything that is not a known status line.
    public static func parse(_ line: String) -> StatusEvent? {
        guard line.hasPrefix("{"), let line = try? JSONDecoder().decode(Line.self, from: Data(line.utf8))
        else {
            return nil
        }
        switch line.event {
        case "connecting":
            return .connecting(server: line.server ?? "")
        case "connected":
            return .connected(
                workerID: line.workerID ?? "", serverVersion: line.serverVersion ?? "",
                profileID: line.profileID ?? "", maxConcurrent: line.maxConcurrent ?? 0,
                sourceAccess: line.sourceAccess ?? "")
        case "settings":
            guard let name = line.name, let maxConcurrent = line.maxConcurrent, let revision = line.revision else {
                return nil
            }
            return .settings(name: name, maxConcurrent: maxConcurrent, weight: line.weight ?? 0, revision: revision)
        case "idle":
            return .idle
        case "job_started":
            guard let id = line.jobID else { return nil }
            return .jobStarted(jobID: id, file: line.file ?? "")
        case "progress":
            guard let id = line.jobID else { return nil }
            return .progress(jobID: id, percent: line.percent ?? 0, frames: line.frames ?? 0)
        case "job_done":
            guard let id = line.jobID else { return nil }
            return .jobDone(jobID: id, frames: line.frames ?? 0, elapsedSeconds: line.elapsedS ?? 0)
        case "job_failed":
            guard let id = line.jobID else { return nil }
            return .jobFailed(jobID: id, message: line.message ?? "", retryable: line.retryable ?? false)
        case "error":
            return .error(code: line.code ?? "", message: line.message ?? "", fatal: line.fatal ?? false)
        case "stopped":
            return .stopped
        default:
            return nil
        }
    }
}
