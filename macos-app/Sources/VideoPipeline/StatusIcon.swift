import SwiftUI
import VideoPipelineCore

/// Menu-bar icon following the overall state. A view of its own so that it observes the model;
/// a plain `systemImage:` string in the `App` body would never update.
struct StatusIcon: View {
    @ObservedObject var model: SupervisorModel

    var body: some View {
        let status = model.overall
        Image(systemName: symbol(status))
            .accessibilityLabel(description(status))
    }

    private func symbol(_ status: OverallStatus) -> String {
        switch status {
        case .off: return "film.stack"
        case .active: return "film.stack.fill"
        case .error: return "exclamationmark.triangle.fill"
        }
    }

    private func description(_ status: OverallStatus) -> String {
        switch status {
        case .off: return "Video Pipeline: services off"
        case .active: return "Video Pipeline: services active"
        case .error: return "Video Pipeline: error"
        }
    }
}
