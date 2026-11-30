package app.tamma.companion.domain.transport

import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.saqr.FrameType
import app.tamma.companion.domain.saqr.SaqrBridge
import app.tamma.companion.domain.saqr.SaqrConstants
import app.tamma.companion.domain.saqr.SaqrRefusal
import app.tamma.companion.domain.surfaces.PairingQr
import app.tamma.companion.domain.surfaces.PairingQrParser
import app.tamma.companion.domain.surfaces.QrParseError
import app.tamma.companion.domain.surfaces.QrParseResult
import app.tamma.companion.domain.surfaces.RouteHint
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull

/** Incoming WebSocket event from the platform socket adapter (OkHttp or test fake). */
public sealed interface WsEvent {
    public data class Binary(val bytes: ByteArray) : WsEvent {
        override fun equals(other: Any?): Boolean = other is Binary && bytes.contentEquals(other.bytes)
        override fun hashCode(): Int = bytes.contentHashCode()
    }

    public data class Text(val text: String) : WsEvent
    public data class Closed(val code: Int, val reason: String) : WsEvent
    public data class Failure(val message: String, val httpCode: Int? = null, val errorCode: String? = null) : WsEvent
}

/** Minimal platform-agnostic WebSocket contract implemented by OkHttp on Android and fakes in JVM tests. */
public interface SaqrWebSocket {
    public suspend fun sendBinary(bytes: ByteArray): Boolean
    public suspend fun sendText(text: String): Boolean
    public suspend fun receive(): WsEvent
    public fun close(code: Int = 1000, reason: String = "normal")
}

public class WsConnectException(
    message: String,
    public val httpCode: Int? = null,
    public val errorCode: String? = null,
) : RuntimeException(message)

public fun interface SaqrWebSocketFactory {
    public suspend fun connect(url: String, headers: Map<String, String>): SaqrWebSocket
}

/** Durable paired host configuration (persisted encrypted in AndroidKeystoreVault). */
public data class PairedHostConfig(
    val hostId: String,
    val bundle: HostKeyBundleData,
    val routes: List<RouteHint>,
    val relayHostHandle: String? = null,
    val hostName: String? = null,
) {
    /** Decodes the 32-byte X25519 host static Noise public key from the verified bundle. */
    public fun hostNoisePublicBytes(): ByteArray = SaqrWire.decodeBase64Url(bundle.noiseKey)

    /** Resolves the relay routing host handle (from the relay URL or explicit handle). */
    public fun resolvedRelayHostHandle(relayUrl: String?): String =
        relayUrl?.let { SaqrWire.extractRelayHostHandle(it) }
            ?: relayHostHandle
            ?: hostId
}

/** Pairing progress emitted during live QR pairing. */
public sealed interface PairingProgress {
    public data object Idle : PairingProgress
    public data class Connecting(val route: RouteKind) : PairingProgress
    public data class ShowingSas(val hostId: String, val sas: String, val requestId: String?, val expiresAtMs: Long) : PairingProgress
    public data class AwaitingApproval(val hostId: String, val sas: String, val attempt: Int, val expiresAtMs: Long) : PairingProgress
    public data class Paired(val config: PairedHostConfig, val grant: SessionGrant, val route: RouteKind) : PairingProgress
    public data class Failed(val code: String?, val reason: String) : PairingProgress
}

/** Result of one serialized Op `0x04` live command call. */
public sealed interface RpcCallResult {
    public data class Ok(
        val commandId: String,
        val status: String,
        val duplicate: Boolean,
        val result: JsonElement,
        val committedAtMs: Long,
    ) : RpcCallResult

    public data class SaqrError(val code: String, val terminal: Boolean) : RpcCallResult
    public data class HeldByRelay(val expiresAtMs: Long) : RpcCallResult
    public data class TransportFailed(val reason: String) : RpcCallResult
}

/**
 * Performs the full `docs/spec/MOBILE-TRANSPORT.md` pairing flow:
 * 1. Parse QR (`tamma://pair?v=1...`) and validate expiry/pins.
 * 2. Connect over candidate routes (LAN first, Relay fallback with `role=pairing` + DPoP).
 * 3. Op `0x01`: fetch signed host key bundle.
 * 4. Construct `SaqrPairingSession` to verify pins & Ed25519 signature -> derive 4-char SAS.
 * 5. Op `0x02`: send Noise IK message 1 (`pair.request`), verify `pair.pending` response.
 * 6. Poll Op `0x03` (`SaqrNoiseSession.open`) with 1s..5s backoff until approved or expired.
 */
