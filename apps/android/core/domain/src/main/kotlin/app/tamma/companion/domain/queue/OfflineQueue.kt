package app.tamma.companion.domain.queue

import app.tamma.companion.domain.contract.CommandKind

/**
 * The six-state offline queue — the product contract shared with the desktop
 * audit view and `packages/saqr-protocol/src/queue.ts`:
 *
 *     queued-local → sending → delivered → acked | failed | superseded
 *
 * A relay hold never adds a state: a held frame stays `sending` with a hold
 * annotation, and a relay expiry lands `failed: expired — not delivered`.
 */
public enum class QueueState(public val wire: String, public val copy: String) {
    QueuedLocal("queued-local", "On your phone — will send when connected"),
    Sending("sending", "Sending…"),
    Delivered("delivered", "Delivered to workstation"),
    Acked("acked", "Applied"),
    Failed("failed", "Failed"),
    Superseded("superseded", "Not sent — a newer prompt replaced it"),
    ;

    public val terminal: Boolean get() = this == Acked || this == Failed || this == Superseded

    public companion object {
        /** Every legal edge (identical to `QUEUE_TRANSITIONS` in TypeScript). */
        public val TRANSITIONS: Map<QueueState, Set<QueueState>> = mapOf(
            QueuedLocal to setOf(Sending, Superseded, Failed),
            Sending to setOf(QueuedLocal, Delivered, Acked, Failed),
            Delivered to setOf(Acked, Failed),
            Acked to emptySet(),
            Failed to setOf(QueuedLocal),
            Superseded to emptySet(),
        )

        public fun canTransition(from: QueueState, to: QueueState): Boolean = to in TRANSITIONS.getValue(from)

        public fun fromWire(wire: String): QueueState? = entries.firstOrNull { it.wire == wire }
    }
}

public enum class QueueFailureCode(public val wire: String) {
    Conflict("conflict"),
    Rejected("rejected"),
    ExpiredNotDelivered("expired-not-delivered"),
    DeliveryUnconfirmed("delivery-unconfirmed"),
    Refused("refused"),
    TooLarge("too-large"),
}

/** A failure always carries the verbatim daemon/relay reason — never a generic "failed". */
public data class QueueFailure(
    val code: QueueFailureCode,
    val reason: String,
    val retryable: Boolean,
    val conflictBy: String? = null,
    val conflictAtMs: Long? = null,
)

public data class QueueItem(
    val commandId: String,
    val kind: CommandKind,
    val targetKey: String,
    val text: String,
    val createdAtMs: Long,
    val state: QueueState = QueueState.QueuedLocal,
    val failure: QueueFailure? = null,
    val receiptId: String? = null,
    val heldByRelay: Boolean = false,
)

public class IllegalQueueTransition(from: QueueState, to: QueueState) :
    IllegalStateException("illegal queue transition ${from.wire} → ${to.wire}")

/**
 * An immutable queue: every mutation returns a new [OfflineQueue], so a
 * snapshot captured before a fold/unfold is byte-for-byte the one restored.
 */
public data class OfflineQueue(val items: List<QueueItem> = emptyList()) {

    /** Items expire locally after 24 h without ever leaving the phone. */
    public companion object {
        public const val LOCAL_TTL_MS: Long = 24L * 60 * 60 * 1000
    }

    public fun get(commandId: String): QueueItem? = items.firstOrNull { it.commandId == commandId }

    /**
     * Enqueue honoring the command's supersede rule: a `LatestWins` kind
     * supersedes any older *unsent* item for the same target.
     */
    public fun enqueue(item: QueueItem): OfflineQueue {
        require(item.kind.spec.queueable) { "${item.kind.wire} is live-only and cannot be queued" }
        require(get(item.commandId) == null) { "duplicate command id" }
        val updated = if (item.kind.spec.supersede == Supersede.LatestWins) {
            items.map {
                if (it.targetKey == item.targetKey && it.kind == item.kind && it.state == QueueState.QueuedLocal) {
                    it.copy(state = QueueState.Superseded)
                } else {
                    it
                }
            }
        } else {
            items
        }
        return OfflineQueue(updated + item.copy(state = QueueState.QueuedLocal))
    }

    public fun transition(
        commandId: String,
        to: QueueState,
        failure: QueueFailure? = null,
        receiptId: String? = null,
        heldByRelay: Boolean? = null,
    ): OfflineQueue {
        val current = requireNotNull(get(commandId)) { "unknown command id" }
        if (!QueueState.canTransition(current.state, to)) throw IllegalQueueTransition(current.state, to)
        if (to == QueueState.Failed) requireNotNull(failure) { "a failure needs its verbatim reason" }
        if (current.state == QueueState.Failed && to == QueueState.QueuedLocal) {
            require(current.failure?.retryable == true) { "only a retryable failure may be retried" }
        }
        val next = current.copy(
            state = to,
            failure = if (to == QueueState.Failed) failure else null,
            receiptId = receiptId ?: current.receiptId,
            heldByRelay = when (to) {
                QueueState.Sending -> heldByRelay ?: current.heldByRelay
                else -> false
            },
        )
        return OfflineQueue(items.map { if (it.commandId == commandId) next else it })
    }

    /** A relay hold folds into `sending` as an annotation — never a new state. */
    public fun markHeld(commandId: String): OfflineQueue {
        val current = requireNotNull(get(commandId)) { "unknown command id" }
        check(current.state == QueueState.Sending) { "only an in-flight item can be held" }
        require(current.kind.spec.holdable) { "${current.kind.wire} may not be held by the relay" }
        return OfflineQueue(items.map { if (it.commandId == commandId) it.copy(heldByRelay = true) else it })
    }

    /** Expire queued-local items older than [LOCAL_TTL_MS] ("expired — not delivered"). */
    public fun expire(nowMs: Long): OfflineQueue = OfflineQueue(
        items.map {
            if (it.state == QueueState.QueuedLocal && nowMs - it.createdAtMs >= LOCAL_TTL_MS) {
                it.copy(
                    state = QueueState.Failed,
                    failure = QueueFailure(QueueFailureCode.ExpiredNotDelivered, "expired — not delivered", retryable = true),
                )
            } else {
                it
            }
        },
    )

    public val pending: List<QueueItem> get() = items.filter { !it.state.terminal }
}

/** How a newer queued item interacts with an older one for the same target. */
public enum class Supersede { LatestWins, Additive }
