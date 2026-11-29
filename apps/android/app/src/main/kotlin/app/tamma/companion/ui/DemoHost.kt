package app.tamma.companion.ui

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.surfaces.Agreement
import app.tamma.companion.domain.surfaces.AutonomyPolicy
import app.tamma.companion.domain.surfaces.CheckStatus
import app.tamma.companion.domain.surfaces.CiCheck
import app.tamma.companion.domain.surfaces.CostProvenance
import app.tamma.companion.domain.surfaces.DecisionCard
import app.tamma.companion.domain.surfaces.DecisionSource
import app.tamma.companion.domain.surfaces.DialTick
import app.tamma.companion.domain.surfaces.DiffFileSummary
import app.tamma.companion.domain.surfaces.DiffHunk
import app.tamma.companion.domain.surfaces.DiffLine
import app.tamma.companion.domain.surfaces.HunkPage
import app.tamma.companion.domain.surfaces.HunkSource
import app.tamma.companion.domain.surfaces.LineKind
import app.tamma.companion.domain.surfaces.ModelUsage
import app.tamma.companion.domain.surfaces.OrcMessage
import app.tamma.companion.domain.surfaces.OrcThread
import app.tamma.companion.domain.surfaces.PairedDevice
import app.tamma.companion.domain.surfaces.ProviderAccount
import app.tamma.companion.domain.surfaces.PullRequest
import app.tamma.companion.domain.surfaces.QuotaTier
import app.tamma.companion.domain.surfaces.QuotaWindow
import app.tamma.companion.domain.surfaces.Role
import app.tamma.companion.domain.surfaces.SpendEntry
import app.tamma.companion.domain.surfaces.Stage
import app.tamma.companion.domain.surfaces.StageStatus
import app.tamma.companion.domain.surfaces.SubThread
import app.tamma.companion.domain.surfaces.SubThreadStatus
import app.tamma.companion.domain.surfaces.TurnDiff
import app.tamma.companion.domain.surfaces.VoteOption
import app.tamma.companion.domain.surfaces.WorkflowState
import app.tamma.companion.domain.surfaces.WorkflowSummary
import java.util.UUID

/**
 * In-process demo host used until the Saqr transport binding lands (the JNI
 * bridge to `crates/tamma-saqr-ffi`). It speaks the same [CommandGateway]
 * contract, so every surface exercises its real receipt/queue state machine.
 */
class DemoGateway(var route: RouteKind = RouteKind.Lan) : CommandGateway {
    override fun isOnline(): Boolean = route != RouteKind.Offline
    override fun newCommandId(): String = UUID.randomUUID().toString()
    override fun nowMs(): Long = System.currentTimeMillis()

    override fun send(command: OutgoingCommand): SendOutcome {
        if (!isOnline()) return SendOutcome.Unreachable("no route to the workstation")
        val now = nowMs()
        val receipt = when (command.kind) {
            // Prompts are delivered first, applied by orc later.
            CommandKind.OrcPrompt -> CommandReceipt.Accepted(command.commandId, "rcpt-${command.commandId.take(8)}", now)
            else -> CommandReceipt.Applied(command.commandId, "rcpt-${command.commandId.take(8)}", now)
        }
        return SendOutcome.Receipt(receipt)
    }
}

object DemoFixtures {
    private val now = System.currentTimeMillis()

    val decisions = listOf(
        DecisionCard("dec-deploy", DecisionSource.TaskView, "Deploy api to production", "tamma-api · v2.14.0", "Release workflow reached the deploy floor", 7, now - 9 * 60_000, 92, alwaysEscalateClass = "deploy"),
        DecisionCard(
            "dec-cache", DecisionSource.Lawh, "Choose the read-model cache", "Lawh · architecture", "Two deciders agreed, one more needed", 3, now - 42 * 60_000, 85,
            options = listOf(VoteOption("sqlite", "SQLite WAL"), VoteOption("redis", "Redis")),
            agreement = Agreement(3, listOf("amira", "omar")),
        ),
        DecisionCard("dec-docs", DecisionSource.TaskView, "Merge docs refresh", "docs/architecture", "Routine change above dial threshold", 2, now - 3 * 60_000, 85),
        DecisionCard("dec-lint", DecisionSource.TaskView, "Apply lint autofix", "apps/desktop", "Routine change above dial threshold", 1, now - 60_000, 85),
    )

