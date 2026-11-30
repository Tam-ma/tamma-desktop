package app.tamma.companion.domain.transport

import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.surfaces.RouteHint
import app.tamma.companion.domain.surfaces.RouteIndicator

/** A concrete route candidate ranked by preference (`Lan > Tailscale > Tunnel > Relay`). */
public data class RouteCandidate(
    val kind: RouteKind,
    val address: String,
    val discoveredViaMdns: Boolean = false,
) {
    init {
        require(kind != RouteKind.Offline) { "Offline is not a dialable route" }
    }
}

/** Honest transport connection state surfaced to UI and Settings. */
public sealed interface TransportState {
    public data object Unpaired : TransportState
    public data class Connecting(val route: RouteKind, val attempt: Int, val generation: Long) : TransportState
    public data class Connected(
        val route: RouteKind,
        val address: String,
        val latencyMs: Int?,
        val generation: Long,
        val lastSyncedAtMs: Long?,
    ) : TransportState
    public data class Reconnecting(
        val lastRoute: RouteKind?,
        val reason: String,
        val nextRetryMs: Long,
        val attempt: Int,
        val generation: Long,
        val lastSyncedAtMs: Long?,
    ) : TransportState
    public data class Offline(val reason: String, val generation: Long, val lastSyncedAtMs: Long?) : TransportState
    public data class Revoked(val code: String, val reason: String) : TransportState
    public data class KeyMismatch(val code: String, val reason: String) : TransportState
    public data class RepairRequired(val code: String, val reason: String) : TransportState

    public fun toRouteIndicator(generationFallback: Long = 0): RouteIndicator = when (this) {
        is Connected -> RouteIndicator(route, latencyMs, generation)
        is Connecting -> RouteIndicator(RouteKind.Offline, null, generation)
        is Reconnecting -> RouteIndicator(RouteKind.Offline, null, generation)
        is Offline -> RouteIndicator(RouteKind.Offline, null, generation)
        Unpaired, is Revoked, is KeyMismatch, is RepairRequired -> RouteIndicator(RouteKind.Offline, null, generationFallback)
    }

    public val isConnected: Boolean get() = this is Connected
    public val isTerminalFailure: Boolean get() = this is Revoked || this is KeyMismatch || this is RepairRequired
}

/**
 * Deterministic route selector and reconnect backoff planner.
 *
 * Mirrors `crates/tamma-saqr/src/routes.rs`:
 * - Preference order: LAN (mDNS or QR hint) → Tailscale → Tunnel → Relay.
 * - Healthy active route stays active (no flapping); loss falls back immediately.
 * - Every route transition bumps [generation] so stale replies/events are discarded.
 * - Reconnect backoff grows exponentially with bounded jitter (capped at 30 s).
 */
public class RouteSelector(
    initialHints: List<RouteHint> = emptyList(),
    private val baseBackoffMs: Long = 1_000L,
    private val maxBackoffMs: Long = 30_000L,
    private val jitterProvider: (Long) -> Long = { 0L },
) {
    private val configured = linkedMapOf<RouteKind, MutableList<RouteCandidate>>()
    private val mdnsDiscovered = linkedSetOf<String>()
    private val failedInCycle = linkedSetOf<String>()

    public var generation: Long = 0
        private set
    public var active: RouteCandidate? = null
        private set
    public var reconnectAttempt: Int = 0
        private set

    init {
        setConfiguredHints(initialHints)
    }

    public fun setConfiguredHints(hints: List<RouteHint>) {
        configured.clear()
        for (h in hints) {
            if (h.kind == RouteKind.Offline || h.address.isBlank()) continue
            configured.getOrPut(h.kind) { mutableListOf() }.add(RouteCandidate(h.kind, h.address))
        }
    }

    /** Adds or updates a LAN WebSocket URL discovered via NsdManager (`_tamma-saqr._tcp.`). */
    public fun onMdnsDiscovered(wsUrl: String) {
        if (wsUrl.isNotBlank()) mdnsDiscovered += wsUrl
    }

    public fun onMdnsLost(wsUrl: String) {
        mdnsDiscovered -= wsUrl
    }

    /** All candidates ordered by route preference: LAN (mDNS then hint) → Tailscale → Tunnel → Relay. */
    public fun orderedCandidates(): List<RouteCandidate> {
        val out = mutableListOf<RouteCandidate>()
        val seen = hashSetOf<String>()
        fun add(c: RouteCandidate) {
            if (seen.add("${c.kind.wire}:${c.address}")) out += c
        }
        // Discovered LAN endpoints first, then configured hints in RouteKind preference order.
        mdnsDiscovered.forEach { add(RouteCandidate(RouteKind.Lan, it, discoveredViaMdns = true)) }
        for (kind in listOf(RouteKind.Lan, RouteKind.Tailscale, RouteKind.Tunnel, RouteKind.Relay)) {
            configured[kind].orEmpty().forEach(::add)
        }
        return out
    }

    /** Picks the next candidate not yet tried in the current connect cycle, or `null` if cycle exhausted. */
    public fun nextCandidate(): RouteCandidate? {
        val candidates = orderedCandidates()
        if (candidates.isEmpty()) return null
        // Keep healthy active route if not marked failed.
        val current = active
        if (current != null && keyOf(current) !in failedInCycle) return current
        return candidates.firstOrNull { keyOf(it) !in failedInCycle }
    }

    /** Marks a candidate connected; bumps [generation] if switching routes or reconnecting, resets backoff. */
    public fun markConnected(candidate: RouteCandidate): Long {
        if (active != candidate || generation == 0L) {
            generation++
        }
        active = candidate
        reconnectAttempt = 0
        failedInCycle.clear()
        return generation
    }

    /** Marks the candidate failed in this cycle; bumps [generation] if it was active so late frames are fenced. */
    public fun markFailed(candidate: RouteCandidate): Long {
        failedInCycle += keyOf(candidate)
        if (active == candidate) {
            active = null
            generation++
        }
        return generation
    }

    /** Resets the failed set after a full cycle failed and returns the next backoff delay in ms. */
    public fun endFailedCycleAndComputeBackoff(): Long {
        failedInCycle.clear()
        val exp = (baseBackoffMs shl reconnectAttempt.coerceAtMost(10)).coerceAtMost(maxBackoffMs)
        reconnectAttempt++
        val jitterBound = (exp / 5).coerceAtLeast(1L)
        val jitter = jitterProvider(jitterBound).coerceIn(0L, jitterBound)
        return (exp + jitter).coerceAtMost(maxBackoffMs)
    }

    /** Manual reconnect / "Sync now": resets cycle and backoff so LAN is probed immediately. */
    public fun resetForManualReconnect() {
        failedInCycle.clear()
        reconnectAttempt = 0
    }

    /** Fence check: returns true only if [gen] belongs to the currently active route. */
    public fun isCurrent(gen: Long): Boolean = active != null && gen == generation

    private fun keyOf(c: RouteCandidate): String = "${c.kind.wire}:${c.address}"
}
