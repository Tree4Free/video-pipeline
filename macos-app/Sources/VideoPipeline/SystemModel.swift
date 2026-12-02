import AppKit
import Combine
import ServiceManagement
import VideoPipelineCore

/// System integration of the app: the periodic `storage_root` check, the sleep assertion while a service
/// is active, and the optional login item. Owned by `AppDelegate`.
@MainActor
final class SystemModel: ObservableObject {
    private static let preventSleepKey = "app.preventSleep"
    private static let assertionReason = "Video Pipeline: encoder/hasher running"
    private static let wakeRecheckDelay: UInt64 = 10_000_000_000

    @Published private(set) var storage: StorageRootStatus = .notSet
    /// False until the first check result arrived; the icon and the warnings ignore `storage` until then.
    @Published private(set) var storageChecked = false
    @Published private(set) var isPreventingSleep = false
    @Published private(set) var loginItemStatus: SMAppService.Status = .notRegistered
    @Published private(set) var loginItemError: String?
    /// Plists of the old launchd services (#284) that still exist; empty when none are installed.
    @Published private(set) var legacyPlists: [String] = []

    /// App preference outside `AppSettings`: applies immediately, not part of Save, so it never causes
    /// a "restart to apply" hint.
    @Published var preventSleep: Bool {
        didSet {
            defaults.set(preventSleep, forKey: SystemModel.preventSleepKey)
            updateAssertion()
        }
    }

    private let defaults: UserDefaults
    private let controller: PowerAssertionController
    private var monitor: StorageMonitor?
    private var latestStates: [ServiceState]
    private var cancellables: [AnyCancellable] = []
    private var wakeObserver: NSObjectProtocol?

    init(settings: SettingsModel, supervisor: SupervisorModel, defaults: UserDefaults = .standard) {
        self.defaults = defaults
        self.preventSleep = defaults.object(forKey: SystemModel.preventSleepKey) as? Bool ?? true
        self.controller = PowerAssertionController(
            api: IOKitPowerAssertion(), reason: SystemModel.assertionReason)
        self.latestStates = ServiceRole.allCases.map { _ in ServiceState.stopped }
        refreshLoginItem()

        // Result callbacks arrive on the main queue (the monitor's default `callbackQueue`).
        monitor = StorageMonitor(
            path: settings.settings.storageRoot,
            scheduler: DispatchSupervisorScheduler(
                queue: DispatchQueue(label: "videopipeline.storage.timers")),
            onChange: { [weak self] status in
                MainActor.assumeIsolated { self?.storageChanged(status) }
            })

        // `@Published` emits before the value changes, so use the emitted values.
        cancellables.append(
            settings.$settings.sink { [weak self] newSettings in
                MainActor.assumeIsolated { self?.monitor?.setPath(newSettings.storageRoot) }
            })
        cancellables.append(
            supervisor.$states.sink { [weak self] states in
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    self.latestStates = ServiceRole.allCases.map { states[$0] ?? .stopped }
                    self.updateAssertion()
                }
            })
        wakeObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didWakeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.handleWake() }
        }
    }

    /// Starts the periodic check. Called once at launch.
    func start() {
        refreshLegacyServices()
        monitor?.start()
    }

    /// File check only (no `launchctl`), so it cannot hang. The warning does not block starting services.
    func refreshLegacyServices() {
        legacyPlists = LegacyServices.installedPlists(
            homeDirectory: NSHomeDirectory(), files: FileManagerFileChecker())
    }

    /// Releases the sleep assertion and stops the check (app quit).
    func shutdown() {
        monitor?.stop()
        controller.update(shouldHold: false)
        isPreventingSleep = false
    }

    /// The storage state the icon and the warnings should use: "reachable" until the first result.
    var effectiveStorage: StorageRootStatus {
        storageChecked ? storage : .ok
    }

    // MARK: - Storage

    private func storageChanged(_ status: StorageRootStatus) {
        storage = status
        storageChecked = true
    }

    /// After wake the SMB connection needs a moment, so check again shortly after the first check.
    private func handleWake() {
        refreshLegacyServices()
        monitor?.checkNow()
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: SystemModel.wakeRecheckDelay)
            self?.monitor?.checkNow()
        }
    }

    // MARK: - Sleep assertion

    private func updateAssertion() {
        controller.update(shouldHold: shouldPreventSleep(states: latestStates, enabled: preventSleep))
        isPreventingSleep = controller.isHeld
    }

    // MARK: - Login item

    /// On also while the user still has to approve the item in System Settings.
    var loginItemEnabled: Bool {
        loginItemStatus == .enabled || loginItemStatus == .requiresApproval
    }

    var loginItemNeedsApproval: Bool {
        loginItemStatus == .requiresApproval
    }

    /// The system is the source of truth; call this when the settings window opens.
    func refreshLoginItem() {
        loginItemStatus = SMAppService.mainApp.status
    }

    func setLoginItem(_ on: Bool) {
        loginItemError = nil
        do {
            if on && !loginItemEnabled {
                try SMAppService.mainApp.register()
            } else if !on && loginItemEnabled {
                try SMAppService.mainApp.unregister()
            }
        } catch {
            loginItemError = error.localizedDescription
        }
        refreshLoginItem()
    }

    func openLoginItemsSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }
}
