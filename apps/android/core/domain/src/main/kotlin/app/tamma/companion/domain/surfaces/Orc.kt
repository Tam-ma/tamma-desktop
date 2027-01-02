package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.queue.QueueFailure
import app.tamma.companion.domain.queue.QueueFailureCode
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.queue.QueueState

/**
 * Direct `orc` threads — the phone's primary conversation is with each
 * project's resident orchestrator (no raw PTY, MOBILE-REMOTE §6).
 */

public enum class SubThreadStatus { Silent, NeedsIntervention, Settled }

public data class SubThread(val id: String, val title: String, val status: SubThreadStatus, val summary: String, val question: String? = null)

public enum class Role { User, Orc, System }

public data class OrcMessage(val id: String, val role: Role, val text: String, val atMs: Long, val commandId: String? = null)

public data class OrcThread(
    val id: String,
    val projectId: String,
    val projectName: String,
    val messages: List<OrcMessage>,
    val subThreads: List<SubThread>,
    val activeTurnId: String?,
) {
    /** Latest user or orchestrator message for list previews; system notices never take the slot. */
    public fun latestPreviewMessage(): OrcMessage? = messages.lastOrNull { it.role != Role.System }
}

/** One action class on the dial: automated at or above `allowedFrom`; > 100 means always a human. */
public data class DialTick(val actionClass: String, val label: String, val allowedFrom: Int) {
    val alwaysEscalate: Boolean get() = allowedFrom > AutonomyDial.MAX
}

public data class AutonomyPolicy(val value: Int, val ticks: List<DialTick>)

/** Autonomy Dial bounds (0–100); the domain never lets a value outside escape. */
public object AutonomyDial {
    public const val MIN: Int = 0
    public const val MAX: Int = 100

    public fun effectLine(value: Int, policy: AutonomyPolicy): String {
        val escalating = policy.ticks.filter { it.allowedFrom > value }.map { it.label }
        val automated = policy.ticks.filter { it.allowedFrom <= value }.map { it.label }
        return buildList {
            add("autonomy $value")
            if (escalating.isNotEmpty()) add("${escalating.joinToString(", ")} escalate")
            if (automated.isNotEmpty()) add("${automated.joinToString(", ")} automated")
        }.joinToString(" — ")
    }
}

/** The dial as rendered: the daemon's value; a pending edit is shown *separately*. */
public data class DialView(
    val value: Int,
    val pendingValue: Int?,
    val ticks: List<DialTick>,
    val effectLine: String,
    val disabledReason: String?,
)

public sealed interface DialResult {
    public data object OutOfRange : DialResult
    public data object Busy : DialResult
    public data class Receipt(val receipt: CommandReceipt) : DialResult
    public data class Unreachable(val reason: String) : DialResult
}

public enum class ComposerMode { Queue, Steer }

public data class MessageView(val key: String, val role: Role, val text: String, val delivery: String?)

