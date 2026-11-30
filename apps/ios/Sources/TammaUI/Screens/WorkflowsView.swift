import SwiftUI
import TammaCore

private extension Workflow {
    var displayTitle: Text {
        let name = L(title)
        return issueId.map { name + Text(verbatim: " · " + $0) } ?? name
    }
}

public struct WorkflowListView: View {
    @Bindable var model: WorkflowsModel
    public init(model: WorkflowsModel) { self.model = model }
    public var body: some View {
        List(model.workflows) { w in
            Button { model.selectedWorkflowId = w.id } label: {
                ActivityRow(project: w.projectId ?? w.id, title: w.displayTitle, context: w.providerChain,
                        status: w.state.rawValue, role: w.isLive ? .working : w.state == .failed ? .approval : .completed)
            }.buttonStyle(.plain)
            .listRowBackground(Rectangle().fill(Token(model.selectedWorkflowId == w.id ? .surfaceRaised : .surface)))
            .accessibilityAddTraits(model.selectedWorkflowId == w.id ? .isSelected : [])
        }
        .navigationTitle(L("Workflows"))
    }
}

func stageRole(_ s: WorkflowStage.Status) -> TokenRole {
    switch s {
    case .done: .success
    case .active: .orcAccent
    case .failed: .danger
    case .pending: .separator
    }
}

public struct WorkflowDetailView: View {
    @Bindable var model: WorkflowsModel
    var inbox: InboxModel?
    let workflowId: String
    @State private var revisionTask: Decision?
    @State private var error: CompanionIssue?

    public init(model: WorkflowsModel, workflowId: String, inbox: InboxModel? = nil) {
        self.model = model
        self.workflowId = workflowId
        self.inbox = inbox
    }

    public var body: some View {
        let workflow = model.workflows.first { $0.id == workflowId }
        let diff = model.diffs[workflowId]
        List {
            if let workflow {
                Section {
                    ForEach(workflow.stages) { stage in
                        HStack { Image(systemName: stage.status == .done ? "checkmark.circle" : "circle.dotted")
                            L(stage.name); Spacer(); L(stage.status.rawValue).foregroundStyle(.token(.textSecondary)) }
                    }
                } header: { L("Stages") }
            }
            if let diff {
                ForEach(diff.files) { file in
                    FileReview(file: file, turn: diff.turnId, model: model)
                }.listRowInsets(EdgeInsets()).listRowBackground(Color.clear)
            } else { L("No diff available").foregroundStyle(.token(.textSecondary)) }
            if let error { IssueNotice(issue: error) }
        }
        .navigationTitle(workflow?.displayTitle ?? L("Diff review"))
        .toolbar {
            if workflow?.isLive == true {
                Button { do { try model.requestStop(workflowId) } catch { self.error = CompanionIssue(error) } } label: { L("Stop") }
            }
        }
        .safeAreaInset(edge: .bottom) {
            if let diff {
                let summary = DiffPager.summary(diff)
                VStack(alignment: .leading, spacing: 8) {
                    HStack { L("Diff review").font(.headline); Spacer()
                        HStack(spacing: 4) {
                            Image(systemName: "doc.on.doc"); Text(summary.files, format: .number)
                            Text("+\(summary.additions)").foregroundStyle(.token(.completed))
                            Text("−\(summary.deletions)").foregroundStyle(.token(.danger))
                        }.font(.subheadline.monospacedDigit()) }
                    if let inbox, let revision = diff.revision,
                       let task = inbox.pending.first(where: { $0.workflowId == workflowId && $0.diffRevision == revision }) {
                        if task.alwaysEscalate && !inbox.acknowledgedFloors.contains(task.id) {
                            Button { inbox.acknowledgeFloor(task.id) } label: { L("Acknowledge always-escalate floor") }
                        } else {
                            HStack {
                                Button { revisionTask = task } label: { L("Request changes") }.buttonStyle(.bordered)
                                Button { approve(inbox, task) } label: { L("Approve") }.buttonStyle(.borderedProminent)
                            }.disabled(!inbox.canSubmit)
                        }
                    } else {
                        L("No pending decision for this revision").font(.caption).foregroundStyle(.token(.textSecondary))
                    }
                }.quietCard().padding(10)
            }
        }
        .sheet(item: $revisionTask) { task in
            RevisionFeedback(title: task.title) { feedback in
                guard let inbox else { return }
                try inbox.respond(task.id, verdict: .revise, feedback: feedback, expectedRevision: task.revision)
            }
        }
        .confirmationDialog(L("Stop this workflow?"), isPresented: Binding(get: { model.stopConfirmation != nil }, set: { if !$0 { model.cancelStop() } })) {
            Button(role: .destructive) { do { try model.confirmStop() } catch { self.error = CompanionIssue(error) } } label: { L("Stop workflow") }
        }
    }

