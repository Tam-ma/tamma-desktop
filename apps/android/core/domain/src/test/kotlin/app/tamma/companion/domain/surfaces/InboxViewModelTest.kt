package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.FakeGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.contract.SurfaceKind
import app.tamma.companion.domain.queue.QueueState
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertTrue

class InboxViewModelTest {
    private val routine = DecisionCard("dec-routine", DecisionSource.TaskView, "Merge docs PR", "docs/README", "low-risk docs change", 3, 1_000, 85)
    private val routine2 = routine.copy(id = "dec-routine-2", title = "Bump lint")
    private val floor = DecisionCard("dec-deploy", DecisionSource.TaskView, "Deploy to prod", "api", "always-escalate floor", 7, 2_000, 95, alwaysEscalateClass = "deploy")
    private val vote = DecisionCard(
        "dec-vote", DecisionSource.Lawh, "Pick a cache", "infra", "architecture vote", 1, 500, 80,
        options = listOf(VoteOption("redis", "Redis"), VoteOption("sqlite", "SQLite")),
        agreement = Agreement(required = 3, agreedBy = listOf("amira", "omar")),
    )

    @Test
    fun `always-escalate floor sorts first and needs an explicit acknowledgement`() {
        val g = FakeGateway()
        val vm = InboxViewModel(g, listOf(routine, floor, vote))
        assertEquals("dec-deploy", vm.view().first().card.id)
        assertEquals(RespondResult.AckRequired("deploy"), vm.respond("dec-deploy", DecisionResponse.Approve))
        assertEquals("acknowledge the deploy floor action first", vm.view().first().blockReason)
        assertTrue(g.sent.isEmpty(), "nothing may be sent before acknowledgement")
        vm.acknowledge("dec-deploy")
        val r = vm.respond("dec-deploy", DecisionResponse.Approve)
        assertIs<RespondResult.Receipt>(r)
        assertEquals("true", g.sent.single().payload["acknowledgedAlwaysEscalate"])
        assertEquals(7L, g.sent.single().expectedRevision, "verdicts carry the CAS revision")
    }

    @Test
    fun `multi-decider agreement progress is shown`() {
        val vm = InboxViewModel(FakeGateway(), listOf(vote))
        val card = vm.view().single()
        assertTrue("2 of 3 deciders agreed" in card.chips)
        val agreement = requireNotNull(vote.agreement)
        assertEquals(2f / 3f, agreement.fraction)
        assertEquals(false, agreement.complete)
        assertEquals(1, Agreement(1, listOf("a", "a")).agreed, "the same decider counts once")
    }

    @Test
    fun `CAS conflict renders already decided by desktop at time`() {
        val g = FakeGateway(respond = {
            SendOutcome.Receipt(CommandReceipt.Conflict(it.commandId, "rc", 0, "revision moved", SurfaceKind.Desktop, 1_800_000_000_000 + (14 * 60 + 2) * 60_000L - 1_800_000_000_000 % 86_400_000))
        })
        val vm = InboxViewModel(g, listOf(routine))
        vm.respond("dec-routine", DecisionResponse.Approve)
        val card = vm.view().single()
        assertEquals(CardStatus.ResolvedElsewhere, card.status)
        assertEquals("already decided by desktop at 14:02", card.notice)
        assertTrue(card.noticeIsAlert)
    }

    @Test
    fun `accepted is not applied - no optimistic done`() {
        val g = FakeGateway(respond = { SendOutcome.Receipt(CommandReceipt.Accepted(it.commandId, "rc", 0)) })
        val vm = InboxViewModel(g, listOf(routine))
        vm.respond("dec-routine", DecisionResponse.Approve)
        assertEquals(CardStatus.Submitting, vm.view().single().status)
        assertEquals("Delivered to workstation", vm.view().single().notice)
    }

