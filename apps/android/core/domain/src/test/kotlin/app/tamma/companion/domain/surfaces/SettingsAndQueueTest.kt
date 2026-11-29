package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.FakeGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.queue.IllegalQueueTransition
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.queue.QueueFailure
import app.tamma.companion.domain.queue.QueueFailureCode
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.queue.QueueState
import app.tamma.companion.domain.saqr.KotlinSaqrReference
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertTrue

class SettingsTest {
    private val now = 1_800_000_000_000
    private val fp1 = "l9gRsXpCbp_NetH_gjpGeesiPcVozTCrMBOKdMLBUpg"
    private val fp2 = "Z73WNzQYdzyp635eSa6GXhPOCvabLwrh0Bqp3iMp5vU"
    private val qr = "tamma://pair?v=1&host=host_vector_0000000001&hfp=$fp1&nfp=$fp2&inv=Zt0ObhbMFg9mLVGgw8i1TNbeTwgPQUiX&exp=${now + 240_000}&r=lan:192.168.1.9:7443,ts:tamma-host,relay:wss://relay.invalid"

    @Test
    fun `route indicator covers all five routes`() {
        assertEquals(listOf("lan", "tailscale", "tunnel", "relay", "offline"), RouteKind.entries.map { it.wire })
        assertEquals("Connected via Tailscale · 41 ms", RouteIndicator(RouteKind.Tailscale, 41, 2).label)
        assertEquals("Offline — showing cached data", RouteIndicator(RouteKind.Offline, null, 2).label)
    }

    @Test
    fun `QR parsing matches the D7-1 contract`() {
        val ok = PairingQrParser.parse(qr, now)
        assertIs<QrParseResult.Ok>(ok)
        assertEquals(listOf(RouteKind.Lan, RouteKind.Tailscale, RouteKind.Relay), ok.qr.routeHints.map { it.kind })
        assertEquals(QrParseResult.Err(QrParseError.EXPIRED), PairingQrParser.parse(qr, now + 300_000))
        assertEquals(QrParseResult.Err(QrParseError.NOT_A_PAIRING_CODE), PairingQrParser.parse("https://evil.invalid", now))
        assertEquals(QrParseResult.Err(QrParseError.UNSUPPORTED_VERSION), PairingQrParser.parse(qr.replace("v=1", "v=2"), now))
        assertEquals(QrParseResult.Err(QrParseError.MALFORMED), PairingQrParser.parse("$qr&v=1", now), "duplicate keys are refused")
        assertEquals(QrParseResult.Err(QrParseError.MALFORMED), PairingQrParser.parse(qr.replace("exp=${now + 240_000}", "exp=${now + 3_600_000}"), now))
    }

    @Test
    fun `SAS pairing - vector transcript yields 2SGQ and tolerates Crockford typos`() {
        val flow = PairingFlow(KotlinSaqrReference())
        flow.scan(qr, now)
        flow.provisionalExchangeComplete("NkxN9sblvb4W9av4OjGgDslXY6Rt9Rg2Uc_FUK4FuC8", "tIIW-qvPYGYeV5TKxmrYw_qGiUqDnjjdt0z20U-wVCs", "VYY8SGy3RRBEHt5aVKvCiQ")
        val compare = flow.stage
        assertIs<PairingStage.CompareSas>(compare)
        assertEquals("2SGQ", compare.sas)
        flow.confirmSas("2sgq")
        assertEquals(PairingStage.AwaitingDesktopApproval, flow.stage)
        flow.desktopApproved()
        assertEquals(PairingStage.Paired, flow.stage)
    }

    @Test
    fun `three wrong SAS entries cancel pairing`() {
        val flow = PairingFlow(KotlinSaqrReference())
        flow.scan(qr, now)
        flow.provisionalExchangeComplete("NkxN9sblvb4W9av4OjGgDslXY6Rt9Rg2Uc_FUK4FuC8", "tIIW-qvPYGYeV5TKxmrYw_qGiUqDnjjdt0z20U-wVCs", "VYY8SGy3RRBEHt5aVKvCiQ")
        repeat(3) { flow.confirmSas("ZZZZ") }
        assertIs<PairingStage.Failed>(flow.stage)
    }

    @Test
    fun `typed-name revoke is exact and live-only`() {
        val g = FakeGateway()
        val vm = SettingsViewModel(g, PairingFlow(KotlinSaqrReference()), listOf(PairedDevice("d1", "Amira's Pixel Fold", false, 0), PairedDevice("d2", "This phone", true, 0)))
        assertEquals(RevokeResult.ConfirmationMismatch, vm.revoke("d1", "amira's pixel fold"))
        assertTrue(g.sent.isEmpty())
        val r = vm.revoke("d1", "  Amira's Pixel Fold ")
        assertIs<RevokeResult.Receipt>(r)
        assertEquals(CommandKind.DeviceRevoke, g.sent.single().kind)
        assertEquals(listOf("d2"), vm.devices.map { it.id })
        g.online = false
        assertIs<RevokeResult.Unreachable>(vm.revoke("d2", "This phone"))
    }

