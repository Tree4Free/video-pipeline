import Foundation

/// Log verbosity chosen in the settings; mapped to the child processes' own log variables.
public enum LogLevel: String, Codable, CaseIterable, Sendable {
    case error
    case warn
    case info
    case debug
    case trace

    /// Value for `RUST_LOG` (Rust services).
    public var rustFilter: String { rawValue }

    /// Value for `VP_LOG_LEVEL` (Python hash worker, names of the `logging` module).
    public var pythonLevel: String {
        switch self {
        case .error: return "ERROR"
        case .warn: return "WARNING"
        case .info: return "INFO"
        case .debug: return "DEBUG"
        case .trace: return "DEBUG"
        }
    }
}

/// The tools whose bundled location can be overridden (development and tests).
public enum ToolOverrideKey: String, CaseIterable, Hashable, Sendable {
    case vpEncoder
    case ffmpeg
    case ffprobe
    case svtav1
    case xav
    case hashWorker
}

/// Optional absolute paths replacing the tools bundled in the app. `nil` or empty means "use the bundled tool".
public struct ToolOverrides: Codable, Equatable, Sendable {
    public var vpEncoder: String?
    public var ffmpeg: String?
    public var ffprobe: String?
    public var svtav1: String?
    public var xav: String?
    public var hashWorker: String?

    public init(
        vpEncoder: String? = nil,
        ffmpeg: String? = nil,
        ffprobe: String? = nil,
        svtav1: String? = nil,
        xav: String? = nil,
        hashWorker: String? = nil
    ) {
        self.vpEncoder = vpEncoder
        self.ffmpeg = ffmpeg
        self.ffprobe = ffprobe
        self.svtav1 = svtav1
        self.xav = xav
        self.hashWorker = hashWorker
    }

    /// The override for a tool; `nil` when unset or empty.
    public func value(for key: ToolOverrideKey) -> String? {
        let raw: String?
        switch key {
        case .vpEncoder: raw = vpEncoder
        case .ffmpeg: raw = ffmpeg
        case .ffprobe: raw = ffprobe
        case .svtav1: raw = svtav1
        case .xav: raw = xav
        case .hashWorker: raw = hashWorker
        }
        guard let value = raw, !value.isEmpty else { return nil }
        return value
    }
}

/// All user-editable settings. Passwords are deliberately **not** part of this type: they live only in the
/// `SecretStore` (Keychain), so they cannot end up in `UserDefaults` by construction.
public struct AppSettings: Codable, Equatable, Sendable {
    public static let currentVersion = 1

    /// Storage format version, written for later migrations.
    public var version: Int
    /// NATS server URL (`VP_NATS_URL`), e.g. `tls://nas.local:4222`.
    public var natsURL: String
    /// CA file for `tls://` (`VP_NATS_CA_FILE`); `nil` = system trust store.
    public var natsCAFile: String?
    public var encoderNatsUser: String
    public var hasherNatsUser: String
    /// Host part of the instance name (`VP_INSTANCE`); the catalog shows `<service>@<host>`.
    public var instanceHost: String
    /// Root of the media storage as mounted on this Mac (`VP_STORAGE_ROOT`).
    public var storageRoot: String
    /// Local scratch directory of the encoder (`VP_WORKDIR`); must be on a local disk.
    public var encoderWorkdir: String
    public var logLevel: LogLevel
    public var toolOverrides: ToolOverrides

    private enum CodingKeys: String, CodingKey {
        case version
        case natsURL
        case natsCAFile
        case encoderNatsUser
        case hasherNatsUser
        case instanceHost
        case storageRoot
        case encoderWorkdir
        case logLevel
        case toolOverrides
    }

    public init(
        version: Int = AppSettings.currentVersion,
        natsURL: String,
        natsCAFile: String? = nil,
        encoderNatsUser: String,
        hasherNatsUser: String,
        instanceHost: String,
        storageRoot: String,
        encoderWorkdir: String,
        logLevel: LogLevel = .info,
        toolOverrides: ToolOverrides = ToolOverrides()
    ) {
        self.version = version
        self.natsURL = natsURL
        self.natsCAFile = natsCAFile
        self.encoderNatsUser = encoderNatsUser
        self.hasherNatsUser = hasherNatsUser
        self.instanceHost = instanceHost
        self.storageRoot = storageRoot
        self.encoderWorkdir = encoderWorkdir
        self.logLevel = logLevel
        self.toolOverrides = toolOverrides
    }

    /// Tolerant decoding: missing keys fall back to the defaults, unknown keys are ignored, so adding a
    /// field later never discards the stored settings.
    public init(from decoder: Decoder) throws {
        let fallback = AppSettings.defaults(hostName: "", homeDirectory: "")
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.version = try c.decodeIfPresent(Int.self, forKey: .version) ?? AppSettings.currentVersion
        self.natsURL = try c.decodeIfPresent(String.self, forKey: .natsURL) ?? fallback.natsURL
        self.natsCAFile = try c.decodeIfPresent(String.self, forKey: .natsCAFile)
        self.encoderNatsUser = try c.decodeIfPresent(String.self, forKey: .encoderNatsUser) ?? fallback.encoderNatsUser
        self.hasherNatsUser = try c.decodeIfPresent(String.self, forKey: .hasherNatsUser) ?? fallback.hasherNatsUser
        self.instanceHost = try c.decodeIfPresent(String.self, forKey: .instanceHost) ?? fallback.instanceHost
        self.storageRoot = try c.decodeIfPresent(String.self, forKey: .storageRoot) ?? fallback.storageRoot
        self.encoderWorkdir = try c.decodeIfPresent(String.self, forKey: .encoderWorkdir) ?? fallback.encoderWorkdir
        self.logLevel = try c.decodeIfPresent(LogLevel.self, forKey: .logLevel) ?? fallback.logLevel
        self.toolOverrides = try c.decodeIfPresent(ToolOverrides.self, forKey: .toolOverrides) ?? ToolOverrides()
    }

    /// Defaults for a fresh install. `storageRoot` stays empty: the user has to choose it.
    public static func defaults(hostName: String, homeDirectory: String) -> AppSettings {
        AppSettings(
            natsURL: "tls://nas.local:4222",
            natsCAFile: nil,
            encoderNatsUser: ServiceRole.encoder.serviceName,
            hasherNatsUser: ServiceRole.hashWorker.serviceName,
            instanceHost: InstanceName.defaultHost(from: hostName),
            storageRoot: "",
            encoderWorkdir: defaultWorkdir(homeDirectory: homeDirectory),
            logLevel: .info,
            toolOverrides: ToolOverrides()
        )
    }

    public static func defaultWorkdir(homeDirectory: String) -> String {
        homeDirectory + "/Library/Application Support/VideoPipeline/encoder-work"
    }

    public func natsUser(for role: ServiceRole) -> String {
        switch role {
        case .encoder: return encoderNatsUser
        case .hashWorker: return hasherNatsUser
        }
    }
}
