import SwiftUI
import TammaCore

public struct WorkflowListView: View {
    @Bindable var model: WorkflowsModel
    public init(model: WorkflowsModel) { self.model = model }
    public var body: some View {
        List(model.workflows, selection: $model.selectedWorkflowId) { w in
            VStack(alignment: .leading, spacing: 6) {
                Text(w.title).font(.headline)
                HStack(spacing: 6) {
                    ForEach(w.stages) { s in
                        Capsule().fill(Token(stageRole(s.status))).frame(height: 4)
                    }
                }
                Text(w.providerChain.joined(separator: " → ")).font(.caption).foregroundStyle(.token(.textSecondary))
            }
            .tapTarget()
            .tag(w.id)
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
    let workflowId: String
    @State private var error: String?

    public init(model: WorkflowsModel, workflowId: String) {
        self.model = model
        self.workflowId = workflowId
    }

    public var body: some View {
        let pages = model.pages(for: workflowId)
        ScrollViewReader { proxy in
            List {
                if let w = model.workflows.first(where: { $0.id == workflowId }) {
                    Section {
                        LabeledContent("PR", value: w.pullRequest ?? "—")
                        LabeledContent("PR status", value: w.prStatus.rawValue)
                        LabeledContent("CI", value: w.ciStatus.rawValue)
                        if w.isLive {
                            Button(role: .destructive) {
                                do { try model.requestStop(workflowId) } catch { self.error = "\(error)" }
                            } label: { L("Stop") }
                            .tapTarget()
                        }
                    }
                }
                if let diff = model.diffs[workflowId] {
                    let s = DiffPager.summary(diff)
                    Section { Text("\(s.files) files  +\(s.additions)  −\(s.deletions)").font(.body.monospacedDigit()) } header: { L("Summary") }
                }
                if pages.indices.contains(model.pageIndex) {
                    Section {
                        ForEach(pages[model.pageIndex].entries) { e in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(e.path).font(.caption.weight(.semibold))
                                Text(e.hunk.header).font(.caption.monospaced()).foregroundStyle(.token(.textSecondary))
                                ForEach(Array(e.hunk.lines.enumerated()), id: \.offset) { _, line in
                                    Text(line).font(.caption.monospaced())
                                        .foregroundStyle(Token(line.hasPrefix("+") ? .success : line.hasPrefix("-") ? .danger : .textPrimary))
                                }
                                if e.truncated { Text("Hunk truncated to fit a 256 KiB page").font(.caption2).foregroundStyle(.token(.warning)) }
                            }
                            .environment(\.layoutDirection, .leftToRight) // code never mirrors
                            .id(e.id)
                            .onAppear { model.scrollAnchor = e.id }
                        }
                    } header: {
                        HStack {
                            L("Page"); Text("\(model.pageIndex + 1) / \(pages.count)")
                            Spacer()
                            Button { model.pageIndex = max(0, model.pageIndex - 1) } label: { Image(systemName: "chevron.backward") }.tapTarget()
                            Button { model.pageIndex = min(pages.count - 1, model.pageIndex + 1) } label: { Image(systemName: "chevron.forward") }.tapTarget()
                        }
                    }
                }
            }
            .onAppear { if let a = model.scrollAnchor { proxy.scrollTo(a) } }
        }
        .confirmationDialog(
            Text("Stop this workflow?", bundle: .module),
            isPresented: Binding(get: { model.stopConfirmation != nil }, set: { if !$0 { model.cancelStop() } })
        ) {
            Button(role: .destructive) {
                do { try model.confirmStop() } catch { self.error = "\(error)" }
            } label: { L("Stop workflow") }
            Button(role: .cancel) { model.cancelStop() } label: { L("Cancel") }
        }
    }
}
