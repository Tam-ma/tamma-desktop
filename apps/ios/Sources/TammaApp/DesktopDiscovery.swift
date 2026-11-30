#if canImport(TammaSaqrFFI)
import Foundation
import Network
import TammaCore

/// Find a paired desktop again after DHCP changes its address or port.
/// A DNS-SD result only supplies a candidate. The stored Noise key authenticates it.
@MainActor
final class DesktopDiscovery: NSObject, @preconcurrency NetServiceDelegate {
    private let browser = NWBrowser(for: .bonjour(type: "_tamma-saqr._tcp", domain: "local."), using: .tcp)
    private var service: NetService?
    private(set) var hint: RouteHint?

    func start(hostID: String) {
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            let endpoint = results.compactMap { result -> NWEndpoint? in
                guard case .service(let name, _, _, _) = result.endpoint, name == hostID else { return nil }
                return result.endpoint
            }.first
            Task { @MainActor in self?.resolve(endpoint) }
        }
        browser.start(queue: .main)
    }

    private func resolve(_ endpoint: NWEndpoint?) {
        service?.stop()
        hint = nil
        guard case .service(let name, let type, let domain, _) = endpoint else { return }
        let resolver = NetService(domain: domain, type: type, name: name)
        service = resolver
        resolver.delegate = self
        resolver.resolve(withTimeout: 5)
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard sender === service, let host = sender.hostName, (1...65535).contains(sender.port) else { return }
        var endpoint = URLComponents()
        endpoint.scheme = "ws"
        endpoint.host = host
        endpoint.port = sender.port
        endpoint.path = "/saqr"
        if let url = endpoint.url { hint = RouteHint(kind: .lan, address: url.absoluteString) }
    }

    func stop() {
        browser.cancel()
        service?.stop()
    }
}
#endif
