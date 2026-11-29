import SwiftUI
import TammaCore

/// Tab bar on compact iPhone; 2- or 3-column `NavigationSplitView` on iPad, Stage Manager and
/// foldables. All state lives in `CompanionStore`, so switching layouts keeps the `orc` draft,
/// thread cursor, diff scroll and decision selection.
public struct AdaptiveRootView: View {
    @Bindable var store: CompanionStore
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var hSize
    #endif

    public init(store: CompanionStore) { self.store = store }

    public var body: some View {
        GeometryReader { geo in
            content
                .onAppear { update(geo.size) }
                .onChange(of: geo.size) { _, size in update(size) }
        }
        .environment(\.layoutDirection, store.language.isRightToLeft ? .rightToLeft : .leftToRight)
        .environment(\.locale, Locale(identifier: store.language.rawValue))
        .tint(Color.orc)
    }

    private func update(_ size: CGSize) {
        #if os(iOS)
        let sizeClass: SizeClass = hSize == .compact ? .compact : .regular
        #else
        let sizeClass: SizeClass = .regular
        #endif
        store.updateLayout(LayoutContext(horizontal: sizeClass, width: size.width, height: size.height))
    }

    @ViewBuilder private var content: some View {
        switch store.navigation.mode {
        case .compactTabs:
            TabView(selection: $store.navigation.surface) {
                ForEach(CompanionSurface.allCases, id: \.self) { s in
                    NavigationStack { stackRoot(s) }
                        .tabItem { Label { L(s.title) } icon: { Image(systemName: s.symbol) } }
                        .tag(s)
                }
            }
        case .twoColumn:
            NavigationSplitView {
                sidebar
            } detail: {
                NavigationStack { stackRoot(store.navigation.surface) }
            }
        case .threeColumn:
            NavigationSplitView {
                sidebar
            } content: {
                list(store.navigation.surface)
            } detail: {
                detail(store.navigation.surface)
            }
        }
    }

    private var sidebar: some View {
        List(CompanionSurface.allCases, id: \.self, selection: Binding<CompanionSurface?>(
            get: { store.navigation.surface }, set: { if let s = $0 { store.navigation.surface = s } }
        )) { s in
            Label { L(s.title) } icon: { Image(systemName: s.symbol) }.tapTarget().tag(s)
        }
        .navigationTitle("Tamma")
        .toolbar { RoutePill(status: store.outbox.routeStatus) }
    }

    /// Single-column flow (tabs, 2-column detail): list with pushed detail.
    @ViewBuilder private func stackRoot(_ s: CompanionSurface) -> some View {
        switch s {
        case .threads:
            ThreadListView(model: store.threads)
                .navigationDestination(item: Binding(get: { store.threads.selectedThreadId }, set: { store.threads.selectedThreadId = $0 })) { id in
                    ThreadDetailView(model: store.threads, threadId: id, queue: store.outbox.queue)
                }
        case .workflows:
            WorkflowListView(model: store.workflows)
                .navigationDestination(item: Binding(get: { store.workflows.selectedWorkflowId }, set: { store.workflows.selectedWorkflowId = $0 })) { id in
                    WorkflowDetailView(model: store.workflows, workflowId: id)
                }
        default:
            list(s)
        }
    }

    @ViewBuilder private func list(_ s: CompanionSurface) -> some View {
        switch s {
        case .inbox: InboxView(model: store.inbox, queue: store.outbox.queue)
        case .threads: ThreadListView(model: store.threads)
        case .workflows: WorkflowListView(model: store.workflows)
        case .quotas: QuotasView(model: store.quotas, now: store.outbox.now)
        case .settings: SettingsView(model: store.settings, language: $store.language)
        }
    }

    @ViewBuilder private func detail(_ s: CompanionSurface) -> some View {
        switch s {
        case .threads:
            if let id = store.threads.selectedThreadId {
                ThreadDetailView(model: store.threads, threadId: id, queue: store.outbox.queue)
            } else { placeholder(s) }
        case .workflows:
            if let id = store.workflows.selectedWorkflowId {
                WorkflowDetailView(model: store.workflows, workflowId: id)
            } else { placeholder(s) }
        case .inbox:
            if let id = store.inbox.selectedDecisionId, let d = store.inbox.decision(id) {
                ScrollView { Text(d.summary).padding() }.navigationTitle(d.title)
            } else { placeholder(s) }
        case .quotas, .settings:
            placeholder(s)
        }
    }

    private func placeholder(_ s: CompanionSurface) -> some View {
        ContentUnavailableView { Label { L(s.title) } icon: { Image(systemName: s.symbol) } }
    }
}
