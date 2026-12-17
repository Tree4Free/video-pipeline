import Foundation

/// Where the bundled programs live inside the app.
public struct BundleLayout: Equatable, Sendable {
    /// `Contents/Resources/bin` of the app.
    public let binDirectory: URL

    public init(binDirectory: URL) {
        self.binDirectory = binDirectory
    }

    /// Layout of an app bundle whose resources are at `resourcesURL`.
    public init(resourcesURL: URL) {
        self.binDirectory = resourcesURL.appendingPathComponent("bin", isDirectory: true)
    }

    public var worker: URL { binDirectory.appendingPathComponent("vp-hash-worker") }
    public var ffmpeg: URL { binDirectory.appendingPathComponent("ffmpeg") }
    public var ffprobe: URL { binDirectory.appendingPathComponent("ffprobe") }
}

/// Command line and environment of the worker process.
public struct LaunchSpec: Equatable, Sendable {
    public var executable: URL
    public var arguments: [String]
    public var environment: [String: String]

    public init(executable: URL, arguments: [String], environment: [String: String]) {
        self.executable = executable
        self.arguments = arguments
        self.environment = environment
    }

    /// Builds the launch of the bundled worker.
    ///
    /// The token goes into the environment (`VP_WORKER_TOKEN`), never onto the command line,
    /// where any user could read it with `ps`. Inherited `VP_*` variables are dropped so a
    /// shell setup cannot change the worker behind the app's back. `--exit-with-parent` ties the
    /// worker to the app: it stops when its stdin, a pipe held by the app, closes.
    /// `--sync-settings` keeps name and parallel jobs in sync with the server (`sync`).
    public static func make(
        settings: WorkerSettings,
        sync: SettingsSyncState = SettingsSyncState(),
        token: String,
        layout: BundleLayout,
        workDirectory: URL,
        inheritedEnvironment: [String: String]
    ) -> LaunchSpec {
        var arguments = [
            "--status-json",
            "--exit-with-parent",
            "--server", settings.serverURL.trimmingCharacters(in: .whitespaces),
            "--concurrency", String(settings.concurrency),
            "--access", settings.access.rawValue,
            "--work-dir", workDirectory.path,
            "--ffmpeg", layout.ffmpeg.path,
            "--ffprobe", layout.ffprobe.path,
            "--sync-settings",
            "--settings-revision", String(sync.revision),
        ]
        if sync.localChanges {
            arguments.append("--settings-changed")
        }
        let name = settings.workerName.trimmingCharacters(in: .whitespaces)
        if !name.isEmpty {
            arguments += ["--name", name]
        }
        let root = settings.sharedRoot.trimmingCharacters(in: .whitespaces)
        if !root.isEmpty && settings.access != .download {
            arguments += ["--shared-root", root]
        }
        var environment = inheritedEnvironment.filter { !$0.key.hasPrefix("VP_") }
        environment["VP_WORKER_TOKEN"] = token.trimmingCharacters(in: .whitespacesAndNewlines)
        if environment["RUST_LOG"] == nil {
            environment["RUST_LOG"] = "info"
        }
        return LaunchSpec(executable: layout.worker, arguments: arguments, environment: environment)
    }
}
