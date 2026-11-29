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
    @State private var store = PreviewData.store(bridge: TammaApp.bridge)

    static var bridge: any SaqrBridge {
        #if canImport(TammaSaqrFFI)
        UniFFISaqrBridge()
        #else
        ReferenceSaqrBridge()
        #endif
    }

    var body: some Scene {
        WindowGroup {
            AdaptiveRootView(store: store)
        }
    }
}
