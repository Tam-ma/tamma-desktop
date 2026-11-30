package app.tamma.companion.platform

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import app.tamma.companion.domain.transport.SaqrWire
import java.net.Inet6Address
import java.net.InetAddress
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors

/**
 * LAN mDNS/Bonjour discovery for `_tamma-saqr._tcp.` (`docs/spec/MOBILE-TRANSPORT.md`).
 *
 * Discovered endpoints (`ws://<host>:<port>/saqr`) are treated strictly as untrusted
 * route hints — host identity is always verified via Noise IK against the paired pin.
 */
class LanMdnsDiscovery(
    private val context: Context,
    private val onDiscovered: (String) -> Unit,
    private val onLost: (String) -> Unit,
) {
    private val nsdManager: NsdManager? = runCatching {
        context.getSystemService(Context.NSD_SERVICE) as? NsdManager
    }.getOrNull()
    private val executor = Executors.newSingleThreadExecutor()
    private val resolvedByName = ConcurrentHashMap<String, String>()
    private var discoveryListener: NsdManager.DiscoveryListener? = null
    private val activeInfoCallbacks = ConcurrentHashMap<String, NsdManager.ServiceInfoCallback>()

    fun start() {
        val manager = nsdManager ?: return
        if (discoveryListener != null) return

        val listener = object : NsdManager.DiscoveryListener {
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                stop()
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) = Unit
            override fun onDiscoveryStarted(serviceType: String) = Unit
            override fun onDiscoveryStopped(serviceType: String) = Unit

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                resolve(manager, serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val url = resolvedByName.remove(serviceInfo.serviceName)
                if (url != null) onLost(url)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    activeInfoCallbacks.remove(serviceInfo.serviceName)?.let { cb ->
                        runCatching { manager.unregisterServiceInfoCallback(cb) }
                    }
                }
            }
        }
        discoveryListener = listener
        runCatching {
            manager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }.onFailure {
            discoveryListener = null
        }
    }

    private fun resolve(manager: NsdManager, info: NsdServiceInfo) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val cb = object : NsdManager.ServiceInfoCallback {
                override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) = Unit
                override fun onServiceUpdated(serviceInfo: NsdServiceInfo) {
                    val host = serviceInfo.hostAddresses.firstOrNull() ?: return
                    val port = serviceInfo.port
                    if (port <= 0) return
                    val url = formatWsUrl(host, port)
                    resolvedByName[serviceInfo.serviceName] = url
                    onDiscovered(url)
                }

                override fun onServiceLost() {
                    val url = resolvedByName.remove(info.serviceName)
                    if (url != null) onLost(url)
                }

                override fun onServiceInfoCallbackUnregistered() = Unit
            }
            activeInfoCallbacks[info.serviceName] = cb
            runCatching { manager.registerServiceInfoCallback(info, executor, cb) }
        } else {
            @Suppress("DEPRECATION")
            runCatching {
                manager.resolveService(
                    info,
                    object : NsdManager.ResolveListener {
                        override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) = Unit
                        override fun onServiceResolved(serviceInfo: NsdServiceInfo) {
                            val host = serviceInfo.host ?: return
                            val port = serviceInfo.port
                            if (port <= 0) return
                            val url = formatWsUrl(host, port)
                            resolvedByName[serviceInfo.serviceName] = url
                            onDiscovered(url)
                        }
                    },
                )
            }
        }
    }

    fun stop() {
        val manager = nsdManager ?: return
        discoveryListener?.let { listener ->
            runCatching { manager.stopServiceDiscovery(listener) }
        }
        discoveryListener = null
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            activeInfoCallbacks.values.forEach { cb ->
                runCatching { manager.unregisterServiceInfoCallback(cb) }
            }
            activeInfoCallbacks.clear()
        }
    }

    companion object {
        // Android NsdManager expects "_tamma-saqr._tcp." (without trailing "local.")
        const val SERVICE_TYPE = SaqrWire.MDNS_SERVICE_TYPE

        internal fun formatWsUrl(host: InetAddress, port: Int): String {
            val literal = host.hostAddress.orEmpty().substringBefore('%')
            val formattedHost = if (host is Inet6Address) "[$literal]" else literal
            return "ws://$formattedHost:$port${SaqrWire.MDNS_PATH}"
        }
    }
}
