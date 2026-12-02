import Foundation

/// Failure of a secret store. Descriptions never contain the secret.
public enum SecretStoreError: Error, Equatable, CustomStringConvertible {
    /// A system error code (an `OSStatus` for the Keychain).
    case failure(code: Int32)
    case invalidData

    public var description: String {
        switch self {
        case .failure(let code): return "Secret store error \(code)"
        case .invalidData: return "Stored secret is not valid UTF-8"
        }
    }
}

/// Storage for the NATS passwords. The production implementation is the Keychain (app target).
public protocol SecretStore {
    func password(for role: ServiceRole) throws -> String?
    func setPassword(_ password: String, for role: ServiceRole) throws
    func deletePassword(for role: ServiceRole) throws
    /// Whether a password exists, without reading its value.
    func hasPassword(for role: ServiceRole) -> Bool
}

/// Secret store for tests and previews; keeps values in memory only.
public final class InMemorySecretStore: SecretStore {
    private var values: [ServiceRole: String] = [:]

    public init() {}

    public func password(for role: ServiceRole) throws -> String? {
        values[role]
    }

    public func setPassword(_ password: String, for role: ServiceRole) throws {
        values[role] = password
    }

    public func deletePassword(for role: ServiceRole) throws {
        values[role] = nil
    }

    public func hasPassword(for role: ServiceRole) -> Bool {
        values[role] != nil
    }
}
