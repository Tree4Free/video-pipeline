import SwiftUI

@main
struct VideoPipelineApp: App {
    var body: some Scene {
        // No WindowGroup: the app lives in the menu bar only (LSUIElement = true in Info.plist).
        MenuBarExtra("Video Pipeline", systemImage: "film.stack") {
            MenuBarContentView()
        }
        .menuBarExtraStyle(.window)
    }
}
