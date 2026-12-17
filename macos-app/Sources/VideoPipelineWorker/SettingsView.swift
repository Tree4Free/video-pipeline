import AppKit
import HashWorkerCore
import SwiftUI

struct SettingsView: View {
    @EnvironmentObject private var model: WorkerModel
    @State private var draft = WorkerSettings()
    @State private var token = ""
    @State private var loaded = false
    @State private var saving = false

    var body: some View {
        Form {
            Section("Server") {
                TextField("Address", text: $draft.serverURL, prompt: Text("http://nas.local:8080"))
                SecureField(
                    "Worker token", text: $token,
                    prompt: Text(model.hasToken ? "Stored in the keychain" : "From the server's Hash workers page"))
                TextField("Worker name", text: $draft.workerName, prompt: Text("Host name"))
                Text(syncNote)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section("Hashing") {
                Stepper(value: $draft.concurrency, in: 1...WorkerSettings.maxConcurrency) {
                    Text("Parallel jobs: \(draft.concurrency)")
                }
                Picker("Files", selection: $draft.access) {
                    ForEach(AccessMode.allCases, id: \.self) { mode in
                        Text(mode.title).tag(mode)
                    }
                }
                HStack {
                    TextField("Shared folder", text: $draft.sharedRoot, prompt: Text("/Volumes/videos"))
                    Button("Choose…") { chooseSharedRoot() }
                }
                Text(
                    "The mounted storage root of the server. With a shared folder the worker reads videos "
                        + "directly instead of downloading them."
                )
                .font(.caption)
                .foregroundStyle(.secondary)
            }

            Section("This Mac") {
                Toggle("Start the worker when the app starts", isOn: $draft.runOnLaunch)
                Toggle("Keep the Mac awake while hashing", isOn: $draft.preventSleep)
                Toggle(
                    "Open at login",
                    isOn: Binding(get: { model.openAtLogin }, set: { model.setOpenAtLogin($0) }))
            }

            let issues = draft.issues(hasToken: model.hasToken || !token.isEmpty)
            if !issues.isEmpty || model.settingsError != nil {
                Section {
                    ForEach(issues, id: \.self) { issue in
                        Label(issue, systemImage: "exclamationmark.circle").foregroundStyle(.orange)
                    }
                    if let error = model.settingsError {
                        Label(error, systemImage: "xmark.octagon").foregroundStyle(.red)
                    }
                }
            }

            HStack {
                Spacer()
                Button("Save") {
                    saving = true
                    Task {
                        await model.save(draft, token: token)
                        token = ""
                        saving = false
                    }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(saving || draft == model.settings && token.isEmpty)
            }
        }
        .formStyle(.grouped)
        .frame(width: 480)
        .onAppear {
            if !loaded {
                draft = model.settings
                loaded = true
            }
        }
        .onChange(of: model.settings) { old, new in
            // Settings synced from the server: show them unless the user is editing.
            if draft == old {
                draft = new
            }
        }
    }

    private var syncNote: String {
        var note =
            "Name and parallel jobs are synced with the server's Hash workers page: a change here "
            + "or there shows up on the other side."
        if let weight = model.status.weight {
            note += " Weight on the server: \(weight)."
        }
        return note
    }

    private func chooseSharedRoot() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose"
        panel.directoryURL = URL(fileURLWithPath: draft.sharedRoot.isEmpty ? "/Volumes" : draft.sharedRoot)
        if panel.runModal() == .OK, let url = panel.url {
            draft.sharedRoot = url.path
        }
    }
}
