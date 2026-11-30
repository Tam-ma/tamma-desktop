package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import kotlinx.coroutines.CancellationException

/**
 * Workflows & turn diffs: stages, provider chain, PR/CI, a summary-first
 * paged hunk reader (≤ 256 KiB per page, well under the 1 MiB relay frame cap),
 * and a live-only, confirmed Stop.
 */

public enum class WorkflowState(public val label: String) {
    Running("running"),
    Suspended("suspended"),
    WaitingInput("waiting for input"),
    Escalated("escalated"),
    Done("done"),
    Error("error"),
}

public enum class StageStatus { Pending, Active, Done, Failed, Skipped }

public data class Stage(val id: String, val name: String, val status: StageStatus)

public enum class CheckStatus { Pending, Pass, Fail }

public data class CiCheck(val name: String, val status: CheckStatus)

public data class PullRequest(val number: Int, val checks: List<CiCheck>)

public data class WorkflowSummary(
    val id: String,
    val title: String,
    val state: WorkflowState,
    val phase: String,
    val progressPercent: Int?,
    val providerChain: List<String>,
    val failovers: Int,
    val stages: List<Stage>,
    val pr: PullRequest?,
    /** Monotonic run generation: Stop carries it so a stale stop cannot hit a newer run. */
    val runGeneration: Long,
)

public enum class PrBadge { Pending, Green, Failed }

public data class PrStatus(val label: String, val badge: PrBadge)

public object WorkflowFormat {
    public fun prStatus(w: WorkflowSummary): PrStatus? {
        val pr = w.pr ?: return null
        val failed = pr.checks.filter { it.status == CheckStatus.Fail }
        return when {
            failed.isNotEmpty() -> PrStatus("PR #${pr.number} failed: ${failed.joinToString(", ") { it.name }}", PrBadge.Failed)
            pr.checks.isEmpty() || pr.checks.any { it.status == CheckStatus.Pending } -> PrStatus("PR #${pr.number} · checks running", PrBadge.Pending)
            else -> PrStatus("PR #${pr.number} checks green", PrBadge.Green)
        }
    }

    public fun providerChain(w: WorkflowSummary): String =
        w.providerChain.joinToString(" → ") + if (w.failovers > 0) "  ⇄ ${w.failovers}" else ""

    /** Unknown progress is a first-class state, never "0%". */
    public fun progress(w: WorkflowSummary): String = w.progressPercent?.let { "$it%" } ?: "progress unknown"
}

// ---------------------------------------------------------------------------
// Turn diff reader
// ---------------------------------------------------------------------------

public data class DiffFileSummary(val fileId: String, val path: String, val additions: Int, val deletions: Int)

public data class TurnDiff(val workflowId: String, val turnId: String, val turnLabel: String, val files: List<DiffFileSummary>) {
    val totals: String get() = "+${files.sumOf { it.additions }} −${files.sumOf { it.deletions }}"
}

public enum class LineKind { Add, Del, Ctx }

public data class DiffLine(val kind: LineKind, val oldNo: Int?, val newNo: Int?, val text: String)

public data class DiffHunk(val header: String, val lines: List<DiffLine>)

public data class HunkPage(val hunks: List<DiffHunk>, val bytes: Int, val nextCursor: String?)

/** Fetches one bounded page of hunks for one file asynchronously. */
public fun interface HunkSource {
    public suspend fun fetch(workflowId: String, turnId: String, fileId: String, cursor: String?, maxBytes: Int): HunkPage
}

public data class DiffFileState(
    val expanded: Boolean = false,
    val loading: Boolean = false,
    val error: String? = null,
    val pages: List<HunkPage> = emptyList(),
) {
    val hunks: List<DiffHunk> get() = pages.flatMap { it.hunks }
    val hasMore: Boolean get() = pages.isNotEmpty() && pages.last().nextCursor != null
}

