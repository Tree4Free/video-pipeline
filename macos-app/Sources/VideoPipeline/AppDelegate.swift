import AppKit
import VideoPipelineCore

/// Owns the models (so they exist before any scene) and handles launch and quit.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let settingsModel: SettingsModel
    let supervisorModel: SupervisorModel
    let systemModel: SystemModel
    let updateModel: UpdateModel

    override init() {
        let settings = SettingsModel()
        settingsModel = settings
        let supervisor = SupervisorModel(settings: settings)
        supervisorModel = supervisor
        systemModel = SystemModel(settings: settings, supervisor: supervisor)
        updateModel = UpdateModel()
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        systemModel.start()
        supervisorModel.restoreAtLaunch()
        updateModel.start()
    }

    func applicationWillTerminate(_ notification: Notification) {
        systemModel.shutdown()
        // After the services have stopped: swaps in a downloaded update once this process has exited.
        updateModel.installOnQuit()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let model = supervisorModel
        if model.isQuitting {
            // A second quit request while the services are stopping: the first one will reply.
            return .terminateLater
        }
        let userQuit = model.userQuitRequested
        model.userQuitRequested = false
        let active = model.activeRoles
        if active.isEmpty {
            return .terminateNow
        }
        // Only our own Quit button asks; logout, shutdown and restart must not be held up by a dialog.
        if userQuit && !confirmQuit(roles: active, runningEncodes: runningEncodePercents(model)) {
            return .terminateCancel
        }
        // `stopAll` always ends (SIGKILL after the grace period, hard cap in `SupervisorGroup`).
        model.stopAll {
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    /// Progress of the encodes that a quit would abort (empty if the encoder is off or idle).
    private func runningEncodePercents(_ model: SupervisorModel) -> [Int] {
        model.liveStatus(for: .encoder).sortedJobs().map { Int($0.percent.rounded()) }
    }

    private func confirmQuit(roles: [ServiceRole], runningEncodes: [Int]) -> Bool {
        let names = roles.map { $0.displayName }.joined(separator: " and ")
        let alert = NSAlert()
        alert.messageText = "Stop \(names) and quit?"
        let restart = "The services you left on start again at the next launch."
        if runningEncodes.isEmpty {
            alert.informativeText = "A running encode is aborted and redelivered later. " + restart
        } else {
            let noun = runningEncodes.count == 1 ? "encode" : "encodes"
            let progress = runningEncodes.map { "\($0) %" }.joined(separator: ", ")
            alert.informativeText =
                "\(runningEncodes.count) \(noun) at \(progress) will be aborted and redelivered later. " + restart
        }
        alert.alertStyle = .warning
        alert.addButton(withTitle: "Stop and Quit")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate()
        return alert.runModal() == .alertFirstButtonReturn
    }
}
