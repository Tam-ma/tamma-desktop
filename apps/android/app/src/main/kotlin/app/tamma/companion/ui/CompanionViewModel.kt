package app.tamma.companion.ui

import android.app.Application
import android.os.Build
import android.speech.SpeechRecognizer
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.contract.DeepLink
import app.tamma.companion.domain.contract.DeepLinks
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.foldable.AdaptiveLayoutState
import app.tamma.companion.domain.foldable.CompanionSession
import app.tamma.companion.domain.foldable.ContinuityController
import app.tamma.companion.domain.foldable.DiffCursor
import app.tamma.companion.domain.foldable.PaneAssignment
import app.tamma.companion.domain.foldable.WindowPostureInput
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.surfaces.ComposerMode
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.DialResult
import app.tamma.companion.domain.surfaces.DiffPager
import app.tamma.companion.domain.surfaces.InboxViewModel
import app.tamma.companion.domain.surfaces.OrcThreadsViewModel
import app.tamma.companion.domain.surfaces.PairingFlow
import app.tamma.companion.domain.surfaces.PromptSource
import app.tamma.companion.domain.surfaces.RouteIndicator
import app.tamma.companion.domain.surfaces.SettingsViewModel
import app.tamma.companion.domain.surfaces.VoicePrompt
import app.tamma.companion.domain.surfaces.WorkflowsViewModel
import app.tamma.companion.input.ShortcutAction
import app.tamma.companion.platform.SaqrBridgeProvider

/**
 * Owns the companion session for the Activity's whole life. Because the
 * Activity handles fold/unfold as a configuration change (no recreation) and
 * this ViewModel holds the [ContinuityController], a posture change re-lays out
 * the UI without touching the session, the queue or the connection.
 */
class CompanionViewModel(app: Application) : AndroidViewModel(app) {
    private val gateway = DemoGateway()

    val continuity = ContinuityController(CompanionSession(projectId = "p-tamma", threadId = "t-tamma"))
    val inbox = InboxViewModel(gateway, DemoFixtures.decisions)
    val orc = OrcThreadsViewModel(gateway, DemoFixtures.threads, DemoFixtures.policy)
    val workflows = WorkflowsViewModel(gateway, DemoFixtures.workflows)
    val settings = SettingsViewModel(gateway, PairingFlow(SaqrBridgeProvider.select(app)), DemoFixtures.devices)
    val diffPager = DiffPager(DemoFixtures.turnDiff, DemoFixtures.hunks)
    val voice = VoicePrompt(onDeviceAvailable = onDeviceSpeech(app))

    /** Bumped after every domain mutation so Compose re-reads the (plain-Kotlin) view models. */
    var version by mutableIntStateOf(0)
        private set
    var layout by mutableStateOf<AdaptiveLayoutState?>(null)
        private set
    var paletteOpen by mutableStateOf(false)
    var dynamicColor by mutableStateOf(false)
    var composerMode by mutableStateOf(ComposerMode.Queue)

    val session: CompanionSession get() = continuity.session
    val panes: PaneAssignment? get() = continuity.panes()
    val route: RouteIndicator get() = RouteIndicator(gateway.route, if (gateway.route == RouteKind.Offline) null else 18, session.connectionGeneration)

    private fun bump() {
        // Mirror both surfaces' queues into the session so continuity snapshots carry them.
        continuity.update { it.copy(queue = OfflineQueue(orc.queue.items + inbox.queue.items)) }
        version++
    }

    fun onWindow(input: WindowPostureInput) {
        layout = continuity.onWindowChanged(input).layout
        version++
    }

    fun select(surface: CompanionSurface) {
        continuity.update { it.copy(surface = surface) }
        bump()
    }

    fun selectDecision(id: String?) {
        continuity.update { it.copy(surface = CompanionSurface.Inbox, selectedDecisionId = id) }
        bump()
    }

    fun selectThread(projectId: String, threadId: String?) {
        continuity.update { it.copy(surface = CompanionSurface.Orc, projectId = projectId, threadId = threadId) }
        bump()
    }

    fun openDiff(workflowId: String, turnId: String) {
        continuity.update { it.copy(surface = CompanionSurface.Workflows, diff = DiffCursor(workflowId, turnId, 0, 0)) }
        bump()
    }

    fun closeDetail() {
        continuity.update {
            when (it.surface) {
                CompanionSurface.Inbox -> it.copy(selectedDecisionId = null)
                CompanionSurface.Orc -> it.copy(threadId = null)
                CompanionSurface.Workflows -> it.copy(diff = null)
                else -> it
            }
        }
        bump()
    }

    fun onDiffScroll(fileIndex: Int, offsetPx: Int) {
        continuity.update { s -> s.copy(diff = s.diff?.copy(fileIndex = fileIndex, scrollOffsetPx = offsetPx)) }
    }

    fun setDraft(text: String) {
        continuity.update { it.copy(orcDraft = text) }
        version++
    }

    fun sendDraft(source: PromptSource = PromptSource.Keyboard) {
        val threadId = session.threadId ?: return
        val text = session.orcDraft
        if (text.isBlank()) return
        orc.sendPrompt(threadId, text, composerMode, source)
        continuity.update { it.copy(orcDraft = "") }
        bump()
    }

    fun respond(decisionId: String, response: DecisionResponse) {
        inbox.respond(decisionId, response)
        bump()
    }

    fun acknowledge(decisionId: String) {
        inbox.acknowledge(decisionId)
        bump()
    }

    fun bulkApprove() {
        inbox.bulkApprove(inbox.view().filter { it.bulkSelectable }.map { it.card.id })
        bump()
    }

    /** Live-only, never optimistic: the dial moves when the daemon's policy arrives. */
    fun setDial(value: Int) {
        val r = orc.setDial(value)
        if (r is DialResult.Receipt && r.receipt is CommandReceipt.Applied) {
            // Demo host: the daemon's POLICY.CHANGED projection follows the applied receipt.
            orc.applyPolicy(orc.policy.copy(value = value))
        }
        bump()
    }

    fun setOffline(offline: Boolean) {
        gateway.route = if (offline) RouteKind.Offline else RouteKind.Lan
        bump()
    }

    fun mutate(block: () -> Unit) {
        block()
        bump()
    }

    fun onShortcut(action: ShortcutAction) {
        when (action) {
            ShortcutAction.OpenPalette -> paletteOpen = true
            is ShortcutAction.GoTo -> {
                paletteOpen = false
                select(action.surface)
            }
        }
    }

    fun openDeepLink(url: String): Boolean {
        val link = DeepLinks.parse(url) ?: return false
        when (link) {
            is DeepLink.Inbox -> selectDecision(link.decisionId)
            is DeepLink.Orc -> continuity.update { it.copy(surface = CompanionSurface.Orc, threadId = link.threadId ?: it.threadId) }
            is DeepLink.Workflows -> {
                val wf = link.workflowId
                val turn = link.turnId
                if (wf != null && turn != null) openDiff(wf, turn) else select(CompanionSurface.Workflows)
            }
            DeepLink.Quotas -> select(CompanionSurface.Quotas)
            is DeepLink.Settings -> select(CompanionSurface.Settings)
        }
        bump()
        return true
    }

    private companion object {
        fun onDeviceSpeech(app: Application): Boolean =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && SpeechRecognizer.isOnDeviceRecognitionAvailable(app)
    }
}
