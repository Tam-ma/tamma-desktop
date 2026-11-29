import Foundation

/// Policy for the Lawh Reading Room web view: content loads into an opaque origin
/// (`loadHTMLString(_, baseURL: nil)`) with a non-persistent data store (zero ambient cookies),
/// no JavaScript bridge beyond the mode/lang attributes, and every external link confirmed.
public enum ReadingRoomPolicy {
    public enum Mode: String, Sendable { case reading, decision }

    public enum NavigationDecision: Sendable, Equatable {
        /// The initial document load into the opaque origin.
        case allowInitialLoad
        /// External HTTPS — open in Safari only after the user confirms the host.
        case confirmExternal(host: String)
        case block
    }

    /// Attributes stamped on `<html>` (`data-lawh-mode`, `data-lawh-lang`, `dir`).
    public static func documentAttributes(mode: Mode, language: AppLanguage) -> [String: String] {
        ["data-lawh-mode": mode.rawValue, "data-lawh-lang": language.lawhLang, "dir": language.isRightToLeft ? "rtl" : "ltr"]
    }

    public static func decide(url: URL?, isInitialLoad: Bool) -> NavigationDecision {
        guard let url else { return isInitialLoad ? .allowInitialLoad : .block }
        if isInitialLoad && (url.absoluteString == "about:blank" || url.scheme == nil) { return .allowInitialLoad }
        guard url.scheme?.lowercased() == "https", let host = url.host, !host.isEmpty, url.user == nil, url.password == nil else { return .block }
        return .confirmExternal(host: host)
    }

    /// Wraps a Lawh fragment in a minimal document with the attributes and a strict CSP
    /// (no network, no frames, inline styles only).
    public static func document(body: String, mode: Mode, language: AppLanguage) -> String {
        let attrs = documentAttributes(mode: mode, language: language)
            .sorted { $0.key < $1.key }
            .map { "\($0.key)=\"\($0.value)\"" }
            .joined(separator: " ")
        return """
        <!doctype html><html \(attrs)><head><meta charset="utf-8">\
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:">\
        <meta name="viewport" content="width=device-width, initial-scale=1"></head><body>\(body)</body></html>
        """
    }
}