public class DiffPager(
    public val diff: TurnDiff,
    private val onStateChanged: () -> Unit = {},
    private val source: HunkSource,
) {
    public companion object {
        public const val MAX_HUNK_PAGE_BYTES: Int = 256 * 1024
    }

    private val lock = Any()
    private val state = linkedMapOf<String, DiffFileState>()

    /** Every page request issued (summary-first means none until a file is expanded). */
    public val requests: MutableList<Pair<String, String?>> = mutableListOf()

    public fun file(fileId: String): DiffFileState = synchronized(lock) { state[fileId] ?: DiffFileState() }

    public suspend fun toggle(fileId: String) {
        val shouldLoad = synchronized(lock) {
            val st = state[fileId] ?: DiffFileState()
            if (st.expanded) {
                state[fileId] = st.copy(expanded = false)
                false
            } else {
                state[fileId] = st.copy(expanded = true)
                st.pages.isEmpty()
            }
        }
        onStateChanged()
        if (shouldLoad) loadMore(fileId)
    }

    public suspend fun retry(fileId: String): Unit = loadMore(fileId)

    public suspend fun loadMore(fileId: String) {
        val cursor: String? = synchronized(lock) {
            val st = state[fileId] ?: DiffFileState()
            if (st.loading) return
            val last = st.pages.lastOrNull()
            if (last != null && last.nextCursor == null) return
            val nextCursor = last?.nextCursor
            requests += fileId to nextCursor
            state[fileId] = st.copy(loading = true, error = null)
            nextCursor
        }
        onStateChanged()
        try {
            val page = source.fetch(diff.workflowId, diff.turnId, fileId, cursor, MAX_HUNK_PAGE_BYTES)
            check(page.bytes <= MAX_HUNK_PAGE_BYTES) {
                "hunk page of ${page.bytes} bytes exceeds the $MAX_HUNK_PAGE_BYTES-byte bound"
            }
            synchronized(lock) {
                val cur = state[fileId] ?: DiffFileState()
                state[fileId] = cur.copy(loading = false, error = null, pages = cur.pages + page)
            }
        } catch (c: CancellationException) {
            synchronized(lock) {
                val cur = state[fileId] ?: DiffFileState()
                state[fileId] = cur.copy(loading = false)
            }
            onStateChanged()
            throw c
        } catch (e: Exception) {
            synchronized(lock) {
                val cur = state[fileId] ?: DiffFileState()
                state[fileId] = cur.copy(loading = false, error = e.message ?: "could not load hunks")
            }
        }
        onStateChanged()
    }
}

// ---------------------------------------------------------------------------
// Live-only Stop with confirmation
// ---------------------------------------------------------------------------

public sealed interface StopFlow {
    public data object Idle : StopFlow
    public data class Confirming(val title: String, val body: String) : StopFlow
    public data object Sending : StopFlow
    public data class Done(val receipt: CommandReceipt) : StopFlow

    /** Honest: never "stopped" without a host receipt. */
    public data class Unreachable(val reason: String) : StopFlow
}

public class WorkflowsViewModel(private val gateway: CommandGateway, workflows: List<WorkflowSummary>) {
    public var workflows: List<WorkflowSummary> = workflows
        private set
    public var stop: StopFlow = StopFlow.Idle
        private set

    public fun replace(next: List<WorkflowSummary>) {
        workflows = next
    }

    public fun requestStop(workflowId: String) {
        val w = workflows.firstOrNull { it.id == workflowId } ?: return
        stop = StopFlow.Confirming(
            title = "Stop ${w.title}?",
            body = "Worktree is kept; resume is supported. The workstation reports the result — nothing is assumed stopped until it does.",
        )
    }

    public fun cancelStop() {
        stop = StopFlow.Idle
    }

    public fun confirmStop(workflowId: String): StopFlow {
        check(stop is StopFlow.Confirming) { "Stop requires the confirmation step" }
        val w = workflows.firstOrNull { it.id == workflowId }
        if (w == null) {
            stop = StopFlow.Idle
            return stop
        }
        if (!gateway.isOnline()) {
            stop = StopFlow.Unreachable("workstation unreachable — stop was not sent")
            return stop
        }
        stop = StopFlow.Sending
        val cmd = OutgoingCommand(gateway.newCommandId(), CommandKind.WorkflowStop, mapOf("workflowId" to w.id), expectedRevision = w.runGeneration)
        stop = when (val outcome = gateway.send(cmd)) {
            is SendOutcome.Receipt -> StopFlow.Done(outcome.receipt)
            is SendOutcome.Held -> StopFlow.Unreachable("held by relay — stop is live-only and was not applied")
            is SendOutcome.Unreachable -> StopFlow.Unreachable("workstation unreachable — ${outcome.reason}")
        }
        return stop
    }
}
