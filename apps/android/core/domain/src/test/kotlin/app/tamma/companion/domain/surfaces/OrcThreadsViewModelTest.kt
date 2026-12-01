package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.FakeGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.queue.QueueState
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class OrcThreadsViewModelTest {
    private val thread = OrcThread(
        id = "t1", projectId = "p1", projectName = "tamma",
        messages = listOf(OrcMessage("m1", Role.Orc, "Migration plan ready.", 0)),
        subThreads = listOf(
            SubThread("s1", "lint sweep", SubThreadStatus.Silent, "fixing 12 warnings"),
            SubThread("s2", "flaky test", SubThreadStatus.Silent, "retrying"),
            SubThread("s3", "schema change", SubThreadStatus.NeedsIntervention, "needs a call", "drop column?"),
        ),
        activeTurnId = "turn-9",
    )
    private val policy = AutonomyPolicy(
        85,
        listOf(DialTick("refactor", "refactors", 80), DialTick("deps", "dependency bumps", 90), DialTick("deploy", "deploys", 101)),
    )

    @Test
    fun `one resident orc thread per project`() {
        assertFailsWith<IllegalArgumentException> {
            OrcThreadsViewModel(FakeGateway(), listOf(thread, thread.copy(id = "t2")), policy)
        }
    }

    @Test
    fun `silent sub-threads collapse but interventions are never hidden`() {
        val vm = OrcThreadsViewModel(FakeGateway(), listOf(thread), policy)
        assertEquals("2 silent sub-threads · 1 needs you", vm.summaryLine(thread))
        assertEquals(listOf("s3"), vm.visibleSubThreads(thread).map { it.id })
        vm.toggleSubThreads("t1")
        assertEquals(3, vm.visibleSubThreads(thread).size)
    }

    @Test
    fun `dial ticks mark always-escalate and edits are never optimistic`() {
        val g = FakeGateway(respond = { SendOutcome.Receipt(CommandReceipt.Accepted(it.commandId, "rc", 0)) })
        val vm = OrcThreadsViewModel(g, listOf(thread), policy)
        assertTrue(policy.ticks.single { it.actionClass == "deploy" }.alwaysEscalate)
        assertEquals("autonomy 85 — dependency bumps, deploys escalate — refactors automated", vm.dialView().effectLine)

        assertIs<DialResult.Receipt>(vm.setDial(92))
        assertEquals(85, vm.dialView().value, "no optimistic jump: the daemon's value is shown")
        assertEquals(92, vm.dialView().pendingValue)
        assertEquals(DialResult.Busy, vm.setDial(95))
        assertEquals(CommandKind.PolicyDialSet, g.sent.single().kind)

        vm.applyPolicy(policy.copy(value = 92))
        assertEquals(92, vm.dialView().value)
        assertNull(vm.dialView().pendingValue)
    }

    @Test
    fun `dial is bounded 0-100 and live-only`() {
        val g = FakeGateway()
        val vm = OrcThreadsViewModel(g, listOf(thread), policy)
        assertEquals(DialResult.OutOfRange, vm.setDial(-1))
        assertEquals(DialResult.OutOfRange, vm.setDial(101))
        g.online = false
        assertIs<DialResult.Unreachable>(vm.setDial(90))
        assertEquals("policy edits need a live connection", vm.dialView().disabledReason)
        assertTrue(g.sent.isEmpty())
        g.online = true
        assertIs<DialResult.Receipt>(vm.setDial(0))
        assertEquals(0, vm.dialView().pendingValue)
    }

    @Test
    fun `prompts go through the durable queue and show honest delivery`() {
        val g = FakeGateway(online = false)
        val vm = OrcThreadsViewModel(g, listOf(thread), policy)
        val item = vm.sendPrompt("t1", "  ship it  ", ComposerMode.Queue, PromptSource.Keyboard)
        assertEquals(QueueState.QueuedLocal, item.state)
        assertEquals("ship it", item.text)
        assertEquals("On your phone — will send when connected", vm.messages(thread).last().delivery)

        g.online = true
        val sent = vm.sendPrompt("t1", "and open a PR", ComposerMode.Steer, PromptSource.Voice)
        assertEquals(QueueState.Acked, sent.state)
        assertEquals("voice", g.sent.single().payload["source"])
        assertEquals("steer", g.sent.single().payload["mode"])
    }

    @Test
    fun `a relay hold stays sending with a held annotation`() {
        val g = FakeGateway(respond = { SendOutcome.Held(expiresAtMs = 9) })
        val vm = OrcThreadsViewModel(g, listOf(thread), policy)
        val item = vm.sendPrompt("t1", "hello", ComposerMode.Queue, PromptSource.Keyboard)
        assertEquals(QueueState.Sending, item.state)
        assertTrue(item.heldByRelay)
    }

    @Test
    fun `steer needs an active turn`() {
        val idle = thread.copy(activeTurnId = null)
        val vm = OrcThreadsViewModel(FakeGateway(), listOf(idle), policy)
        assertEquals("orc has no active turn to steer", vm.steerUnavailableReason(idle))
        assertFailsWith<IllegalArgumentException> { vm.sendPrompt("t1", "x", ComposerMode.Steer, PromptSource.Keyboard) }
    }

    @Test
    fun `voice push-to-talk transcript is editable and never auto-sent`() {
        val v = VoicePrompt(onDeviceAvailable = true)
        assertTrue(v.usesOnDevice)
        v.press()
        assertEquals(VoicePromptState.Recording, v.state)
        v.release()
        assertEquals(VoicePromptState.Transcribing, v.state)
        v.transcribed("refactor the auth modul")
        assertEquals(VoicePromptState.Review("refactor the auth modul", onDevice = true), v.state)
        v.edit("refactor the auth module")
        assertEquals("refactor the auth module", v.confirm())
        assertEquals(VoicePromptState.Idle, v.state)
        assertNull(v.confirm(), "nothing is sent without a fresh review")

        val none = VoicePrompt(onDeviceAvailable = false)
        assertIs<VoicePromptState.Unavailable>(none.state)
    }
}
