package app.tamma.companion.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.AssistChip
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.surfaces.AutonomyDial
import app.tamma.companion.domain.surfaces.ComposerMode
import app.tamma.companion.domain.surfaces.PromptSource
import app.tamma.companion.domain.surfaces.Role
import app.tamma.companion.domain.surfaces.SubThreadStatus
import app.tamma.companion.domain.surfaces.VoicePromptState
import app.tamma.companion.domain.transport.UserFacingErrors
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.theme.QuietStudio

@Composable
fun OrcThreadList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val palette = QuietStudio.statusPalette()
    val computerName = vm.computerDisplayName(stringResource(R.string.your_computer))
    val assistantLabel = stringResource(R.string.chat_assistant_label)
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("${stringResource(R.string.nav_orc)} · ${routeLabel(vm.route.route)}") }
        if (vm.orc.threads.isEmpty()) {
            item {
                SectionHeader(stringResource(if (vm.route.online) R.string.orc_empty else R.string.orc_offline))
            }
        }
        items(vm.orc.threads, key = { it.id }) { t ->
            val needs = t.subThreads.count { it.status == SubThreadStatus.NeedsIntervention }
            val selected = vm.session.threadId == t.id
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 4.dp)
                    .clickable { vm.selectThread(t.projectId, t.id) },
                shape = RoundedCornerShape(16.dp),
                color = if (selected) MaterialTheme.colorScheme.primary.copy(alpha = 0.12f) else MaterialTheme.colorScheme.surface,
            ) {
                Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Text(assistantLabel, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                        when {
                            needs > 0 -> Text(stringResource(R.string.status_input), style = MaterialTheme.typography.labelMedium, color = palette.input)
                            t.activeTurnId != null -> Text(stringResource(R.string.status_working), style = MaterialTheme.typography.labelMedium, color = palette.working)
                            else -> Unit
                        }
                    }
                    Text(t.projectName, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(
                        t.latestPreviewMessage()?.text ?: stringResource(R.string.chat_no_messages),
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Text(
                        if (t.projectId.isNotBlank() && t.projectId != t.projectName) "${t.projectId} · $computerName" else computerName,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}

/**
 * Glanceable transcript (upper pane in tabletop):
 * - Header with `project · computer` monospace subtitle + compact action capsule (Changes, Workflows; zero PTY).
 * - User messages in trailing rounded grey bubbles; assistant replies as plain text on the canvas
 *   with a collapsible "Worked · N steps" disclosure when background tasks are present.
 */
@Composable
fun OrcTranscript(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    val computerName = vm.computerDisplayName(stringResource(R.string.your_computer))
    var workedExpanded by rememberSaveable(threadId) { mutableStateOf(false) }
    val msgs = vm.orc.messages(thread)
    val firstOrcIndex = msgs.indexOfFirst { it.role == Role.Orc }

    LazyColumn(modifier.fillMaxSize()) {
        item {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Column(Modifier.weight(1f)) {
                    Text(thread.projectName, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(
                        if (thread.projectId.isNotBlank() && thread.projectId != thread.projectName) "${thread.projectId} · $computerName" else computerName,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                // Compact action capsule: Diff & Workflows only (zero terminal / zero PTY).
                Surface(shape = RoundedCornerShape(20.dp), color = MaterialTheme.colorScheme.surface) {
                    Row(Modifier.padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        val wf = vm.workflows.workflows.firstOrNull()
                        IconButton(
                            onClick = {
                                if (wf != null) vm.openDiff(wf.id, wf.phase) else vm.select(CompanionSurface.Workflows)
                            },
                        ) {
                            Icon(TammaIcons.Diff, contentDescription = stringResource(R.string.orc_open_diff), modifier = Modifier.size(20.dp))
                        }
                        IconButton(onClick = { vm.select(CompanionSurface.Workflows) }) {
                            Icon(TammaIcons.Workflows, contentDescription = stringResource(R.string.orc_open_workflows), modifier = Modifier.size(20.dp))
                        }
                    }
                }
            }
            HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.35f))
        }

        items(msgs.size, key = { msgs[it].key }) { idx ->
            val m = msgs[idx]
            if (m.role == Role.User) {
                // Trailing rounded grey user bubble (mirrors automatically in Arabic RTL).
                Column(
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                    horizontalAlignment = Alignment.End,
                ) {
                    Surface(
                        shape = RoundedCornerShape(18.dp),
                        color = MaterialTheme.colorScheme.surfaceVariant,
                        modifier = Modifier.widthIn(max = 320.dp),
                    ) {
                        Text(
                            m.text,
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurface,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        )
                    }
                    m.delivery?.let { rawDelivery ->
                        if (rawDelivery.startsWith("Failed:")) {
                            FriendlyErrorBanner(
                                error = UserFacingErrors.fromRaw(rawDelivery.removePrefix("Failed:").trim()),
                                modifier = Modifier.padding(top = 4.dp, end = 4.dp),
                            )
                        } else {
                            val friendlyDelivery = when {
                                rawDelivery.contains("workstation", ignoreCase = true) -> stringResource(R.string.delivery_delivered)
                                rawDelivery.contains("Queued", ignoreCase = true) -> stringResource(R.string.inbox_sends_on_reconnect)
                                rawDelivery.contains("Sending", ignoreCase = true) -> stringResource(R.string.delivery_sending)
                                rawDelivery.contains("Applied", ignoreCase = true) -> stringResource(R.string.delivery_applied)
                                else -> rawDelivery
                            }
                            Text(
                                friendlyDelivery,
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(top = 3.dp, end = 4.dp),
                            )
                        }
                    }
                }
            } else if (m.role == Role.System) {
                QuietCard {
                    Text(
                        m.text,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                // Plain agent text directly on the canvas (no bubble), preceded by collapsible "Worked" when sub-threads exist.
                Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (idx == firstOrcIndex && thread.subThreads.isNotEmpty()) {
                        Row(
                            Modifier
                                .clickable {
                                    workedExpanded = !workedExpanded
                                    vm.mutate { vm.orc.toggleSubThreads(thread.id) }
                                }
                                .padding(vertical = 2.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                stringResource(R.string.orc_worked_steps, thread.subThreads.size),
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Icon(
                                if (workedExpanded) TammaIcons.ChevronDown else TammaIcons.ChevronRight,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                    }
                    Text(m.text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onBackground)
                }
            }
        }

        if (thread.subThreads.isNotEmpty()) {
            val visibleSubs = vm.orc.visibleSubThreads(thread)
            items(visibleSubs, key = { "sub-" + it.id }) { s ->
                QuietCard(escalated = s.status == SubThreadStatus.NeedsIntervention) {
                    Text(s.title, style = MaterialTheme.typography.titleMedium)
                    Text(s.summary, style = MaterialTheme.typography.bodyMedium)
                    s.question?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.tertiary) }
                }
            }
        }
    }
}

/** Optional right-hand inspector pane for `orc` on wide screens (sub-threads & autonomy). */
@Composable
fun OrcInspector(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    LazyColumn(modifier.fillMaxSize().padding(vertical = 8.dp)) {
        item { SectionHeader(stringResource(R.string.subthreads_toggle)) }
        if (thread.subThreads.isEmpty()) {
            item { Text(stringResource(R.string.chat_no_background_tasks), Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        } else {
            items(thread.subThreads, key = { "insp-sub-${it.id}" }) { s ->
                QuietCard(escalated = s.status == SubThreadStatus.NeedsIntervention) {
                    Text(s.title, style = MaterialTheme.typography.titleMedium)
                    Text(s.summary, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
        item { SectionHeader(stringResource(R.string.dial_title)) }
        item { AutonomyDialControl(vm) }
    }
}

/** Full thread: transcript plus floating rounded composer (compact / dual-pane detail). */
@Composable
fun OrcThreadDetail(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    Column(modifier.fillMaxSize()) {
        OrcTranscript(vm, threadId, Modifier.weight(1f))
        OrcControls(vm, threadId)
    }
}

/** Floating composer + optional mode/quick-steer tray + Autonomy Dial. */
@Composable
fun OrcControls(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    var toolsOpen by rememberSaveable(threadId) { mutableStateOf(false) }
    Column(modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (toolsOpen) {
            QuickSteerBar(vm, threadId)
            AutonomyDialControl(vm)
        }
        OrcComposer(vm, threadId, onToggleTools = { toolsOpen = !toolsOpen })
    }
}

@Composable
fun QuickSteerBar(vm: CompanionViewModel, threadId: String) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    val steerBlocked = vm.orc.steerUnavailableReason(thread)
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        SingleChoiceSegmentedButtonRow {
            ComposerMode.entries.forEachIndexed { i, mode ->
                SegmentedButton(
                    selected = vm.composerMode == mode,
                    onClick = { vm.composerMode = mode },
                    shape = SegmentedButtonDefaults.itemShape(i, ComposerMode.entries.size),
                    enabled = mode == ComposerMode.Queue || steerBlocked == null,
                ) { Text(stringResource(if (mode == ComposerMode.Queue) R.string.composer_mode_queue else R.string.composer_mode_steer)) }
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(stringResource(R.string.steer_bar), style = MaterialTheme.typography.labelMedium)
            listOf("keep going", "pause after this step", "open a PR").forEach { phrase ->
                AssistChip(
                    onClick = {
                        vm.composerMode = ComposerMode.Steer
                        vm.setDraft(phrase)
                        vm.sendDraft()
                    },
                    label = { Text(phrase) },
                    enabled = steerBlocked == null,
                )
            }
        }
    }
}

/** Floating rounded composer: `+` (mode/tools), text field, hold-to-talk mic, round send button. */
@Composable
fun OrcComposer(vm: CompanionViewModel, threadId: String, onToggleTools: (() -> Unit)? = null) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    val online = vm.route.online
    val voiceState = vm.voice.state
    val currentText = (voiceState as? VoicePromptState.Review)?.text ?: vm.session.orcDraft

    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (voiceState is VoicePromptState.Review) {
            Text(
                stringResource(R.string.voice_review),
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.padding(horizontal = 12.dp),
            )
        }
        Surface(
            shape = RoundedCornerShape(28.dp),
            color = MaterialTheme.colorScheme.surface,
            tonalElevation = 2.dp,
            shadowElevation = 2.dp,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                IconButton(
                    onClick = {
                        if (onToggleTools != null) {
                            onToggleTools()
                        } else {
                            vm.composerMode = if (vm.composerMode == ComposerMode.Queue && vm.orc.steerUnavailableReason(thread) == null) {
                                ComposerMode.Steer
                            } else {
                                ComposerMode.Queue
                            }
                        }
                    },
                ) {
                    Icon(TammaIcons.Plus, contentDescription = stringResource(R.string.steer_bar), modifier = Modifier.size(20.dp))
                }
                Box(Modifier.weight(1f).padding(vertical = 10.dp), contentAlignment = Alignment.CenterStart) {
                    if (currentText.isEmpty()) {
                        Text(
                            stringResource(R.string.composer_hint, thread.projectName),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    BasicTextField(
                        value = currentText,
                        onValueChange = { text ->
                            if (voiceState is VoicePromptState.Review) vm.mutate { vm.voice.edit(text) } else vm.setDraft(text)
                        },
                        textStyle = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurface),
                        cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                // Push-to-talk: press records, release transcribes; the transcript is reviewed, never auto-sent.
                val holdToTalkDesc = stringResource(R.string.voice_hold)
                Box(
                    Modifier
                        .sizeIn(minWidth = 44.dp, minHeight = 44.dp)
                        .semantics { contentDescription = holdToTalkDesc }
                        .pointerInput(Unit) {
                            detectTapGestures(onPress = {
                                vm.mutate { vm.voice.press() }
                                tryAwaitRelease()
                                vm.mutate { vm.voice.release() }
                            })
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(TammaIcons.Mic, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
                }
                FilledIconButton(
                    onClick = {
                        val reviewed = vm.voice.confirm()
                        if (reviewed != null) {
                            vm.setDraft(reviewed)
                            vm.sendDraft(PromptSource.Voice)
                        } else {
                            vm.sendDraft()
                        }
                    },
                    shape = CircleShape,
                    enabled = vm.session.orcDraft.isNotBlank() || voiceState is VoicePromptState.Review,
                ) {
                    Icon(TammaIcons.Send, contentDescription = stringResource(if (online) R.string.composer_send else R.string.composer_queue), modifier = Modifier.size(18.dp))
                }
            }
        }
    }
}

/** 0–100 dial; shows the daemon's value and a separate pending edit (never optimistic). */
@Composable
fun AutonomyDialControl(vm: CompanionViewModel) {
    vm.version
    val dial = vm.orc.dialView()
    Column(Modifier.fillMaxWidth().padding(horizontal = 8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("${stringResource(R.string.dial_title)} · ${dial.value}", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
            dial.pendingValue?.let { Text(stringResource(R.string.dial_pending, it), style = MaterialTheme.typography.labelMedium) }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = { vm.setDial(dial.value - 1) }, enabled = dial.disabledReason == null && dial.value > AutonomyDial.MIN) {
                Text("−", style = MaterialTheme.typography.titleLarge)
            }
            // Read-only meter: each change is one audited ±1 `policy.dial.set` command.
            LinearProgressIndicator(
                progress = { (dial.value - AutonomyDial.MIN).toFloat() / (AutonomyDial.MAX - AutonomyDial.MIN) },
                modifier = Modifier.weight(1f).semantics { stateDescription = dial.effectLine },
            )
            IconButton(onClick = { vm.setDial(dial.value + 1) }, enabled = dial.disabledReason == null && dial.value < AutonomyDial.MAX) {
                Text("+", style = MaterialTheme.typography.titleLarge)
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            dial.ticks.forEach { t -> Chip(if (t.alwaysEscalate) "${t.label}: always you" else "${t.label} ≥ ${t.allowedFrom}", emphasis = t.alwaysEscalate) }
        }
        val footerText = when {
            dial.disabledReason == null -> dial.effectLine
            dial.pendingValue != null -> stringResource(R.string.dial_confirming_reason)
            else -> stringResource(R.string.dial_offline_reason)
        }
        Text(footerText, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
