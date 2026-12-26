package app.tamma.companion.ui

import android.app.Application
import android.os.Build
import android.speech.SpeechRecognizer
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.contract.DeepLink
import app.tamma.companion.domain.contract.DeepLinks
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.foldable.AdaptiveLayoutState
import app.tamma.companion.domain.foldable.CompanionSession
import app.tamma.companion.domain.foldable.ContinuityController
import app.tamma.companion.domain.foldable.DiffCursor
import app.tamma.companion.domain.foldable.PaneAssignment
import app.tamma.companion.domain.foldable.WindowPostureInput
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.queue.QueueFailure
import app.tamma.companion.domain.queue.QueueFailureCode
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.queue.QueueState
import app.tamma.companion.domain.saqr.UniFFISaqrBridge
import app.tamma.companion.domain.surfaces.AutonomyDial
import app.tamma.companion.domain.surfaces.AutonomyPolicy
import app.tamma.companion.domain.surfaces.ComposerMode
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.DiffPager
import app.tamma.companion.domain.surfaces.InboxViewModel
import app.tamma.companion.domain.surfaces.OrcThreadsViewModel
import app.tamma.companion.domain.surfaces.PairingFlow
import app.tamma.companion.domain.surfaces.PromptSource
import app.tamma.companion.domain.surfaces.RouteIndicator
import app.tamma.companion.domain.surfaces.SettingsViewModel
import app.tamma.companion.domain.surfaces.VoicePrompt
import app.tamma.companion.domain.surfaces.WorkflowsViewModel
import app.tamma.companion.domain.transport.CompanionTransportSupervisor
import app.tamma.companion.domain.transport.DaemonProjections
import app.tamma.companion.domain.transport.DeviceIdentityHandle
import app.tamma.companion.domain.transport.LiveSessionChannel
import app.tamma.companion.domain.transport.PairingCoordinator
import app.tamma.companion.domain.transport.PairingProgress
import app.tamma.companion.domain.transport.QuotaProjection
import app.tamma.companion.domain.transport.RpcCallResult
import app.tamma.companion.domain.transport.SyncCursor
import app.tamma.companion.domain.transport.TransportState
import app.tamma.companion.domain.transport.UniFFISaqrCryptoProvider
import app.tamma.companion.R
import app.tamma.companion.input.ShortcutAction
import app.tamma.companion.notify.LiveUpdateNotifier
import app.tamma.companion.platform.CompanionStorage
import app.tamma.companion.platform.LanMdnsDiscovery
import app.tamma.companion.platform.OkHttpSaqrWebSocketFactory
import app.tamma.companion.platform.SaqrBridgeProvider
import app.tamma.companion.widget.UsageGlanceWidget
import app.tamma.companion.widget.UsageWidgetSnapshotStore
import androidx.glance.appwidget.updateAll
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.util.concurrent.ConcurrentHashMap

/**
 * Owns the companion session, live Saqr transport, and all five surface models
 * for the Activity's whole life. Because the Activity handles fold/unfold as a
 * configuration change (no recreation) and this ViewModel holds the
 * [ContinuityController], a posture change re-lays out the UI without touching
 * the session, the offline queue, or the active transport connection.
 */
class CompanionViewModel(app: Application) : AndroidViewModel(app) {
    private val bridge = SaqrBridgeProvider.select(app)
    private val storage = CompanionStorage(app)
    private val wsFactory = OkHttpSaqrWebSocketFactory()
    private val crypto = UniFFISaqrCryptoProvider
    private val json = Json { ignoreUnknownKeys = true }

    private var deviceIdentity: DeviceIdentityHandle? = null
    private var pairingJob: Job? = null
    private var eventsPollJob: Job? = null

    /** Retains outgoing payloads for items waiting in [OfflineQueue] so reconnect replays them with the same commandId. */
    private val queuedCommands = ConcurrentHashMap<String, OutgoingCommand>()

    private val supervisor = CompanionTransportSupervisor(
        scope = viewModelScope,
        wsFactory = wsFactory,
        crypto = crypto,
        bridge = bridge,
        onConnected = ::onSessionConnected,
        onSealedReceipt = ::onSealedReceipt,
    )
    private val gateway = LiveCommandGateway(supervisor)
    private val mdns = LanMdnsDiscovery(
        context = app,
        onDiscovered = supervisor::onMdnsDiscovered,
        onLost = supervisor::onMdnsLost,
    )

