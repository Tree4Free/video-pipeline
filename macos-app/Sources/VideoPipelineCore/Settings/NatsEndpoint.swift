import Foundation

public enum SettingsError: Error, Equatable, CustomStringConvertible {
    case invalidNatsURL(String)

    public var description: String {
        switch self {
        case .invalidNatsURL(let reason): return reason
        }
    }
}

/// A parsed NATS URL (`nats://host[:port]` or `tls://host[:port]`).
public struct NatsEndpoint: Equatable, Sendable {
    public static let defaultPort = 4222

    public let host: String
    public let port: Int
    public let usesTLS: Bool

    public static func parse(_ url: String) -> Result<NatsEndpoint, SettingsError> {
        let trimmed = url.trimmingCharacters(in: .whitespaces)
        guard let schemeRange = trimmed.range(of: "://") else {
            return .failure(.invalidNatsURL("URL must start with nats:// or tls://"))
        }
        let scheme = trimmed[trimmed.startIndex..<schemeRange.lowerBound].lowercased()
        guard scheme == "nats" || scheme == "tls" else {
            return .failure(.invalidNatsURL("Scheme must be nats or tls"))
        }
        var authority = String(trimmed[schemeRange.upperBound...])
        if let end = authority.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) {
            authority = String(authority[authority.startIndex..<end])
        }
        if authority.contains("@") {
            return .failure(.invalidNatsURL("Credentials do not belong in the URL"))
        }
        var host = authority
        var portText: String?
        if authority.hasPrefix("[") {
            guard let close = authority.firstIndex(of: "]") else {
                return .failure(.invalidNatsURL("Unterminated IPv6 address"))
            }
            host = String(authority[authority.index(after: authority.startIndex)..<close])
            let rest = String(authority[authority.index(after: close)...])
            if !rest.isEmpty {
                guard rest.hasPrefix(":") else {
                    return .failure(.invalidNatsURL("Unexpected text after IPv6 address"))
                }
                portText = String(rest.dropFirst())
            }
        } else if let colon = authority.lastIndex(of: ":") {
            host = String(authority[authority.startIndex..<colon])
            portText = String(authority[authority.index(after: colon)...])
        }
        if host.isEmpty || host.contains(" ") {
            return .failure(.invalidNatsURL("Host is missing"))
        }
        var port = defaultPort
        if let text = portText {
            guard let value = Int(text), value >= 1, value <= 65535 else {
                return .failure(.invalidNatsURL("Port must be between 1 and 65535"))
            }
            port = value
        }
        return .success(NatsEndpoint(host: host, port: port, usesTLS: scheme == "tls"))
    }
}
