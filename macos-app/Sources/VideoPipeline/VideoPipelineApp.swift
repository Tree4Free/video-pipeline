import SwiftUI

@main
struct VideoPipelineApp: App {
    @StateObject private var settingsModel = SettingsModel()

    var body: some Scene {
        // No WindowGroup: the app lives in the menu bar only (LSUIElement = true in Info.plist).
        MenuBarExtra("Video Pipeline", systemImage: "film.stack") {
            MenuBarContentView()
                .environmentObject(settingsModel)
        }
        .menuBarExtraStyle(.window)

        // Placeholder: the settings window itself is #287.
        Settings {
            Text("Settings: see #287")
                .padding(24)
        }
    }
}
