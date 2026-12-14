import Foundation

/// A published build of the app: a GitHub release tagged `macos-app-v<version>-build.<n>` that carries
/// the zipped app bundle (`UpdateFeed.archiveName`).
public struct AppRelease: Equatable, Sendable {
    public let version: String
    /// `CFBundleVersion` of the build (the CI run number); the only value compared for "newer".
    public let build: Int
    public let tag: String
    public let pageURL: URL?
    public let notes: String
    public let archiveURL: URL
    public let archiveSize: Int
    /// Lowercase hex SHA-256 of the archive, from the asset's `digest` in the GitHub API.
    public let archiveSHA256: String

    public init(
        version: String, build: Int, tag: String, pageURL: URL?, notes: String, archiveURL: URL,
        archiveSize: Int, archiveSHA256: String
    ) {
        self.version = version
        self.build = build
        self.tag = tag
        self.pageURL = pageURL
        self.notes = notes
        self.archiveURL = archiveURL
        self.archiveSize = archiveSize
        self.archiveSHA256 = archiveSHA256
    }

    /// Same format as `AppInfo.version`: `0.1.0 (123)`.
    public var displayVersion: String { "\(version) (\(build))" }
}

/// Where updates come from and how releases are recognised. Pure logic, no networking.
public enum UpdateFeed {
    public static let repository = "Tree4Free/video-pipeline"
    public static let tagPrefix = "macos-app-v"
    public static let archiveName = "VideoPipeline-macos-arm64.zip"
    /// The newest releases of the whole repository; app releases are filtered by tag.
    public static let releasesURL = URL(string: "https://api.github.com/repos/\(repository)/releases?per_page=30")

    /// `macos-app-v0.1.0-build.123` → (`0.1.0`, 123); nil for any other tag.
    public static func parseTag(_ tag: String) -> (version: String, build: Int)? {
        guard tag.hasPrefix(tagPrefix) else { return nil }
        let rest = tag.dropFirst(tagPrefix.count)
        guard let marker = rest.range(of: "-build.", options: .backwards) else { return nil }
        let version = String(rest[rest.startIndex..<marker.lowerBound])
        let buildText = rest[marker.upperBound...]
        guard !version.isEmpty, !buildText.isEmpty, buildText.allSatisfy({ $0.isASCII && $0.isNumber }),
            let build = Int(buildText), build > 0
        else { return nil }
        return (version, build)
    }

    /// `sha256:<64 hex>` (GitHub asset digest) → lowercase hex; nil for other algorithms or malformed values.
    public static func sha256Hex(fromDigest digest: String?) -> String? {
        guard let digest = digest, digest.hasPrefix("sha256:") else { return nil }
        let hex = digest.dropFirst("sha256:".count).lowercased()
        guard hex.count == 64, hex.allSatisfy({ $0.isHexDigit }) else { return nil }
        return hex
    }

    /// App releases in a GitHub `GET /repos/{owner}/{repo}/releases` response. Drafts, prereleases,
    /// foreign tags and releases without a verifiable archive are left out.
    public static func releases(fromJSON data: Data) throws -> [AppRelease] {
        let decoded = try JSONDecoder().decode([GitHubRelease].self, from: data)
        return decoded.compactMap { release in
            guard !release.draft, !release.prerelease, let parsed = parseTag(release.tagName),
                let asset = release.assets.first(where: { $0.name == archiveName }),
                let url = URL(string: asset.browserDownloadURL), url.scheme == "https",
                let sha = sha256Hex(fromDigest: asset.digest), asset.size > 0
            else { return nil }
            return AppRelease(
                version: parsed.version, build: parsed.build, tag: release.tagName,
                pageURL: release.htmlURL.flatMap { URL(string: $0) }, notes: release.body ?? "",
                archiveURL: url, archiveSize: asset.size, archiveSHA256: sha)
        }
    }

    /// The release with the highest build number above `currentBuild`, if any.
    public static func newest(in releases: [AppRelease], newerThan currentBuild: Int) -> AppRelease? {
        releases.filter { $0.build > currentBuild }.max { $0.build < $1.build }
    }

    /// `CFBundleVersion` as a number; nil for development builds without a usable build number.
    public static func currentBuild(infoDictionary: [String: Any]?) -> Int? {
        guard let text = infoDictionary?["CFBundleVersion"] as? String, let build = Int(text), build > 0 else {
            return nil
        }
        return build
    }
}

/// Why updates cannot be installed in place; nil from `installBlocker` when they can.
public enum UpdateInstallBlocker: Equatable, Sendable {
    /// Gatekeeper runs quarantined apps from a read-only, randomised copy.
    case translocated
    /// The folder containing the app is not writable for this user.
    case notWritable(folder: String)
    /// Not started from an `.app` bundle (e.g. `swift run`).
    case notBundled

    public var message: String {
        switch self {
        case .translocated:
            return "Move Video Pipeline to the Applications folder and open it from there to enable updates."
        case .notWritable(let folder):
            return "Updates need write access to \(folder)."
        case .notBundled:
            return "Updates are only available for the bundled app."
        }
    }
}

public enum UpdateInstaller {
    public static func installBlocker(appPath: String, parentWritable: Bool) -> UpdateInstallBlocker? {
        guard appPath.hasSuffix(".app") else { return .notBundled }
        if appPath.contains("/AppTranslocation/") { return .translocated }
        if !parentWritable {
            return .notWritable(folder: (appPath as NSString).deletingLastPathComponent)
        }
        return nil
    }

    /// Script run by `/bin/sh` after the app has quit: waits for `pid` to exit (at most 10 minutes),
    /// moves the installed app aside, moves the new app into place (rolling back on failure), clears
    /// quarantine and, if `relaunch` is 1, opens the app again. Paths are passed as positional arguments,
    /// never interpolated.
    public static let swapScript = """
        pid="$1"; app="$2"; new="$3"; old="$4"; relaunch="$5"
        i=0
        while kill -0 "$pid" 2>/dev/null; do
          i=$((i + 1))
          if [ "$i" -gt 1200 ]; then exit 1; fi
          sleep 0.5
        done
        mv "$app" "$old" || exit 1
        if ! mv "$new" "$app"; then
          mv "$old" "$app"
          if [ "$relaunch" = 1 ]; then open "$app"; fi
          exit 1
        fi
        xattr -dr com.apple.quarantine "$app" 2>/dev/null
        if [ "$relaunch" = 1 ]; then open "$app"; fi
        exit 0
        """

    /// Arguments for `/bin/sh` (`sh -c <script> sh <pid> <app> <new> <old> <relaunch>`). `old` must not exist
    /// yet and should be on the same volume as `app` so that both moves are atomic renames.
    public static func swapArguments(
        pid: Int32, installedApp: String, newApp: String, backup: String, relaunch: Bool
    ) -> [String] {
        ["-c", swapScript, "sh", String(pid), installedApp, newApp, backup, relaunch ? "1" : "0"]
    }
}

private struct GitHubRelease: Decodable {
    let tagName: String
    let draft: Bool
    let prerelease: Bool
    let htmlURL: String?
    let body: String?
    let assets: [GitHubAsset]

    enum CodingKeys: String, CodingKey {
        case tagName = "tag_name"
        case draft
        case prerelease
        case htmlURL = "html_url"
        case body
        case assets
    }
}

private struct GitHubAsset: Decodable {
    let name: String
    let size: Int
    let digest: String?
    let browserDownloadURL: String

    enum CodingKeys: String, CodingKey {
        case name
        case size
        case digest
        case browserDownloadURL = "browser_download_url"
    }
}
