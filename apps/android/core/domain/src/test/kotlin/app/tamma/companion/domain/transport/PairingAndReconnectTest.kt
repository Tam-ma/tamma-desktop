package app.tamma.companion.domain.transport

import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.saqr.FrameHeader
import app.tamma.companion.domain.saqr.FrameType
import app.tamma.companion.domain.saqr.KotlinSaqrReference
import app.tamma.companion.domain.saqr.SaqrRefusal
import app.tamma.companion.domain.surfaces.RouteHint
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.net.URLEncoder
import java.util.Base64
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class PairingAndReconnectTest {

    private val bridge = KotlinSaqrReference()
    private val hostId = "host_0123456789abcdef"
    private val relayHandle = "relayHostHandle_0123456789abcdefghijk"
    private val hfp = "A".repeat(43)
    private val nfp = "B".repeat(43)
    private val inv = "inv_0123456789abcdefghij"
    private val noiseKeyB64 = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(32) { it.toByte() })

    private fun qrUri(nowMs: Long, lanUrl: String?, relayUrl: String?): String {
        val routes = buildList {
            if (lanUrl != null) add("lan:$lanUrl")
            if (relayUrl != null) add("relay:$relayUrl")
        }.joinToString(",")
        val encRoutes = URLEncoder.encode(routes, "UTF-8")
        return "tamma://pair?v=1&host=$hostId&hfp=$hfp&nfp=$nfp&inv=$inv&exp=${nowMs + 300_000L}&r=$encRoutes"
    }

    private val validBundleJson =
        """{"v":1,"hostId":"$hostId","signingKey":"$noiseKeyB64","noiseKey":"$noiseKeyB64","signature":"sig"}""".toByteArray()

    private class FakeDeviceIdentity(override val deviceId: String = "dev_0123456789abcdef") : DeviceIdentityHandle {
        override val jkt: String = "J".repeat(43)
        override val noiseFingerprint: String = "N".repeat(43)
        override fun exportForKeystore(): DeviceSecretMaterial = DeviceSecretMaterial(deviceId, ByteArray(32) { 1 }, ByteArray(32) { 2 })
        override fun buildDpopProof(htm: String, htu: String, nowMs: Long, jti: String, nonce: String?, ath: String?): String =
            "dpop.$htm.$htu.$jti"
        override fun close() {}
    }

    private class FakeCryptoProvider(
        private val rejectBundleCode: String? = null,
        private val sasCode: String = "2SGQ",
        val offeredCursors: MutableList<SyncCursor?> = mutableListOf(),
    ) : SaqrCryptoProvider {
        override fun generateDeviceKeys(): DeviceIdentityHandle = FakeDeviceIdentity()
        override fun restoreDeviceKeys(material: DeviceSecretMaterial): DeviceIdentityHandle = FakeDeviceIdentity(material.deviceId)

        override fun startPairing(
            device: DeviceIdentityHandle,
            qrUri: String,
            bundle: HostKeyBundleData,
            label: String,
            platform: String,
            nowMs: Long,
        ): PairingSessionHandle {
            if (rejectBundleCode != null) throw SaqrRefusal(rejectBundleCode)
            return object : PairingSessionHandle {
                override fun sas(): String = sasCode
                override fun requestMessage(nowMs: Long): ByteArray = "noise-m1-pair".toByteArray()
                override fun readResponse(message: ByteArray): String = message.toString(Charsets.UTF_8)
                override fun close() {}
            }
        }

        override fun openSession(
            device: DeviceIdentityHandle,
            hostId: String,
            hostNoisePublic: ByteArray,
            nowMs: Long,
            resume: SyncCursor?,
        ): NoiseSessionHandle {
            offeredCursors += resume
            return object : NoiseSessionHandle {
                private var open = false
                override fun handshakeMessage(): ByteArray = "noise-m1-session".toByteArray()
                override fun finish(message: ByteArray): SessionGrant {
                    open = true
                    return SessionGrant("sess-1", 3L, 1, """{"kind":"delta","afterSeq":${resume?.seq ?: 0}}""")
                }
                override fun isOpen(): Boolean = open
                override fun command(method: String, paramsJson: String, commandId: String, nowMs: Long): ByteArray =
                    "$method|$commandId|$paramsJson".toByteArray()
                override fun readReply(wire: ByteArray, nowMs: Long): String = wire.toString(Charsets.UTF_8)
                override fun sealOffline(method: String, paramsJson: String, commandId: String, nowMs: Long, ttlMs: Long): ByteArray =
                    "TR\u0001sealed:$method:$commandId".toByteArray()
                override fun openReceipt(frame: ByteArray, nowMs: Long): String = frame.toString(Charsets.UTF_8)
                override fun closeSession() { open = false }
                override fun close() { open = false }
            }
        }
    }

    private class ScriptedSocket(
        private val onBinary: suspend (ByteArray, Channel<WsEvent>) -> Unit,
    ) : SaqrWebSocket {
        val incoming = Channel<WsEvent>(Channel.UNLIMITED)
        val sentBinary = mutableListOf<ByteArray>()
        var closed = false

        override suspend fun sendBinary(bytes: ByteArray): Boolean {
            if (closed) return false
            sentBinary += bytes
            onBinary(bytes, incoming)
            return true
        }

        override suspend fun sendText(text: String): Boolean = !closed
        override suspend fun receive(): WsEvent = incoming.receive()
        override fun close(code: Int, reason: String) {
            if (!closed) {
                closed = true
                incoming.trySend(WsEvent.Closed(code, reason))
            }
        }
    }

    @Test
    fun pairingOverLanShowsSasAndPollsUntilDesktopApproval(): Unit = runBlocking {
        var now = 1_800_000_000_000L
        var sessionAttempts = 0
        val factory = SaqrWebSocketFactory { _, _ ->
            ScriptedSocket { wire, inbox ->
                val op = wire[0]
                when (op) {
                    SaqrWire.OP_HOST_BUNDLE -> inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_HOST_BUNDLE, validBundleJson)))
                    SaqrWire.OP_PAIRING -> inbox.trySend(
                        WsEvent.Binary(
                            SaqrWire.encodeOp(
                                SaqrWire.OP_PAIRING,
                                """{"t":"pair.pending","requestId":"req-1","expiresAt":${now + 290_000L}}""".toByteArray(),
                            ),
                        ),
                    )
                    SaqrWire.OP_SESSION_OPEN -> {
                        sessionAttempts++
                        when (sessionAttempts) {
                            1 -> inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_ERROR, "PAIRING.PENDING".toByteArray())))
                            2 -> inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_ERROR, "DEVICE.UNKNOWN".toByteArray())))
                            else -> inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_SESSION_OPEN, "noise-m2-grant".toByteArray())))
                        }
                    }
                }
            }
        }

        val stages = mutableListOf<PairingProgress>()
        val coordinator = PairingCoordinator(
            wsFactory = factory,
            crypto = FakeCryptoProvider(sasCode = "4K72"),
            bridge = bridge,
            clockMs = { now },
            sleepMs = { dt -> now += dt },
        )

        val result = coordinator.pair(
            device = FakeDeviceIdentity(),
            qrUri = qrUri(now, "ws://192.168.1.9:47321/saqr", null),
            deviceLabel = "Pixel Fold",
            onProgress = { stages += it },
        )

        val paired = assertIs<PairingProgress.Paired>(result)
        assertEquals(hostId, paired.config.hostId)
        assertEquals(RouteKind.Lan, paired.route)
        assertEquals(3, sessionAttempts)
        assertTrue(stages.any { it is PairingProgress.ShowingSas && it.sas == "4K72" })
        assertTrue(stages.any { it is PairingProgress.AwaitingApproval && it.attempt == 2 })
    }

    @Test
    fun pairingFallsBackToRelayWithDpopAndEnvelopes(): Unit = runBlocking {
        var now = 1_800_000_000_000L
        val dialedUrls = mutableListOf<Pair<String, Map<String, String>>>()
        val relayUrl = "wss://tamma-relay.tamma.workers.dev/v1/hosts/$relayHandle/connect"
        val device = FakeDeviceIdentity()

        val factory = SaqrWebSocketFactory { url, headers ->
            dialedUrls += url to headers
            if (url.startsWith("ws://192.168.")) {
                throw WsConnectException("LAN unreachable")
            }
            ScriptedSocket { wire, inbox ->
                val unwrapped = assertIs<RelayEnvelopeResult.Ok>(SaqrWire.unwrapRelayEnvelope(bridge, wire))
                assertEquals(relayHandle, unwrapped.header.hostId)
                val op = unwrapped.body[0]
                val replyBody = when (op) {
                    SaqrWire.OP_HOST_BUNDLE -> SaqrWire.encodeOp(SaqrWire.OP_HOST_BUNDLE, validBundleJson)
                    SaqrWire.OP_PAIRING -> SaqrWire.encodeOp(SaqrWire.OP_PAIRING, """{"t":"pair.pending","requestId":"r2","expiresAt":${now + 200_000L}}""".toByteArray())
                    SaqrWire.OP_SESSION_OPEN -> SaqrWire.encodeOp(SaqrWire.OP_SESSION_OPEN, "grant".toByteArray())
                    else -> SaqrWire.encodeOp(SaqrWire.OP_ERROR, "UNKNOWN".toByteArray())
                }
                val replyType = if (op == SaqrWire.OP_SESSION_OPEN) FrameType.Response else FrameType.Pairing
                val replyEnv = bridge.encodeEnvelope(
                    FrameHeader(relayHandle, unwrapped.header.deviceId, replyType, holdable = false),
                    replyBody,
                )
                inbox.trySend(WsEvent.Binary(replyEnv))
            }
        }

        val coordinator = PairingCoordinator(
            wsFactory = factory,
            crypto = FakeCryptoProvider(),
            bridge = bridge,
            clockMs = { now },
            sleepMs = { dt -> now += dt },
        )

        val result = coordinator.pair(device, qrUri(now, "ws://192.168.1.9:47321/saqr", relayUrl), "Pixel 9")
        val paired = assertIs<PairingProgress.Paired>(result)
        assertEquals(RouteKind.Relay, paired.route)
        assertEquals(relayHandle, paired.config.relayHostHandle)

        // Verify LAN attempted first, then Relay pairing upgrade with DPoP, then Relay device upgrade with DPoP.
        assertEquals(3, dialedUrls.size)
        assertTrue(dialedUrls[0].first.startsWith("ws://192.168.1.9"))
        assertTrue(dialedUrls[1].first.contains("role=pairing&pairingHandle=${SaqrWire.pairingHandle(inv)}"))
        assertNotNull(dialedUrls[1].second["DPoP"])
        assertTrue(dialedUrls[2].first.contains("role=device&deviceId=${device.deviceId}"))
        assertNotNull(dialedUrls[2].second["DPoP"])
    }

    @Test
    fun pairingRejectsHostKeySubstitutionBeforeOp02(): Unit = runBlocking {
        val now = 1_800_000_000_000L
        var op02Seen = false
        val factory = SaqrWebSocketFactory { _, _ ->
            ScriptedSocket { wire, inbox ->
                if (wire[0] == SaqrWire.OP_HOST_BUNDLE) {
                    inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_HOST_BUNDLE, validBundleJson)))
                } else if (wire[0] == SaqrWire.OP_PAIRING) {
                    op02Seen = true
                }
            }
        }
        val coordinator = PairingCoordinator(
            wsFactory = factory,
            crypto = FakeCryptoProvider(rejectBundleCode = "PAIRING.HOST_BUNDLE_INVALID"),
            bridge = bridge,
            clockMs = { now },
        )
        val failed = assertIs<PairingProgress.Failed>(
            coordinator.pair(FakeDeviceIdentity(), qrUri(now, "ws://192.168.1.9:47321/saqr", null), "Pixel"),
        )
        assertEquals("PAIRING.HOST_BUNDLE_INVALID", failed.code)
        assertEquals(false, op02Seen)
    }

    @Test
    fun supervisorFallsBackFromLanToRelayResumesWithAfterSeqAndHoldsOffline(): Unit = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            val crypto = FakeCryptoProvider()
            val relayUrl = "wss://tamma-relay.tamma.workers.dev/v1/hosts/$relayHandle/connect"
            var lanSocket: ScriptedSocket? = null
            var relaySocket: ScriptedSocket? = null
            var lanDropOnce = false

            val factory = SaqrWebSocketFactory { url, _ ->
                if (url.startsWith("ws://192.168.")) {
                    if (lanDropOnce) throw WsConnectException("LAN still down")
                    ScriptedSocket { wire, inbox ->
                        when (wire[0]) {
                            SaqrWire.OP_SESSION_OPEN -> inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_SESSION_OPEN, "m2".toByteArray())))
                            SaqrWire.OP_COMMAND -> {
                                val replyJson = """{"commandId":"cmd-1","status":"committed","duplicate":false,"committedAt":100,"result":{"tasks":[],"pending_count":0}}"""
                                inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_COMMAND, replyJson.toByteArray())))
                            }
                        }
                    }.also { lanSocket = it }
                } else {
                    ScriptedSocket { wire, inbox ->
                        val unwrapped = assertIs<RelayEnvelopeResult.Ok>(SaqrWire.unwrapRelayEnvelope(bridge, wire))
                        if (unwrapped.header.holdable) {
                            inbox.trySend(
                                WsEvent.Text(
                                    """{"t":"hold.receipt","dedupeKey":"d1","commandId":"${unwrapped.header.commandId}","state":"held","duplicate":false,"forwarded":false,"arrivedAt":1,"expiresAt":999999,"deliveredAt":null,"expiredAt":null,"reason":null,"deliveryAttempts":0}""",
                                ),
                            )
                        } else if (unwrapped.body[0] == SaqrWire.OP_SESSION_OPEN) {
                            val reply = bridge.encodeEnvelope(
                                FrameHeader(relayHandle, unwrapped.header.deviceId, FrameType.Response, holdable = false),
                                SaqrWire.encodeOp(SaqrWire.OP_SESSION_OPEN, "m2".toByteArray()),
                            )
                            inbox.trySend(WsEvent.Binary(reply))
                        }
                    }.also { relaySocket = it }
                }
            }

            val supervisor = CompanionTransportSupervisor(
                scope = scope,
                wsFactory = factory,
                crypto = crypto,
                bridge = bridge,
                sleepMs = {},
                jitterProvider = { 0L },
            )
            val cfg = PairedHostConfig(
                hostId = hostId,
                bundle = SaqrWire.parseHostKeyBundle(validBundleJson)!!,
                routes = listOf(
                    RouteHint(RouteKind.Lan, "ws://192.168.1.9:47321/saqr"),
                    RouteHint(RouteKind.Relay, relayUrl),
                ),
                relayHostHandle = relayHandle,
            )

            supervisor.start(FakeDeviceIdentity(), cfg, cursor = SyncCursor("store-1", 42L))

            // Wait for LAN connect
            val lanState = withTimeout(5_000L) { supervisor.state.first { it is TransportState.Connected } } as TransportState.Connected
            assertEquals(RouteKind.Lan, lanState.route)
            assertEquals(SyncCursor("store-1", 42L), crypto.offeredCursors.first())

            // Execute serialized live command over LAN
            val rpc = assertIs<RpcCallResult.Ok>(supervisor.call("inbox.list", "{}", "cmd-1"))
            assertEquals("committed", rpc.status)

            // Update cursor, then drop LAN -> must fall back to Relay with new cursor and bumped generation!
            supervisor.updateCursor(SyncCursor("store-1", 48L))
            lanDropOnce = true
            lanSocket!!.close(1006, "network lost")

            val relayState = withTimeout(5_000L) {
                supervisor.state.first { it is TransportState.Connected && it.route == RouteKind.Relay }
            } as TransportState.Connected
            assertTrue(relayState.generation > lanState.generation)
            assertEquals(SyncCursor("store-1", 48L), crypto.offeredCursors.last())

            // Send offline holdable orc.prompt over Relay
            val held = assertIs<RpcCallResult.HeldByRelay>(
                supervisor.sendOfflineHoldable("orc.prompt", """{"thread_id":"t1","text":"hi"}""", "cmd-hold-1"),
            )
            assertEquals(999999L, held.expiresAtMs)

            // Revocation stops reconnects immediately
            relaySocket!!.close(SaqrWire.RELAY_CLOSE_REVOKED, "revoked")
            val revoked = withTimeout(5_000L) { supervisor.state.first { it is TransportState.Revoked } } as TransportState.Revoked
            assertEquals("DEVICE.REVOKED", revoked.code)
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun supervisorStopsOnTerminalRevocationDuringHandshake(): Unit = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            val done = CompletableDeferred<Unit>()
            val factory = SaqrWebSocketFactory { _, _ ->
                ScriptedSocket { wire, inbox ->
                    if (wire[0] == SaqrWire.OP_SESSION_OPEN) {
                        inbox.trySend(WsEvent.Binary(SaqrWire.encodeOp(SaqrWire.OP_ERROR, "DEVICE.REVOKED".toByteArray())))
                        done.complete(Unit)
                    }
                }
            }
            val supervisor = CompanionTransportSupervisor(scope, factory, FakeCryptoProvider(), bridge, sleepMs = {}, jitterProvider = { 0L })
            val cfg = PairedHostConfig(
                hostId = hostId,
                bundle = SaqrWire.parseHostKeyBundle(validBundleJson)!!,
                routes = listOf(RouteHint(RouteKind.Lan, "ws://192.168.1.9:47321/saqr")),
            )
            supervisor.start(FakeDeviceIdentity(), cfg)
            val state = withTimeout(5_000L) { supervisor.state.first { it is TransportState.Revoked } }
            assertIs<TransportState.Revoked>(state)
        } finally {
            scope.cancel()
        }
    }
}
