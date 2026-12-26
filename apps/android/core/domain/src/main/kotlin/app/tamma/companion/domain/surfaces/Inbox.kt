package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.contract.Clock
import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.queue.QueueState

/**
 * Inbox: Lawh decision pages and Task View approvals as decision cards.
 *
 * - Responses carry the card revision (CAS); the card shows the daemon's
 *   receipt, never an optimistic "sent".
 * - A conflict renders "already decided by desktop at 14:02".
 * - Always-escalate floor actions need an explicit acknowledgement and are
 *   never bulk-actionable; Lawh votes need an explicit choice.
 * - Multi-decider cards show agreement progress ("2 of 3 deciders agreed").
 */

public enum class DecisionSource(public val label: String) { Lawh("Lawh decision"), TaskView("Task View approval") }

public data class VoteOption(val id: String, val label: String)

/** Multi-decider agreement: `required` approvals from distinct deciders. */
public data class Agreement(val required: Int, val agreedBy: List<String>) {
    init {
        require(required >= 1) { "an agreement needs at least one decider" }
    }

    val agreed: Int get() = agreedBy.distinct().size
    val complete: Boolean get() = agreed >= required
    val progressLabel: String get() = "$agreed of $required deciders agreed"
    val fraction: Float get() = (agreed.coerceAtMost(required)).toFloat() / required
}

public data class Resolution(val by: String, val atMs: Long)

public enum class ComputerOnlyApproval(public val label: String) {
    PackageInstall("Package install"),
    ChangedCommand("Changed command"),
}

public data class DecisionCard(
    val id: String,
    val source: DecisionSource,
    val title: String,
    val subject: String,
    val whyLine: String,
    val revision: Long,
    val createdAtMs: Long,
    val dialAtEscalation: Int,
    /** Non-null for Always-Escalate floor actions (e.g. "deploy", "secret.read"). */
    val alwaysEscalateClass: String? = null,
    /** Non-null when approval must happen in Tamma Desktop on the computer. */
    val computerOnlyKind: ComputerOnlyApproval? = null,
    val options: List<VoteOption> = emptyList(),
    val agreement: Agreement? = null,
    val resolution: Resolution? = null,
) {
    val isVote: Boolean get() = source == DecisionSource.Lawh && options.isNotEmpty()
    val pending: Boolean get() = resolution == null
}

public sealed interface DecisionResponse {
    public val wire: String

    public data object Approve : DecisionResponse {
        override val wire: String get() = "approve"
    }

    public data class Reject(val note: String?) : DecisionResponse {
        override val wire: String get() = "reject"
    }

    public data class Vote(val optionId: String) : DecisionResponse {
        override val wire: String get() = "vote"
    }
}

public enum class CardStatus { Pending, Submitting, Queued, Applied, ResolvedElsewhere, Failed, Resolved }

public data class CardLocal(val status: CardStatus, val notice: String?, val receiptId: String? = null)

public data class DecisionCardView(
    val card: DecisionCard,
    val status: CardStatus,
    val notice: String?,
    val noticeIsAlert: Boolean,
    val acknowledged: Boolean,
    val bulkSelectable: Boolean,
    /** Why approve/reject/vote is disabled, or `null` when actionable. */
    val blockReason: String?,
    val chips: List<String>,
)

public sealed interface RespondResult {
    public data class AckRequired(val actionClass: String) : RespondResult
    public data class ComputerOnly(val kind: ComputerOnlyApproval) : RespondResult
    public data object NotPending : RespondResult
    public data object InvalidOption : RespondResult
    public data class Queued(val commandId: String) : RespondResult
    public data class Receipt(val receipt: CommandReceipt) : RespondResult
    public data class Unreachable(val reason: String) : RespondResult
}

public data class BulkResult(val results: Map<String, RespondResult>, val skipped: Map<String, String>)

