import Foundation

/// The settings field an issue belongs to; the settings UI (#287) shows the message at that field.
public enum SettingsField: Hashable, Sendable {
    case natsURL
    case natsCAFile
    case natsUser(ServiceRole)
    case natsPassword(ServiceRole)
    case instanceHost
    case storageRoot
    case encoderWorkdir
    case toolOverride(ToolOverrideKey)
}

public struct ValidationIssue: Equatable, Sendable {
    public let field: SettingsField
    public let message: String

    public init(field: SettingsField, message: String) {
        self.field = field
        self.message = message
    }
}

/// File system queries needed by the validation, abstracted for tests.
public protocol FileChecking {
    func fileExists(_ path: String) -> Bool
    func directoryExists(_ path: String) -> Bool
    func isReadable(_ path: String) -> Bool
    func isExecutable(_ path: String) -> Bool
}

public struct FileManagerFileChecker: FileChecking {
    public init() {}

    public func fileExists(_ path: String) -> Bool {
        var isDirectory: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &isDirectory) && !isDirectory.boolValue
    }

    public func directoryExists(_ path: String) -> Bool {
        var isDirectory: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &isDirectory) && isDirectory.boolValue
    }

    public func isReadable(_ path: String) -> Bool {
        FileManager.default.isReadableFile(atPath: path)
    }

    public func isExecutable(_ path: String) -> Bool {
        FileManager.default.isExecutableFile(atPath: path)
    }
}

private func trimmedSlashes(_ path: String) -> String {
    var result = path
    while result.count > 1 && result.hasSuffix("/") {
        result.removeLast()
    }
    return result
}

private func isInside(_ path: String, directory: String) -> Bool {
    let p = trimmedSlashes(path)
    let d = trimmedSlashes(directory)
    if d == "/" { return true }
    return p == d || p.hasPrefix(d + "/")
}

private func toolName(_ key: ToolOverrideKey) -> String {
    switch key {
    case .vpEncoder: return "vp-encoder"
    case .ffmpeg: return "ffmpeg"
    case .ffprobe: return "ffprobe"
    case .svtav1: return "SvtAv1EncApp"
    case .xav: return "xav"
    case .hashWorker: return "hash worker"
    }
}

/// Validates all settings. `storedPasswords` is the set of roles that have a password in the secret store.
/// A missing `storageRoot` directory is deliberately not an error: the share may simply not be mounted yet
/// (that state is shown separately by the storage check).
public func validate(
    _ settings: AppSettings,
    storedPasswords: Set<ServiceRole>,
    files: FileChecking
) -> [ValidationIssue] {
    var result: [ValidationIssue] = []

    if case .failure(let error) = NatsEndpoint.parse(settings.natsURL) {
        result.append(ValidationIssue(field: .natsURL, message: error.description))
    }

    if let ca = settings.natsCAFile, !ca.isEmpty {
        if !ca.hasPrefix("/") {
            result.append(ValidationIssue(field: .natsCAFile, message: "CA file must be an absolute path"))
        } else if !files.fileExists(ca) || !files.isReadable(ca) {
            result.append(ValidationIssue(field: .natsCAFile, message: "CA file does not exist or is not readable"))
        }
    }

    for role in ServiceRole.allCases {
        let user = settings.natsUser(for: role)
        if user.isEmpty {
            result.append(ValidationIssue(field: .natsUser(role), message: "User is required"))
        } else if user.rangeOfCharacter(from: .whitespacesAndNewlines) != nil {
            result.append(ValidationIssue(field: .natsUser(role), message: "User must not contain whitespace"))
        }
        if !storedPasswords.contains(role) {
            result.append(ValidationIssue(field: .natsPassword(role), message: "Password is not set"))
        }
    }

    if !InstanceName.isValidHost(settings.instanceHost) {
        result.append(
            ValidationIssue(
                field: .instanceHost,
                message: "Use letters, digits, '.', '_' or '-' (max 253 characters, starting with a letter or digit)"
            ))
    }

    if settings.storageRoot.isEmpty {
        result.append(ValidationIssue(field: .storageRoot, message: "Storage root is required"))
    } else if !settings.storageRoot.hasPrefix("/") {
        result.append(ValidationIssue(field: .storageRoot, message: "Storage root must be an absolute path"))
    }

    let rootIsAbsolute = settings.storageRoot.hasPrefix("/")
    if settings.encoderWorkdir.isEmpty {
        result.append(ValidationIssue(field: .encoderWorkdir, message: "Work directory is required"))
    } else if !settings.encoderWorkdir.hasPrefix("/") {
        result.append(ValidationIssue(field: .encoderWorkdir, message: "Work directory must be an absolute path"))
    } else if isInside(settings.encoderWorkdir, directory: "/Volumes") {
        result.append(
            ValidationIssue(
                field: .encoderWorkdir,
                message: "Work directory must be on the local disk, not on a mounted volume"
            ))
    } else if rootIsAbsolute && isInside(settings.encoderWorkdir, directory: settings.storageRoot) {
        result.append(
            ValidationIssue(field: .encoderWorkdir, message: "Work directory must not be inside the storage root"))
    }

    for key in ToolOverrideKey.allCases {
        guard let path = settings.toolOverrides.value(for: key) else { continue }
        if !path.hasPrefix("/") {
            result.append(
                ValidationIssue(field: .toolOverride(key), message: "\(toolName(key)) path must be absolute"))
        } else if !files.isExecutable(path) {
            result.append(
                ValidationIssue(field: .toolOverride(key), message: "\(toolName(key)) is not an executable file"))
        }
    }

    return result
}

/// The issues that block starting one service. The encoder does not need the hasher's credentials and vice
/// versa; the hasher needs neither the work directory nor the encoder-only tools.
public func issues(_ all: [ValidationIssue], for role: ServiceRole) -> [ValidationIssue] {
    all.filter { issue in
        switch issue.field {
        case .natsUser(let other), .natsPassword(let other):
            return other == role
        case .encoderWorkdir:
            return role == .encoder
        case .toolOverride(let key):
            switch key {
            case .vpEncoder, .svtav1, .xav: return role == .encoder
            case .hashWorker: return role == .hashWorker
            case .ffmpeg, .ffprobe: return true
            }
        case .natsURL, .natsCAFile, .instanceHost, .storageRoot:
            return true
        }
    }
}
