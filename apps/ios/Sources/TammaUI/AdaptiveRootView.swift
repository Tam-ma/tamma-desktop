import SwiftUI
import TammaCore

/// Tab bar on compact iPhone and adaptive columns on iPad, Stage Manager and
/// foldables. All state lives in `CompanionStore`, so switching layouts keeps the `orc` draft,
/// thread cursor, diff scroll and decision selection.
public struct AdaptiveRootView: View {
    @Environment(\.colorScheme) private var scheme
    @Bindable var store: CompanionStore
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var hSize
    #endif

    public init(store: CompanionStore) { self.store = store }

    public var body: some View {
        content
            .id(store.language)
            .background {
                GeometryReader { geo in
                    Color.clear
                        .onAppear { update(geo.size) }
                        .onChange(of: geo.size) { _, size in update(size) }
                }
                .ignoresSafeArea(.keyboard)
            }
        .environment(\.layoutDirection, store.language.isRightToLeft ? .rightToLeft : .leftToRight)
        .environment(\.locale, Locale(identifier: store.language.rawValue))
        .tint(Color(QuietStudio.color(.input, .init(scheme))))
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
            GeometryReader { geometry in
                HStack(spacing: 0) {
                    NavigationStack {
                        Group {
                            if [.quotas, .settings].contains(store.navigation.surface) { sidebar }
                            else { list(store.navigation.surface) }
                        }
                        .safeAreaInset(edge: .top) {
                            Menu {
                                ForEach(CompanionSurface.allCases, id: \.self) { surface in
                                    Button { store.navigation.surface = surface } label: { L(surface.title) }
                                }
                            } label: {
                                HStack { Image(systemName: "square.grid.2x2"); Text("Tamma"); Spacer(); Image(systemName: "chevron.down") }
                                    .padding(.horizontal).frame(height: 44)
                            }.accessibilityLabel(L("Navigate"))
                        }
                    }.frame(width: min(320, geometry.size.width * 0.27))
                    Divider()
                    NavigationStack {
                        if [.quotas, .settings].contains(store.navigation.surface) { list(store.navigation.surface) }
                        else { detail(store.navigation.surface) }
                    }.frame(maxWidth: .infinity)
                    Divider()
                    NavigationStack {
                        List {
                            if let id = store.workflows.selectedWorkflowId, store.navigation.surface == .workflows,
                               let diff = store.workflows.diffs[id] {
                                Section { ForEach(diff.files) { Text($0.path).font(.caption.monospaced()) } } header: { L("Changed files") }
                            }
                            Section {
                                RoutePill(status: store.outbox.routeStatus)
                                if store.settings.machine != nil { computerLabel(store.settings).font(.subheadline) }
                            } header: { L("Machine") }
                        }.navigationTitle(L("Inspector"))
                    }.frame(width: min(280, geometry.size.width * 0.22))
                }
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
                    ThreadDetailView(model: store.threads, threadId: id, queue: store.outbox.queue, voiceEnabled: store.settings.speech != .off)
                }
        case .workflows:
            WorkflowListView(model: store.workflows)
                .navigationDestination(item: Binding(get: { store.workflows.selectedWorkflowId }, set: { store.workflows.selectedWorkflowId = $0 })) { id in
                    WorkflowDetailView(model: store.workflows, workflowId: id, inbox: store.inbox)
                }
        default:
            list(s)
        }
    }

    @ViewBuilder private func list(_ s: CompanionSurface) -> some View {
        switch s {
        case .inbox: InboxView(store: store)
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
                ThreadDetailView(model: store.threads, threadId: id, queue: store.outbox.queue, voiceEnabled: store.settings.speech != .off)
            } else { placeholder(s) }
        case .workflows:
            if let id = store.workflows.selectedWorkflowId {
                WorkflowDetailView(model: store.workflows, workflowId: id, inbox: store.inbox)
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
