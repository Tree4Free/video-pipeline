import SwiftUI
import VideoPipelineCore

struct MenuBarContentView: View {
    @EnvironmentObject var model: SettingsModel
    @EnvironmentObject var supervisor: SupervisorModel
    @EnvironmentObject var system: SystemModel
    @EnvironmentObject var updates: UpdateModel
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
            storageSection
            if !system.legacyPlists.isEmpty {
                legacySection
            }
            if system.isPreventingSleep {
                Text("Preventing sleep")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if supervisor.isQuitting {
                Text("Stopping services…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            updateSection
            Divider()
            Button("Show Logs…") {
                NSApp.activate()
                openWindow(id: "logs")
            }
            Button("Check for Updates…") { updates.checkNow() }
                .disabled(!updates.isEnabled || updates.isBusy)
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

    @ViewBuilder
    private var storageSection: some View {
        let unreachable = system.storageChecked && system.storage != .ok
        let root = model.settings.storageRoot
        let icon = unreachable ? "externaldrive.badge.exclamationmark" : "externaldrive.fill.badge.checkmark"
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                Image(systemName: icon)
                    .foregroundStyle(unreachable ? Color.orange : Color.secondary)
                Text(system.storageChecked ? "Storage: \(system.storage.label)" : "Storage: checking…")
            }
            Text(root.isEmpty ? "No storage root set" : root)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            if unreachable {
                Text("Storage not reachable – mount the share in Finder.")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        }
    }

    @ViewBuilder
    private var updateSection: some View {
        switch updates.phase {
        case .idle, .upToDate:
            EmptyView()
        case .checking:
            Text("Checking for updates…")
                .font(.caption)
                .foregroundStyle(.secondary)
        case .downloading(let release):
            Text("Downloading update \(release.displayVersion)…")
                .font(.caption)
                .foregroundStyle(.secondary)
        case .ready(let release):
            VStack(alignment: .leading, spacing: 2) {
                Text("Update \(release.displayVersion) is ready – installs when the app quits.")
                    .font(.caption)
                    .foregroundStyle(.blue)
                Button("Restart to Update") { updates.restartToInstall(supervisor: supervisor) }
                    .disabled(supervisor.isQuitting)
            }
        case .failed(let message):
            Text("Update failed: \(message)")
                .font(.caption)
                .foregroundStyle(.orange)
                .lineLimit(3)
        }
    }

    private static let migrationGuideURL = URL(
        string: "https://github.com/Tree4Free/video-pipeline/blob/main/deploy/macos/README.md#migration-von-launchd")

    @ViewBuilder
    private var legacySection: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("Old launchd services installed – they may run the encoder twice.")
                .font(.caption)
                .foregroundStyle(.orange)
            if let url = MenuBarContentView.migrationGuideURL {
                Button("See migration guide") {
                    NSWorkspace.shared.open(url)
                }
                .buttonStyle(.link)
                .font(.caption)
            }
        }
    }

    private func showSettings() {
        // An LSUIElement app is not active by default; without this the window opens behind others.
        NSApp.activate()
        openSettings()
    }
}