public class InboxViewModel(
    private val gateway: CommandGateway,
    cards: List<DecisionCard>,
    queue: OfflineQueue = OfflineQueue(),
    private val tzOffsetMinutes: Int = 0,
) {
    public var cards: List<DecisionCard> = cards
        private set
    public var queue: OfflineQueue = queue
        private set
    private val local = mutableMapOf<String, CardLocal>()
    private val acknowledgedIds = mutableSetOf<String>()

    public val acknowledged: Set<String> get() = acknowledgedIds.toSet()

    public fun replaceCards(next: List<DecisionCard>) {
        cards = next
    }

    public fun replaceQueue(next: OfflineQueue) {
        queue = next
    }

    public fun acknowledge(decisionId: String) {
        acknowledgedIds += decisionId
    }

    private fun conflictNotice(by: String, atMs: Long) = "already decided by $by at ${Clock.formatClock(atMs, tzOffsetMinutes)}"

    public fun view(): List<DecisionCardView> {
        val visible = cards.filter { it.pending || local.containsKey(it.id) || queuedFor(it.id) != null }
            .sortedWith(compareByDescending<DecisionCard> { it.alwaysEscalateClass != null }.thenBy { it.createdAtMs })
        return visible.map(::cardView)
    }

    public val pendingCount: Int get() = view().count { it.status == CardStatus.Pending }

    private fun queuedFor(decisionId: String): QueueItem? =
        queue.items.lastOrNull { it.kind == CommandKind.DecisionRespond && it.targetKey == "decision:$decisionId" }

    private fun cardView(d: DecisionCard): DecisionCardView {
        var status = local[d.id]?.status ?: CardStatus.Pending
        var notice = local[d.id]?.notice
        val queued = queuedFor(d.id)
        if (queued != null && (status == CardStatus.Pending || status == CardStatus.Queued)) {
            val failure = queued.failure
            when {
                queued.state == QueueState.Failed && failure != null -> {
                    val by = failure.conflictBy
                    val at = failure.conflictAtMs
                    status = if (by != null) CardStatus.ResolvedElsewhere else CardStatus.Failed
                    notice = if (by != null && at != null) conflictNotice(by, at) else "Failed: ${failure.reason}"
                }
                queued.state == QueueState.Acked -> {
                    status = CardStatus.Applied
                    notice = "Applied — receipt ${queued.receiptId.orEmpty()}".trim()
                }
                queued.state != QueueState.Superseded -> {
                    status = CardStatus.Queued
                    notice = queued.state.copy
                }
                else -> Unit
            }
        }
        val resolution = d.resolution
        if (resolution != null && status == CardStatus.Pending) {
            status = CardStatus.Resolved
            notice = conflictNotice(resolution.by, resolution.atMs)
        }
        val actionable = status == CardStatus.Pending
        val ackNeeded = d.alwaysEscalateClass != null && d.id !in acknowledgedIds
        val blockReason = when {
            !actionable -> when (status) {
                CardStatus.Submitting -> "waiting for the workstation's receipt"
                CardStatus.Queued -> "a response is already queued on this phone"
                else -> "this decision is no longer pending"
            }
            ackNeeded -> "acknowledge the ${d.alwaysEscalateClass} floor action first"
            else -> null
        }
        val chips = buildList {
            d.computerOnlyKind?.let { add(it.label) }
            d.agreement?.let { add(it.progressLabel) }
            add("rev ${d.revision}")
            add("dial ${d.dialAtEscalation}")
        }
        return DecisionCardView(
            card = d,
            status = status,
            notice = notice,
            noticeIsAlert = status == CardStatus.ResolvedElsewhere || status == CardStatus.Failed,
            acknowledged = !ackNeeded,
            bulkSelectable = d.alwaysEscalateClass == null && d.computerOnlyKind == null && !d.isVote && actionable,
            blockReason = blockReason,
            chips = chips,
        )
    }

    public fun respond(decisionId: String, response: DecisionResponse): RespondResult {
        val d = cards.firstOrNull { it.id == decisionId }
        if (d == null || !d.pending) return RespondResult.NotPending
        val status = local[d.id]?.status
        if (status != null && status != CardStatus.Pending) return RespondResult.NotPending
        val escalateClass = d.alwaysEscalateClass
        if (escalateClass != null && d.id !in acknowledgedIds) return RespondResult.AckRequired(escalateClass)
        val computerOnly = d.computerOnlyKind
        if (computerOnly != null && response is DecisionResponse.Approve) return RespondResult.ComputerOnly(computerOnly)
        if (response is DecisionResponse.Vote && d.options.none { it.id == response.optionId }) return RespondResult.InvalidOption
        if (response !is DecisionResponse.Vote && d.isVote) return RespondResult.InvalidOption

        val payload = buildMap {
            put("decisionId", d.id)
            put("action", response.wire)
            if (response is DecisionResponse.Vote) put("optionId", response.optionId)
            if (response is DecisionResponse.Reject) response.note?.let { put("note", it) }
            put("acknowledgedAlwaysEscalate", (escalateClass != null).toString())
        }
        val commandId = gateway.newCommandId()

        if (!gateway.isOnline()) {
            // Verdicts may wait on the phone (never at the relay) and are re-validated against the revision.
            queue = queue.enqueue(
                QueueItem(commandId, CommandKind.DecisionRespond, "decision:${d.id}", "${response.wire} ${d.title}", gateway.nowMs()),
            )
            local[d.id] = CardLocal(CardStatus.Queued, QueueState.QueuedLocal.copy)
            return RespondResult.Queued(commandId)
        }

        local[d.id] = CardLocal(CardStatus.Submitting, null)
        return when (val outcome = gateway.send(OutgoingCommand(commandId, CommandKind.DecisionRespond, payload, d.revision))) {
            is SendOutcome.Receipt -> {
                applyReceipt(d.id, outcome.receipt)
                RespondResult.Receipt(outcome.receipt)
            }
            is SendOutcome.Held -> unreachable(d.id, "held by relay")
            is SendOutcome.Unreachable -> unreachable(d.id, outcome.reason)
        }
    }

    private fun unreachable(id: String, reason: String): RespondResult {
        local[id] = CardLocal(CardStatus.Pending, "Not sent — workstation unreachable ($reason)")
        return RespondResult.Unreachable(reason)
    }

    public fun applyReceipt(decisionId: String, receipt: CommandReceipt) {
        local[decisionId] = when (receipt) {
            is CommandReceipt.Applied -> CardLocal(CardStatus.Applied, "Applied — receipt ${receipt.receiptId}", receipt.receiptId)
            is CommandReceipt.Accepted -> CardLocal(CardStatus.Submitting, QueueState.Delivered.copy, receipt.receiptId)
            is CommandReceipt.Conflict -> {
                val by = receipt.resolvedBy
                val at = receipt.resolvedAtMs
                CardLocal(
                    CardStatus.ResolvedElsewhere,
                    if (by != null && at != null) conflictNotice(by.wire, at) else receipt.reason,
                    receipt.receiptId,
                )
            }
            is CommandReceipt.Rejected -> CardLocal(CardStatus.Failed, "Failed: ${receipt.reason}", receipt.receiptId)
        }
    }

    /** Approve routine cards only; always-escalate and vote cards are skipped with a reason. */
    public fun bulkApprove(ids: List<String>): BulkResult {
        val results = linkedMapOf<String, RespondResult>()
        val skipped = linkedMapOf<String, String>()
        for (id in ids) {
            val d = cards.firstOrNull { it.id == id }
            when {
                d?.alwaysEscalateClass != null -> skipped[id] = "always-escalate — decide individually"
                d?.computerOnlyKind != null -> skipped[id] = "approve on the computer"
                d != null && d.isVote -> skipped[id] = "a Lawh vote needs an explicit choice"
                else -> results[id] = respond(id, DecisionResponse.Approve)
            }
        }
        return BulkResult(results, skipped)
    }
}