    val continuity = ContinuityController(CompanionSession())
    val inbox = InboxViewModel(gateway, emptyList())
    val orc = OrcThreadsViewModel(gateway, emptyList(), AutonomyPolicy(AutonomyDial.MIN, emptyList()))
    val workflows = WorkflowsViewModel(gateway, emptyList())
    val settings = SettingsViewModel(gateway, PairingFlow(bridge), emptyList())
    val voice = VoicePrompt(onDeviceAvailable = onDeviceSpeech(app))

    var diffPager by mutableStateOf<DiffPager?>(null)
        private set
    var diffLoading by mutableStateOf(false)
        private set
    var diffError by mutableStateOf<String?>(null)
        private set
    var quotaProjection by mutableStateOf(QuotaProjection(emptyList(), emptyList(), emptyList(), 0L))
        private set
    var transportState by mutableStateOf<TransportState>(TransportState.Unpaired)
        private set
    var pairingProgress by mutableStateOf<PairingProgress>(PairingProgress.Idle)
        private set
    var pairedHostId by mutableStateOf<String?>(null)
        private set
    var pairedHostName by mutableStateOf<String?>(null)
        private set
    var connectionEnabled by mutableStateOf(true)
        private set
    var viewedDiffFiles by mutableStateOf<Set<String>>(emptySet())
        private set
    var snoozedDecisionIds by mutableStateOf<Set<String>>(emptySet())
        private set

    /** Friendly computer name from `device.list` (`hostName`), never an IP or raw host ID. */
    fun computerDisplayName(fallback: String): String =
        DaemonProjections.sanitizeHostName(pairedHostName) ?: fallback

    val pairedRouteHints: List<app.tamma.companion.domain.surfaces.RouteHint>
        get() = storage.loadPairedHost()?.routes.orEmpty()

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
    val route: RouteIndicator get() = transportState.toRouteIndicator(session.connectionGeneration)

    init {
        viewModelScope.launch {
            supervisor.state.collect { next ->
                transportState = next
                if (next is TransportState.Connected && next.generation != session.connectionGeneration) {
                    continuity.update { it.copy(connectionGeneration = next.generation) }
                }
                version++
            }
        }
        restorePairedSessionIfAvailable()
    }

