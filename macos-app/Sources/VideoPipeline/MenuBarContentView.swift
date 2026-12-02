import SwiftUI
import VideoPipelineCore

struct MenuBarContentView: View {
    @EnvironmentObject var model: SettingsModel
    @EnvironmentObject var supervisor: SupervisorModel
    @Environment(\.openSettings) private var openSettings
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Video Pipeline").font(.headline)
            Text("Version \(AppInfo.version(infoDictionary: Bundle.main.infoDictionary))")
                .font(.caption)
                .foregroundStyle(.secondary)
            Divider()
            ForEach(ServiceRole.allCases, id: \.self) { role in
                ServiceRowView(role: role, showSettings: showSettings)
            }
            if supervisor.isQuitting {
                Text("Stopping services…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Divider()
            Button("Show Logs…") {
                NSApp.activate()
                openWindow(id: "logs")
            }
            Button("Settings…", action: showSettings)
                .keyboardShortcut(",")
            Button("Quit Video Pipeline") {
                // The delegate asks for confirmation only when the user quits from here.
                supervisor.userQuitRequested = true
                NSApplication.shared.terminate(nil)
            }
            .keyboardShortcut("q")
            .disabled(supervisor.isQuitting)
        }
        .padding(12)
        .frame(width: 300)
    }

    private func showSettings() {
        // An LSUIElement app is not active by default; without this the window opens behind others.
        NSApp.activate()
        openSettings()
    }
}
