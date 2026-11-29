package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.FakeGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.SendOutcome
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class WorkflowsTest {
    private val wf = WorkflowSummary(
        "wf-1", "Auth refactor", WorkflowState.Running, "implement", null,
        listOf("claude", "codex"), failovers = 1,
        stages = listOf(Stage("s1", "plan", StageStatus.Done), Stage("s2", "implement", StageStatus.Active)),
        pr = PullRequest(42, listOf(CiCheck("build", CheckStatus.Pass), CiCheck("lint", CheckStatus.Fail))),
        runGeneration = 4,
    )

    @Test
    fun `provider chain, PR status and unknown progress`() {
        assertEquals("claude → codex  ⇄ 1", WorkflowFormat.providerChain(wf))
        assertEquals(PrStatus("PR #42 failed: lint", PrBadge.Failed), WorkflowFormat.prStatus(wf))
        assertEquals("progress unknown", WorkflowFormat.progress(wf))
        assertEquals(PrBadge.Green, WorkflowFormat.prStatus(wf.copy(pr = PullRequest(1, listOf(CiCheck("b", CheckStatus.Pass)))))?.badge)
        assertEquals(PrBadge.Pending, WorkflowFormat.prStatus(wf.copy(pr = PullRequest(1, emptyList())))?.badge)
    }

    @Test
    fun `diff reader is summary-first and pages hunks within 256 KiB`() {
        val diff = TurnDiff("wf-1", "turn-7", "Turn 7", listOf(DiffFileSummary("f1", "src/auth.kt", 30, 4), DiffFileSummary("f2", "README.md", 2, 0)))
        assertEquals("+32 −4", diff.totals)
        val pages = ArrayDeque(listOf(HunkPage(listOf(DiffHunk("@@ -1 +1 @@", emptyList())), 120_000, "c2"), HunkPage(emptyList(), 1_000, null)))
        val pager = DiffPager(diff) { _, _, _, _, max ->
            assertEquals(DiffPager.MAX_HUNK_PAGE_BYTES, max)
            pages.removeFirst()
        }
        assertTrue(pager.requests.isEmpty(), "nothing fetched until a file is expanded")
        pager.toggle("f1")
        assertEquals(listOf<Pair<String, String?>>("f1" to null), pager.requests)
        assertTrue(pager.file("f1").hasMore)
        pager.loadMore("f1")
        assertEquals("f1" to "c2", pager.requests.last())
        pager.loadMore("f1")
        assertEquals(2, pager.requests.size, "no fetch past the last page")
    }

    @Test
    fun `an oversize hunk page is refused honestly`() {
        val diff = TurnDiff("wf", "t", "T", listOf(DiffFileSummary("f", "big.bin", 1, 1)))
        val pager = DiffPager(diff) { _, _, _, _, _ -> HunkPage(emptyList(), DiffPager.MAX_HUNK_PAGE_BYTES + 1, null) }
        pager.toggle("f")
        assertEquals("hunk page of 262145 bytes exceeds the 262144-byte bound", pager.file("f").error)
    }

    @Test
    fun `stop is confirmed, live-only and carries the run generation`() {
        val g = FakeGateway()
        val vm = WorkflowsViewModel(g, listOf(wf))
        assertFailsWith<IllegalStateException> { vm.confirmStop("wf-1") }
        vm.requestStop("wf-1")
        assertTrue((vm.stop as StopFlow.Confirming).body.startsWith("Worktree is kept; resume is supported."))
        assertIs<StopFlow.Done>(vm.confirmStop("wf-1"))
        assertEquals(CommandKind.WorkflowStop, g.sent.single().kind)
        assertEquals(4L, g.sent.single().expectedRevision)

        g.online = false
        vm.requestStop("wf-1")
        assertEquals(StopFlow.Unreachable("workstation unreachable — stop was not sent"), vm.confirmStop("wf-1"))

        g.online = true
        g.respond = { SendOutcome.Held(0) }
        vm.requestStop("wf-1")
        assertIs<StopFlow.Unreachable>(vm.confirmStop("wf-1"), "a relay hold never counts as stopped")
    }
}