public class PairingCoordinator(
    private val wsFactory: SaqrWebSocketFactory,
    private val crypto: SaqrCryptoProvider,
    private val bridge: SaqrBridge,
    private val clockMs: () -> Long = System::currentTimeMillis,
    private val sleepMs: suspend (Long) -> Unit = { delay(it) },
    private val rpcTimeoutMs: Long = 15_000L,
) {
    private val json: Json = Json { ignoreUnknownKeys = true }

    public suspend fun pair(
        device: DeviceIdentityHandle,
        qrUri: String,
        deviceLabel: String,
        platform: String = "android",
        onProgress: (PairingProgress) -> Unit = {},
    ): PairingProgress {
        val now = clockMs()
        val qr: PairingQr = when (val parsed = PairingQrParser.parse(qrUri, now)) {
            is QrParseResult.Ok -> parsed.qr
            is QrParseResult.Err -> {
                val msg = when (parsed.error) {
                    QrParseError.NOT_A_PAIRING_CODE -> "Not a Tamma pairing code"
                    QrParseError.UNSUPPORTED_VERSION -> "This pairing code requires a newer app"
                    QrParseError.MALFORMED -> "Pairing code is malformed — generate a fresh QR on desktop"
                    QrParseError.EXPIRED -> "Pairing code expired — generate a fresh QR on desktop"
                }
                return PairingProgress.Failed(parsed.error.name, msg).also(onProgress)
            }
        }

        val candidates = RouteSelector(qr.routeHints).orderedCandidates()
        if (candidates.isEmpty()) {
            return PairingProgress.Failed("ROUTE.NONE", "QR code contains no reachable routes").also(onProgress)
        }

        val pairingHandle = SaqrWire.pairingHandle(qr.invitation)
        var bundle: HostKeyBundleData? = null
        var sas: String? = null
        var requestId: String? = null
        var activeRoute: RouteCandidate? = null
        var lastErrorCode: String? = null
        var lastErrorMessage = "Could not reach workstation on any route"

        // Phase 1: Op 0x01 (fetch bundle) -> verify pins -> SAS -> Op 0x02 (pair.request)
        for (candidate in candidates) {
            onProgress(PairingProgress.Connecting(candidate.kind))
            var ws: SaqrWebSocket? = null
            try {
                ws = connectForPairing(candidate, device, pairingHandle)
                val relayHandle = if (candidate.kind == RouteKind.Relay) {
                    SaqrWire.extractRelayHostHandle(candidate.address) ?: qr.hostId
                } else {
                    null
                }

                // Op 0x01: fetch signed host key bundle
                val bundleReply = sendSingleOp(
                    ws = ws,
                    op = SaqrWire.OP_HOST_BUNDLE,
                    payload = ByteArray(0),
                    relayHandle = relayHandle,
                    deviceIdForRelay = device.jkt,
                    frameType = FrameType.Pairing,
                )
                val bundleBytes = when (bundleReply) {
                    is OpReply.Ok -> {
                        if (bundleReply.op != SaqrWire.OP_HOST_BUNDLE) {
                            lastErrorMessage = "Unexpected op ${bundleReply.op} for host bundle"
                            continue
                        }
                        bundleReply.payload
                    }
                    is OpReply.Error -> {
                        lastErrorCode = bundleReply.code
                        lastErrorMessage = "Host refused bundle fetch: ${bundleReply.code}"
                        if (SaqrWire.isTerminalAuthError(bundleReply.code)) {
                            return PairingProgress.Failed(bundleReply.code, lastErrorMessage).also(onProgress)
                        }
                        continue
                    }
                    is OpReply.Malformed -> {
                        lastErrorMessage = bundleReply.reason
                        continue
                    }
                }

                val parsedBundle = SaqrWire.parseHostKeyBundle(bundleBytes)
                if (parsedBundle == null) {
                    lastErrorMessage = "Malformed host key bundle JSON"
                    continue
                }

                // Verify bundle pins against QR before sending Op 0x02 (host-key substitution fails loudly!)
                val pairingSession = try {
                    crypto.startPairing(device, qrUri, parsedBundle, deviceLabel, platform, clockMs())
                } catch (e: SaqrRefusal) {
                    return PairingProgress.Failed(e.code, "Host key verification failed (${e.code})").also(onProgress)
                }

                val derivedSas = pairingSession.sas()
                onProgress(PairingProgress.ShowingSas(qr.hostId, derivedSas, null, qr.expiresAtMs))

                // Op 0x02: send provisional pairing request (Noise IK msg 1)
                val reqBytes = try {
                    pairingSession.requestMessage(clockMs())
                } catch (e: SaqrRefusal) {
                    pairingSession.close()
                    return PairingProgress.Failed(e.code, "Could not construct pairing request (${e.code})").also(onProgress)
                }
                val pairReply = sendSingleOp(
                    ws = ws,
                    op = SaqrWire.OP_PAIRING,
                    payload = reqBytes,
                    relayHandle = relayHandle,
                    deviceIdForRelay = device.jkt,
                    frameType = FrameType.Pairing,
                )
                val responseJson = when (pairReply) {
                    is OpReply.Ok -> {
                        if (pairReply.op != SaqrWire.OP_PAIRING) {
                            pairingSession.close()
                            lastErrorMessage = "Unexpected op ${pairReply.op} for pairing reply"
                            continue
                        }
                        try {
                            pairingSession.readResponse(pairReply.payload)
                        } catch (e: SaqrRefusal) {
                            pairingSession.close()
                            return PairingProgress.Failed(e.code, "Pairing response authentication failed (${e.code})").also(onProgress)
                        }
                    }
                    is OpReply.Error -> {
                        pairingSession.close()
                        lastErrorCode = pairReply.code
                        lastErrorMessage = "Pairing request refused: ${pairReply.code}"
                        if (pairReply.code == "INVITATION.EXPIRED" || pairReply.code == "INVITATION.USED" || SaqrWire.isTerminalAuthError(pairReply.code)) {
                            return PairingProgress.Failed(pairReply.code, lastErrorMessage).also(onProgress)
                        }
                        continue
                    }
                    is OpReply.Malformed -> {
                        pairingSession.close()
                        lastErrorMessage = pairReply.reason
                        continue
                    }
                }
                pairingSession.close()

                val respObj = runCatching { json.parseToJsonElement(responseJson).jsonObject }.getOrNull()
                val respType = respObj?.get("t")?.jsonPrimitive?.content
                if (respType == "pair.rejected") {
                    return PairingProgress.Failed("PAIRING.REJECTED", "Pairing was rejected on the desktop").also(onProgress)
                }
                requestId = respObj?.get("requestId")?.jsonPrimitive?.content
                bundle = parsedBundle
                sas = derivedSas
                activeRoute = candidate
                onProgress(PairingProgress.ShowingSas(qr.hostId, derivedSas, requestId, qr.expiresAtMs))
                break
            } catch (c: CancellationException) {
                throw c
            } catch (e: WsConnectException) {
                lastErrorCode = e.errorCode
                lastErrorMessage = e.message ?: "Connection failed"
                if (e.errorCode != null && SaqrWire.isTerminalAuthError(e.errorCode)) {
                    return PairingProgress.Failed(e.errorCode, lastErrorMessage).also(onProgress)
                }
            } catch (e: Exception) {
                lastErrorMessage = e.message ?: "Transport error during pairing"
            } finally {
                ws?.close()
            }
        }

        val verifiedBundle = bundle
        val shownSas = sas
        val chosenRoute = activeRoute
        if (verifiedBundle == null || shownSas == null || chosenRoute == null) {
            return PairingProgress.Failed(lastErrorCode, lastErrorMessage).also(onProgress)
        }

        val relayUrl = qr.routeHints.firstOrNull { it.kind == RouteKind.Relay }?.address
        val hostConfig = PairedHostConfig(
            hostId = qr.hostId,
            bundle = verifiedBundle,
            routes = qr.routeHints,
            relayHostHandle = relayUrl?.let { SaqrWire.extractRelayHostHandle(it) },
        )

        // Phase 2: Poll Op 0x03 with fresh SaqrNoiseSession.open() backing off 1s..5s until approval or expiry.
        val hostNoisePub = hostConfig.hostNoisePublicBytes()
        var attempt = 0
        var backoffMs = 1_000L
        while (clockMs() < qr.expiresAtMs) {
            attempt++
            onProgress(PairingProgress.AwaitingApproval(qr.hostId, shownSas, attempt, qr.expiresAtMs))
            var ws: SaqrWebSocket? = null
            var session: NoiseSessionHandle? = null
            try {
                ws = connectAsDevice(chosenRoute, device)
                val relayHandle = if (chosenRoute.kind == RouteKind.Relay) {
                    hostConfig.resolvedRelayHostHandle(chosenRoute.address)
                } else {
                    null
                }
                session = crypto.openSession(device, qr.hostId, hostNoisePub, clockMs(), resume = null)
                val reply = sendSingleOp(
                    ws = ws,
                    op = SaqrWire.OP_SESSION_OPEN,
                    payload = session.handshakeMessage(),
                    relayHandle = relayHandle,
                    deviceIdForRelay = device.deviceId,
                    frameType = FrameType.Command,
                )
                when (reply) {
                    is OpReply.Ok -> {
                        if (reply.op == SaqrWire.OP_SESSION_OPEN) {
                            val grant = session.finish(reply.payload)
                            session.closeSession()
                            session.close()
                            ws.close()
                            return PairingProgress.Paired(hostConfig, grant, chosenRoute.kind).also(onProgress)
                        }
                    }
                    is OpReply.Error -> {
                        if (reply.code == "PAIRING.REJECTED") {
                            return PairingProgress.Failed(reply.code, "Pairing rejected on desktop").also(onProgress)
                        }
                        if (SaqrWire.isTerminalAuthError(reply.code)) {
                            return PairingProgress.Failed(reply.code, "Pairing refused (${reply.code})").also(onProgress)
                        }
                        if (!SaqrWire.isPendingApprovalError(reply.code)) {
                            lastErrorCode = reply.code
                            lastErrorMessage = "Session open refused: ${reply.code}"
                        }
                    }
                    is OpReply.Malformed -> {
                        lastErrorMessage = reply.reason
                    }
                }
            } catch (c: CancellationException) {
                throw c
            } catch (e: WsConnectException) {
                if (e.errorCode != null && SaqrWire.isTerminalAuthError(e.errorCode)) {
                    return PairingProgress.Failed(e.errorCode, e.message ?: e.errorCode).also(onProgress)
                }
                // Transient relay 403 DEVICE_UNKNOWN / 503 ALLOWLIST_STALE while host hasn't synced approval yet.
            } catch (e: SaqrRefusal) {
                if (SaqrWire.isTerminalAuthError(e.code)) {
                    return PairingProgress.Failed(e.code, "Authentication failed (${e.code})").also(onProgress)
                }
            } catch (_: Exception) {
                // Transient network blip during approval poll; retry until expiry.
            } finally {
                session?.closeSession()
                session?.close()
                ws?.close()
            }

            val remaining = qr.expiresAtMs - clockMs()
            if (remaining <= 0L) break
            sleepMs(backoffMs.coerceAtMost(remaining))
            backoffMs = (backoffMs + 1_000L).coerceAtMost(5_000L)
        }

        return PairingProgress.Failed("INVITATION.EXPIRED", "Pairing invitation expired before desktop approval").also(onProgress)
    }

    private suspend fun connectForPairing(
        candidate: RouteCandidate,
        device: DeviceIdentityHandle,
        pairingHandle: String,
    ): SaqrWebSocket {
        if (candidate.kind != RouteKind.Relay) {
            return wsFactory.connect(SaqrWire.toWebSocketUrl(candidate.address), emptyMap())
        }
        val url = SaqrWire.relayPairingUpgradeUrl(candidate.address, pairingHandle)
        val htu = SaqrWire.relayDpopHtu(candidate.address)
        val proof = device.buildDpopProof("GET", htu, clockMs(), UuidV7.generate(clockMs()))
        return wsFactory.connect(url, mapOf("DPoP" to proof))
    }

    private suspend fun connectAsDevice(
        candidate: RouteCandidate,
        device: DeviceIdentityHandle,
    ): SaqrWebSocket {
        if (candidate.kind != RouteKind.Relay) {
            return wsFactory.connect(SaqrWire.toWebSocketUrl(candidate.address), emptyMap())
        }
        val url = SaqrWire.relayDeviceUpgradeUrl(candidate.address, device.deviceId)
        val htu = SaqrWire.relayDpopHtu(candidate.address)
        val proof = device.buildDpopProof("GET", htu, clockMs(), UuidV7.generate(clockMs()))
        return wsFactory.connect(url, mapOf("DPoP" to proof))
    }

    private suspend fun sendSingleOp(
        ws: SaqrWebSocket,
        op: Byte,
        payload: ByteArray,
        relayHandle: String?,
        deviceIdForRelay: String,
        frameType: FrameType,
    ): OpReply {
        val opPacket = SaqrWire.encodeOp(op, payload)
        val wireOut = if (relayHandle != null) {
            SaqrWire.wrapRelayLive(bridge, relayHandle, deviceIdForRelay, frameType, opPacket)
        } else {
            opPacket
        }
        if (!ws.sendBinary(wireOut)) {
            throw WsConnectException("Failed to send binary op frame")
        }
        return withTimeout(rpcTimeoutMs) {
            while (true) {
                when (val ev = ws.receive()) {
                    is WsEvent.Binary -> {
                        val inner = if (relayHandle != null) {
                            when (val env = SaqrWire.unwrapRelayEnvelope(bridge, ev.bytes)) {
                                is RelayEnvelopeResult.Ok -> env.body
                                is RelayEnvelopeResult.Malformed -> return@withTimeout OpReply.Malformed(env.reason)
                            }
                        } else {
                            ev.bytes
                        }
                        return@withTimeout SaqrWire.decodeOp(inner)
                    }
                    is WsEvent.Text -> {
                        val ctrl = SaqrWire.parseRelayControl(ev.text)
                        if (ctrl is RelayControlMessage.Error) {
                            return@withTimeout OpReply.Error(ctrl.code)
                        }
                    }
                    is WsEvent.Closed -> {
                        if (ev.code == SaqrWire.RELAY_CLOSE_REVOKED) {
                            return@withTimeout OpReply.Error("DEVICE.REVOKED")
                        }
                        throw WsConnectException("WebSocket closed (${ev.code}): ${ev.reason}")
                    }
                    is WsEvent.Failure -> {
                        throw WsConnectException(ev.message, ev.httpCode, ev.errorCode)
                    }
                }
            }
            @Suppress("UNREACHABLE_CODE")
            OpReply.Malformed("unreachable")
        }
    }
}