public class OrcThreadsViewModel(
    private val gateway: CommandGateway,
    threads: List<OrcThread>,
    policy: AutonomyPolicy,
    queue: OfflineQueue = OfflineQueue(),
) {
    init {
        requireOneResidentPerProject(threads)
        require(policy.value in AutonomyDial.MIN..AutonomyDial.MAX) { "dial out of range" }
    }

    public var threads: List<OrcThread> = threads
        private set
    public var policy: AutonomyPolicy = policy
        private set
    public var queue: OfflineQueue = queue
        private set
    public var pendingDial: Int? = null
        private set
    private val expanded = mutableSetOf<String>()

    public companion object {
        /** One resident `orc` thread per project — duplicates are a contract violation. */
        public fun requireOneResidentPerProject(threads: List<OrcThread>) {
            val dupes = threads.groupBy { it.projectId }.filterValues { it.size > 1 }.keys
            require(dupes.isEmpty()) { "more than one resident orc thread for project(s) $dupes" }
        }
    }

    public fun replaceThreads(next: List<OrcThread>) {
        requireOneResidentPerProject(next)
        threads = next
    }

    public fun replaceQueue(next: OfflineQueue) {
        queue = next
    }

    public fun threadFor(projectId: String): OrcThread? = threads.firstOrNull { it.projectId == projectId }

    public fun summaryLine(thread: OrcThread): String {
        if (thread.subThreads.isEmpty()) return "No sub-threads"
        val silent = thread.subThreads.count { it.status == SubThreadStatus.Silent }
        val needs = thread.subThreads.count { it.status == SubThreadStatus.NeedsIntervention }
        val base = "$silent silent sub-thread${if (silent == 1) "" else "s"}"
        return if (needs > 0) "$base · $needs need${if (needs == 1) "s" else ""} you" else base
    }

    public fun toggleSubThreads(threadId: String) {
        if (!expanded.add(threadId)) expanded.remove(threadId)
    }

    /** Collapsed: only steer cards that need a human (interventions are never hidden). */
    public fun visibleSubThreads(thread: OrcThread): List<SubThread> =
        if (thread.id in expanded) thread.subThreads else thread.subThreads.filter { it.status == SubThreadStatus.NeedsIntervention }

    /** Synced messages plus not-yet-applied phone prompts with honest delivery copy. */
    public fun messages(thread: OrcThread): List<MessageView> {
        val applied = thread.messages.mapNotNull { it.commandId }.toSet()
        val synced = thread.messages.map { MessageView(it.id, it.role, it.text, null) }
        val local = queue.items
            .filter { it.kind == CommandKind.OrcPrompt && it.targetKey == "thread:${thread.id}" && it.commandId !in applied && it.state != QueueState.Superseded }
            .map { q ->
                val f = q.failure
                MessageView(q.commandId, Role.User, q.text, if (q.state == QueueState.Failed && f != null) "Failed: ${f.reason}" else q.state.copy)
            }
        return synced + local
    }

    public fun steerUnavailableReason(thread: OrcThread): String? =
        if (thread.activeTurnId == null) "orc has no active turn to steer" else null

    /** Every prompt goes through the durable queue first so a dead route never loses it. */
    public fun sendPrompt(threadId: String, text: String, mode: ComposerMode, source: PromptSource): QueueItem {
        val trimmed = text.trim()
        require(trimmed.isNotEmpty()) { "empty prompt" }
        val thread = requireNotNull(threads.firstOrNull { it.id == threadId }) { "unknown thread" }
        if (mode == ComposerMode.Steer) require(steerUnavailableReason(thread) == null) { "nothing to steer" }
        val item = QueueItem(gateway.newCommandId(), CommandKind.OrcPrompt, "thread:$threadId", trimmed, gateway.nowMs())
        queue = queue.enqueue(item)
        drain(item, mapOf("threadId" to threadId, "text" to trimmed, "mode" to mode.name.lowercase(), "source" to source.wire))
        return requireNotNull(queue.get(item.commandId))
    }

    public fun intervene(threadId: String, subThreadId: String, text: String): QueueItem {
        val trimmed = text.trim()
        require(trimmed.isNotEmpty()) { "empty steer" }
        val item = QueueItem(gateway.newCommandId(), CommandKind.OrcSubThreadIntervene, "subthread:$subThreadId", trimmed, gateway.nowMs())
        queue = queue.enqueue(item)
        drain(item, mapOf("threadId" to threadId, "subThreadId" to subThreadId, "text" to trimmed))
        return requireNotNull(queue.get(item.commandId))
    }

    private fun drain(item: QueueItem, payload: Map<String, String>) {
        if (!gateway.isOnline()) return
        queue = queue.transition(item.commandId, QueueState.Sending)
        queue = when (val outcome = gateway.send(OutgoingCommand(item.commandId, item.kind, payload))) {
            is SendOutcome.Receipt -> when (val r = outcome.receipt) {
                is CommandReceipt.Applied -> queue.transition(item.commandId, QueueState.Acked, receiptId = r.receiptId)
                is CommandReceipt.Accepted -> queue.transition(item.commandId, QueueState.Delivered, receiptId = r.receiptId)
                is CommandReceipt.Conflict -> queue.transition(
                    item.commandId,
                    QueueState.Failed,
                    QueueFailure(QueueFailureCode.Conflict, r.reason, retryable = false, r.resolvedBy?.wire, r.resolvedAtMs),
                )
                is CommandReceipt.Rejected -> queue.transition(
                    item.commandId,
                    QueueState.Failed,
                    QueueFailure(QueueFailureCode.Rejected, r.reason, retryable = false),
                )
            }
            is SendOutcome.Held -> queue.markHeld(item.commandId)
            is SendOutcome.Unreachable -> queue.transition(item.commandId, QueueState.QueuedLocal)
        }
    }

    public fun dialView(): DialView {
        val reason = when {
            !gateway.isOnline() -> "policy edits need a live connection"
            pendingDial != null -> "waiting for the workstation to confirm the last edit"
            else -> null
        }
        return DialView(policy.value, pendingDial, policy.ticks, AutonomyDial.effectLine(policy.value, policy), reason)
    }

    /**
     * Live-only, audited policy edit. **No optimistic jump**: `policy.value` is
     * unchanged until the daemon pushes its new policy via [applyPolicy].
     */
    public fun setDial(value: Int): DialResult {
        if (value !in AutonomyDial.MIN..AutonomyDial.MAX) return DialResult.OutOfRange
        if (pendingDial != null) return DialResult.Busy
        if (!gateway.isOnline()) return DialResult.Unreachable("policy edits need a live connection")
        pendingDial = value
        return when (val outcome = gateway.send(OutgoingCommand(gateway.newCommandId(), CommandKind.PolicyDialSet, mapOf("value" to value.toString())))) {
            is SendOutcome.Receipt -> {
                if (outcome.receipt is CommandReceipt.Conflict || outcome.receipt is CommandReceipt.Rejected) pendingDial = null
                DialResult.Receipt(outcome.receipt)
            }
            is SendOutcome.Held -> {
                pendingDial = null
                DialResult.Unreachable("held by relay")
            }
            is SendOutcome.Unreachable -> {
                pendingDial = null
                DialResult.Unreachable(outcome.reason)
            }
        }
    }

    /** The daemon's authoritative policy (after `POLICY.CHANGED`) — the only thing that moves the dial. */
    public fun applyPolicy(next: AutonomyPolicy) {
        require(next.value in AutonomyDial.MIN..AutonomyDial.MAX) { "dial out of range" }
        policy = next
        pendingDial = null
    }
}

