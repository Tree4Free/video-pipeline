import Foundation
import SwiftUI
import VideoPipelineCore

/// Holds the current settings for the UI and hands out child environments. No views here (see `SettingsView`).
@MainActor
final class SettingsModel: ObservableObject {
    @Published private(set) var settings: AppSettings
    /// All validation issues of the saved settings.
    @Published private(set) var validationIssues: [ValidationIssue] = []
    @Published private(set) var storedPasswords: Set<ServiceRole> = []

    private let store: SettingsStore
    private let secrets: SecretStore
    private let files: FileChecking

    init(
        store: SettingsStore = UserDefaultsSettingsStore(),
        secrets: SecretStore = KeychainSecretStore(),
        files: FileChecking = FileManagerFileChecker()
    ) {
        self.store = store
        self.secrets = secrets
        self.files = files
        self.settings = loadSettings(
            store: store,
            hostName: ProcessInfo.processInfo.hostName,
            homeDirectory: NSHomeDirectory()
        )
        refresh()
    }

    /// Persists the settings and any new passwords (an empty password leaves the stored one unchanged).
    func save(settings newSettings: AppSettings, newPasswords: [ServiceRole: String] = [:]) throws {
        for (role, password) in newPasswords where !password.isEmpty {
            try secrets.setPassword(password, for: role)
        }
        try store.save(newSettings)
        settings = newSettings
        refresh()
    }

    func removePassword(for role: ServiceRole) throws {
        try secrets.deletePassword(for: role)
        refresh()
    }

    /// Environment for a child process. Reads the password from the Keychain only now, at start time.
    func environment(for role: ServiceRole) throws -> [String: String] {
        let password = try secrets.password(for: role)
        let bin = BundleLayout.binDirectory(appBundlePath: Bundle.main.bundlePath)
        let tools = ResolvedTools.resolve(
            overrides: settings.toolOverrides,
            bundleBinDirectory: files.directoryExists(bin) ? bin : nil
        )
        return ChildEnvironment.make(
            role: role,
            settings: settings,
            password: password,
            tools: tools,
            base: ProcessInfo.processInfo.environment
        )
    }

    /// The subset of `validationIssues` that blocks starting one service (used by the supervisor, #279).
    func startBlockers(for role: ServiceRole) -> [ValidationIssue] {
        VideoPipelineCore.issues(validationIssues, for: role)
    }

    /// Issues of an unsaved draft. `newPasswords` counts as stored when non-empty. Only cheap `stat` calls:
    /// validation never touches `storageRoot` on disk, so a hanging mount cannot block the UI here.
    func draftIssues(_ draft: AppSettings, newPasswords: [ServiceRole: String]) -> [ValidationIssue] {
        var available = storedPasswords
        for (role, password) in newPasswords where !password.isEmpty {
            available.insert(role)
        }
        return validate(draft, storedPasswords: available, files: files)
    }

    /// Checks `storage_root` off the main actor with a timeout.
    func checkStorageRoot(_ path: String) async -> StorageRootStatus {
        await StorageRootStatus.checkWithTimeout(path, files: files)
    }

    private func refresh() {
        var stored: Set<ServiceRole> = []
        for role in ServiceRole.allCases where secrets.hasPassword(for: role) {
            stored.insert(role)
        }
        storedPasswords = stored
        validationIssues = validate(settings, storedPasswords: stored, files: files)
    }
}
