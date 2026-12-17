import Foundation

/// How the worker reads video files.
public enum AccessMode: String, Codable, CaseIterable, Sendable {
    /// Use the shared folder when it is set, otherwise download.
    case auto
    /// Always download the file from the server.
    case download
    /// Always read from the shared folder (a mount of the server's storage root).
    case shared

    public var title: String {
        switch self {
        case .auto: return "Automatic"
        case .download: return "Download from the server"
        case .shared: return "Shared folder only"
        }
    }
}

/// Settings of the app. The worker token is not part of them: it lives in the keychain.
public struct WorkerSettings: Codable, Equatable, Sendable {
    /// Server origin, e.g. `http://nas.local:8080`.
    public var serverURL: String
    /// Display name of this worker on the server; empty means the host name.
    public var workerName: String
    /// Jobs to run in parallel (the server may grant fewer).
    public var concurrency: Int
    public var access: AccessMode
    /// Local mount point of the server's storage root, e.g. `/Volumes/videos`.
    public var sharedRoot: String
    /// Start the worker when the app starts.
    public var runOnLaunch: Bool
    /// Keep the Mac from idle sleep while the worker hashes.
    public var preventSleep: Bool

    public init(
        serverURL: String = "",
        workerName: String = "",
        concurrency: Int = WorkerSettings.defaultConcurrency,
        access: AccessMode = .auto,
        sharedRoot: String = "",
        runOnLaunch: Bool = true,
        preventSleep: Bool = true
    ) {
        self.serverURL = serverURL
        self.workerName = workerName
        self.concurrency = concurrency
        self.access = access
        self.sharedRoot = sharedRoot
        self.runOnLaunch = runOnLaunch
        self.preventSleep = preventSleep
    }

    /// Half of the cores, at least one.
    public static var defaultConcurrency: Int {
        max(1, ProcessInfo.processInfo.activeProcessorCount / 2)
    }

    public static let maxConcurrency = 64

    /// Problems that keep the worker from starting, as sentences for the user. Empty when the
    /// settings are complete.
    public func issues(hasToken: Bool) -> [String] {
        var issues: [String] = []
        let server = serverURL.trimmingCharacters(in: .whitespaces)
        if server.isEmpty {
            issues.append("Enter the server address.")
        } else if let url = URL(string: server), let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https", url.host?.isEmpty == false
        {
            if !url.path.isEmpty && url.path != "/" {
                issues.append("The server address must not contain a path.")
            }
        } else {
            issues.append("The server address must look like http://nas.local:8080.")
        }
        if !hasToken {
            issues.append("Enter the worker token from the server's Hash workers page.")
        }
        if !(1...WorkerSettings.maxConcurrency).contains(concurrency) {
            issues.append("Parallel jobs must be between 1 and \(WorkerSettings.maxConcurrency).")
        }
        let root = sharedRoot.trimmingCharacters(in: .whitespaces)
        if access == .shared && root.isEmpty {
            issues.append("Choose the shared folder, or let the worker download files.")
        }
        if !root.isEmpty && !root.hasPrefix("/") {
            issues.append("The shared folder must be an absolute path.")
        }
        return issues
    }
}

/// Reads and writes the settings as JSON in `UserDefaults`.
public struct SettingsStore {
    public static let key = "settings.v1"
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    /// The stored settings, or the defaults when nothing (or nothing readable) is stored.
    public func load() -> WorkerSettings {
        guard let data = defaults.data(forKey: SettingsStore.key),
            let settings = try? JSONDecoder().decode(WorkerSettings.self, from: data)
        else {
            return WorkerSettings()
        }
        return settings
    }

    public func save(_ settings: WorkerSettings) {
        if let data = try? JSONEncoder().encode(settings) {
            defaults.set(data, forKey: SettingsStore.key)
        }
    }
}