    @Test
    fun `quiet hours wrap midnight and escalations break through only when opted in`() {
        val q = QuietHours(22 * 60, 7 * 60)
        val midnightUtc = now - now % 86_400_000
        assertTrue(q.contains(midnightUtc + 23 * 3_600_000L, 0))
        assertTrue(q.contains(midnightUtc + 3 * 3_600_000L, 0))
        assertTrue(!q.contains(midnightUtc + 12 * 3_600_000L, 0))
        val prefs = NotificationPrefs(quietHours = q)
        val night = midnightUtc + 2 * 3_600_000L
        assertEquals(NotificationDelivery.Silent, NotificationPolicy.delivery(prefs, alwaysEscalate = true, night, 0))
        assertEquals(NotificationDelivery.Alert, NotificationPolicy.delivery(prefs.copy(timeSensitiveEscalations = true), alwaysEscalate = true, night, 0))
        assertEquals(NotificationDelivery.Silent, NotificationPolicy.delivery(prefs.copy(timeSensitiveEscalations = true), alwaysEscalate = false, night, 0))
    }

    @Test
    fun `speech defaults to on-device and privacy statement is versioned`() {
        assertEquals("On-device transcription only", VoicePrefs().engineLabel)
        assertEquals("1.0.0", RelayPrivacyStatement.VERSION)
        assertTrue(RelayPrivacyStatement.CANNOT_SEE.any { "wake code" in it })
    }
}

class OfflineQueueTest {
    private fun item(id: String, kind: CommandKind = CommandKind.OrcPrompt, target: String = "thread:t1", at: Long = 0) =
        QueueItem(id, kind, target, "text $id", at)

    @Test
    fun `six states with the exact TypeScript edges`() {
        assertEquals(listOf("queued-local", "sending", "delivered", "acked", "failed", "superseded"), QueueState.entries.map { it.wire })
        val legal = QueueState.TRANSITIONS.flatMap { (from, tos) -> tos.map { from.wire to it.wire } }.toSet()
        assertEquals(
            setOf(
                "queued-local" to "sending", "queued-local" to "superseded", "queued-local" to "failed",
                "sending" to "queued-local", "sending" to "delivered", "sending" to "acked", "sending" to "failed",
                "delivered" to "acked", "delivered" to "failed",
                "failed" to "queued-local",
            ),
            legal,
        )
        assertTrue(QueueState.Acked.terminal && QueueState.Failed.terminal && QueueState.Superseded.terminal)
    }

    @Test
    fun `full happy path and illegal edges`() {
        var q = OfflineQueue().enqueue(item("c1"))
        q = q.transition("c1", QueueState.Sending).transition("c1", QueueState.Delivered).transition("c1", QueueState.Acked, receiptId = "r1")
        assertEquals("r1", q.get("c1")?.receiptId)
        assertFailsWith<IllegalQueueTransition> { q.transition("c1", QueueState.Sending) }
    }

    @Test
    fun `latest-wins supersedes unsent items, additive keeps them`() {
        var q = OfflineQueue()
            .enqueue(item("i1", CommandKind.OrcSubThreadIntervene, "subthread:s1"))
            .enqueue(item("i2", CommandKind.OrcSubThreadIntervene, "subthread:s1"))
        assertEquals(QueueState.Superseded, q.get("i1")?.state)
        assertEquals("Not sent — a newer prompt replaced it", q.get("i1")?.state?.copy)
        q = q.enqueue(item("p1")).enqueue(item("p2"))
        assertEquals(QueueState.QueuedLocal, q.get("p1")?.state)
    }

    @Test
    fun `failures carry verbatim reasons and only retryable ones may retry`() {
        var q = OfflineQueue().enqueue(item("c1")).transition("c1", QueueState.Sending)
        assertFailsWith<IllegalArgumentException> { q.transition("c1", QueueState.Failed) }
        q = q.transition("c1", QueueState.Failed, QueueFailure(QueueFailureCode.Rejected, "policy floor: deploy", retryable = false))
        assertFailsWith<IllegalArgumentException> { q.transition("c1", QueueState.QueuedLocal) }
    }

    @Test
    fun `live-only kinds cannot be queued and local items expire after 24h`() {
        assertFailsWith<IllegalArgumentException> { OfflineQueue().enqueue(item("x", CommandKind.WorkflowStop, "wf")) }
        val q = OfflineQueue().enqueue(item("old", at = 0)).expire(OfflineQueue.LOCAL_TTL_MS)
        assertEquals(QueueState.Failed, q.get("old")?.state)
        assertEquals(QueueFailureCode.ExpiredNotDelivered, q.get("old")?.failure?.code)
        assertEquals(QueueState.QueuedLocal, q.transition("old", QueueState.QueuedLocal).get("old")?.state, "expired items may be retried")
    }

    @Test
    fun `relay holds annotate sending and only holdable kinds may be held`() {
        val q = OfflineQueue().enqueue(item("c1")).transition("c1", QueueState.Sending).markHeld("c1")
        assertTrue(q.get("c1")!!.heldByRelay)
        assertEquals(false, q.transition("c1", QueueState.Acked).get("c1")!!.heldByRelay)
        val verdict = OfflineQueue().enqueue(item("v1", CommandKind.DecisionRespond, "decision:d")).transition("v1", QueueState.Sending)
        assertFailsWith<IllegalArgumentException> { verdict.markHeld("v1") }
    }
}
