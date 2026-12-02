import Foundation
import VideoPipelineCore

/// One line of check output in the settings window.
struct CheckLine: Identifiable, Equatable {
    let id = UUID()
    let text: String
    let ok: Bool
}

/// Turns check results into display lines. Pure functions, no secrets involved.
enum CheckResultText {
    static func nats(_ result: NatsCheckResult) -> CheckLine {
        switch result {
        case .ok(let info):
            let name = info.serverName ?? "unnamed server"
            let version = info.version ?? "unknown version"
            var tls = "TLS off"
            if info.tlsRequired {
                tls = "TLS required"
            } else if info.tlsAvailable {
                tls = "TLS available"
            }
            let auth = info.authRequired ? ", login required" : ""
            return CheckLine(text: "NATS server \(name), version \(version), \(tls)\(auth)", ok: true)
        case .unreachable(let reason):
            return CheckLine(text: "NATS unreachable: \(reason)", ok: false)
        case .notNats:
            return CheckLine(text: "The server did not answer like NATS (no INFO line)", ok: false)
        case .tlsMismatch(let reason):
            return CheckLine(text: "TLS mismatch: \(reason)", ok: false)
        }
    }

    static func caFile(_ status: CAFileStatus) -> CheckLine? {
        switch status {
        case .notSet:
            return nil
        case .unreadable:
            return CheckLine(text: "CA file cannot be read", ok: false)
        case .noCertificate:
            return CheckLine(text: "CA file contains no valid certificate", ok: false)
        case .ok(let subject, let count):
            let more = count > 1 ? " (+\(count - 1) more)" : ""
            return CheckLine(text: "CA file: \(subject)\(more)", ok: true)
        }
    }

    static func storage(_ status: StorageRootStatus) -> CheckLine {
        switch status {
        case .ok: return CheckLine(text: "Storage root is a readable directory", ok: true)
        case .notSet: return CheckLine(text: "Storage root is not set", ok: false)
        case .missing: return CheckLine(text: "Storage root does not exist (share not mounted?)", ok: false)
        case .notADirectory: return CheckLine(text: "Storage root is not a directory", ok: false)
        case .notReadable: return CheckLine(text: "Storage root is not readable", ok: false)
        case .timedOut: return CheckLine(text: "No answer from the storage root (hanging mount?)", ok: false)
        }
    }
}

extension ToolOverrides {
    /// A copy with one override replaced; an empty value clears it (use the bundled tool).
    func setting(_ key: ToolOverrideKey, to value: String) -> ToolOverrides {
        var copy = self
        let stored: String? = value.isEmpty ? nil : value
        switch key {
        case .vpEncoder: copy.vpEncoder = stored
        case .ffmpeg: copy.ffmpeg = stored
        case .ffprobe: copy.ffprobe = stored
        case .svtav1: copy.svtav1 = stored
        case .xav: copy.xav = stored
        case .hashWorker: copy.hashWorker = stored
        }
        return copy
    }
}

extension ToolOverrideKey {
    var displayName: String {
        switch self {
        case .vpEncoder: return "vp-encoder"
        case .ffmpeg: return "ffmpeg"
        case .ffprobe: return "ffprobe"
        case .svtav1: return "SvtAv1EncApp"
        case .xav: return "xav"
        case .hashWorker: return "Hash worker"
        }
    }
}
