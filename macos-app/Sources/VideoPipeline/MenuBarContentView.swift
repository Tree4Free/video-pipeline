import SwiftUI
import VideoPipelineCore

struct MenuBarContentView: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Video Pipeline").font(.headline)
            Text("Version \(AppInfo.version(infoDictionary: Bundle.main.infoDictionary))")
                .font(.caption)
                .foregroundStyle(.secondary)
            Divider()
            ForEach(ServiceRole.allCases, id: \.self) { role in
                HStack {
                    Text(role.displayName)
                    Spacer()
                    Text("not available yet").foregroundStyle(.secondary)
                }
            }
            Divider()
            Button("Quit Video Pipeline") {
                NSApplication.shared.terminate(nil)
            }
            .keyboardShortcut("q")
        }
        .padding(12)
        .frame(width: 300)
    }
}