/**
 * Serialized live transport session over one connected WebSocket (`LAN` / `Tailscale` / `Tunnel` / `Relay`).
 *
 * Enforces `docs/spec/MOBILE-TRANSPORT.md` invariants:
 * - Strictly one outstanding binary request at a time (guarded by [rpcMutex]).
 * - Transparently wraps/unwraps v1 relay envelopes on `RouteKind.Relay`.
 * - Handles relay control frames (`hello`, `hold.receipt`, `error`) and unsolicited sealed receipts.
 */
public class LiveSessionChannel(
    public val route: RouteCandidate,
    public val generation: Long,
    public val grant: SessionGrant,
    private val ws: SaqrWebSocket,
    private val session: NoiseSessionHandle,
    private val bridge: SaqrBridge,
    private val relayHostHandle: String?,
    private val deviceId: String,
    private val clockMs: () -> Long,
    private val rpcTimeoutMs: Long = 15_000L,
    private val onSealedReceipt: (String) -> Unit = {},
    private val onDisconnected: (Int?, String, String?) -> Unit = { _, _, _ -> },
) {
    private val json: Json = Json { ignoreUnknownKeys = true }
    private val rpcMutex = Mutex()
    private val binaryReplies = Channel<ByteArray>(capacity = Channel.UNLIMITED)
    private val controlErrors = Channel<RelayControlMessage.Error>(capacity = Channel.UNLIMITED)
    private val holdReceipts = Channel<RelayControlMessage.HoldReceipt>(capacity = Channel.UNLIMITED)
    private var readerJob: Job? = null

    @Volatile
    public var hostOnline: Boolean = route.kind != RouteKind.Relay
        private set

    @Volatile
    public var isClosed: Boolean = false
        private set

    public fun startReader(scope: CoroutineScope) {
        readerJob = scope.launch {
            try {
                while (isActive && !isClosed) {
                    when (val ev = ws.receive()) {
                        is WsEvent.Binary -> handleIncomingBinary(ev.bytes)
                        is WsEvent.Text -> handleIncomingText(ev.text)
                        is WsEvent.Closed -> {
                            isClosed = true
                            val errCode = if (ev.code == SaqrWire.RELAY_CLOSE_REVOKED) "DEVICE.REVOKED" else null
                            onDisconnected(ev.code, ev.reason, errCode)
                            break
                        }
                        is WsEvent.Failure -> {
                            isClosed = true
                            onDisconnected(ev.httpCode, ev.message, ev.errorCode)
                            break
                        }
                    }
                }
            } catch (_: CancellationException) {
                // Normal shutdown
            } catch (e: Exception) {
                if (!isClosed) {
                    isClosed = true
                    onDisconnected(null, e.message ?: "socket read failed", null)
                }
            } finally {
                binaryReplies.close()
                controlErrors.close()
                holdReceipts.close()
            }
        }
    }

    private fun handleIncomingBinary(bytes: ByteArray) {
        if (relayHostHandle == null) {
            binaryReplies.trySend(bytes)
            return
        }
        when (val env = SaqrWire.unwrapRelayEnvelope(bridge, bytes)) {
            is RelayEnvelopeResult.Ok -> {
                // Sealed receipts from host-to-phone start with "TR\x01" (nested sealed envelope)
                if (env.header.frameType == FrameType.Response && isNestedSealedEnvelope(env.body)) {
                    runCatching { session.openReceipt(env.body, clockMs()) }
                        .onSuccess(onSealedReceipt)
                    return
                }
                binaryReplies.trySend(env.body)
            }
            is RelayEnvelopeResult.Malformed -> Unit
        }
    }

    private fun isNestedSealedEnvelope(body: ByteArray): Boolean =
        body.size >= 5 && body[0] == 'T'.code.toByte() && body[1] == 'R'.code.toByte() && body[2] == 1.toByte()

    private fun handleIncomingText(text: String) {
        when (val ctrl = SaqrWire.parseRelayControl(text)) {
            is RelayControlMessage.Hello -> {
                hostOnline = ctrl.hostOnline
            }
            is RelayControlMessage.HoldReceipt -> {
                holdReceipts.trySend(ctrl)
            }
            is RelayControlMessage.Error -> {
                if (ctrl.code == "HOST_OFFLINE") {
                    hostOnline = false
                }
                controlErrors.trySend(ctrl)
                if (SaqrWire.isTerminalAuthError(ctrl.code)) {
                    close()
                    onDisconnected(null, ctrl.message, ctrl.code)
                }
            }
            else -> Unit
        }
    }

    /** Executes one serialized Op `0x04` live RPC command. */
    public suspend fun executeLive(method: String, paramsJson: String, commandId: String): RpcCallResult =
        rpcMutex.withLock {
            if (isClosed || !session.isOpen()) {
                return RpcCallResult.TransportFailed("session closed")
            }
            val now = clockMs()
            val records = try {
                session.command(method, paramsJson, commandId, now)
            } catch (e: SaqrRefusal) {
                return RpcCallResult.SaqrError(e.code, SaqrWire.isTerminalAuthError(e.code))
            }
            val opPacket = SaqrWire.encodeOp(SaqrWire.OP_COMMAND, records)
            val wireOut = if (relayHostHandle != null) {
                SaqrWire.wrapRelayLive(bridge, relayHostHandle, deviceId, FrameType.Command, opPacket)
            } else {
                opPacket
            }

            // Drain any stale control errors before sending.
            while (controlErrors.tryReceive().isSuccess) {
                // discard stale error
            }

            if (!ws.sendBinary(wireOut)) {
                return RpcCallResult.TransportFailed("failed to write command frame")
            }

            return try {
                withTimeout(rpcTimeoutMs) {
                    val replyOrError = awaitBinaryOrControlError()
                    when (replyOrError) {
                        is EitherReply.Binary -> {
                            when (val decoded = SaqrWire.decodeOp(replyOrError.bytes)) {
                                is OpReply.Ok -> {
                                    if (decoded.op != SaqrWire.OP_COMMAND) {
                                        return@withTimeout RpcCallResult.TransportFailed("unexpected reply op ${decoded.op}")
                                    }
                                    val plainJson = try {
                                        session.readReply(decoded.payload, clockMs())
                                    } catch (e: SaqrRefusal) {
                                        return@withTimeout RpcCallResult.SaqrError(e.code, SaqrWire.isTerminalAuthError(e.code))
                                    }
                                    parseLiveCommandReply(commandId, plainJson)
                                }
                                is OpReply.Error -> RpcCallResult.SaqrError(
                                    code = decoded.code,
                                    terminal = SaqrWire.isTerminalAuthError(decoded.code),
                                )
                                is OpReply.Malformed -> RpcCallResult.TransportFailed(decoded.reason)
                            }
                        }
                        is EitherReply.CtrlError -> {
                            RpcCallResult.SaqrError(
                                code = replyOrError.error.code,
                                terminal = SaqrWire.isTerminalAuthError(replyOrError.error.code),
                            )
                        }
                        EitherReply.Closed -> RpcCallResult.TransportFailed("connection closed while awaiting reply")
                    }
                }
            } catch (c: CancellationException) {
                throw c
            } catch (e: Exception) {
                RpcCallResult.TransportFailed(e.message ?: "command timed out")
            }
        }

    /**
     * Sends a holdable command (`orc.prompt` or `orc.steer`) as a sealed offline envelope over the relay.
     * Per `MOBILE-TRANSPORT.md`, wraps `seal_offline` in an outer holdable v1 relay envelope (`frameType=command`).
     */
    public suspend fun sendOfflineHoldable(
        method: String,
        paramsJson: String,
        commandId: String,
        ttlMs: Long = SaqrConstants.MAX_ENVELOPE_TTL_MS - 5L * 60_000L,
    ): RpcCallResult = rpcMutex.withLock {
        val handle = relayHostHandle ?: return RpcCallResult.TransportFailed("offline holding requires the relay route")
        if (isClosed || !session.isOpen()) return RpcCallResult.TransportFailed("session closed")
        val now = clockMs()
        val sealed = try {
            session.sealOffline(method, paramsJson, commandId, now, ttlMs)
        } catch (e: SaqrRefusal) {
            return RpcCallResult.SaqrError(e.code, SaqrWire.isTerminalAuthError(e.code))
        }
        val wrapped = SaqrWire.wrapRelayOffline(bridge, handle, deviceId, commandId, sealed)
        if (!ws.sendBinary(wrapped)) {
            return RpcCallResult.TransportFailed("failed to write holdable frame")
        }
        return try {
            withTimeout(rpcTimeoutMs) {
                val receipt = holdReceipts.receiveCatching().getOrNull()
                    ?: return@withTimeout RpcCallResult.TransportFailed("closed before hold receipt")
                when (receipt.state) {
                    "held", "delivered" -> RpcCallResult.HeldByRelay(receipt.expiresAtMs)
                    else -> RpcCallResult.SaqrError(receipt.reason ?: "RELAY.HOLD_REFUSED", terminal = false)
                }
            }
        } catch (c: CancellationException) {
            throw c
        } catch (e: Exception) {
            RpcCallResult.TransportFailed(e.message ?: "timed out awaiting hold receipt")
        }
    }

    private sealed interface EitherReply {
        data class Binary(val bytes: ByteArray) : EitherReply
        data class CtrlError(val error: RelayControlMessage.Error) : EitherReply
        data object Closed : EitherReply
    }

    private suspend fun awaitBinaryOrControlError(): EitherReply {
        val result = CompletableDeferred<EitherReply>()
        val scope = kotlinx.coroutines.coroutineScope {
            val j1 = launch {
                val b = binaryReplies.receiveCatching().getOrNull()
                result.complete(if (b != null) EitherReply.Binary(b) else EitherReply.Closed)
            }
            val j2 = launch {
                val err = controlErrors.receiveCatching().getOrNull()
                if (err != null) result.complete(EitherReply.CtrlError(err))
            }
            val out = result.await()
            j1.cancel()
            j2.cancel()
            out
        }
        return scope
    }

    private fun parseLiveCommandReply(fallbackCommandId: String, plainJson: String): RpcCallResult {
        val obj: JsonObject = try {
            json.parseToJsonElement(plainJson).jsonObject
        } catch (_: Exception) {
            return RpcCallResult.TransportFailed("malformed JSON reply")
        }
        val errorCode = obj["error"]?.let { runCatching { it.jsonObject["code"]?.jsonPrimitive?.content }.getOrNull() }
        if (errorCode != null) {
            return RpcCallResult.SaqrError(errorCode, SaqrWire.isTerminalAuthError(errorCode))
        }
        val status = obj["status"]?.jsonPrimitive?.content ?: "committed"
        val cid = obj["commandId"]?.jsonPrimitive?.content ?: fallbackCommandId
        val duplicate = obj["duplicate"]?.jsonPrimitive?.booleanOrNull ?: false
        val committedAt = obj["committedAt"]?.jsonPrimitive?.longOrNull ?: clockMs()
        val result = obj["result"] ?: JsonObject(emptyMap())
        return RpcCallResult.Ok(cid, status, duplicate, result, committedAt)
    }

    public fun close() {
        isClosed = true
        readerJob?.cancel()
        session.closeSession()
        session.close()
        ws.close()
    }
}

