import SwiftUI
import TammaCore

struct IssueNotice: View {
    let issue: CompanionIssue
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            L(issue.messageKey).foregroundStyle(.token(.textPrimary))
            DisclosureGroup {
                Text(verbatim: issue.code).font(.caption.monospaced()).textSelection(.enabled)
            } label: { L("Details").font(.caption) }
            .foregroundStyle(.token(.textSecondary))
        }
    }
}

@MainActor
func computerLabel(_ settings: SettingsModel) -> Text {
    settings.computerName.map { Text(verbatim: $0) } ?? L("Your computer")
}

func queuedItemLabel(_ kind: String) -> Text {
    switch kind {
    case "orc.prompt", "orc.steer": L("Message")
    case "decision.respond", "task.respond": L("Decision")
    default: L("Pending request")
    }
}
