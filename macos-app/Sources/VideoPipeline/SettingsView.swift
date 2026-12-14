import SwiftUI
import UniformTypeIdentifiers
import VideoPipelineCore

/// What the shared file importer is currently choosing.
enum PickTarget {
    case caFile
    case storageRoot
    case workdir
}

/// The settings window. Edits a draft; nothing is stored before "Save". Passwords live only in
/// `newPasswords` (memory) until they are handed to the Keychain by `SettingsModel.save`.
@MainActor
struct SettingsView: View {
    @EnvironmentObject var model: SettingsModel
    @EnvironmentObject var system: SystemModel
    @EnvironmentObject var updates: UpdateModel

    @State var draft: AppSettings = AppSettings.defaults(hostName: "", homeDirectory: "")
    @State var newPasswords: [ServiceRole: String] = [:]
    @State var pickTarget: PickTarget?
    @State var showImporter = false
    @State var roleToRemove: ServiceRole?
    @State var saveError: String?
    @State var natsLines: [CheckLine] = []
    @State var storageLines: [CheckLine] = []
    @State var checkingNats = false
    @State var checkingStorage = false

    var currentIssues: [ValidationIssue] {
        model.draftIssues(draft, newPasswords: newPasswords)
    }

    var isDirty: Bool {
        draft != model.settings || newPasswords.values.contains { !$0.isEmpty }
    }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                natsSection
                instanceSection
                storageSection
                loggingSection
                systemSection
                advancedSection
                checksSection
            }
            .formStyle(.grouped)
            Divider()
            HStack {
                Spacer()
                Button("Revert") { revert() }
                    .disabled(!isDirty)
                Button("Save") { save() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!isDirty)
            }
            .padding(12)
        }
        .frame(width: 520, height: 600)
        .onAppear {
            revert()
            system.refreshLoginItem()
        }
        .fileImporter(
            isPresented: $showImporter,
            allowedContentTypes: pickTarget == .caFile ? [UTType.item] : [UTType.folder],
            allowsMultipleSelection: false
        ) { result in
            handlePick(result)
        }
        .confirmationDialog(
            "Remove the stored password?",
            isPresented: Binding(
                get: { roleToRemove != nil },
                set: { if !$0 { roleToRemove = nil } }
            ),
            titleVisibility: .visible
        ) {
            Button("Remove", role: .destructive) {
                if let role = roleToRemove { removePassword(role) }
                roleToRemove = nil
            }
        }
        .alert(
            "Could not save",
            isPresented: Binding(
                get: { saveError != nil },
                set: { if !$0 { saveError = nil } }
            )
        ) {
            Button("OK") { saveError = nil }
        } message: {
            Text(saveError ?? "")
        }
    }

    // MARK: Actions

    func revert() {
        draft = model.settings
        newPasswords = [:]
        natsLines = []
        storageLines = []
    }

    func save() {
        do {
            try model.save(settings: draft, newPasswords: newPasswords)
            newPasswords = [:]
        } catch {
            saveError = describe(error)
        }
    }

    func removePassword(_ role: ServiceRole) {
        do {
            try model.removePassword(for: role)
            newPasswords[role] = nil
        } catch {
            saveError = describe(error)
        }
    }

    /// Error text for the alert; `SecretStoreError` descriptions never contain the secret.
    private func describe(_ error: Error) -> String {
        if let secretError = error as? SecretStoreError { return secretError.description }
        return error.localizedDescription
    }

    func pick(_ target: PickTarget) {
        pickTarget = target
        showImporter = true
    }

    private func handlePick(_ result: Result<[URL], Error>) {
        guard case .success(let urls) = result, let url = urls.first, let target = pickTarget else { return }
        switch target {
        case .caFile: draft.natsCAFile = url.path
        case .storageRoot: draft.storageRoot = url.path
        case .workdir: draft.encoderWorkdir = url.path
        }
    }

    func runNatsCheck() {
        checkingNats = true
        natsLines = []
        let url = draft.natsURL
        let caFile = draft.natsCAFile
        Task {
            let result = await NatsChecker(probe: NWNatsProbe()).check(url: url)
            let caStatus = await CAFileCheck.check(path: caFile)
            var lines = [CheckResultText.nats(result)]
            if let caLine = CheckResultText.caFile(caStatus) { lines.append(caLine) }
            natsLines = lines
            checkingNats = false
        }
    }

    func runStorageCheck() {
        checkingStorage = true
        storageLines = []
        let path = draft.storageRoot
        Task {
            let status = await model.checkStorageRoot(path)
            storageLines = [CheckResultText.storage(status)]
            checkingStorage = false
        }
    }
}
