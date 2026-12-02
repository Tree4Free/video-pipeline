import AppKit
import VideoPipelineCore

/// Owns the models (so they exist before any scene) and handles launch and quit.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let settingsModel: SettingsModel
    let supervisorModel: SupervisorModel
    let systemModel: SystemModel

    override init() {
        let settings = SettingsModel()
        settingsModel = settings
        let supervisor = SupervisorModel(settings: settings)
        supervisorModel = supervisor
        systemModel = SystemModel(settings: settings, supervisor: supervisor)
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        systemModel.start()
        supervisorModel.restoreAtLaunch()
    }

    func applicationWillTerminate(_ notification: Notification) {
        systemModel.shutdown()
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
        if userQuit && !confirmQuit(roles: active) {
            return .terminateCancel
        }
        // `stopAll` always ends (SIGKILL after the grace period, hard cap in `SupervisorGroup`).
        model.stopAll {
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    private func confirmQuit(roles: [ServiceRole]) -> Bool {
        let names = roles.map { $0.displayName }.joined(separator: " and ")
        let alert = NSAlert()
        alert.messageText = "Stop \(names) and quit?"
        alert.informativeText =
            "A running encode is aborted and redelivered later. The services you left on start again "
            + "at the next launch."
        alert.alertStyle = .warning
        alert.addButton(withTitle: "Stop and Quit")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate()
        return alert.runModal() == .alertFirstButtonReturn
    }
}