/**
 * Persistent companion transport supervisor:
 * - Connects across ranked routes (LAN -> Tailscale -> Tunnel -> Relay) with mDNS support.
 * - Opens Noise IK sessions with the stored `after_seq` cursor and bumps route generation.
 * - Falls back promptly on route loss, reconnects with exponential backoff, and stops on
 *   terminal auth errors (`DEVICE.REVOKED`, `HOST_REVOKED`, `PAIRING.HOST_BUNDLE_INVALID`, `DEVICE.REPAIR_REQUIRED`).
 * - Exposes serialized RPC execution (`call`) and offline holdable submission (`sendOffline`).
 */
public class CompanionTransportSupervisor(
    private val scope: CoroutineScope,
    private val wsFactory: SaqrWebSocketFactory,
    private val crypto: SaqrCryptoProvider,
    private val bridge: SaqrBridge,
    private val clockMs: () -> Long = System::currentTimeMillis,
    private val sleepMs: suspend (Long) -> Unit = { delay(it) },
    private val jitterProvider: (Long) -> Long = { bound -> if (bound <= 0L) 0L else (System.nanoTime().let { if (it < 0) -it else it } % bound) },
    private val rpcTimeoutMs: Long = 15_000L,
    private val onConnected: suspend (LiveSessionChannel, SyncCursor?) -> Unit = { _, _ -> },
    private val onSealedReceipt: (String) -> Unit = {},
) {
    private val _state = MutableStateFlow<TransportState>(TransportState.Unpaired)
    public val state: StateFlow<TransportState> = _state.asStateFlow()

    private val selector = RouteSelector(jitterProvider = jitterProvider)
    private var device: DeviceIdentityHandle? = null
    private var hostConfig: PairedHostConfig? = null
    private var syncCursor: SyncCursor? = null
    private var lastSyncedAtMs: Long? = null
    private var supervisorJob: Job? = null
    private val wakeSignal = Channel<Unit>(capacity = Channel.CONFLATED)

    @Volatile
    private var activeChannel: LiveSessionChannel? = null

    public val currentGeneration: Long get() = selector.generation

    public fun isOnline(): Boolean = activeChannel?.let { !it.isClosed } == true && _state.value.isConnected

    public fun currentCursor(): SyncCursor? = syncCursor

    public fun updateCursor(cursor: SyncCursor) {
        syncCursor = cursor
        lastSyncedAtMs = clockMs()
        val cur = _state.value
        if (cur is TransportState.Connected) {
            _state.value = cur.copy(lastSyncedAtMs = lastSyncedAtMs)
        }
    }

    public fun updateLatency(latencyMs: Int) {
        val cur = _state.value
        if (cur is TransportState.Connected) {
            _state.value = cur.copy(latencyMs = latencyMs)
        }
    }

    public fun onMdnsDiscovered(wsUrl: String) {
        selector.onMdnsDiscovered(wsUrl)
        if (!isOnline() && hostConfig != null) {
            wakeSignal.trySend(Unit)
        }
    }

    public fun onMdnsLost(wsUrl: String) {
        selector.onMdnsLost(wsUrl)
    }

    /** Starts supervising connectivity to [config] using [identity] and optional persisted [cursor]. */
    public fun start(identity: DeviceIdentityHandle, config: PairedHostConfig, cursor: SyncCursor? = null) {
        stop()
        device = identity
        hostConfig = config
        syncCursor = cursor
        selector.setConfiguredHints(config.routes)
        selector.resetForManualReconnect()
        supervisorJob = scope.launch { runLoop() }
    }

    /** Triggers an immediate reconnect attempt (resets backoff and re-probes LAN first). */
    public fun reconnectNow() {
        if (hostConfig == null || _state.value.isTerminalFailure) return
        selector.resetForManualReconnect()
        activeChannel?.close()
        activeChannel = null
        wakeSignal.trySend(Unit)
    }

    /** Stops the supervisor and closes any active session cleanly. */
    public fun stop() {
        supervisorJob?.cancel()
        supervisorJob = null
        activeChannel?.close()
        activeChannel = null
    }

    /** Unpairs and resets state to [TransportState.Unpaired]. */
    public fun unpair() {
        stop()
        hostConfig = null
        device = null
        syncCursor = null
        _state.value = TransportState.Unpaired
    }

    /** Executes a live RPC method on the active channel, verifying route generation fencing. */
    public suspend fun call(method: String, paramsJson: String = "{}", commandId: String = UuidV7.generate(clockMs())): RpcCallResult {
        val ch = activeChannel ?: return RpcCallResult.TransportFailed("not connected")
        val gen = ch.generation
        if (!selector.isCurrent(gen)) {
            return RpcCallResult.TransportFailed("stale route generation")
        }
        val result = ch.executeLive(method, paramsJson, commandId)
        if (result is RpcCallResult.SaqrError && result.terminal) {
            handleTerminalError(result.code, "Host refused command (${result.code})")
            ch.close()
        } else if (result is RpcCallResult.TransportFailed && ch.isClosed) {
            wakeSignal.trySend(Unit)
        }
        return result
    }

    /** Sends a holdable command (`orc.prompt` or `orc.steer`) as a sealed offline envelope over the relay. */
    public suspend fun sendOfflineHoldable(method: String, paramsJson: String, commandId: String): RpcCallResult {
        val ch = activeChannel ?: return RpcCallResult.TransportFailed("not connected")
        return ch.sendOfflineHoldable(method, paramsJson, commandId)
    }

    private suspend fun runLoop() {
        val dev = device ?: return
        val cfg = hostConfig ?: return
        val hostNoisePub = cfg.hostNoisePublicBytes()

        while (scope.isActive) {
            if (_state.value.isTerminalFailure) return

            val candidate = selector.nextCandidate()
            if (candidate == null) {
                val delayMs = selector.endFailedCycleAndComputeBackoff()
                _state.value = TransportState.Reconnecting(
                    lastRoute = selector.active?.kind,
                    reason = "All routes unreachable — retrying",
                    nextRetryMs = delayMs,
                    attempt = selector.reconnectAttempt,
                    generation = selector.generation,
                    lastSyncedAtMs = lastSyncedAtMs,
                )
                waitOrWake(delayMs)
                continue
            }

            _state.value = TransportState.Connecting(candidate.kind, selector.reconnectAttempt + 1, selector.generation)
            val attemptStart = clockMs()
            var ws: SaqrWebSocket? = null
            var session: NoiseSessionHandle? = null
            try {
                ws = dialDeviceSocket(candidate, dev)
                val relayHandle = if (candidate.kind == RouteKind.Relay) {
                    cfg.resolvedRelayHostHandle(candidate.address)
                } else {
                    null
                }
                val offeredCursor = syncCursor
                session = crypto.openSession(dev, cfg.hostId, hostNoisePub, clockMs(), offeredCursor)
                val handshakeReply = performSessionOpen(ws, session.handshakeMessage(), relayHandle, dev.deviceId)
                when (handshakeReply) {
                    is OpReply.Ok -> {
                        if (handshakeReply.op != SaqrWire.OP_SESSION_OPEN) {
                            throw WsConnectException("Unexpected op ${handshakeReply.op} during session open")
                        }
                        val grant = session.finish(handshakeReply.payload)
                        val rttMs = (clockMs() - attemptStart).coerceAtLeast(0L).toInt()
                        val gen = selector.markConnected(candidate)

                        val disconnectSignal = CompletableDeferred<Triple<Int?, String, String?>>()
                        val channel = LiveSessionChannel(
                            route = candidate,
                            generation = gen,
                            grant = grant,
                            ws = ws,
                            session = session,
                            bridge = bridge,
                            relayHostHandle = relayHandle,
                            deviceId = dev.deviceId,
                            clockMs = clockMs,
                            rpcTimeoutMs = rpcTimeoutMs,
                            onSealedReceipt = onSealedReceipt,
                            onDisconnected = { code, reason, errCode ->
                                disconnectSignal.complete(Triple(code, reason, errCode))
                            },
                        )
                        // Channel now owns ws and session
                        ws = null
                        session = null
                        activeChannel = channel
                        channel.startReader(scope)
                        _state.value = TransportState.Connected(
                            route = candidate.kind,
                            address = candidate.address,
                            latencyMs = rttMs,
                            generation = gen,
                            lastSyncedAtMs = lastSyncedAtMs,
                        )

                        // Notify consumer (drain offline queue, initial sync, start live events polling)
                        val onConnectedJob = scope.launch {
                            try {
                                onConnected(channel, offeredCursor)
                            } catch (_: CancellationException) {
                                // Channel closed mid-sync
                            } catch (_: Exception) {
                                // Handled via RPC failures
                            }
                        }

                        // Wait until this channel drops or is explicitly closed
                        val (_, reason, errCode) = disconnectSignal.await()
                        onConnectedJob.cancel()
                        if (activeChannel === channel) {
                            activeChannel = null
                        }
                        channel.close()

                        if (errCode != null && SaqrWire.isTerminalAuthError(errCode)) {
                            handleTerminalError(errCode, reason)
                            return
                        }
                        selector.markFailed(candidate)
                        // Immediately try next candidate in the same cycle (e.g. LAN -> Relay fallback)
                    }
                    is OpReply.Error -> {
                        if (SaqrWire.isTerminalAuthError(handshakeReply.code)) {
                            handleTerminalError(handshakeReply.code, "Host refused session (${handshakeReply.code})")
                            return
                        }
                        selector.markFailed(candidate)
                    }
                    is OpReply.Malformed -> {
                        selector.markFailed(candidate)
                    }
                }
            } catch (c: CancellationException) {
                throw c
            } catch (e: WsConnectException) {
                if (e.errorCode != null && SaqrWire.isTerminalAuthError(e.errorCode)) {
                    handleTerminalError(e.errorCode, e.message ?: e.errorCode)
                    return
                }
                selector.markFailed(candidate)
            } catch (e: SaqrRefusal) {
                if (SaqrWire.isTerminalAuthError(e.code)) {
                    handleTerminalError(e.code, "Authentication refused (${e.code})")
                    return
                }
                selector.markFailed(candidate)
            } catch (_: Exception) {
                selector.markFailed(candidate)
            } finally {
                session?.closeSession()
                session?.close()
                ws?.close()
            }
        }
    }

    private fun handleTerminalError(code: String, reason: String) {
        _state.value = when (code) {
            "DEVICE.REVOKED", "HOST_REVOKED" ->
                TransportState.Revoked(code, "This device was revoked on the workstation — re-pair to continue.")
            "DEVICE.REPAIR_REQUIRED" ->
                TransportState.RepairRequired(code, "Workstation keys changed — re-pair to continue.")
            else ->
                TransportState.KeyMismatch(code, reason)
        }
    }

    private suspend fun dialDeviceSocket(candidate: RouteCandidate, dev: DeviceIdentityHandle): SaqrWebSocket {
        if (candidate.kind != RouteKind.Relay) {
            return wsFactory.connect(SaqrWire.toWebSocketUrl(candidate.address), emptyMap())
        }
        val url = SaqrWire.relayDeviceUpgradeUrl(candidate.address, dev.deviceId)
        val htu = SaqrWire.relayDpopHtu(candidate.address)
        val proof = dev.buildDpopProof("GET", htu, clockMs(), UuidV7.generate(clockMs()))
        return wsFactory.connect(url, mapOf("DPoP" to proof))
    }

    private suspend fun performSessionOpen(
        ws: SaqrWebSocket,
        handshakeMsg: ByteArray,
        relayHandle: String?,
        deviceId: String,
    ): OpReply {
        val opPacket = SaqrWire.encodeOp(SaqrWire.OP_SESSION_OPEN, handshakeMsg)
        val wireOut = if (relayHandle != null) {
            SaqrWire.wrapRelayLive(bridge, relayHandle, deviceId, FrameType.Command, opPacket)
        } else {
            opPacket
        }
        if (!ws.sendBinary(wireOut)) {
            throw WsConnectException("Failed to send session.open")
        }
        return withTimeout(rpcTimeoutMs) {
            while (true) {
                when (val ev = ws.receive()) {
                    is WsEvent.Binary -> {
                        val inner = if (relayHandle != null) {
                            when (val env = SaqrWire.unwrapRelayEnvelope(bridge, ev.bytes)) {
                                is RelayEnvelopeResult.Ok -> env.body
                                is RelayEnvelopeResult.Malformed -> return@withTimeout OpReply.Malformed(env.reason)
                            }
                        } else {
                            ev.bytes
                        }
                        return@withTimeout SaqrWire.decodeOp(inner)
                    }
                    is WsEvent.Text -> {
                        val ctrl = SaqrWire.parseRelayControl(ev.text)
                        if (ctrl is RelayControlMessage.Error) {
                            return@withTimeout OpReply.Error(ctrl.code)
                        }
                    }
                    is WsEvent.Closed -> {
                        if (ev.code == SaqrWire.RELAY_CLOSE_REVOKED) {
                            return@withTimeout OpReply.Error("DEVICE.REVOKED")
                        }
                        throw WsConnectException("Closed during session open (${ev.code}): ${ev.reason}")
                    }
                    is WsEvent.Failure -> throw WsConnectException(ev.message, ev.httpCode, ev.errorCode)
                }
            }
            @Suppress("UNREACHABLE_CODE")
            OpReply.Malformed("unreachable")
        }
    }

    private suspend fun waitOrWake(delayMs: Long) {
        val done = CompletableDeferred<Unit>()
        kotlinx.coroutines.coroutineScope {
            val timer = launch {
                sleepMs(delayMs)
                done.complete(Unit)
            }
            val wake = launch {
                wakeSignal.receive()
                done.complete(Unit)
            }
            done.await()
            timer.cancel()
            wake.cancel()
        }
    }
}
