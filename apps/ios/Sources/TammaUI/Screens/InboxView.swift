import SwiftUI
import TammaCore

public struct InboxView: View {
    @Bindable var store: CompanionStore
    @State private var showSnoozed = false
    @State private var showSettled = false
    @State private var expanded: String?
    @State private var revisionTask: Decision?
    @State private var error: CompanionIssue?
    public init(store: CompanionStore) { self.store = store }

    private var model: InboxModel { store.inbox }
    private var machine: Text? { store.settings.machine == nil ? nil : computerLabel(store.settings) }

    @ViewBuilder private func decisionRow(_ d: Decision) -> some View {
        let branch = d.workflowId.flatMap { id in store.threads.threads.first { $0.workflowId == id }?.branch }
        Button {
            model.selectedDecisionId = d.id
            expanded = expanded == d.id ? nil : d.id
        } label: {
            ActivityRow(project: d.projectId, title: Text(verbatim: d.title), context: [branch].compactMap { $0 },
                        status: "Review", role: .approval, computer: machine)
        }
        .buttonStyle(.plain)
        .swipeActions(edge: .leading) {
            Button { toggleSnooze(d.id) } label: { L(model.snoozed.contains(d.id) ? "Return to inbox" : "Snooze") }
        }
        if expanded == d.id {
            DecisionCard(decision: d, acknowledged: model.acknowledgedFloors.contains(d.id),
                agreement: model.agreement(d.id), queued: store.outbox.queue.pending(targetKey: "decision:\(d.id)").last?.state,
                onAcknowledge: { model.acknowledgeFloor(d.id) }, onVerdict: { verdict in
                    if verdict == .revise { revisionTask = d; return }
                    do { try model.respond(d.id, verdict: verdict, expectedRevision: d.revision) } catch { self.error = CompanionIssue(error) }
                })
            Button { toggleSnooze(d.id) } label: { L(model.snoozed.contains(d.id) ? "Return to inbox" : "Snooze") }
        }
    }

    private func toggleSnooze(_ id: String) {
        if model.snoozed.contains(id) { model.snoozed.remove(id) } else { model.snoozed.insert(id) }
    }

    public var body: some View {
        List {
            if let error { IssueNotice(issue: error) }
            if let conflict = model.conflict { Text(conflict.message()) }
            Section {
                ForEach(model.pending.filter { !model.snoozed.contains($0.id) }) { decisionRow($0) }
                ForEach(store.threads.threads.filter { $0.displayStatus.0 != "Complete" }) { thread in
                    Button {
                        store.navigation.surface = .threads
                        store.threads.selectedThreadId = thread.id
                    } label: {
                        ActivityRow(project: thread.projectId, title: Text(verbatim: thread.projectName),
                            context: [thread.branch].compactMap { $0 },
                            status: thread.displayStatus.0, role: thread.displayStatus.1, computer: machine)
                    }.buttonStyle(.plain)
                }
                if model.pending.isEmpty && store.threads.threads.isEmpty {
                    ContentUnavailableView { Label { L("Nothing awaiting review") } icon: { Image(systemName: "tray") } }
                    description: { L(store.settings.machine == nil ? "Pair a workstation to see its activity." : "New decisions and threads appear here.") }
                }
            }
            let unsent = store.outbox.queue.ordered.filter { $0.state == .queuedLocal || $0.state == .sending }
            if !unsent.isEmpty {
                Section {
                    ForEach(unsent) { item in
                        VStack(alignment: .leading) { queuedItemLabel(item.kind).font(.subheadline); QueueStateBadge(state: item.state) }
                    }
                } header: { L("Unsent — sends on reconnect") }
            }
            Section {
                DisclosureGroup(isExpanded: $showSnoozed) {
                    ForEach(model.pending.filter { model.snoozed.contains($0.id) }) { decisionRow($0) }
                } label: { HStack { L("Snoozed"); Spacer(); Text(model.pending.filter { model.snoozed.contains($0.id) }.count, format: .number) } }
                let finished = store.threads.threads.filter { $0.displayStatus.0 == "Complete" }
                DisclosureGroup(isExpanded: $showSettled) {
                    ForEach(model.settled) { Text($0.title) }
                    ForEach(finished) { Text($0.projectName) }
                } label: { HStack { L("Settled"); Spacer(); Text(model.settled.count + finished.count, format: .number) } }
            }.foregroundStyle(.token(.textSecondary))
        }
        .navigationTitle(L("Inbox"))
        .sheet(item: $revisionTask) { task in
            RevisionFeedback(title: task.title) { feedback in try model.respond(task.id, verdict: .revise, feedback: feedback, expectedRevision: task.revision) }
        }
        .toolbar {
            Menu {
                Button { _ = model.bulkApprove(model.pending.filter { !model.snoozed.contains($0.id) }.map(\.id)) } label: { L("Approve eligible") }
                Button { store.navigation.surface = .settings } label: { L("Machines") }
            } label: { Image(systemName: "ellipsis") }.accessibilityLabel(L("Inbox actions"))
        }
    }
}

struct DecisionCard: View {
    let decision: Decision
    let acknowledged: Bool
    let agreement: (have: Int, need: Int)
    let queued: QueueState?
    let onAcknowledge: () -> Void
    let onVerdict: (Verdict) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: decision.source == .lawh ? "doc.richtext" : "checklist")
                Text(decision.title).font(.headline)
                Spacer()
                if decision.alwaysEscalate {
                    Image(systemName: "exclamationmark.shield").foregroundStyle(.token(.warning))
                        .accessibilityLabel("Always escalates")
                }
            }
            Text(decision.summary).font(.subheadline).foregroundStyle(.token(.textSecondary))
            if let kind = decision.computerOnlyKind {
                Text(kind.label).font(.caption).foregroundStyle(.token(.warning))
                L("Approve this in Tamma Desktop on the computer where the work runs.")
                    .font(.caption).foregroundStyle(.token(.textSecondary))
            }
            if decision.isMultiDecider {
                ProgressView(value: Double(agreement.have), total: Double(max(agreement.need, 1))) {
                    Text("\(agreement.have) of \(agreement.need) deciders agree").font(.caption)
                }

            }
            if let queued { QueueStateBadge(state: queued) }
            if decision.alwaysEscalate && !acknowledged {
                Button(action: onAcknowledge) { L("Acknowledge always-escalate floor") }
                    .buttonStyle(.bordered).tapTarget()
            } else if decision.computerOnlyKind != nil {
                HStack {
                    Button { onVerdict(.revise) } label: { L("Ask for a change") }.buttonStyle(.bordered)
                    Button(role: .destructive) { onVerdict(.reject) } label: { L("Decline") }.buttonStyle(.bordered)
                }
                .tapTarget()
            } else {
                HStack {
                    Button { onVerdict(.approve) } label: { L("Approve") }.buttonStyle(.borderedProminent)
                    Button { onVerdict(.revise) } label: { L("Revise") }.buttonStyle(.bordered)
                    Button(role: .destructive) { onVerdict(.reject) } label: { L("Reject") }.buttonStyle(.bordered)
                }
                .tapTarget()
            }
        }
        .quietCard()
    }
}
