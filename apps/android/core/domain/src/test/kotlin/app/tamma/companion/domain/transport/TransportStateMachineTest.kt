package app.tamma.companion.domain.transport

import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.saqr.FrameType
import app.tamma.companion.domain.saqr.KotlinSaqrReference
import app.tamma.companion.domain.surfaces.RouteHint
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class TransportStateMachineTest {

    @Test
    fun routePreferenceRanksMdnsLanThenConfiguredLanTailscaleTunnelRelay() {
        val selector = RouteSelector(
            listOf(
                RouteHint(RouteKind.Relay, "wss://tamma-relay.tamma.workers.dev/v1/hosts/host_handle_0123456789/connect"),
                RouteHint(RouteKind.Tunnel, "wss://tamma.example.invalid/saqr"),
                RouteHint(RouteKind.Lan, "ws://192.168.1.20:47321/saqr"),
                RouteHint(RouteKind.Tailscale, "ws://100.64.0.9:47321/saqr"),
            ),
        )
        selector.onMdnsDiscovered("ws://192.168.1.42:47321/saqr")

        val ordered = selector.orderedCandidates()
        assertEquals(
            listOf(
                RouteKind.Lan to "ws://192.168.1.42:47321/saqr",
                RouteKind.Lan to "ws://192.168.1.20:47321/saqr",
                RouteKind.Tailscale to "ws://100.64.0.9:47321/saqr",
                RouteKind.Tunnel to "wss://tamma.example.invalid/saqr",
                RouteKind.Relay to "wss://tamma-relay.tamma.workers.dev/v1/hosts/host_handle_0123456789/connect",
            ),
            ordered.map { it.kind to it.address },
        )
        assertTrue(ordered.first().discoveredViaMdns)
    }

    @Test
    fun routeFallbackBumpsGenerationAndFencesStaleRoutes() {
        val selector = RouteSelector(
            listOf(
                RouteHint(RouteKind.Lan, "ws://192.168.1.20:47321/saqr"),
                RouteHint(RouteKind.Relay, "wss://tamma-relay.tamma.workers.dev/v1/hosts/host_handle_0123456789/connect"),
            ),
            baseBackoffMs = 1_000L,
            maxBackoffMs = 30_000L,
            jitterProvider = { 0L },
        )

        val lan = selector.nextCandidate()!!
        assertEquals(RouteKind.Lan, lan.kind)
        val g1 = selector.markConnected(lan)
        assertTrue(selector.isCurrent(g1))

        // LAN drops -> generation bumps, LAN fenced, Relay selected immediately.
        val gDrop = selector.markFailed(lan)
        assertTrue(gDrop > g1)
        assertFalse(selector.isCurrent(g1))

        val relay = selector.nextCandidate()!!
        assertEquals(RouteKind.Relay, relay.kind)
        val g2 = selector.markConnected(relay)
        assertTrue(g2 > gDrop)
        assertTrue(selector.isCurrent(g2))
        assertFalse(selector.isCurrent(g1))

        // Healthy active route stays active (no flapping even when mDNS rediscovers LAN).
        selector.onMdnsDiscovered("ws://192.168.1.99:47321/saqr")
        assertEquals(relay, selector.nextCandidate())

        // Both fail -> cycle exhausted -> exponential backoff grows up to 30 s cap.
        selector.markFailed(relay)
        val nextLan = selector.nextCandidate()!!
        assertEquals(RouteKind.Lan, nextLan.kind)
        selector.markFailed(nextLan)
        selector.markFailed(selector.nextCandidate()!!) // configured LAN hint
        assertNull(selector.nextCandidate())

        assertEquals(1_000L, selector.endFailedCycleAndComputeBackoff())
        assertEquals(2_000L, selector.endFailedCycleAndComputeBackoff())
        assertEquals(4_000L, selector.endFailedCycleAndComputeBackoff())
        repeat(6) { selector.endFailedCycleAndComputeBackoff() }
        assertEquals(30_000L, selector.endFailedCycleAndComputeBackoff())

        // Manual reconnect resets backoff and retries LAN first.
        selector.resetForManualReconnect()
        assertEquals(0, selector.reconnectAttempt)
        assertEquals(RouteKind.Lan, selector.nextCandidate()?.kind)
    }

    @Test
    fun wireOpFramingAndRelayEnvelopeHelpersFollowSpec() {
        val payload = "hello".toByteArray()
        val encoded = SaqrWire.encodeOp(SaqrWire.OP_COMMAND, payload)
        assertEquals(SaqrWire.OP_COMMAND, encoded[0])
        val decoded = assertIs<OpReply.Ok>(SaqrWire.decodeOp(encoded))
        assertEquals(SaqrWire.OP_COMMAND, decoded.op)
        assertContentEquals(payload, decoded.payload)

        val errFrame = SaqrWire.encodeOp(SaqrWire.OP_ERROR, "DEVICE.REVOKED".toByteArray(Charsets.US_ASCII))
        val err = assertIs<OpReply.Error>(SaqrWire.decodeOp(errFrame))
        assertEquals("DEVICE.REVOKED", err.code)
        assertTrue(SaqrWire.isTerminalAuthError(err.code))
        assertFalse(SaqrWire.isPendingApprovalError(err.code))
        assertTrue(SaqrWire.isPendingApprovalError("PAIRING.PENDING"))
        assertTrue(SaqrWire.isPendingApprovalError("DEVICE.UNKNOWN"))

        // 1 MiB ceiling enforced
        assertFailsWith<IllegalArgumentException> {
            SaqrWire.encodeOp(SaqrWire.OP_COMMAND, ByteArray(SaqrWire.MAX_WS_MESSAGE_BYTES))
        }

        // Relay host handle & DPoP HTU & pairingHandle derivation
        val relayUrl = "wss://tamma-relay.tamma.workers.dev/v1/hosts/abcDEF1234567890_jkt/connect"
        assertEquals("abcDEF1234567890_jkt", SaqrWire.extractRelayHostHandle(relayUrl))
        assertEquals(
            "https://tamma-relay.tamma.workers.dev/v1/hosts/abcDEF1234567890_jkt/connect",
            SaqrWire.relayDpopHtu("$relayUrl?role=device&deviceId=dev1"),
        )
        val pairHandle = SaqrWire.pairingHandle("inv_0123456789abcdefghij")
        assertEquals(43, pairHandle.length) // base64url(SHA-256)
        assertTrue(SaqrWire.relayPairingUpgradeUrl(relayUrl, pairHandle).contains("role=pairing&pairingHandle=$pairHandle"))
        assertTrue(SaqrWire.relayDeviceUpgradeUrl(relayUrl, "dev_12345678").endsWith("?role=device&deviceId=dev_12345678"))

        // Relay envelope round-trip
        val bridge = KotlinSaqrReference()
        val wrapped = SaqrWire.wrapRelayLive(bridge, "abcDEF1234567890_jkt", "dev_12345678", FrameType.Command, encoded)
        val unwrapped = assertIs<RelayEnvelopeResult.Ok>(SaqrWire.unwrapRelayEnvelope(bridge, wrapped))
        assertEquals("abcDEF1234567890_jkt", unwrapped.header.hostId)
        assertEquals("dev_12345678", unwrapped.header.deviceId)
        assertEquals(FrameType.Command, unwrapped.header.frameType)
        assertFalse(unwrapped.header.holdable)
        assertContentEquals(encoded, unwrapped.body)

        // Relay control messages
        val hello = assertIs<RelayControlMessage.Hello>(SaqrWire.parseRelayControl("""{"t":"hello","v":1,"role":"device","hostOnline":true,"generation":7}"""))
        assertTrue(hello.hostOnline)
        assertEquals(7L, hello.generation)
        val hold = assertIs<RelayControlMessage.HoldReceipt>(
            SaqrWire.parseRelayControl("""{"t":"hold.receipt","dedupeKey":"k1","commandId":"c1","state":"held","duplicate":false,"forwarded":false,"arrivedAt":1,"expiresAt":999,"deliveredAt":null,"expiredAt":null,"reason":null,"deliveryAttempts":0}"""),
        )
        assertEquals("held", hold.state)
        assertEquals(999L, hold.expiresAtMs)
        assertIs<RelayControlMessage.Pong>(SaqrWire.parseRelayControl("pong"))
    }

    @Test
    fun uuidV7GeneratesValidVersion7AndVariantBits() {
        val id = UuidV7.generate(1_800_000_000_000L)
        assertEquals(36, id.length)
        assertEquals('7', id[14]) // version 7
        assertTrue(id[19] in setOf('8', '9', 'a', 'b')) // RFC 9562 variant 10
    }
}
