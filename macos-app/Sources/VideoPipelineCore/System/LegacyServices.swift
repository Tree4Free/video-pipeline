import Foundation

/// Detects launchd jobs left over from the old installation (`deploy/macos/legacy/install.sh`, #284).
/// Only plist files are checked; `launchctl` is never called, so this cannot hang.
public enum LegacyServices {
    /// launchd labels of the old encoder and hash worker services.
    public static let labels: [String] = [
        "com.tree4free.vp.encoder",
        "com.tree4free.vp.hash-worker",
    ]

    /// Paths of the old plists that exist: user LaunchAgents first, then system LaunchDaemons,
    /// each in the order of `labels`.
    public static func installedPlists(homeDirectory: String, files: FileChecking) -> [String] {
        var candidates: [String] = []
        for label in labels {
            candidates.append(homeDirectory + "/Library/LaunchAgents/" + label + ".plist")
        }
        for label in labels {
            candidates.append("/Library/LaunchDaemons/" + label + ".plist")
        }
        return candidates.filter { files.fileExists($0) }
    }
}
