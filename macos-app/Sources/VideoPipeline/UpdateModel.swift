import AppKit
import CryptoKit
import Foundation
import VideoPipelineCore
import os

/// Auto-update from GitHub Releases: checks the release feed at launch and every few hours, downloads
/// a newer build in the background, verifies it (size, SHA-256 from the GitHub asset digest, bundle id,
/// build number, code signature) and installs it when the app quits. Owned by `AppDelegate`.
@MainActor
final class UpdateModel: ObservableObject {
    enum Phase: Equatable {
        case idle
        case checking
        case upToDate
        case downloading(AppRelease)
        /// Verified and unpacked; swapped in when the app quits.
        case ready(AppRelease)
        case failed(String)
    }

    private static let autoCheckKey = "app.autoCheckUpdates"
    private static let launchDelay: TimeInterval = 15
    private static let checkInterval: TimeInterval = 6 * 60 * 60
    private static let logger = Logger(subsystem: "com.tree4free.videopipeline", category: "update")

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var lastChecked: Date?

    /// App preference outside `AppSettings`, like `SystemModel.preventSleep`.
    @Published var autoCheck: Bool {
        didSet {
            defaults.set(autoCheck, forKey: UpdateModel.autoCheckKey)
            scheduleTimer()
        }
    }

    let currentBuild: Int?
    let blocker: UpdateInstallBlocker?

    private let defaults: UserDefaults
    private let session: URLSession
    private let appURL: URL
    private var timer: Timer?
    private var task: Task<Void, Never>?
    /// The unpacked new bundle and the backup path for the swap script.
    private var staged: (newApp: URL, backup: URL)?
    /// Set by "Restart to Update"; a plain quit installs the update without opening the app again.
    private var relaunchOnQuit = false

    init(defaults: UserDefaults = .standard, bundle: Bundle = .main) {
        self.defaults = defaults
        self.autoCheck = defaults.object(forKey: UpdateModel.autoCheckKey) as? Bool ?? true
        self.appURL = bundle.bundleURL
        self.currentBuild = UpdateFeed.currentBuild(infoDictionary: bundle.infoDictionary)
        let parent = bundle.bundleURL.deletingLastPathComponent().path
        self.blocker =
            currentBuild == nil
            ? .notBundled
            : UpdateInstaller.installBlocker(
                appPath: bundle.bundleURL.path,
                parentWritable: FileManager.default.isWritableFile(atPath: parent))
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 60
        config.httpAdditionalHeaders = [
            "Accept": "application/vnd.github+json",
            "User-Agent": "VideoPipeline-macOS-updater",
        ]
        self.session = URLSession(configuration: config)
    }

    var isEnabled: Bool { blocker == nil }

    var isBusy: Bool {
        switch phase {
        case .checking, .downloading: return true
        default: return false
        }
    }

    /// First automatic check shortly after launch, then every `checkInterval`.
    func start() {
        guard isEnabled else { return }
        if autoCheck {
            DispatchQueue.main.asyncAfter(deadline: .now() + UpdateModel.launchDelay) { [weak self] in
                guard let self = self, self.autoCheck else { return }
                self.checkNow()
            }
        }
        scheduleTimer()
    }

    func checkNow() {
        guard isEnabled, !isBusy else { return }
        if case .ready = phase { return }
        task = Task { [weak self] in await self?.run() }
    }

    /// Quits the app; the delegate starts the swap in `installOnQuit` and the new build relaunches.
    func restartToInstall(supervisor: SupervisorModel) {
        guard case .ready = phase else { return }
        relaunchOnQuit = true
        supervisor.userQuitRequested = true
        NSApp.terminate(nil)
    }

    /// Called from `applicationWillTerminate`: starts the detached swap script if an update is staged.
    func installOnQuit() {
        guard case .ready(let release) = phase, let staged = staged else { return }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = UpdateInstaller.swapArguments(
            pid: ProcessInfo.processInfo.processIdentifier, installedApp: appURL.path,
            newApp: staged.newApp.path, backup: staged.backup.path, relaunch: relaunchOnQuit)
        process.environment = ["PATH": "/usr/bin:/bin:/usr/sbin:/sbin"]
        do {
            try process.run()
            UpdateModel.logger.info("installing update \(release.displayVersion, privacy: .public) on quit")
        } catch {
            UpdateModel.logger.error("cannot start update installer: \(error.localizedDescription, privacy: .public)")
        }
    }