    private func approve(_ inbox: InboxModel, _ task: Decision) {
        do { try inbox.respond(task.id, verdict: .approve, expectedRevision: task.revision) } catch { self.error = CompanionIssue(error) }
    }
}

struct FileReview: View {
    let file: DiffFile
    let turn: String
    @Bindable var model: WorkflowsModel
    struct Line: Identifiable {
        var id: Int
        var number: Int?
        var text: String
    }
    private func lines(_ hunk: DiffHunk) -> [Line] {
        var old = hunk.oldStart, new = hunk.newStart
        return hunk.lines.enumerated().map { index, text in
            let number = text.hasPrefix("-") ? old : new
            if !text.hasPrefix("+") { old = old.map { $0 + 1 } }
            if !text.hasPrefix("-") { new = new.map { $0 + 1 } }
            return Line(id: index, number: number, text: text)
        }
    }
    var key: String { turn + "/" + file.path }
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Button {
                    if !model.collapsedFiles.insert(key).inserted { model.collapsedFiles.remove(key) }
                } label: {
                    HStack {
                        Image(systemName: model.collapsedFiles.contains(key) ? "chevron.forward" : "chevron.down")
                        Text(file.path).font(.caption.monospaced()).lineLimit(1).truncationMode(.middle)
                        Spacer()
                        Text("+\(file.hunks.reduce(0) { $0 + $1.additions })").foregroundStyle(.token(.completed))
                        Text("−\(file.hunks.reduce(0) { $0 + $1.deletions })").foregroundStyle(.token(.danger))
                    }.font(.caption).frame(minHeight: 44)
                }.buttonStyle(.plain)
                Button {
                    if !model.viewedFiles.insert(key).inserted { model.viewedFiles.remove(key) }
                } label: { Image(systemName: model.viewedFiles.contains(key) ? "checkmark.square.fill" : "square").tapTarget() }
                    .buttonStyle(.borderless)
                    .accessibilityLabel(L("Viewed")).accessibilityAddTraits(model.viewedFiles.contains(key) ? .isSelected : [])
            }
            if !model.collapsedFiles.contains(key) {
                LazyVStack(alignment: .leading, spacing: 1) {
                    ForEach(file.hunks) { hunk in
                        if !hunk.header.isEmpty { Text(hunk.header).foregroundStyle(.token(.textSecondary)) }
                        ForEach(lines(hunk)) { row in
                            let line = row.text
                            let role: TokenRole = line.hasPrefix("+") ? .completed : line.hasPrefix("-") ? .danger : .textPrimary
                            HStack(alignment: .firstTextBaseline, spacing: 8) {
                                if let number = row.number { Text(number, format: .number.grouping(.never)).foregroundStyle(.token(.textSecondary)).frame(minWidth: 28, alignment: .trailing) }
                                Text(line).textSelection(.enabled)
                            }.frame(maxWidth: .infinity, alignment: .leading)
                                .foregroundStyle(.token(role)).padding(.vertical, 2)
                                .background(line.hasPrefix("+") ? Color.green.opacity(0.07) : line.hasPrefix("-") ? Color.red.opacity(0.07) : .clear)
                        }
                    }
                }.font(.caption.monospaced()).environment(\.layoutDirection, .leftToRight)
            }
        }.quietCard().padding(.vertical, 4)
    }
}
