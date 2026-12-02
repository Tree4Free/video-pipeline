import SwiftUI
import VideoPipelineCore

/// Menu-bar icon following the overall state. A view of its own so that it observes the model;
/// a plain `systemImage:` string in the `App` body would never update.
struct StatusIcon: View {
    @ObservedObject var model: SupervisorModel
    @ObservedObject var system: SystemModel

    var body: some View {
        let states = ServiceRole.allCases.map { model.state(for: $0) }
        let status = OverallStatus.from(states, storage: system.effectiveStorage)
        Image(systemName: symbol(status))
            .accessibilityLabel(description(status))
    }

    private func symbol(_ status: OverallStatus) -> String {
        switch status {
        case .off: return "film.stack"
        case .active: return "film.stack.fill"
        case .error: return "exclamationmark.triangle.fill"
        case .warning: return "exclamationmark.triangle"
        }
    }

    private func description(_ status: OverallStatus) -> String {
        switch status {
        case .off: return "Video Pipeline: services off"
        case .active: return "Video Pipeline: services active"
        case .error: return "Video Pipeline: error"
        case .warning: return "Video Pipeline: storage not reachable"
        }
    }
}