    private fun restorePairedSessionIfAvailable() {
        if (!UniFFISaqrBridge.isNativeAvailable) return
        val savedHost = storage.loadPairedHost() ?: return
        val savedKeys = storage.loadDeviceKeys() ?: return
        val identity = runCatching { crypto.restoreDeviceKeys(savedKeys) }.getOrNull() ?: return
        deviceIdentity = identity
        pairedHostId = savedHost.hostId
        pairedHostName = DaemonProjections.sanitizeHostName(savedHost.hostName)
        mdns.start()
        supervisor.start(identity, savedHost, storage.loadSyncCursor())
    }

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
        if (threadId != null && supervisor.isOnline()) {
            viewModelScope.launch(Dispatchers.IO) { refreshThreadDetail(threadId) }
        }
    }

    fun openDiff(workflowId: String, turnId: String) {
        continuity.update { it.copy(surface = CompanionSurface.Workflows, diff = DiffCursor(workflowId, turnId, 0, 0)) }
        bump()
        if (supervisor.isOnline()) {
            viewModelScope.launch(Dispatchers.IO) { loadWorkflowAndDiff(workflowId, turnId) }
        }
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
        val threadId = session.threadId?.takeIf { id -> orc.threads.any { it.id == id } } ?: return
        val text = session.orcDraft.trim()
        if (text.isBlank()) return
        val mode = composerMode
        continuity.update { it.copy(orcDraft = "") }

        if (!supervisor.isOnline()) {
            val item = orc.sendPrompt(threadId, text, mode, source)
            queuedCommands[item.commandId] = OutgoingCommand(
                commandId = item.commandId,
                kind = CommandKind.OrcPrompt,
                payload = mapOf(
                    "threadId" to threadId,
                    "text" to text,
                    "mode" to mode.name.lowercase(),
                    "source" to source.wire,
                ),
            )
            bump()
            return
        }

        // Online: enqueue locally first for durability, then send off the main thread.
        val commandId = gateway.newCommandId()
        val item = QueueItem(commandId, CommandKind.OrcPrompt, "thread:$threadId", text, gateway.nowMs())
        val cmd = OutgoingCommand(
            commandId = commandId,
            kind = CommandKind.OrcPrompt,
            payload = mapOf(
                "threadId" to threadId,
                "text" to text,
                "mode" to mode.name.lowercase(),
                "source" to source.wire,
            ),
        )
        queuedCommands[commandId] = cmd
        orc.replaceQueue(orc.queue.enqueue(item).transition(commandId, QueueState.Sending))
        bump()

        viewModelScope.launch(Dispatchers.IO) {
            val outcome = gateway.sendAsync(cmd)
            withContext(Dispatchers.Main) {
                applyOrcQueueOutcome(commandId, outcome)
                bump()
            }
            if (outcome is SendOutcome.Receipt) {
                refreshThreadDetail(threadId)
            }
        }
    }

    fun respond(decisionId: String, response: DecisionResponse) {
        if (!supervisor.isOnline()) {
            val d = inbox.cards.firstOrNull { it.id == decisionId }
            val result = inbox.respond(decisionId, response)
            if (result is app.tamma.companion.domain.surfaces.RespondResult.Queued && d != null) {
                val payload = buildMap {
                    put("decisionId", d.id)
                    put("action", response.wire)
                    if (response is DecisionResponse.Vote) put("optionId", response.optionId)
                    if (response is DecisionResponse.Reject) response.note?.let { put("note", it) }
                }
                queuedCommands[result.commandId] = OutgoingCommand(result.commandId, CommandKind.DecisionRespond, payload, d.revision)
            }
            bump()
            return
        }

        val d = inbox.cards.firstOrNull { it.id == decisionId } ?: return
        if (!d.pending) return
        if (d.alwaysEscalateClass != null && d.id !in inbox.acknowledged) return
        if (d.computerOnlyKind != null && response is DecisionResponse.Approve) {
            inbox.applyReceipt(
                decisionId,
                CommandReceipt.Rejected(
                    gateway.newCommandId(),
                    "Approve this in Tamma Desktop on the computer where the work runs. From your phone you can decline, stop the run, or ask for a change.",
                ),
            )
            bump()
            return
        }
        val commandId = gateway.newCommandId()
        val payload = buildMap {
            put("decisionId", d.id)
            put("action", response.wire)
            if (response is DecisionResponse.Vote) put("optionId", response.optionId)
            if (response is DecisionResponse.Reject) response.note?.let { put("note", it) }
        }
        val cmd = OutgoingCommand(commandId, CommandKind.DecisionRespond, payload, d.revision)
        viewModelScope.launch(Dispatchers.IO) {
            val outcome = gateway.sendAsync(cmd)
            withContext(Dispatchers.Main) {
                if (outcome is SendOutcome.Receipt) {
                    inbox.applyReceipt(decisionId, outcome.receipt)
                }
                bump()
            }
            refreshInbox()
        }
    }

    fun acknowledge(decisionId: String) {
        inbox.acknowledge(decisionId)
        bump()
    }

    fun toggleSnoozeDecision(decisionId: String) {
        snoozedDecisionIds = if (decisionId in snoozedDecisionIds) {
            snoozedDecisionIds - decisionId
        } else {
            snoozedDecisionIds + decisionId
        }
        version++
    }

    fun toggleDiffFileViewed(fileId: String) {
        viewedDiffFiles = if (fileId in viewedDiffFiles) {
            viewedDiffFiles - fileId
        } else {
            viewedDiffFiles + fileId
        }
        version++
    }

    /** Expands/collapses a diff file and loads its first hunk page off the main thread. */
    fun toggleDiffFile(fileId: String) {
        val pager = diffPager ?: return
        viewModelScope.launch(Dispatchers.IO) {
            pager.toggle(fileId)
        }
    }

    /** Loads the next `diff.read` page (or retries a failed page) off the main thread. */
    fun loadMoreDiffHunks(fileId: String) {
        val pager = diffPager ?: return
        viewModelScope.launch(Dispatchers.IO) {
            pager.loadMore(fileId)
        }
    }

    fun pendingDecisionForWorkflow(workflowId: String): app.tamma.companion.domain.surfaces.DecisionCardView? {
        val pending = inbox.view().filter { it.status == app.tamma.companion.domain.surfaces.CardStatus.Pending }
        return pending.firstOrNull { it.card.subject.contains(workflowId, ignoreCase = true) || it.card.title.contains(workflowId, ignoreCase = true) }
            ?: pending.firstOrNull()
    }

    /** Sends `task.respond` with `response = "request_revision"` and user feedback. */
    fun requestChanges(decisionId: String, feedback: String) {
        val trimmed = feedback.trim().ifEmpty { "Changes requested from mobile" }
        val d = inbox.cards.firstOrNull { it.id == decisionId } ?: return
        if (!d.pending) return
        if (!supervisor.isOnline()) {
            respond(decisionId, DecisionResponse.Reject(trimmed))
            return
        }
        val commandId = gateway.newCommandId()
        val cmd = OutgoingCommand(
            commandId = commandId,
            kind = CommandKind.DecisionRespond,
            payload = mapOf(
                "decisionId" to d.id,
                "action" to "request_revision",
                "note" to trimmed,
            ),
            expectedRevision = d.revision,
        )
        viewModelScope.launch(Dispatchers.IO) {
            val outcome = gateway.sendAsync(cmd)
            withContext(Dispatchers.Main) {
                if (outcome is SendOutcome.Receipt) {
                    inbox.applyReceipt(decisionId, outcome.receipt)
                }
                bump()
            }
            refreshInbox()
        }
    }

    fun toggleConnection(enabled: Boolean) {
        connectionEnabled = enabled
        if (!enabled) {
            eventsPollJob?.cancel()
            mdns.stop()
            supervisor.stop()
            transportState = TransportState.Offline("Paused by user", supervisor.currentGeneration, null)
            version++
            return
        }
        restorePairedSessionIfAvailable()
        if (pairedHostId != null) {
            supervisor.reconnectNow()
        }
        version++
    }

    fun bulkApprove() {
        val ids = inbox.view().filter { it.bulkSelectable }.map { it.card.id }
        if (!supervisor.isOnline()) {
            inbox.bulkApprove(ids)
            bump()
            return
        }
        ids.forEach { id -> respond(id, DecisionResponse.Approve) }
    }

    /** Live-only, never optimistic: the dial moves when the daemon's policy arrives. */
    fun setDial(value: Int) {
        if (!supervisor.isOnline()) {
            orc.setDial(value)
            bump()
            return
        }
        viewModelScope.launch(Dispatchers.IO) {
            orc.setDial(value)
            withContext(Dispatchers.Main) { bump() }
        }
    }

    fun confirmWorkflowStop(workflowId: String) {
        if (!supervisor.isOnline()) {
            workflows.confirmStop(workflowId)
            bump()
            return
        }
        viewModelScope.launch(Dispatchers.IO) {
            workflows.confirmStop(workflowId)
            withContext(Dispatchers.Main) { bump() }
            refreshWorkflows()
        }
    }

    fun revokeDevice(deviceId: String, typedName: String) {
        if (!supervisor.isOnline()) {
            settings.revoke(deviceId, typedName)
            bump()
            return
        }
        viewModelScope.launch(Dispatchers.IO) {
            val res = settings.revoke(deviceId, typedName)
            withContext(Dispatchers.Main) {
                if (res is app.tamma.companion.domain.surfaces.RevokeResult.Receipt && res.revokedSelf) {
                    unpair()
                } else {
                    bump()
                }
            }
            refreshDevices()
        }
    }

    /** Starts the live QR pairing flow (`Op 0x01` -> pin verify -> SAS -> `Op 0x02` -> approval poll `Op 0x03`). */
    fun startPairing(qrUri: String) {
        pairingJob?.cancel()
        if (!UniFFISaqrBridge.isNativeAvailable) {
            pairingProgress = PairingProgress.Failed(
                "NATIVE.UNAVAILABLE",
                "Native tamma_saqr_ffi library is not packaged in this debug build. Build jniLibs with scripts/build-jni-libs.sh.",
            )
            version++
            return
        }
        pairingJob = viewModelScope.launch(Dispatchers.IO) {
            val identity = deviceIdentity ?: run {
                val loaded = storage.loadDeviceKeys()?.let { runCatching { crypto.restoreDeviceKeys(it) }.getOrNull() }
                val created = loaded ?: crypto.generateDeviceKeys().also {
                    storage.saveDeviceKeys(it.exportForKeystore())
                }
                deviceIdentity = created
                created
            }
            val label = Build.MODEL.orEmpty().ifBlank { "Android Companion" }
            val coordinator = PairingCoordinator(wsFactory, crypto, bridge)
            val result = coordinator.pair(
                device = identity,
                qrUri = qrUri,
                deviceLabel = label,
                platform = "android",
                onProgress = { progress ->
                    viewModelScope.launch(Dispatchers.Main) {
                        pairingProgress = progress
                        version++
                    }
                },
            )
            if (result is PairingProgress.Paired) {
                storage.savePairedHost(result.config)
                withContext(Dispatchers.Main) {
                    pairedHostId = result.config.hostId
                    pairingProgress = result
                    version++
                }
                mdns.start()
                supervisor.start(identity, result.config, storage.loadSyncCursor())
            }
        }
    }

    fun cancelPairing() {
        pairingJob?.cancel()
        pairingJob = null
        pairingProgress = PairingProgress.Idle
        settings.pairing.cancel()
        version++
    }

    fun reconnectNow() {
        supervisor.reconnectNow()
        if (supervisor.isOnline()) {
            viewModelScope.launch(Dispatchers.IO) { refreshAll() }
        }
    }

    fun unpair() {
        pairingJob?.cancel()
        eventsPollJob?.cancel()
        mdns.stop()
        supervisor.unpair()
        deviceIdentity?.close()
        deviceIdentity = null
        storage.destroyAll()
        queuedCommands.clear()
        pairedHostId = null
        pairedHostName = null
        pairingProgress = PairingProgress.Idle
        inbox.replaceCards(emptyList())
        orc.replaceThreads(emptyList())
        workflows.replace(emptyList())
        settings.replaceDevices(emptyList())
        quotaProjection = QuotaProjection(emptyList(), emptyList(), emptyList(), 0L)
        diffPager = null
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

    // -------------------------------------------------------------------------
    // Live session sync, offline queue draining & events.resume loop
    // -------------------------------------------------------------------------

    private suspend fun onSessionConnected(channel: LiveSessionChannel, offeredCursor: SyncCursor?) {
        // 1. Drain any locally queued commands oldest-first, preserving commandId.
        drainOfflineQueues()

        // 2. Measure live RTT via remote.ping.
        val pingStart = System.currentTimeMillis()
        if (supervisor.call("remote.ping", "{}") is RpcCallResult.Ok) {
            val rtt = (System.currentTimeMillis() - pingStart).coerceAtLeast(0L).toInt()
            supervisor.updateLatency(rtt)
        }

        // 3. Initial full projection hydration.
        refreshAll()

        // 4. Sequential events.resume polling while this channel stays active.
        eventsPollJob?.cancel()
        eventsPollJob = viewModelScope.launch(Dispatchers.IO) {
            var cursor = offeredCursor ?: supervisor.currentCursor()
            while (isActive && !channel.isClosed) {
                val params = DaemonProjections.eventsResumeParams(cursor?.storeId, cursor?.seq ?: 0L)
                when (val res = supervisor.call("events.resume", params)) {
                    is RpcCallResult.Ok -> {
                        val page = DaemonProjections.parseEventsResume(res.result, cursor?.storeId.orEmpty())
                        if (page != null) {
                            val nextCursor = SyncCursor(page.storeId, page.seq)
                            if (nextCursor != cursor && page.storeId.isNotBlank()) {
                                cursor = nextCursor
                                supervisor.updateCursor(nextCursor)
                                storage.saveSyncCursor(nextCursor)
                            }
                            if (page.snapshot) {
                                refreshAll()
                            } else if (page.events.isNotEmpty()) {
                                handleResumedEvents(page.events.map { it.type })
                            }
                        }
                    }
                    is RpcCallResult.SaqrError -> {
                        if (res.terminal) break
                    }
                    is RpcCallResult.TransportFailed -> break
                    is RpcCallResult.HeldByRelay -> Unit
                }
                delay(EVENTS_POLL_INTERVAL_MS)
            }
        }
    }

    private suspend fun handleResumedEvents(types: List<String>) {
        val prefixes = types.map { it.substringBefore('.').uppercase() }.toSet()
        if (prefixes.any { it in setOf("TASK", "BOOKMARK", "DECISION", "LAWH") }) refreshInbox()
        if (prefixes.any { it in setOf("THREAD", "SUBTHREAD", "ORC", "POLICY", "GOVERNANCE") }) refreshThreads()
        if (prefixes.any { it in setOf("WORKFLOW", "WORKTREE", "CHECKPOINT") }) refreshWorkflows()
        if (prefixes.any { it in setOf("PROVIDER", "QUOTA", "BUDGET") }) refreshQuotas()
        if ("DEVICE" in prefixes) refreshDevices()
    }

    private suspend fun refreshAll() {
        refreshInbox()
        refreshThreads()
        refreshWorkflows()
        refreshQuotas()
        refreshDevices()
        updateLiveNotification()
    }

    private suspend fun updateLiveNotification() {
        if (!settings.notifications.liveUpdates) return
        withContext(Dispatchers.Main) {
            val activeWorkflows = workflows.workflows.filter { it.state == app.tamma.companion.domain.surfaces.WorkflowState.Running }
            val pendingDecisions = inbox.view().filter { it.status == app.tamma.companion.domain.surfaces.CardStatus.Pending }
            val lines = buildList {
                pendingDecisions.take(3).forEach { add(it.card.title to "Approval") }
                activeWorkflows.take(3).forEach { add(it.title to "Working") }
            }
            val app = getApplication<Application>()
            LiveUpdateNotifier.showSummary(
                context = app,
                activeCount = activeWorkflows.size,
                attentionCount = pendingDecisions.size,
                statusLines = lines,
                computerName = computerDisplayName(app.getString(R.string.your_computer)),
            )
        }
    }

    private suspend fun refreshInbox() {
        val res = supervisor.call("inbox.list", "{}")
        if (res is RpcCallResult.Ok) {
            val cards = DaemonProjections.parseInbox(res.result, System.currentTimeMillis())
            withContext(Dispatchers.Main) {
                inbox.replaceCards(cards)
                bump()
            }
        }
    }

    private suspend fun refreshThreads() {
        val res = supervisor.call("thread.list", "{}")
        if (res is RpcCallResult.Ok) {
            val list = DaemonProjections.parseThreadList(res.result, orc.threads)
            withContext(Dispatchers.Main) {
                orc.replaceThreads(list)
                bump()
            }
            val selected = session.threadId
            if (selected != null && list.any { it.id == selected }) {
                refreshThreadDetail(selected)
            }
        }
    }

    private suspend fun refreshThreadDetail(threadId: String) {
        val res = supervisor.call("thread.read", DaemonProjections.threadReadParams(threadId))
        if (res is RpcCallResult.Ok) {
            val merged = DaemonProjections.mergeThreadDetail(orc.threads, res.result)
            withContext(Dispatchers.Main) {
                orc.replaceThreads(merged)
                bump()
            }
        }
    }

    private suspend fun refreshWorkflows() {
        val res = supervisor.call("workflow.list", "{}")
        if (res is RpcCallResult.Ok) {
            val list = DaemonProjections.parseWorkflowList(res.result, workflows.workflows)
            withContext(Dispatchers.Main) {
                workflows.replace(list)
                bump()
            }
            session.diff?.let { cur ->
                if (list.any { it.id == cur.workflowId }) {
                    loadWorkflowAndDiff(cur.workflowId, cur.turnId)
                }
            }
        }
    }

    private suspend fun loadWorkflowAndDiff(workflowId: String, turnId: String) {
        withContext(Dispatchers.Main) {
            diffLoading = true
            diffError = null
            version++
        }
        val wfDetail = supervisor.call("workflow.read", DaemonProjections.workflowReadParams(workflowId))
        if (wfDetail is RpcCallResult.Ok) {
            val merged = DaemonProjections.mergeWorkflowDetail(workflows.workflows, wfDetail.result)
            withContext(Dispatchers.Main) {
                workflows.replace(merged)
                bump()
            }
        }
        val diffRes = supervisor.call("diff.read", DaemonProjections.diffReadParams(checkpointId = turnId))
        when (diffRes) {
            is RpcCallResult.Ok -> {
                val parsed = DaemonProjections.parseDiffPage(workflowId, turnId, diffRes.result)
                withContext(Dispatchers.Main) {
                    diffLoading = false
                    if (parsed != null) {
                        val pathByFileId = parsed.turnDiff.files.associate { it.fileId to it.path }
                        diffPager = DiffPager(
                            diff = parsed.turnDiff,
                            source = { _, _, fileId, cursor, _ ->
                                if (cursor == null) {
                                    DaemonProjections.toHunkPage(
                                        parsed.hunksByFileId[fileId].orEmpty(),
                                        parsed.nextCursorJson,
                                    )
                                } else {
                                    val targetPath = pathByFileId[fileId]
                                    val nextRes = supervisor.call(
                                        "diff.read",
                                        DaemonProjections.diffReadParams(
                                            checkpointId = parsed.checkpointId,
                                            cursorJson = cursor,
                                        ),
                                    )
                                    when (nextRes) {
                                        is RpcCallResult.Ok -> {
                                            val nextPage = DaemonProjections.parseDiffPage(workflowId, turnId, nextRes.result)
                                                ?: throw IllegalStateException("malformed diff page response")
                                            val matchingIds = nextPage.turnDiff.files
                                                .filter { targetPath == null || it.path == targetPath }
                                                .map { it.fileId }
                                            val matchingHunks = matchingIds.flatMap { nextPage.hunksByFileId[it].orEmpty() }
                                            val fileContinues = matchingIds.isNotEmpty() && nextPage.nextCursorJson != null
                                            DaemonProjections.toHunkPage(
                                                matchingHunks,
                                                if (fileContinues) nextPage.nextCursorJson else null,
                                            )
                                        }
                                        is RpcCallResult.SaqrError -> throw IllegalStateException(nextRes.code)
                                        is RpcCallResult.TransportFailed -> throw IllegalStateException(nextRes.reason)
                                        is RpcCallResult.HeldByRelay -> throw IllegalStateException("REMOTE.LIVE_ONLY")
                                    }
                                }
                            },
                            onStateChanged = {
                                viewModelScope.launch(Dispatchers.Main) { version++ }
                            },
                        )
                        diffError = null
                    } else {
                        diffPager = null
                    }
                    version++
                }
            }
            is RpcCallResult.SaqrError -> {
                withContext(Dispatchers.Main) {
                    diffLoading = false
                    diffError = diffRes.code
                    version++
                }
            }
            is RpcCallResult.TransportFailed -> {
                withContext(Dispatchers.Main) {
                    diffLoading = false
                    diffError = diffRes.reason
                    version++
                }
            }
            is RpcCallResult.HeldByRelay -> {
                withContext(Dispatchers.Main) {
                    diffLoading = false
                    diffError = "REMOTE.LIVE_ONLY"
                    version++
                }
            }
        }
    }

    private suspend fun refreshQuotas() {
        val res = supervisor.call("quota.read", "{}")
        if (res is RpcCallResult.Ok) {
            val parsed = DaemonProjections.parseQuotas(res.result)
            try {
                val widgetObj = (res.result as? JsonObject)?.get("widget") as? JsonObject
                if (widgetObj != null) {
                    val ctx = getApplication<Application>()
                    UsageWidgetSnapshotStore.writeRawJson(ctx, widgetObj.toString())
                    UsageGlanceWidget().updateAll(ctx)
                }
            } catch (_: Throwable) {
                // Best-effort widget update; never disrupt quota screen refresh.
            }
            withContext(Dispatchers.Main) {
                quotaProjection = parsed
                version++
            }
        }
    }

    private suspend fun refreshDevices() {
        val res = supervisor.call("device.list", "{}")
        if (res is RpcCallResult.Ok) {
            val parsed = DaemonProjections.parseDeviceList(res.result, deviceIdentity?.deviceId)
            val updatedHostName = parsed.hostName
            if (updatedHostName != null) {
                storage.loadPairedHost()?.let { existing ->
                    if (existing.hostName != updatedHostName) {
                        storage.savePairedHost(existing.copy(hostName = updatedHostName))
                    }
                }
            }
            withContext(Dispatchers.Main) {
                if (updatedHostName != null) pairedHostName = updatedHostName
                settings.replaceDevices(parsed.devices)
                bump()
            }
        }
    }

    private suspend fun drainOfflineQueues() {
        val orcPending = orc.queue.items.filter { it.state == QueueState.QueuedLocal }
        for (item in orcPending) {
            val cmd = queuedCommands[item.commandId] ?: OutgoingCommand(
                commandId = item.commandId,
                kind = item.kind,
                payload = mapOf(
                    "threadId" to item.targetKey.removePrefix("thread:"),
                    "text" to item.text,
                    "mode" to "queue",
                ),
            )
            withContext(Dispatchers.Main) {
                if (orc.queue.get(item.commandId)?.state == QueueState.QueuedLocal) {
                    orc.replaceQueue(orc.queue.transition(item.commandId, QueueState.Sending))
                    bump()
                }
            }
            val outcome = gateway.sendAsync(cmd)
            withContext(Dispatchers.Main) {
                applyOrcQueueOutcome(item.commandId, outcome)
                bump()
            }
            if (outcome is SendOutcome.Unreachable) break
        }

        val inboxPending = inbox.queue.items.filter { it.state == QueueState.QueuedLocal }
        for (item in inboxPending) {
            val cmd = queuedCommands[item.commandId] ?: continue
            withContext(Dispatchers.Main) {
                if (inbox.queue.get(item.commandId)?.state == QueueState.QueuedLocal) {
                    inbox.replaceQueue(inbox.queue.transition(item.commandId, QueueState.Sending))
                    bump()
                }
            }
            val outcome = gateway.sendAsync(cmd)
            withContext(Dispatchers.Main) {
                applyInboxQueueOutcome(item.commandId, outcome)
                bump()
            }
            if (outcome is SendOutcome.Unreachable) break
        }
    }

    private fun applyOrcQueueOutcome(commandId: String, outcome: SendOutcome) {
        val current = orc.queue.get(commandId) ?: return
        if (current.state != QueueState.Sending) return
        val next = when (outcome) {
            is SendOutcome.Receipt -> {
                queuedCommands.remove(commandId)
                when (val r = outcome.receipt) {
                    is CommandReceipt.Applied -> orc.queue.transition(commandId, QueueState.Acked, receiptId = r.receiptId)
                    is CommandReceipt.Accepted -> orc.queue.transition(commandId, QueueState.Delivered, receiptId = r.receiptId)
                    is CommandReceipt.Conflict -> orc.queue.transition(
                        commandId,
                        QueueState.Failed,
                        QueueFailure(QueueFailureCode.Conflict, r.reason, retryable = false, r.resolvedBy?.wire, r.resolvedAtMs),
                    )
                    is CommandReceipt.Rejected -> orc.queue.transition(
                        commandId,
                        QueueState.Failed,
                        QueueFailure(QueueFailureCode.Rejected, r.reason, retryable = false),
                    )
                }
            }
            is SendOutcome.Held -> orc.queue.markHeld(commandId)
            is SendOutcome.Unreachable -> orc.queue.transition(commandId, QueueState.QueuedLocal)
        }
        orc.replaceQueue(next)
    }

    private fun applyInboxQueueOutcome(commandId: String, outcome: SendOutcome) {
        val current = inbox.queue.get(commandId) ?: return
        if (current.state != QueueState.Sending) return
        val next = when (outcome) {
            is SendOutcome.Receipt -> {
                queuedCommands.remove(commandId)
                when (val r = outcome.receipt) {
                    is CommandReceipt.Applied -> inbox.queue.transition(commandId, QueueState.Acked, receiptId = r.receiptId)
                    is CommandReceipt.Accepted -> inbox.queue.transition(commandId, QueueState.Delivered, receiptId = r.receiptId)
                    is CommandReceipt.Conflict -> inbox.queue.transition(
                        commandId,
                        QueueState.Failed,
                        QueueFailure(QueueFailureCode.Conflict, r.reason, retryable = false, r.resolvedBy?.wire, r.resolvedAtMs),
                    )
                    is CommandReceipt.Rejected -> inbox.queue.transition(
                        commandId,
                        QueueState.Failed,
                        QueueFailure(QueueFailureCode.Rejected, r.reason, retryable = false),
                    )
                }
            }
            is SendOutcome.Held -> inbox.queue.transition(commandId, QueueState.QueuedLocal)
            is SendOutcome.Unreachable -> inbox.queue.transition(commandId, QueueState.QueuedLocal)
        }
        inbox.replaceQueue(next)
    }

    private fun onSealedReceipt(receiptJson: String) {
        val obj = runCatching { json.parseToJsonElement(receiptJson).jsonObject }.getOrNull() ?: return
        val commandId = obj["commandId"]?.jsonPrimitive?.content ?: return
        val status = obj["status"]?.jsonPrimitive?.content ?: "committed"
        viewModelScope.launch(Dispatchers.Main) {
            val item = orc.queue.get(commandId) ?: return@launch
            if (item.state == QueueState.Sending || item.state == QueueState.Delivered) {
                val updated = if (status == "committed" || status == "applied") {
                    orc.queue.transition(commandId, QueueState.Acked, receiptId = commandId)
                } else {
                    orc.queue.transition(commandId, QueueState.Failed, QueueFailure(QueueFailureCode.Rejected, status, retryable = false))
                }
                orc.replaceQueue(updated)
                queuedCommands.remove(commandId)
                bump()
            }
        }
    }

    override fun onCleared() {
        super.onCleared()
        pairingJob?.cancel()
        eventsPollJob?.cancel()
        mdns.stop()
        supervisor.stop()
        deviceIdentity?.close()
    }

    private companion object {
        const val EVENTS_POLL_INTERVAL_MS = 2_500L

        fun onDeviceSpeech(app: Application): Boolean =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && SpeechRecognizer.isOnDeviceRecognitionAvailable(app)
    }
}
