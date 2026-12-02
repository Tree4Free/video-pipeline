import SwiftUI
import VideoPipelineCore

/// One service in the menu-bar window: toggle, state, last error, hints.
struct ServiceRowView: View {
    let role: ServiceRole
    let showSettings: () -> Void

    @EnvironmentObject var settingsModel: SettingsModel
    @EnvironmentObject var model: SupervisorModel
    @EnvironmentObject var system: SystemModel

    var body: some View {
        let state = model.state(for: role)
        let blocked = !settingsModel.startBlockers(for: role).isEmpty
        let canToggle = !model.isQuitting && state != .stopping && (state.isOn || !blocked)
        VStack(alignment: .leading, spacing: 2) {
            Toggle(
                role.displayName,
                isOn: Binding(
                    get: { state.isOn },
                    set: { model.setOn($0, for: role) })
            )
            .toggleStyle(.switch)
            .disabled(!canToggle)
            Text(state.label)
                .font(.caption)
                .foregroundStyle(.secondary)
            if state.isActive {
                LiveStatusView(role: role)
            }
            if state.isActive && system.storageChecked && system.storage != .ok {
                Text("Storage not reachable – service will report degraded")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            if let message = state.errorMessage {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .lineLimit(3)
                    .textSelection(.enabled)
            }
            if blocked && !state.isOn {
                HStack(spacing: 4) {
                    Text("Settings incomplete")
                    Button("Settings…", action: showSettings)
                        .buttonStyle(.link)
                }
                .font(.caption)
                .foregroundStyle(.orange)
            }
            if needsRestart(startedWith: model.startedWith[role], current: settingsModel.settings, state: state) {
                HStack(spacing: 4) {
                    Text("Settings changed – restart to apply")
                    Button("Restart") { model.restart(role) }
                        .buttonStyle(.link)
                        .disabled(model.isQuitting)
                }
                .font(.caption)
            }
        }
    }
}