class QuotasTest {
    private val now = 1_800_000_000_000
    private val accounts = listOf(
        ProviderAccount("a1", "claude", "Work", listOf(QuotaWindow(QuotaTier.FiveHour, 80.0, now + 30 * 60_000), QuotaWindow(QuotaTier.SevenDay, 40.0, now + 3 * 86_400_000L), QuotaWindow(QuotaTier.Monthly, null, null)), recoveredAtMs = now - 5 * 60_000),
        ProviderAccount("a2", "claude", "Personal", listOf(QuotaWindow(QuotaTier.FiveHour, 100.0, now + 4 * 3_600_000L), QuotaWindow(QuotaTier.SevenDay, null, null), QuotaWindow(QuotaTier.Monthly, null, null))),
        ProviderAccount("b1", "codex", "Team", listOf(QuotaWindow(QuotaTier.FiveHour, 95.0, null))),
    )

    @Test
    fun `pooled 5h bar averages accounts and previews the refill`() {
        val bar = Quotas.pooledBar("claude", accounts, QuotaTier.FiveHour, now)
        assertEquals(90.0, bar.fillPercent)
        assertEquals(QuotaBarState.Approaching, bar.state)
        assertEquals(50.0, bar.refillPreviewPercent, "a1 resets within the hour → its 80% returns")
    }

    @Test
    fun `unknown is hatched, never 0 percent, and partial reporting is disclosed`() {
        val monthly = Quotas.pooledBar("claude", accounts, QuotaTier.Monthly, now)
        assertEquals(QuotaBarState.Unknown, monthly.state)
        assertNull(monthly.fillPercent)
        assertEquals("unknown", monthly.valueText)

        val weekly = Quotas.pooledBar("claude", accounts, QuotaTier.SevenDay, now)
        assertTrue(weekly.partial)
        assertEquals("40% used · 1 of 2 accounts reporting", weekly.valueText)
        assertNull(weekly.refillPreviewPercent)

        val codexMonthly = Quotas.pooledBar("codex", accounts, QuotaTier.Monthly, now)
        assertEquals(QuotaBarState.Unknown, codexMonthly.state, "a missing window is unknown, not empty")
    }

    @Test
    fun `bars cover every provider and tier`() {
        assertEquals(6, Quotas.bars(accounts, now).size)
    }

    @Test
    fun `recovered badge shows for 30 minutes after the event`() {
        assertEquals("PROVIDER.QUOTA.RECOVERED", Quotas.recoveredBadge(accounts[0], now))
        assertNull(Quotas.recoveredBadge(accounts[0], now + 31 * 60_000))
        assertNull(Quotas.recoveredBadge(accounts[1], now))
    }

    @Test
    fun `three-bucket spend and model breakdown`() {
        val s = Quotas.spend(listOf(SpendEntry(6_000_000, CostProvenance.Actual), SpendEntry(3_000_000, CostProvenance.Estimated), SpendEntry(1_000_000, CostProvenance.Imputed)))
        assertEquals(10_000_000, s.totalMicros)
        assertEquals(0.6, s.share(CostProvenance.Actual))
        assertEquals(0.1, s.share(CostProvenance.Imputed))
        assertEquals("$10.00", Quotas.formatMicros(s.totalMicros))
        assertEquals(0.0, Quotas.spend(emptyList()).share(CostProvenance.Actual))

        val models = listOf(ModelUsage("haiku", 10, 5, 1_000_000), ModelUsage("opus", 100, 50, 3_000_000))
        assertEquals(listOf("opus", "haiku"), Quotas.modelBreakdown(models).map { it.model })
        assertEquals(0.75, Quotas.modelBreakdown(models).first().share)
        assertEquals(UsageKpis(12, 110, 55, 4_000_000), Quotas.kpis(models, 12))
    }
}
