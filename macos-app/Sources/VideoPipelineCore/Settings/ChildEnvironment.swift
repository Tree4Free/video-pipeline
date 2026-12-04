import Foundation

/// Location of the bundled tools inside the `.app` (design doc 11.2, produced by #280/#281).
public enum BundleLayout {
    public static let binRelativePath = "Contents/Resources/bin"
    /// Root of the embedded Python runtime (python-build-standalone, #281).
    public static let pythonRelativePath = "Contents/Resources/python"
    public static let vpEncoderName = "vp-encoder"
    public static let ffmpegName = "ffmpeg"
    public static let ffprobeName = "ffprobe"
    public static let svtav1Name = "SvtAv1EncApp"

    public static func binDirectory(appBundlePath: String) -> String {
        var base = appBundlePath
        while base.count > 1 && base.hasSuffix("/") {
            base.removeLast()
        }
        return base + "/" + binRelativePath
    }

    /// The embedded interpreter. The console script `bin/vp-hash-service` is deliberately not used
    /// (see `LaunchCommand.hasher`).
    public static func pythonExecutable(appBundlePath: String) -> String {
        var base = appBundlePath
        while base.count > 1 && base.hasSuffix("/") {
            base.removeLast()
        }
        return base + "/" + pythonRelativePath + "/bin/python3"
    }
}

/// Paths of the tools a child process uses: override, else bundled, else the bare program name.
public struct ResolvedTools: Equatable, Sendable {
    public var vpEncoder: String
    public var ffmpeg: String
    public var ffprobe: String
    public var svtav1: String
    /// Only set when overridden; xav is not bundled.
    public var xav: String?
    /// Directory of the bundled tools, if the app is running from a bundle.
    public var binDirectory: String?

    public init(
        vpEncoder: String,
        ffmpeg: String,
        ffprobe: String,
        svtav1: String,
        xav: String? = nil,
        binDirectory: String? = nil
    ) {
        self.vpEncoder = vpEncoder
        self.ffmpeg = ffmpeg
        self.ffprobe = ffprobe
        self.svtav1 = svtav1
        self.xav = xav
        self.binDirectory = binDirectory
    }

    public static func resolve(overrides: ToolOverrides, bundleBinDirectory: String?) -> ResolvedTools {
        func pick(_ key: ToolOverrideKey, _ name: String) -> String {
            if let override = overrides.value(for: key) { return override }
            if let bin = bundleBinDirectory { return bin + "/" + name }
            return name
        }
        return ResolvedTools(
            vpEncoder: pick(.vpEncoder, BundleLayout.vpEncoderName),
            ffmpeg: pick(.ffmpeg, BundleLayout.ffmpegName),
            ffprobe: pick(.ffprobe, BundleLayout.ffprobeName),
            svtav1: pick(.svtav1, BundleLayout.svtav1Name),
            xav: overrides.value(for: .xav),
            binDirectory: bundleBinDirectory
        )
    }
}

