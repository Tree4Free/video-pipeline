import Foundation

/// Result of the `storage_root` check (settings window, later the periodic check in #282).
public enum StorageRootStatus: Equatable, Sendable {
    case ok
    case notSet
    case missing
    case notADirectory
    case notReadable
    case timedOut

    public static let defaultTimeout: TimeInterval = 5

    /// Synchronous check; may block on a hanging mount, so UI code uses `checkWithTimeout`.
    public static func check(_ path: String, files: FileChecking) -> StorageRootStatus {
        if path.isEmpty { return .notSet }
        if files.directoryExists(path) {
            return files.isReadable(path) ? .ok : .notReadable
        }
        return files.fileExists(path) ? .notADirectory : .missing
    }

    /// Runs `check` off the calling task and gives up after `timeout` seconds.
    public static func checkWithTimeout(
        _ path: String,
        files: FileChecking,
        timeout: TimeInterval = StorageRootStatus.defaultTimeout
    ) async -> StorageRootStatus {
        let box = UncheckedFiles(files)
        let result = await runBlocking(timeout: timeout) {
            StorageRootStatus.check(path, files: box.files)
        }
        return result ?? .timedOut
    }
}

/// Carries a `FileChecking` into the `@Sendable` closure; the checkers are stateless or read-only.
private struct UncheckedFiles: @unchecked Sendable {
    let files: FileChecking

    init(_ files: FileChecking) {
        self.files = files
    }
}
