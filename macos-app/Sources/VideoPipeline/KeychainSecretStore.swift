import Foundation
import Security
import VideoPipelineCore

/// Stores the NATS passwords as generic passwords in the user's login keychain.
///
/// The account is the service role (`encoder`, `hash-worker`), independent of the configured NATS user name.
/// Values are never logged. No data-protection keychain: it needs an entitlement and a team ID, which an
/// ad-hoc-signed app does not have.
final class KeychainSecretStore: SecretStore {
    static let defaultService = "com.tree4free.videopipeline.nats"

    private let service: String

    init(service: String = KeychainSecretStore.defaultService) {
        self.service = service
    }

    private func baseQuery(for role: ServiceRole) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: role.serviceName,
        ]
    }

    func password(for role: ServiceRole) throws -> String? {
        var query = baseQuery(for: role)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw SecretStoreError.failure(code: status) }
        guard let data = item as? Data, let value = String(data: data, encoding: .utf8) else {
            throw SecretStoreError.invalidData
        }
        return value
    }

    func setPassword(_ password: String, for role: ServiceRole) throws {
        let data = Data(password.utf8)
        let update = [kSecValueData as String: data]
        let updateStatus = SecItemUpdate(baseQuery(for: role) as CFDictionary, update as CFDictionary)
        if updateStatus == errSecSuccess { return }
        guard updateStatus == errSecItemNotFound else { throw SecretStoreError.failure(code: updateStatus) }
        var add = baseQuery(for: role)
        add[kSecValueData as String] = data
        let addStatus = SecItemAdd(add as CFDictionary, nil)
        guard addStatus == errSecSuccess else { throw SecretStoreError.failure(code: addStatus) }
    }

    func deletePassword(for role: ServiceRole) throws {
        let status = SecItemDelete(baseQuery(for: role) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw SecretStoreError.failure(code: status)
        }
    }

    func hasPassword(for role: ServiceRole) -> Bool {
        // Attributes only: reading the attributes does not touch the secret and does not prompt.
        var query = baseQuery(for: role)
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        return SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess
    }
}