    private func scheduleTimer() {
        timer?.invalidate()
        timer = nil
        guard isEnabled, autoCheck else { return }
        timer = Timer.scheduledTimer(withTimeInterval: UpdateModel.checkInterval, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkNow() }
        }
    }

    private func run() async {
        guard let currentBuild = currentBuild, let feedURL = UpdateFeed.releasesURL else { return }
        phase = .checking
        do {
            let (data, response) = try await session.data(from: feedURL)
            try Self.requireOK(response)
            let releases = try UpdateFeed.releases(fromJSON: data)
            lastChecked = Date()
            guard let release = UpdateFeed.newest(in: releases, newerThan: currentBuild) else {
                phase = .upToDate
                return
            }
            phase = .downloading(release)
            let newApp = try await download(release)
            phase = .ready(release)
            UpdateModel.logger.info("update \(release.displayVersion, privacy: .public) ready at \(newApp.path)")
        } catch {
            UpdateModel.logger.error("update failed: \(error.localizedDescription, privacy: .public)")
            phase = .failed(error.localizedDescription)
        }
    }

    /// Downloads, verifies and unpacks `release` into a staging folder on the app's volume.
    private func download(_ release: AppRelease) async throws -> URL {
        let fm = FileManager.default
        let staging = try fm.url(
            for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: appURL, create: true)
        let (tmp, response) = try await session.download(from: release.archiveURL)
        try Self.requireOK(response)
        let zip = staging.appendingPathComponent(UpdateFeed.archiveName)
        try fm.moveItem(at: tmp, to: zip)

        let size = (try fm.attributesOfItem(atPath: zip.path)[.size] as? NSNumber)?.intValue ?? -1
        guard size == release.archiveSize else {
            throw UpdateError("Download has \(size) bytes, expected \(release.archiveSize).")
        }
        let digest = try await Task.detached { try Self.sha256(of: zip) }.value
        guard digest == release.archiveSHA256 else {
            throw UpdateError("Checksum mismatch for \(UpdateFeed.archiveName).")
        }

        let extracted = staging.appendingPathComponent("extracted")
        try await Self.runTool("/usr/bin/ditto", ["-x", "-k", zip.path, extracted.path])
        let newApp = extracted.appendingPathComponent(appURL.lastPathComponent)
        let fallback = extracted.appendingPathComponent("VideoPipeline.app")
        let candidate = fm.fileExists(atPath: newApp.path) ? newApp : fallback
        guard let info = Bundle(url: candidate)?.infoDictionary else {
            throw UpdateError("The archive contains no app bundle.")
        }
        guard info["CFBundleIdentifier"] as? String == Bundle.main.bundleIdentifier else {
            throw UpdateError("The archive contains a different app.")
        }
        guard UpdateFeed.currentBuild(infoDictionary: info) == release.build else {
            throw UpdateError("The archive's build number does not match the release.")
        }
        try await Self.runTool("/usr/bin/codesign", ["--verify", "--strict", "--deep", candidate.path])
        try? await Self.runTool("/usr/bin/xattr", ["-dr", "com.apple.quarantine", candidate.path])
        try? fm.removeItem(at: zip)
        staged = (candidate, staging.appendingPathComponent("previous.app"))
        return candidate
    }

    private static func requireOK(_ response: URLResponse) throws {
        if let http = response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
            throw UpdateError("GitHub answered HTTP \(http.statusCode).")
        }
    }

    nonisolated private static func sha256(of url: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hasher = SHA256()
        while let chunk = try handle.read(upToCount: 1 << 20), !chunk.isEmpty {
            hasher.update(data: chunk)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    private static func runTool(_ path: String, _ arguments: [String]) async throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: path)
        process.arguments = arguments
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        let status: Int32 = try await withCheckedThrowingContinuation { continuation in
            process.terminationHandler = { continuation.resume(returning: $0.terminationStatus) }
            do {
                try process.run()
            } catch {
                process.terminationHandler = nil
                continuation.resume(throwing: error)
            }
        }
        guard status == 0 else {
            throw UpdateError("\((path as NSString).lastPathComponent) failed with status \(status).")
        }
    }
}

struct UpdateError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
