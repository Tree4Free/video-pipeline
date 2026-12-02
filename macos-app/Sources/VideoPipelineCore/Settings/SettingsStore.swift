import Foundation

public protocol SettingsStore {
    /// The stored settings, or `nil` when nothing (or nothing readable) is stored.
    func load() -> AppSettings?
    func save(_ settings: AppSettings) throws
}

/// Persists the JSON-encoded settings in `UserDefaults`. Contains no passwords (see `AppSettings`).
public final class UserDefaultsSettingsStore: SettingsStore {
    public static let key = "settings.v1"

    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public func load() -> AppSettings? {
        guard let data = defaults.data(forKey: UserDefaultsSettingsStore.key) else { return nil }
        return try? JSONDecoder().decode(AppSettings.self, from: data)
    }

    public func save(_ settings: AppSettings) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        defaults.set(try encoder.encode(settings), forKey: UserDefaultsSettingsStore.key)
    }
}

/// Settings store for tests and previews.
public final class InMemorySettingsStore: SettingsStore {
    private var settings: AppSettings?

    public init(settings: AppSettings? = nil) {
        self.settings = settings
    }

    public func load() -> AppSettings? { settings }

    public func save(_ settings: AppSettings) throws {
        self.settings = settings
    }
}

/// Stored settings or defaults; empty `instanceHost` / `encoderWorkdir` are filled with the defaults.
public func loadSettings(store: SettingsStore, hostName: String, homeDirectory: String) -> AppSettings {
    let defaults = AppSettings.defaults(hostName: hostName, homeDirectory: homeDirectory)
    guard var settings = store.load() else { return defaults }
    if settings.instanceHost.isEmpty { settings.instanceHost = defaults.instanceHost }
    if settings.encoderWorkdir.isEmpty { settings.encoderWorkdir = defaults.encoderWorkdir }
    return settings
}
