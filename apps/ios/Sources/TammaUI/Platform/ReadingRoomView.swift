#if canImport(WebKit)
import SwiftUI
import TammaCore
import WebKit

/// The Lawh Reading Room: an opaque-origin `WKWebView` (HTML loaded with `baseURL: nil`) on a
/// non-persistent data store — zero ambient cookies — with JavaScript disabled and every
/// external HTTPS link confirmed by host before it opens.
public struct ReadingRoomView: View {
    let html: String
    let mode: ReadingRoomPolicy.Mode
    let language: AppLanguage
    @State private var pendingExternal: URL?
    @Environment(\.openURL) private var openURL

    public init(html: String, mode: ReadingRoomPolicy.Mode, language: AppLanguage) {
        self.html = html
        self.mode = mode
        self.language = language
    }

    public var body: some View {
        ReadingRoomWebView(document: ReadingRoomPolicy.document(body: html, mode: mode, language: language)) { pendingExternal = $0 }
            .confirmationDialog(
                "Open \(pendingExternal?.host ?? "") in your browser?",
                isPresented: Binding(get: { pendingExternal != nil }, set: { if !$0 { pendingExternal = nil } }),
                titleVisibility: .visible
            ) {
                Button("Open \(pendingExternal?.host ?? "")") { if let u = pendingExternal { openURL(u) }; pendingExternal = nil }
                Button("Cancel", role: .cancel) { pendingExternal = nil }
            }
    }
}

@MainActor
final class ReadingRoomCoordinator: NSObject, WKNavigationDelegate {
    let onExternal: (URL) -> Void
    private var loaded = false
    init(onExternal: @escaping (URL) -> Void) { self.onExternal = onExternal }

    static func makeWebView(coordinator: ReadingRoomCoordinator) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.defaultWebpagePreferences.allowsContentJavaScript = false
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        let view = WKWebView(frame: .zero, configuration: config)
        view.navigationDelegate = coordinator
        return view
    }

    func load(_ document: String, into view: WKWebView) {
        loaded = false
        view.loadHTMLString(document, baseURL: nil)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction) async -> WKNavigationActionPolicy {
        let initial = !loaded && navigationAction.navigationType == .other
        switch ReadingRoomPolicy.decide(url: navigationAction.request.url, isInitialLoad: initial) {
        case .allowInitialLoad:
            loaded = true
            return .allow
        case .confirmExternal:
            if let url = navigationAction.request.url { onExternal(url) }
            return .cancel
        case .block:
            return .cancel
        }
    }
}

#if os(iOS)
struct ReadingRoomWebView: UIViewRepresentable {
    let document: String
    let onExternal: (URL) -> Void
    func makeCoordinator() -> ReadingRoomCoordinator { ReadingRoomCoordinator(onExternal: onExternal) }
    func makeUIView(context: Context) -> WKWebView {
        let v = ReadingRoomCoordinator.makeWebView(coordinator: context.coordinator)
        context.coordinator.load(document, into: v)
        return v
    }
    func updateUIView(_ view: WKWebView, context: Context) {}
}
#else
struct ReadingRoomWebView: NSViewRepresentable {
    let document: String
    let onExternal: (URL) -> Void
    func makeCoordinator() -> ReadingRoomCoordinator { ReadingRoomCoordinator(onExternal: onExternal) }
    func makeNSView(context: Context) -> WKWebView {
        let v = ReadingRoomCoordinator.makeWebView(coordinator: context.coordinator)
        context.coordinator.load(document, into: v)
        return v
    }
    func updateNSView(_ view: WKWebView, context: Context) {}
}
#endif
#endif
