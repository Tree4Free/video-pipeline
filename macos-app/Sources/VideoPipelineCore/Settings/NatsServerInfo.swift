import Foundation

/// The parts of the NATS `INFO` line that the settings check reports.
///
/// A NATS server sends `INFO {json}` in plain text right after the TCP connect, before any TLS upgrade, so a
/// plain TCP read is enough to identify the server. No login and no TLS handshake happens in the check.
public struct NatsServerInfo: Decodable, Equatable, Sendable {
    public let serverName: String?
    public let version: String?
    public let tlsRequired: Bool
    public let tlsAvailable: Bool
    public let authRequired: Bool

    public init(
        serverName: String? = nil,
        version: String? = nil,
        tlsRequired: Bool = false,
        tlsAvailable: Bool = false,
        authRequired: Bool = false
    ) {
        self.serverName = serverName
        self.version = version
        self.tlsRequired = tlsRequired
        self.tlsAvailable = tlsAvailable
        self.authRequired = authRequired
    }

    private enum CodingKeys: String, CodingKey {
        case serverName = "server_name"
        case version
        case tlsRequired = "tls_required"
        case tlsAvailable = "tls_available"
        case authRequired = "auth_required"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.serverName = try c.decodeIfPresent(String.self, forKey: .serverName)
        self.version = try c.decodeIfPresent(String.self, forKey: .version)
        self.tlsRequired = try c.decodeIfPresent(Bool.self, forKey: .tlsRequired) ?? false
        self.tlsAvailable = try c.decodeIfPresent(Bool.self, forKey: .tlsAvailable) ?? false
        self.authRequired = try c.decodeIfPresent(Bool.self, forKey: .authRequired) ?? false
    }

    /// Parses `INFO {json}` with an optional trailing line break. Anything else (`-ERR ...`, garbage, truncated
    /// JSON) gives `nil`.
    public static func parse(line: String) -> NatsServerInfo? {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        let prefix = "INFO "
        guard trimmed.hasPrefix(prefix) else { return nil }
        let json = trimmed.dropFirst(prefix.count).trimmingCharacters(in: .whitespaces)
        guard json.hasPrefix("{"), let data = json.data(using: .utf8) else { return nil }
        return try? JSONDecoder().decode(NatsServerInfo.self, from: data)
    }

    /// Compares the server's TLS setting with the configured URL scheme.
    public static func evaluate(_ info: NatsServerInfo, endpoint: NatsEndpoint) -> NatsCheckResult {
        if endpoint.usesTLS {
            if info.tlsRequired || info.tlsAvailable { return .ok(info) }
            return .tlsMismatch("server does not offer TLS, use nats://")
        }
        if info.tlsRequired {
            return .tlsMismatch("server requires TLS, use tls://")
        }
        return .ok(info)
    }
}

/// Outcome of the NATS check button.
public enum NatsCheckResult: Equatable, Sendable {
    case ok(NatsServerInfo)
    case unreachable(String)
    case notNats
    case tlsMismatch(String)
}
