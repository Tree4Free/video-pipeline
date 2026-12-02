import Foundation

/// Program and arguments of a child process. Pure value; the supervisor (#279) combines it with
/// `ChildEnvironment.make`.
public struct LaunchCommand: Equatable, Sendable {
    public var executable: String
    public var arguments: [String]

    public init(executable: String, arguments: [String] = []) {
        self.executable = executable
        self.arguments = arguments
    }

    /// The encoder is a single binary configured through its environment.
    public static func encoder(tools: ResolvedTools) -> LaunchCommand {
        LaunchCommand(executable: tools.vpEncoder)
    }

    /// The hash worker.
    ///
    /// - With a `hashWorker` override: the override (a `vp-hash-service` console script, e.g. from a
    ///   development venv) with the argument `worker`.
    /// - Inside a bundle: the embedded `python3` running `-m hash_service worker`. The console script
    ///   in the bundle is not used because its shebang is the absolute path of the build machine,
    ///   so it is not relocatable. `-I` (isolated) ignores `PYTHON*` variables and the user site, so
    ///   no system or Homebrew Python is reached; `-B` writes no `.pyc` into the signed bundle
    ///   (they are precompiled at build time); `-u` gives unbuffered logs for the supervisor.
    /// - Without a bundle (`swift run` during development): `vp-hash-service worker` found via `PATH`.
    public static func hasher(overrides: ToolOverrides, appBundlePath: String?) -> LaunchCommand {
        if let override = overrides.value(for: .hashWorker) {
            return LaunchCommand(executable: override, arguments: ["worker"])
        }
        if let bundle = appBundlePath {
            return LaunchCommand(
                executable: BundleLayout.pythonExecutable(appBundlePath: bundle),
                arguments: ["-I", "-B", "-u", "-m", "hash_service", "worker"])
        }
        return LaunchCommand(executable: "vp-hash-service", arguments: ["worker"])
    }
}
