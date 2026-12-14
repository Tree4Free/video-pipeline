import SwiftUI
import VideoPipelineCore

extension SettingsView {
    /// Red caption(s) below a field for the validation issues of that field.
    @ViewBuilder
    func errors(_ field: SettingsField) -> some View {
        ForEach(messages(currentIssues, for: field), id: \.self) { message in
            Text(message).font(.caption).foregroundStyle(.red)
        }
    }

    func passwordBinding(_ role: ServiceRole) -> Binding<String> {
        Binding(
            get: { newPasswords[role] ?? "" },
            set: { newPasswords[role] = $0 }
        )
    }

    func toolBinding(_ key: ToolOverrideKey) -> Binding<String> {
        Binding(
            get: { draft.toolOverrides.value(for: key) ?? "" },
            set: { draft.toolOverrides = draft.toolOverrides.setting(key, to: $0) }
        )
    }

    func userBinding(_ role: ServiceRole) -> Binding<String> {
        switch role {
        case .encoder: return $draft.encoderNatsUser
        case .hashWorker: return $draft.hasherNatsUser
        }
    }

    var natsSection: some View {
        Section("NATS") {
            VStack(alignment: .leading, spacing: 2) {
                TextField("URL", text: $draft.natsURL, prompt: Text("tls://nas.local:4222"))
                errors(.natsURL)
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text("CA file")
                    Text(draft.natsCAFile ?? "System trust store")
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer()
                    Button("Choose…") { pick(.caFile) }
                    Button("Clear") { draft.natsCAFile = nil }
                        .disabled(draft.natsCAFile == nil)
                }
                errors(.natsCAFile)
            }
            ForEach(ServiceRole.allCases, id: \.self) { role in
                credentialRows(role)
            }
        }
    }

    @ViewBuilder
    func credentialRows(_ role: ServiceRole) -> some View {
        let stored = model.storedPasswords.contains(role)
        VStack(alignment: .leading, spacing: 2) {
            TextField("\(role.displayName) user", text: userBinding(role))
            errors(.natsUser(role))
        }
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                SecureField(
                    "\(role.displayName) password",
                    text: passwordBinding(role),
                    prompt: Text(stored ? "Stored in Keychain (empty = keep)" : "Not set")
                )
                Button("Remove") { roleToRemove = role }
                    .disabled(!stored)
            }
            errors(.natsPassword(role))
        }
    }

    var systemSection: some View {
        Section {
            Toggle("Prevent sleep while a service runs", isOn: $system.preventSleep)
            Toggle(
                "Open at login",
                isOn: Binding(
                    get: { system.loginItemEnabled },
                    set: { system.setLoginItem($0) })
            )
            if system.loginItemNeedsApproval {
                HStack(spacing: 4) {
                    Text("Approve in System Settings → General → Login Items")
                    Button("Open Login Items") { system.openLoginItemsSettings() }
                        .buttonStyle(.link)
                }
                .font(.caption)
                .foregroundStyle(.orange)
            }
            if let message = system.loginItemError {
                Text(message).font(.caption).foregroundStyle(.red)
            }
            Toggle("Check for updates automatically", isOn: $updates.autoCheck)
                .disabled(!updates.isEnabled)
            if let blocker = updates.blocker {
                Text(blocker.message).font(.caption).foregroundStyle(.secondary)
            } else if let checked = updates.lastChecked {
                Text("Last checked \(checked.formatted(date: .abbreviated, time: .shortened)).")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        } header: {
            Text("System")
        } footer: {
            Text("These options apply immediately and are not part of Save.")
        }
    }

    var instanceSection: some View {
        Section("Instance") {
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    TextField("Host name", text: $draft.instanceHost)
                    Button("Use default") {
                        draft.instanceHost = InstanceName.defaultHost(from: ProcessInfo.processInfo.hostName)
                    }
                }
                errors(.instanceHost)
                ForEach(ServiceRole.allCases, id: \.self) { role in
                    Text(role.instanceName(host: draft.instanceHost))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    var storageSection: some View {
        Section("Storage") {
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    TextField("Storage root", text: $draft.storageRoot, prompt: Text("/Volumes/media"))
                    Button("Choose…") { pick(.storageRoot) }
                }
                errors(.storageRoot)
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    TextField("Encoder work directory", text: $draft.encoderWorkdir)
                    Button("Choose…") { pick(.workdir) }
                    Button("Reset to default") {
                        draft.encoderWorkdir = AppSettings.defaultWorkdir(homeDirectory: NSHomeDirectory())
                    }
                }
                errors(.encoderWorkdir)
            }
        }
    }

    var loggingSection: some View {
        Section("Logging") {
            Picker("Log level", selection: $draft.logLevel) {
                ForEach(LogLevel.allCases, id: \.self) { level in
                    Text(level.rawValue).tag(level)
                }
            }
        }
    }

    var advancedSection: some View {
        Section {
            DisclosureGroup("Advanced: tool paths") {
                ForEach(ToolOverrideKey.allCases, id: \.self) { key in
                    VStack(alignment: .leading, spacing: 2) {
                        TextField(key.displayName, text: toolBinding(key), prompt: Text("bundled"))
                        errors(.toolOverride(key))
                    }
                }
            }
        }
    }

    var checksSection: some View {
        Section("Checks") {
            checkRow(title: "Check NATS", running: checkingNats, lines: natsLines, action: runNatsCheck)
            checkRow(title: "Check storage", running: checkingStorage, lines: storageLines, action: runStorageCheck)
        }
    }

    func checkRow(title: String, running: Bool, lines: [CheckLine], action: @escaping () -> Void) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Button(title, action: action)
                    .disabled(running)
                if running { ProgressView().controlSize(.small) }
            }
            ForEach(lines) { line in
                Text(line.text)
                    .font(.caption)
                    .foregroundStyle(line.ok ? Color.green : Color.red)
            }
        }
    }
}