    @Test
    fun `bulk approve skips always-escalate and votes`() {
        val g = FakeGateway()
        val vm = InboxViewModel(g, listOf(routine, routine2, floor, vote))
        assertEquals(setOf("dec-routine", "dec-routine-2"), vm.view().filter { it.bulkSelectable }.map { it.card.id }.toSet())
        val r = vm.bulkApprove(listOf("dec-routine", "dec-deploy", "dec-vote", "dec-routine-2"))
        assertEquals(setOf("dec-routine", "dec-routine-2"), r.results.keys)
        assertEquals("always-escalate — decide individually", r.skipped["dec-deploy"])
        assertEquals("a Lawh vote needs an explicit choice", r.skipped["dec-vote"])
        assertEquals(2, g.sent.size)
    }

    @Test
    fun `votes need a valid option and approve is refused on a vote card`() {
        val vm = InboxViewModel(FakeGateway(), listOf(vote))
        assertEquals(RespondResult.InvalidOption, vm.respond("dec-vote", DecisionResponse.Vote("memcached")))
        assertEquals(RespondResult.InvalidOption, vm.respond("dec-vote", DecisionResponse.Approve))
        assertIs<RespondResult.Receipt>(vm.respond("dec-vote", DecisionResponse.Vote("sqlite")))
    }

    @Test
    fun `offline verdicts queue on the phone as queued-local`() {
        val g = FakeGateway(online = false)
        val vm = InboxViewModel(g, listOf(routine))
        val r = vm.respond("dec-routine", DecisionResponse.Reject("needs tests"))
        assertIs<RespondResult.Queued>(r)
        val item = vm.queue.items.single()
        assertEquals(CommandKind.DecisionRespond, item.kind)
        assertEquals(QueueState.QueuedLocal, item.state)
        assertEquals(CardStatus.Queued, vm.view().single().status)
        assertEquals(RespondResult.NotPending, vm.respond("dec-routine", DecisionResponse.Approve), "no double verdicts")
    }

    @Test
    fun `resolved elsewhere cards render honestly`() {
        val resolved = routine.copy(resolution = Resolution("cli", 0))
        val vm = InboxViewModel(FakeGateway(), listOf(resolved, routine2))
        assertEquals(listOf("dec-routine-2"), vm.view().map { it.card.id }, "resolved cards without local state leave the inbox")
        assertEquals(1, vm.pendingCount)
    }

    @Test
    fun `computer-only approvals block approve on phone and allow decline`() {
        val deps = DecisionCard(
            "dec-deps", DecisionSource.TaskView, "Install dependencies", "deps", "build scripts",
            1, 1_000, 85, computerOnlyKind = ComputerOnlyApproval.PackageInstall,
        )
        val cmd = DecisionCard(
            "dec-cmd", DecisionSource.TaskView, "Confirm changed command", "not_done", "changed script",
            2, 1_500, 85, computerOnlyKind = ComputerOnlyApproval.ChangedCommand,
        )
        val g = FakeGateway()
        val vm = InboxViewModel(g, listOf(deps, cmd))
        val views = vm.view()
        assertTrue("Package install" in views.first { it.card.id == "dec-deps" }.chips)
        assertTrue("Changed command" in views.first { it.card.id == "dec-cmd" }.chips)
        assertTrue(views.none { it.bulkSelectable })
        assertEquals(RespondResult.ComputerOnly(ComputerOnlyApproval.PackageInstall), vm.respond("dec-deps", DecisionResponse.Approve))
        assertEquals(RespondResult.ComputerOnly(ComputerOnlyApproval.ChangedCommand), vm.respond("dec-cmd", DecisionResponse.Approve))
        assertTrue(g.sent.isEmpty(), "approve must never be sent from phone for computer-only cards")
        val bulk = vm.bulkApprove(listOf("dec-deps", "dec-cmd"))
        assertEquals("approve on the computer", bulk.skipped["dec-deps"])
        assertEquals("approve on the computer", bulk.skipped["dec-cmd"])
        assertIs<RespondResult.Receipt>(vm.respond("dec-deps", DecisionResponse.Reject(null)))
        assertIs<RespondResult.Receipt>(vm.respond("dec-cmd", DecisionResponse.Reject(null)))
    }
}
