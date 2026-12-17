import Foundation
import Security

enum TokenStoreError: Error, LocalizedError {
    case failure(OSStatus)
    case invalidData

    var errorDescription: String? {
        switch self {
        case .failure(let status):
            let text = SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
            return "Keychain: \(text)"
        case .invalidData:
            return "Keychain: the stored token is not readable."
        }
    }
}

/// Keeps the worker token as a generic password in the login keychain. The token is never
/// written to the settings, the log or the command line.
///
/// No data-protection keychain: it needs an entitlement and a team ID, which an ad-hoc-signed
/// app does not have. After an update macOS may ask once more for access (choose "Always Allow").
struct KeychainTokenStore {
    static let service = "com.tree4free.vp-hash-worker"
    static let account = "worker-token"

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: KeychainTokenStore.service,
            kSecAttrAccount as String: KeychainTokenStore.account,
        ]
    }

    func token() throws -> String? {
        var query = self.query
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw TokenStoreError.failure(status) }
        guard let data = item as? Data, let value = String(data: data, encoding: .utf8) else {
            throw TokenStoreError.invalidData
        }
        return value
    }

    func setToken(_ token: String) throws {
        let data = Data(token.trimmingCharacters(in: .whitespacesAndNewlines).utf8)
        let update = [kSecValueData as String: data]
        let updateStatus = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if updateStatus == errSecSuccess { return }
        guard updateStatus == errSecItemNotFound else { throw TokenStoreError.failure(updateStatus) }
        var add = query
        add[kSecValueData as String] = data
        let addStatus = SecItemAdd(add as CFDictionary, nil)
        guard addStatus == errSecSuccess else { throw TokenStoreError.failure(addStatus) }
    }

    /// Whether a token is stored. Reads only the attributes, which does not prompt.
    var hasToken: Bool {
        var query = self.query
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        return SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess
    }
}
