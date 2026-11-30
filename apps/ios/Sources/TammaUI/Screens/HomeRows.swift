import SwiftUI
import TammaCore

struct ActivityRow: View {
    let project: String
    let title: String
    let context: [String]
    let status: String
    let role: TokenRole

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(alignment: .firstTextBaseline) {
                Label(project, systemImage: "square.stack").lineLimit(1)
                    .foregroundStyle(.token(.textSecondary))
                Spacer()
                L(status).foregroundStyle(.token(role)).fontWeight(.semibold)
            }.font(.caption)
            Text(title).font(.headline).foregroundStyle(.token(.textPrimary))
            if !context.isEmpty {
                Text(context.joined(separator: " · ")).font(.caption.monospaced())
                    .foregroundStyle(.token(.textSecondary)).lineLimit(1).truncationMode(.middle)
            }
        }.padding(.vertical, 6).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
    }
}

extension OrcThread {
    var displayStatus: (String, TokenRole) {
        switch workState {
        case "working": ("In progress", .working)
        case "waiting_for_approval": ("Review", .approval)
        case "waiting_for_children", "waiting_for_ci": ("Waiting", .input)
        case "failed": ("Needs attention", .approval)
        case "completed", "succeeded", "done": ("Complete", .completed)
        default: ("Idle", .textSecondary)
        }
    }
}

struct RevisionFeedback: View {
    let title: String
    let submit: (String) throws -> Void
    @State private var note = ""
    @State private var error: String?
    @Environment(\.dismiss) private var dismiss
    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField(text: $note, axis: .vertical) { L("Describe the changes") }.lineLimit(3...8)
                    if let error { Text(error).foregroundStyle(.token(.danger)) }
                } header: { Text(title) }
                Button {
                    do { try submit(note); dismiss() } catch { self.error = String(describing: error) }
                } label: { L("Request changes") }.disabled(note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }.navigationTitle(L("Request changes"))
            .toolbar { Button { dismiss() } label: { L("Cancel") } }
        }
    }
}
