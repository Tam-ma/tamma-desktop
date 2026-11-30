import SwiftUI
import TammaCore
import TammaUI
#if canImport(TammaSaqrFFI)
import TammaSaqrFFI
#endif

/// App entry. In the XcodeGen app (`project.yml`) the `TammaSaqrFFI` framework is linked and
/// the Rust core backs every protocol operation through UniFFI; `swift run` on macOS and SwiftUI
/// previews fall back to the pure-Swift reference bridge.
@main
struct TammaApp: App {
    @State private var store = CompanionStore(bridge: TammaApp.bridge)

    #if canImport(TammaSaqrFFI)
    @State private var connection: CompanionConnection?
    #endif

    static var bridge: any SaqrBridge {
        #if canImport(TammaSaqrFFI)
        UniFFISaqrBridge()
        #else
        ReferenceSaqrBridge()
        #endif
    }

    #if os(iOS)
    private var activityState: ThreadActivity.ContentState {
        .init(threads: store.outbox.routeStatus.isLive ? store.threads.threads : [], arabic: store.language.isRightToLeft)
    }
    #endif
    var body: some Scene {
        WindowGroup {
            AdaptiveRootView(store: store)
                #if os(iOS)
                .task(id: activityState) { await ThreadActivityPresenter.synchronize(activityState) }
                #endif
                #if canImport(TammaSaqrFFI)
                .task {
                    if connection == nil { connection = CompanionConnection(store: store) }
                    connection?.start()
                }
                #endif
        }
    }
}