/// Maps settings to the environment of one child process. Pure function, no I/O.
///
/// Passwords are passed only through the child's environment (`VP_NATS_PASSWORD`), never logged and never
/// written to a file. Nothing but the whitelisted variables of `base` is inherited.
///
/// `VP_*` inventory (read today by `crates/common`, `crates/encoder`, `python/hash-service/src`):
///
/// | Variable | Read by | Set by the app | Reason |
/// |---|---|---|---|
/// | `VP_NATS_URL` | all | yes | settings |
/// | `VP_NATS_CA_FILE` | all | if configured | settings |
/// | `VP_NATS_USER` | all | yes | settings, per role |
/// | `VP_NATS_PASSWORD` | all | if user and password exist | Keychain; only together with the user |
/// | `VP_INSTANCE` | all | yes | settings (host part) |
/// | `VP_STORAGE_ROOT` | all | if configured | settings |
/// | `VP_LOG_FORMAT` | all | yes (`json`) | structured logs for the app's log viewer |
/// | `VP_LOG_LEVEL` | hasher | yes | settings (`pythonLevel`) |
/// | `VP_WORKDIR` | encoder | yes | settings |
/// | `VP_FFMPEG`, `VP_FFPROBE`, `VP_SVTAV1` | encoder | yes | bundled path or override |
/// | `VP_XAV` | encoder | only if overridden | xav is not bundled |
/// | `VP_HEARTBEAT_INTERVAL_S` | all | no | default is right |
/// | `VP_NATS_CONNECT_TIMEOUT_S` | hasher | no | default is right |
/// | `VP_DEV_FAULTS` | all | no | fault injection, never in the app |
/// | `VP_LOG_FORWARD_LEVEL` | all | no | default `info` is right; NATS log forwarding (#366/#369) |
/// | `VP_GIT_COMMIT` | none at run time | no | build time only: baked in by `vp-build-info` / `BUILD_COMMIT`, exported by `build-app.sh` |
/// | `VP_STATE_DIR`, `VP_MATCHER_INDEX`, `VP_MATCHER_SNAPSHOT_INTERVAL_S` | matcher | no | matcher runs on the NAS |
/// | `VP_EXIT_WITH_PARENT` | all | no | added by `supervisedEnvironment` (#279) |
/// | `VP_STATUS_PIPE` | all | no | FIFO path set by the launcher (#283), not by `ChildEnvironment` |
///
/// In addition `RUST_LOG` is set for the encoder (log level) and `PATH` for both (bundled `ffmpeg`/`ffprobe`
/// are found by name by the hasher, which has no `VP_FFMPEG` variable; no Homebrew paths).
public enum ChildEnvironment {
    /// Every `VP_*` variable the app knows about, set or deliberately not set (see the table above).
    /// `EnvInventoryTests` checks that all variables read by the services are listed here.
    public static let knownVariables: Set<String> = [
        "VP_NATS_URL", "VP_NATS_CA_FILE", "VP_NATS_USER", "VP_NATS_PASSWORD",
        "VP_INSTANCE", "VP_STORAGE_ROOT", "VP_LOG_FORMAT", "VP_LOG_LEVEL",
        "VP_WORKDIR", "VP_FFMPEG", "VP_FFPROBE", "VP_SVTAV1", "VP_XAV",
        "VP_HEARTBEAT_INTERVAL_S", "VP_NATS_CONNECT_TIMEOUT_S", "VP_DEV_FAULTS",
        "VP_STATE_DIR", "VP_MATCHER_INDEX", "VP_MATCHER_SNAPSHOT_INTERVAL_S",
        "VP_EXIT_WITH_PARENT", "VP_STATUS_PIPE", "VP_LOG_FORWARD_LEVEL", "VP_GIT_COMMIT",
    ]

    /// Variables copied from the app's own environment.
    public static let passthroughVariables = ["HOME", "USER", "LOGNAME", "TMPDIR", "LANG"]

    static let systemPath = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]

    public static func make(
        role: ServiceRole,
        settings: AppSettings,
        password: String?,
        tools: ResolvedTools,
        base: [String: String]
    ) -> [String: String] {
        var env: [String: String] = [:]
        for name in passthroughVariables {
            if let value = base[name] { env[name] = value }
        }

        var pathEntries: [String] = []
        if let bin = tools.binDirectory { pathEntries.append(bin) }
        for tool in [tools.ffmpeg, tools.ffprobe] where tool.hasPrefix("/") {
            let directory = URL(fileURLWithPath: tool).deletingLastPathComponent().path
            if !pathEntries.contains(directory) { pathEntries.append(directory) }
        }
        env["PATH"] = (pathEntries + systemPath).joined(separator: ":")

        env["VP_NATS_URL"] = settings.natsURL
        if let ca = settings.natsCAFile, !ca.isEmpty { env["VP_NATS_CA_FILE"] = ca }
        let user = settings.natsUser(for: role)
        if !user.isEmpty, let password = password, !password.isEmpty {
            env["VP_NATS_USER"] = user
            env["VP_NATS_PASSWORD"] = password
        }
        env["VP_INSTANCE"] = settings.instanceHost
        if !settings.storageRoot.isEmpty { env["VP_STORAGE_ROOT"] = settings.storageRoot }
        env["VP_LOG_FORMAT"] = "json"

        switch role {
        case .encoder:
            env["RUST_LOG"] = settings.logLevel.rustFilter
            env["VP_WORKDIR"] = settings.encoderWorkdir
            env["VP_FFMPEG"] = tools.ffmpeg
            env["VP_FFPROBE"] = tools.ffprobe
            env["VP_SVTAV1"] = tools.svtav1
            if let xav = tools.xav { env["VP_XAV"] = xav }
        case .hashWorker:
            env["VP_LOG_LEVEL"] = settings.logLevel.pythonLevel
        }
        return env
    }
}
