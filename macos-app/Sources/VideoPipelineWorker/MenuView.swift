import AppKit
import HashWorkerCore
import SwiftUI

struct MenuView: View {
    @EnvironmentObject private var model: WorkerModel
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Video Pipeline Worker").font(.headline)
                Spacer()
                Toggle(
                    "Run",
                    isOn: Binding(get: { model.wanted }, set: { model.setWanted($0) })
                )
                .toggleStyle(.switch)
                .labelsHidden()
                .disabled(!model.issues.isEmpty && !model.wanted)
            }

            Text(model.status.summary)
                .font(.callout)
                .foregroundStyle(summaryColor)
                .fixedSize(horizontal: false, vertical: true)

            if !model.status.jobs.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(model.status.jobs, id: \.id) { job in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(job.name).font(.caption).lineLimit(1).truncationMode(.middle)
                            ProgressView(value: job.percent, total: 100)
                        }
                    }
                }
            }

            if model.status.completed > 0 || model.status.failed > 0 {
                Text("Hashed \(model.status.completed) · failed \(model.status.failed) since start")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if let version = model.status.serverVersion, model.status.isRunning {
                Text("Server \(version)\(accessText)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if !model.issues.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(model.issues, id: \.self) { issue in
                        Label(issue, systemImage: "exclamationmark.circle")
                            .font(.caption)
                            .foregroundStyle(.orange)
                    }
                }
            }

            Divider()

            HStack {
                SettingsLink {
                    Text("Settings…")
                }
                .simultaneousGesture(TapGesture().onEnded { NSApp.activate(ignoringOtherApps: true) })
                Button("Show Log") {
                    openWindow(id: "log")
                    NSApp.activate(ignoringOtherApps: true)
                }
                Spacer()
                Button("Quit") {
                    NSApp.terminate(nil)
                }
            }
        }
        .padding(14)
        .frame(width: 320)
    }

    private var summaryColor: Color {
        if case .failed = model.status.phase {
            return .red
        }
        return .primary
    }

    private var accessText: String {
        switch model.status.sourceAccess {
        case "shared_path": return " · shared folder"
        case "download": return " · download"
        default: return ""
        }
    }
}