    val threads = listOf(
        OrcThread(
            "t-tamma", "p-tamma", "tamma-desktop",
            listOf(
                OrcMessage("m1", Role.User, "Refactor the relay reconnect path and keep the API stable.", now - 30 * 60_000),
                OrcMessage("m2", Role.Orc, "Plan ready: 3 steps, 2 sub-threads. Starting with the backoff jitter.", now - 29 * 60_000),
                OrcMessage("m3", Role.Orc, "Step 1 done. Tests green. A schema question needs you.", now - 4 * 60_000),
            ),
            listOf(
                SubThread("s-lint", "lint sweep", SubThreadStatus.Silent, "fixed 12 of 14 warnings"),
                SubThread("s-flaky", "flaky relay test", SubThreadStatus.Silent, "retry budget raised, observing"),
                SubThread("s-schema", "held-frames schema", SubThreadStatus.NeedsIntervention, "a column rename would break old receipts", "Keep the old column for one release?"),
            ),
            activeTurnId = "turn-12",
        ),
        OrcThread("t-lawh", "p-lawh", "tamma-lawh", listOf(OrcMessage("m4", Role.Orc, "Viewer publish finished.", now - 2 * 3_600_000)), emptyList(), activeTurnId = null),
    )

    val policy = AutonomyPolicy(
        85,
        listOf(
            DialTick("refactor", "refactors", 80),
            DialTick("deps", "dependency bumps", 90),
            DialTick("migration", "migrations", 97),
            DialTick("deploy", "deploys", 101),
            DialTick("secret", "secret access", 101),
        ),
    )

    val workflows = listOf(
        WorkflowSummary(
            "wf-relay", "Relay reconnect refactor", WorkflowState.Running, "implement", 58,
            listOf("claude", "codex"), 1,
            listOf(Stage("plan", "plan", StageStatus.Done), Stage("impl", "implement", StageStatus.Active), Stage("review", "review", StageStatus.Pending)),
            PullRequest(212, listOf(CiCheck("build", CheckStatus.Pass), CiCheck("android", CheckStatus.Pending))),
            runGeneration = 3,
        ),
        WorkflowSummary("wf-docs", "Docs refresh", WorkflowState.Done, "merged", 100, listOf("claude"), 0, listOf(Stage("all", "all", StageStatus.Done)), PullRequest(208, listOf(CiCheck("docs", CheckStatus.Pass))), 1),
    )

    val turnDiff = TurnDiff(
        "wf-relay", "turn-12", "Turn 12",
        listOf(DiffFileSummary("f1", "crates/tamma-saqr/src/client.rs", 48, 12), DiffFileSummary("f2", "apps/relay/src/hold.ts", 9, 3)),
    )

    val hunks = HunkSource { _, _, fileId, cursor, _ ->
        val lines = listOf(
            DiffLine(LineKind.Ctx, 41, 41, "fn reconnect(&mut self) {"),
            DiffLine(LineKind.Del, 42, null, "    let delay = self.base * 2u32.pow(self.attempt);"),
            DiffLine(LineKind.Add, null, 42, "    let delay = jittered(self.base, self.attempt, &mut self.rng);"),
            DiffLine(LineKind.Ctx, 43, 43, "    self.schedule(delay);"),
        )
        HunkPage(listOf(DiffHunk("@@ $fileId -41,3 +41,3 @@", lines)), 640, if (cursor == null) "page-2" else null)
    }

    val accounts = listOf(
        ProviderAccount("a-work", "claude", "Work", listOf(QuotaWindow(QuotaTier.FiveHour, 72.0, now + 40 * 60_000), QuotaWindow(QuotaTier.SevenDay, 41.0, now + 3 * 86_400_000L), QuotaWindow(QuotaTier.Monthly, null, null)), recoveredAtMs = now - 6 * 60_000),
        ProviderAccount("a-personal", "claude", "Personal", listOf(QuotaWindow(QuotaTier.FiveHour, 96.0, now + 4 * 3_600_000L), QuotaWindow(QuotaTier.SevenDay, null, null), QuotaWindow(QuotaTier.Monthly, null, null))),
        ProviderAccount("a-codex", "codex", "Team", listOf(QuotaWindow(QuotaTier.FiveHour, 22.0, now + 2 * 3_600_000L), QuotaWindow(QuotaTier.SevenDay, 30.0, null), QuotaWindow(QuotaTier.Monthly, 12.0, null))),
    )

    val models = listOf(
        ModelUsage("claude-opus-5-5", 1_200_000, 310_000, 18_400_000),
        ModelUsage("claude-sonnet-5-5", 2_900_000, 640_000, 9_100_000),
        ModelUsage("codex", 800_000, 120_000, 2_300_000),
    )

    val spend = listOf(
        SpendEntry(21_000_000, CostProvenance.Actual),
        SpendEntry(6_200_000, CostProvenance.Estimated),
        SpendEntry(2_600_000, CostProvenance.Imputed),
    )

    val devices = listOf(
        PairedDevice("d-self", "This phone", true, now),
        PairedDevice("d-tab", "Studio tablet", false, now - 86_400_000L),
    )
}
