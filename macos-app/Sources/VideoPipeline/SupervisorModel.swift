import Combine
import Foundation
import VideoPipelineCore

/// Start refused because of incomplete settings (second guard behind the disabled toggle).
struct StartBlocked: Error, LocalizedError {
    let message: String

    var errorDescription: String? { message }
}

/// Everything `prepare` needs, readable from the supervisor queue. `prepare` must never touch a
/// `@MainActor` object: main calls into the supervisor queue (`state`, `recentLines()` use `queue.sync`), so a
/// `main.sync` from that queue could deadlock. The model updates this box on main, `prepare` only reads it.
final class LaunchInputs: @unchecked Sendable {
    struct Snapshot {
        var settings: AppSettings
        var blockers: [ServiceRole: [ValidationIssue]]
        var appBundlePath: String?
        var bundleBinExists: Bool
    }

    private let lock = NSLock()
    private var value: Snapshot

    init(_ initial: Snapshot) {
        value = initial
    }

    var snapshot: Snapshot {
        lock.lock()
        defer { lock.unlock() }
        return value
    }

    func update(settings: AppSettings, blockers: [ServiceRole: [ValidationIssue]]) {
        lock.lock()
        value.settings = settings
        value.blockers = blockers
        lock.unlock()
    }
}

/// Connects the supervisors (#279) to the UI: published states, toggles, restore at launch, orderly quit.
@MainActor
final class SupervisorModel: ObservableObject {
    @Published private(set) var states: [ServiceRole: ServiceState] = [:]
    /// Settings a service was last started with (reported by `prepare`), for "settings changed" hints.
    @Published private(set) var startedWith: [ServiceRole: AppSettings] = [:]
    @Published private(set) var isQuitting = false
    /// Live status per service from the status pipe (#283). Reset when a service (re)starts.
    @Published private(set) var live: [ServiceRole: LiveStatus] = [:]

    /// Set by the Quit button before `NSApp.terminate`; read by the app delegate to ask for confirmation.
    var userQuitRequested = false

    private let settingsModel: SettingsModel
    private let inputs: LaunchInputs
    private let defaults: UserDefaults
    private var group: SupervisorGroup?
    private var cancellable: AnyCancellable?

    init(settings settingsModel: SettingsModel, defaults: UserDefaults = .standard) {
        self.settingsModel = settingsModel
        self.defaults = defaults

        // Only `.app` bundles have bundled tools; `swift run` has the build directory as bundle path.
        let bundlePath = Bundle.main.bundlePath
        let appBundlePath: String? = bundlePath.hasSuffix(".app") ? bundlePath : nil
        var binExists = false
        if let bundle = appBundlePath {
            binExists = FileManagerFileChecker().directoryExists(BundleLayout.binDirectory(appBundlePath: bundle))
        }
        let inputs = LaunchInputs(
            LaunchInputs.Snapshot(
                settings: settingsModel.settings,
                blockers: SupervisorModel.blockers(settingsModel.validationIssues),
                appBundlePath: appBundlePath,
                bundleBinExists: binExists))
        self.inputs = inputs
        for role in ServiceRole.allCases {
            states[role] = .stopped
            live[role] = LiveStatus()
        }

        // `@Published` emits before the value changes, so use the emitted issues. `SettingsModel.refresh`
        // sets `settings` before `validationIssues`, so both are current here.
        cancellable = settingsModel.$validationIssues.sink { [weak self] issues in
            MainActor.assumeIsolated {
                guard let self = self else { return }
                self.inputs.update(
                    settings: self.settingsModel.settings, blockers: SupervisorModel.blockers(issues))
            }
        }

        let scheduler = DispatchSupervisorScheduler()
        var supervisors: [ServiceSupervisor] = []
        for role in ServiceRole.allCases {
            let supervisor = SupervisorModel.makeSupervisor(
                role: role,
                scheduler: scheduler,
                inputs: inputs,
                started: { [weak self] settings in
                    DispatchQueue.main.async {
                        MainActor.assumeIsolated { self?.startedWith[role] = settings }
                    }
                },
                changed: { [weak self] state in
                    // Called on the main queue (the supervisor's default `callbackQueue`).
                    MainActor.assumeIsolated { self?.stateChanged(state, for: role) }
                },
                status: { [weak self] line in
                    // Called on the main queue (the supervisor's default `callbackQueue`).
                    MainActor.assumeIsolated { self?.liveLine(line, for: role) }
                })
            supervisors.append(supervisor)
        }
        group = SupervisorGroup(supervisors: supervisors, scheduler: scheduler)
    }

    // MARK: - Status

    var overall: OverallStatus {
        OverallStatus.from(ServiceRole.allCases.map { states[$0] ?? .stopped })
    }

    func state(for role: ServiceRole) -> ServiceState {
        states[role] ?? .stopped
    }

    func liveStatus(for role: ServiceRole) -> LiveStatus {
        live[role] ?? LiveStatus()
    }

    private func stateChanged(_ state: ServiceState, for role: ServiceRole) {
        states[role] = state
        switch state {
        case .starting:
            live[role] = LiveStatus()
        case .stopped, .failedManual, .failed:
            // The process is gone: its jobs and heartbeat are history; the counter stays until the next start.
            var status = liveStatus(for: role)
            status.jobs = [:]
            status.activeJobs = nil
            status.heartbeatStatus = nil
            status.lastHeartbeat = nil
            live[role] = status
        case .running, .stopping:
            break
        }
    }

