import AppKit
import Foundation
import HashWorkerCore
import ServiceManagement

/// State of the app: settings, the worker process and what the menu shows.
@MainActor
final class WorkerModel: ObservableObject {
    @Published private(set) var settings: WorkerSettings
    /// Sync of name and parallel jobs with the server.
    private var sync: SettingsSyncState
    @Published private(set) var status = WorkerStatus()
    @Published private(set) var hasToken: Bool
    /// The user wants the worker to run.
    @Published private(set) var wanted = false
    @Published private(set) var logLines: [String] = []
    @Published private(set) var openAtLogin: Bool
    /// A problem with saving settings or the login item, shown in the settings window.
    @Published var settingsError: String?

    let logs: LogBuffer
    static let logURL = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Logs/Video Pipeline Worker/worker.log")

    private let store = SettingsStore()
    private let tokens = KeychainTokenStore()
    private let policy = RestartPolicy()
    private let sleepGuard = SleepGuard()
    private var process: WorkerProcess?
    private var restartTask: Task<Void, Never>?
    private var restartAttempt = 0
    private var startedAt: Date?
    private var logRefreshPending = false

    init() {
        settings = store.load()
        sync = store.loadSync()
        hasToken = tokens.hasToken
        logs = LogBuffer(fileURL: WorkerModel.logURL)
        openAtLogin = SMAppService.mainApp.status == .enabled
        if settings.runOnLaunch && issues.isEmpty {
            start()
        }
    }

    var issues: [String] { settings.issues(hasToken: hasToken) }

    /// SF Symbol of the menu bar item.
    var iconName: String {
        switch status.phase {
        case .failed: return "exclamationmark.triangle"
        case .stopped: return "square.stack.3d.up.slash"
        case .starting, .connecting, .waitingToRestart: return "square.stack.3d.up.badge.automatic"
        case .connected: return status.isBusy ? "square.stack.3d.up.fill" : "square.stack.3d.up"
        }
    }

    // MARK: Worker

    func setWanted(_ run: Bool) {
        if run {
            start()
        } else {
            Task { await stop() }
        }
    }

    func start() {
        let problems = issues
        guard problems.isEmpty else {
            status.launchFailed(problems.joined(separator: " "))
            return
        }
        wanted = true
        restartTask?.cancel()
        restartAttempt = 0
        launch()
    }

    func stop() async {
        wanted = false
        restartTask?.cancel()
        restartTask = nil
        if let process {
            await process.stop()
        } else if case .waitingToRestart = status.phase {
            status.processEnded(exitCode: 0, byUser: true, restartIn: nil)
        }
        updateSleepGuard()
    }

    /// Called when the app quits: the worker must not outlive it.
    func shutdown() async {
        await stop()
        sleepGuard.set(false)
    }

    private func launch() {
        guard process == nil else { return }
        let token: String
        do {
            guard let stored = try tokens.token(), !stored.isEmpty else {
                hasToken = false
                status.launchFailed("No worker token is stored.")
                wanted = false
                return
            }
            token = stored
        } catch {
            status.launchFailed(error.localizedDescription)
            wanted = false
            return
        }
        guard let resources = Bundle.main.resourceURL else {
            status.launchFailed("The app bundle has no resources.")
            return
        }
        let workDirectory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("vp-hash-worker", isDirectory: true)
        let spec = LaunchSpec.make(
            settings: settings, sync: sync, token: token, layout: BundleLayout(resourcesURL: resources),
            workDirectory: workDirectory, inheritedEnvironment: ProcessInfo.processInfo.environment)

        let process = WorkerProcess()
        let logs = self.logs
        process.onStatusLine = { [weak self] line in
            Task { @MainActor in self?.handleStatus(line) }
        }
        process.onLogLine = { [weak self] line in
            logs.append(line)
            Task { @MainActor in self?.scheduleLogRefresh() }
        }
        process.onExit = { [weak self] code, byUser in
            Task { @MainActor in self?.handleExit(code: code, byUser: byUser) }
        }
        do {
            try process.start(spec)
        } catch {
            status.launchFailed("The worker could not be started: \(error.localizedDescription)")
            wanted = false
            return
        }
        self.process = process
        startedAt = Date()
        status.processStarted()
        logs.append("--- worker started \(Date().formatted(date: .numeric, time: .standard)) ---")
        scheduleLogRefresh()
    }

