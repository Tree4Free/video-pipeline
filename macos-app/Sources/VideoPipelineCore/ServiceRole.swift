import Foundation

/// The two services the app supervises as child processes.
public enum ServiceRole: String, CaseIterable, Sendable {
    case encoder
    case hashWorker

    /// Service name as used in the event envelope (`schemas/defs/service-name.schema.json`).
    public var serviceName: String {
        switch self {
        case .encoder: return "encoder"
        case .hashWorker: return "hash-worker"
        }
    }

    public var displayName: String {
        switch self {
        case .encoder: return "Encoder"
        case .hashWorker: return "Hasher"
        }
    }

    /// Instance name as reported in heartbeats: `<service>@<host>`.
    public func instanceName(host: String) -> String {
        "\(serviceName)@\(host)"
    }
}

public enum AppInfo {
    /// Human-readable version from the bundle's Info.plist dictionary; `"dev"` when unavailable.
    public static func version(infoDictionary: [String: Any]?) -> String {
        guard let short = infoDictionary?["CFBundleShortVersionString"] as? String, !short.isEmpty else {
            return "dev"
        }
        if let build = infoDictionary?["CFBundleVersion"] as? String, !build.isEmpty {
            return "\(short) (\(build))"
        }
        return short
    }
}