    private func liveLine(_ line: StatusLine, for role: ServiceRole) {
        var status = liveStatus(for: role)
        status.apply(line, now: Date())
        live[role] = status
    }

    /// Roles whose process runs or may start soon (used for the quit confirmation).
    var activeRoles: [ServiceRole] {
        ServiceRole.allCases.filter { state(for: $0).isActive }
    }

    // MARK: - User actions

    func setOn(_ on: Bool, for role: ServiceRole) {
        guard let supervisor = group?.supervisor(for: role) else { return }
        if on {
            guard settingsModel.startBlockers(for: role).isEmpty else { return }
            setDesired(true, for: role)
            supervisor.start()
        } else {
            setDesired(false, for: role)
            supervisor.stop()
        }
    }

    /// Stops and starts again with the current settings. Does not change the desired flag.
    func restart(_ role: ServiceRole) {
        guard let supervisor = group?.supervisor(for: role) else { return }
        supervisor.stop {
            supervisor.start()
        }
    }

    /// Starts the services the user left on, unless their settings block the start.
    func restoreAtLaunch() {
        var blockers: [ServiceRole: [ValidationIssue]] = [:]
        for role in ServiceRole.allCases {
            blockers[role] = settingsModel.startBlockers(for: role)
        }
        for role in rolesToRestore(desired: desiredRoles(), blockers: blockers) {
            group?.supervisor(for: role)?.start()
        }
    }

    /// Stops both services (SIGTERM, bounded wait, SIGKILL). The desired flags stay set, so the next
    /// launch restores them. `completion` runs on the main queue.
    func stopAll(completion: @escaping () -> Void) {
        isQuitting = true
        guard let group = group else {
            completion()
            return
        }
        group.stopAll(completion: completion)
    }

    // MARK: - Logs

    func logPath(for role: ServiceRole) -> String {
        LogLocation.filePath(for: role, homeDirectory: NSHomeDirectory())
    }

    /// Reads the in-memory log off the main thread (`recentLines()` synchronises with the supervisor queue).
    func fetchRecentLines(for role: ServiceRole, completion: @escaping ([String]) -> Void) {
        guard let supervisor = group?.supervisor(for: role) else {
            completion([])
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            let lines = supervisor.recentLines()
            DispatchQueue.main.async { completion(lines) }
        }
    }

    // MARK: - Desired state

    private static func desiredKey(_ role: ServiceRole) -> String {
        "supervisor.desired." + role.serviceName
    }

    private func setDesired(_ value: Bool, for role: ServiceRole) {
        defaults.set(value, forKey: SupervisorModel.desiredKey(role))
    }

    private func desiredRoles() -> Set<ServiceRole> {
        var result: Set<ServiceRole> = []
        for role in ServiceRole.allCases where defaults.bool(forKey: SupervisorModel.desiredKey(role)) {
            result.insert(role)
        }
        return result
    }

    // MARK: - Launch (supervisor queue)

    private static func blockers(_ issues: [ValidationIssue]) -> [ServiceRole: [ValidationIssue]] {
        var result: [ServiceRole: [ValidationIssue]] = [:]
        for role in ServiceRole.allCases {
            result[role] = VideoPipelineCore.issues(issues, for: role)
        }
        return result
    }

    /// Built in a nonisolated context so that the closures handed to the supervisor are not main-actor
    /// isolated (`prepare` is called on the supervisor queue, `changed` on the main queue).
    private nonisolated static func makeSupervisor(
        role: ServiceRole,
        scheduler: SupervisorScheduler,
        inputs: LaunchInputs,
        started: @escaping @Sendable (AppSettings) -> Void,
        changed: @escaping @Sendable (ServiceState) -> Void,
        status: @escaping @Sendable (StatusLine) -> Void
    ) -> ServiceSupervisor {
        let log = ServiceLog(filePath: LogLocation.filePath(for: role, homeDirectory: NSHomeDirectory()))
        return ServiceSupervisor(
            role: role,
            launcher: PosixProcessLauncher(),
            scheduler: scheduler,
            log: log,
            prepare: { try SupervisorModel.prepare(role: role, inputs: inputs, started: started) },
            onChange: changed,
            onStatus: status)
    }

    /// Runs on the supervisor queue: reads only `inputs` and the Keychain, never a `@MainActor` object.
    /// Declared `nonisolated` explicitly because the enclosing class is `@MainActor`.
    private nonisolated static func prepare(
        role: ServiceRole,
        inputs: LaunchInputs,
        started: @Sendable (AppSettings) -> Void
    ) throws -> (LaunchCommand, [String: String]) {
        let snapshot = inputs.snapshot
        if let first = snapshot.blockers[role]?.first {
            throw StartBlocked(message: "Settings incomplete: \(first.message)")
        }
        // The Keychain API is thread-safe; a fresh store avoids sharing main-actor state.
        let password = try KeychainSecretStore().password(for: role)
        let spec = launchSpec(
            role: role,
            settings: snapshot.settings,
            password: password,
            appBundlePath: snapshot.appBundlePath,
            bundleBinExists: snapshot.bundleBinExists,
            base: ProcessInfo.processInfo.environment)
        started(snapshot.settings)
        return spec
    }
}