    private func handleStatus(_ line: String) {
        guard let event = StatusEvent.parse(line) else { return }
        status.apply(event)
        if case .settings(let name, let maxConcurrent, _, let revision) = event {
            applyServerSettings(name: name, maxConcurrent: maxConcurrent, revision: revision)
        }
        updateSleepGuard()
    }

    /// Takes name and parallel jobs from the server. The running worker already follows them,
    /// so it is not restarted.
    private func applyServerSettings(name: String, maxConcurrent: Int, revision: Int64) {
        let synced = settings.applyingServer(name: name, maxConcurrent: maxConcurrent)
        if synced != settings {
            settings = synced
            store.save(synced)
        }
        sync = SettingsSyncState(revision: revision, localChanges: false)
        store.saveSync(sync)
    }

    private func handleExit(code: Int32, byUser: Bool) {
        process = nil
        if let startedAt, Date().timeIntervalSince(startedAt) >= policy.stableAfterSeconds {
            restartAttempt = 0
        }
        let delay = wanted ? policy.restartDelay(exitCode: code, byUser: byUser, attempt: restartAttempt) : nil
        status.processEnded(exitCode: code, byUser: byUser || !wanted, restartIn: delay)
        logs.append("--- worker ended with exit code \(code) ---")
        scheduleLogRefresh()
        if let delay {
            restartAttempt += 1
            restartTask = Task { [weak self] in
                try? await Task.sleep(nanoseconds: UInt64(delay) * 1_000_000_000)
                guard !Task.isCancelled, let self, self.wanted else { return }
                self.launch()
            }
        } else if !byUser {
            wanted = false
        }
        updateSleepGuard()
    }

    private func updateSleepGuard() {
        sleepGuard.set(settings.preventSleep && status.isBusy)
    }

    /// Publishes the log at most a few times per second.
    private func scheduleLogRefresh() {
        guard !logRefreshPending else { return }
        logRefreshPending = true
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 300_000_000)
            guard let self else { return }
            self.logRefreshPending = false
            self.logLines = self.logs.snapshot
        }
    }

    // MARK: Settings

    /// Stores new settings and, when given, a new token. A running worker restarts with them.
    func save(_ newSettings: WorkerSettings, token: String) async {
        settingsError = nil
        let newToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
        if !newToken.isEmpty {
            do {
                try tokens.setToken(newToken)
                hasToken = true
            } catch {
                settingsError = error.localizedDescription
                return
            }
        }
        let changed = newSettings != settings || !newToken.isEmpty
        // A new token may belong to another worker entry: start the sync over. A worker that
        // was added on the server with its id only takes the app's values anyway.
        let base = newToken.isEmpty ? sync : SettingsSyncState()
        sync = base.afterSaving(newSettings, over: settings)
        store.saveSync(sync)
        settings = newSettings
        store.save(newSettings)
        updateSleepGuard()
        if changed && wanted {
            await stop()
            start()
        }
    }

    func setOpenAtLogin(_ enabled: Bool) {
        settingsError = nil
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
        } catch {
            settingsError = "Open at login: \(error.localizedDescription)"
        }
        openAtLogin = SMAppService.mainApp.status == .enabled
        if enabled && SMAppService.mainApp.status == .requiresApproval {
            settingsError = "Allow Video Pipeline Worker under System Settings → General → Login Items."
            SMAppService.openSystemSettingsLoginItems()
        }
    }

    func revealLogFile() {
        NSWorkspace.shared.activateFileViewerSelecting([WorkerModel.logURL])
    }
}
