import SwiftUI
import TammaCore

public struct InboxView: View {
    @Bindable var model: InboxModel
    let queue: OfflineQueue
    @State private var error: String?

    public init(model: InboxModel, queue: OfflineQueue) {
        self.model = model
        self.queue = queue
    }

    public var body: some View {
        List(selection: $model.selectedDecisionId) {
            if let error { Text(error).foregroundStyle(.token(.danger)) }
            if let banner = model.conflict {
                Label(banner.message(), systemImage: "exclamationmark.arrow.triangle.2.circlepath")
                    .foregroundStyle(.token(.warning))
                    .onTapGesture { model.dismissConflict() }
                    .accessibilityAddTraits(.isButton)
            }
            ForEach(model.pending) { d in
                DecisionCard(
                    decision: d,
                    acknowledged: model.acknowledgedFloors.contains(d.id),
                    agreement: model.agreement(d.id),
                    queued: queue.pending(targetKey: "decision:\(d.id)").last?.state,
                    onAcknowledge: { model.acknowledgeFloor(d.id) },
                    onVerdict: { v in
                        do { try model.respond(d.id, verdict: v) } catch { self.error = "\(error)" }
                    }
                )
                .tag(d.id)
                .listRowBackground(Color.clear)
            }
        }
        .listStyle(.plain)
        .navigationTitle(L("Inbox"))
        .toolbar {
            Button {
                _ = model.bulkApprove(model.pending.map(\.id))
            } label: {
                L("Approve eligible")
            }
            .tapTarget()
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
            if decision.isMultiDecider {
                ProgressView(value: Double(agreement.have), total: Double(max(agreement.need, 1))) {
                    Text("\(agreement.have) of \(agreement.need) deciders agree").font(.caption)
                }
                .tint(Color.orc)
            }
            if let queued { QueueStateBadge(state: queued) }
            if decision.alwaysEscalate && !acknowledged {
                Button(action: onAcknowledge) { L("Acknowledge always-escalate floor") }
                    .buttonStyle(.bordered).tapTarget()
            } else {
                HStack {
                    Button { onVerdict(.approve) } label: { L("Approve") }.buttonStyle(.borderedProminent).tint(Color.orc)
                    Button { onVerdict(.revise) } label: { L("Revise") }.buttonStyle(.bordered)
                    Button(role: .destructive) { onVerdict(.reject) } label: { L("Reject") }.buttonStyle(.bordered)
                }
                .tapTarget()
            }
        }
        .quietCard()
    }
}
