import SwiftUI

@main
struct VideoPipelineApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    var body: some Scene {
        // No WindowGroup: the app lives in the menu bar only (LSUIElement = true in Info.plist).
        MenuBarExtra {
            MenuBarContentView()
                .environmentObject(appDelegate.settingsModel)
                .environmentObject(appDelegate.supervisorModel)
        } label: {
            StatusIcon(model: appDelegate.supervisorModel)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView()
                .environmentObject(appDelegate.settingsModel)
        }

        Window("Logs", id: "logs") {
            LogView()
                .environmentObject(appDelegate.supervisorModel)
        }
        .defaultSize(width: 700, height: 450)
    }
}
