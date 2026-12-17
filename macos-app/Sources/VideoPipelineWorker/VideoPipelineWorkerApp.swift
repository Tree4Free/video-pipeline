import AppKit
import SwiftUI

@main
struct VideoPipelineWorkerApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    var body: some Scene {
        MenuBarExtra {
            MenuView()
                .environmentObject(appDelegate.model)
        } label: {
            MenuBarIcon()
                .environmentObject(appDelegate.model)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView()
                .environmentObject(appDelegate.model)
        }

        Window("Worker Log", id: "log") {
            LogView()
                .environmentObject(appDelegate.model)
        }
        .defaultSize(width: 760, height: 480)
    }
}

/// Owns the model and stops the worker before the app quits, so it never outlives the app.
/// (If the app is killed, the worker stops by itself: its stdin pipe closes.)
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let model = WorkerModel()

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        Task { @MainActor in
            await model.shutdown()
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }
}

struct MenuBarIcon: View {
    @EnvironmentObject private var model: WorkerModel

    var body: some View {
        Image(systemName: model.iconName)
    }
}