public enum class PromptSource(public val wire: String) { Keyboard("keyboard"), Voice("voice"), Share("share") }

/**
 * Push-to-talk voice prompt. Transcription is on-device by default; the
 * transcript is always *editable* and is never sent without an explicit
 * confirmation (no auto-send on release).
 */
public sealed interface VoicePromptState {
    public data object Idle : VoicePromptState
    public data object Recording : VoicePromptState
    public data object Transcribing : VoicePromptState
    public data class Review(val text: String, val onDevice: Boolean) : VoicePromptState
    public data class Unavailable(val reason: String) : VoicePromptState
}

public class VoicePrompt(private val onDeviceAvailable: Boolean, private val cloudOptIn: Boolean = false) {
    public var state: VoicePromptState =
        if (onDeviceAvailable || cloudOptIn) VoicePromptState.Idle else VoicePromptState.Unavailable("on-device speech is not available")
        private set

    /** On-device whenever available; cloud only when the user opted in and on-device is missing. */
    public val usesOnDevice: Boolean get() = onDeviceAvailable

    public fun press() {
        if (state == VoicePromptState.Idle || state is VoicePromptState.Review) state = VoicePromptState.Recording
    }

    public fun release() {
        if (state == VoicePromptState.Recording) state = VoicePromptState.Transcribing
    }

    public fun transcribed(text: String) {
        if (state == VoicePromptState.Transcribing) state = VoicePromptState.Review(text, usesOnDevice)
    }

    public fun edit(text: String) {
        val s = state
        if (s is VoicePromptState.Review) state = s.copy(text = text)
    }

    /** Explicit confirm: returns the reviewed text to send and resets; `null` if nothing to send. */
    public fun confirm(): String? {
        val s = state as? VoicePromptState.Review ?: return null
        state = VoicePromptState.Idle
        return s.text.trim().ifEmpty { null }
    }

    public fun cancel() {
        if (state !is VoicePromptState.Unavailable) state = VoicePromptState.Idle
    }
}
