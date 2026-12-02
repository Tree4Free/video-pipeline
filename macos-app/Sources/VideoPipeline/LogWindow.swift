import AppKit
import SwiftUI
import VideoPipelineCore

/// Log window: the last lines of one service, refreshed once a second while visible.
struct LogView: View {
    @EnvironmentObject var model: SupervisorModel

    @State private var role: ServiceRole = .encoder
    @State private var lines: [String] = []
    @State private var visible = false
    @State private var fileExists = false

    private let timer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(spacing: 8) {
            HStack {
                Picker("Service", selection: $role) {
                    ForEach(ServiceRole.allCases, id: \.self) { role in
                        Text(role.displayName).tag(role)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(width: 200)
                Spacer()
                Button("Open in Console", action: openInConsole)
                    .disabled(!fileExists)
                Button("Show in Finder", action: showInFinder)
                    .disabled(!fileExists)
            }
            if lines.isEmpty {
                Spacer()
                Text("No log yet").foregroundStyle(.secondary)
                Spacer()
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 1) {
                            ForEach(Array(lines.enumerated()), id: \.offset) { entry in
                                Text(entry.element)
                                    .font(.system(.caption, design: .monospaced))
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .id(entry.offset)
                            }
                        }
                    }
                    .onChange(of: lines) { _, newLines in
                        if let last = newLines.indices.last {
                            proxy.scrollTo(last, anchor: .bottom)
                        }
                    }
                }
            }
        }
        .padding(12)
        .frame(minWidth: 400, minHeight: 250)
        .onAppear {
            visible = true
            refresh()
        }
        .onDisappear { visible = false }
        .onChange(of: role) { _, _ in
            lines = []
            refresh()
        }
        .onReceive(timer) { _ in refresh() }
    }

    private var path: String { model.logPath(for: role) }

    private func refresh() {
        guard visible else { return }
        let requested = role
        fileExists = FileManager.default.fileExists(atPath: path)
        model.fetchRecentLines(for: requested) { fetched in
            // Ignore a late answer for a role that is no longer selected.
            if requested == role {
                lines = fetched
            }
        }
    }

    private func openInConsole() {
        let file = URL(fileURLWithPath: path)
        let console = URL(fileURLWithPath: "/System/Applications/Utilities/Console.app")
        if FileManager.default.fileExists(atPath: console.path) {
            NSWorkspace.shared.open([file], withApplicationAt: console, configuration: NSWorkspace.OpenConfiguration())
        } else {
            NSWorkspace.shared.open(file)
        }
    }

    private func showInFinder() {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
    }
}
