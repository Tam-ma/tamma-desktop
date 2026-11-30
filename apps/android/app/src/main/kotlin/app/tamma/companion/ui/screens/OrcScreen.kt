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
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AssistChip
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.AutonomyDial
import app.tamma.companion.domain.surfaces.ComposerMode
import app.tamma.companion.domain.surfaces.PromptSource
import app.tamma.companion.domain.surfaces.Role
import app.tamma.companion.domain.surfaces.SubThreadStatus
import app.tamma.companion.domain.surfaces.VoicePromptState
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons

@Composable
fun OrcThreadList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("orc · ${vm.route.label}") }
        if (vm.orc.threads.isEmpty()) {
            item {
                SectionHeader(stringResource(if (vm.route.online) R.string.orc_empty else R.string.orc_offline))
            }
        }
        items(vm.orc.threads, key = { it.id }) { t ->
            val needs = t.subThreads.count { it.status == SubThreadStatus.NeedsIntervention }
            QuietCard(Modifier.clickable { vm.selectThread(t.projectId, t.id) }) {
                Text("orc · ${t.projectName}", style = MaterialTheme.typography.titleMedium)
                Text(t.messages.lastOrNull()?.text ?: "No messages yet", maxLines = 2, style = MaterialTheme.typography.bodyMedium)
                if (needs > 0) Chip("$needs need you", emphasis = true)
            }
        }
    }
}

/** Glanceable transcript (upper pane in tabletop). */
@Composable
fun OrcTranscript(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("orc · ${thread.projectName}") }
        items(vm.orc.messages(thread), key = { it.key }) { m ->
            Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp)) {
                Text(if (m.role == Role.Orc) "orc" else "you", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
                Text(m.text, style = MaterialTheme.typography.bodyMedium)
                m.delivery?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
            }
        }
        item {
            TextButton(onClick = { vm.mutate { vm.orc.toggleSubThreads(thread.id) } }) {
                Text("${stringResource(R.string.subthreads_toggle)}: ${vm.orc.summaryLine(thread)}")
            }
        }
        items(vm.orc.visibleSubThreads(thread), key = { "sub-" + it.id }) { s ->
            QuietCard(escalated = s.status == SubThreadStatus.NeedsIntervention) {
                Text(s.title, style = MaterialTheme.typography.titleMedium)
                Text(s.summary, style = MaterialTheme.typography.bodyMedium)
                s.question?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.tertiary) }
            }
        }
    }
}

/** Full thread: transcript plus controls (compact / dual-pane detail). */
@Composable
fun OrcThreadDetail(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    Column(modifier.fillMaxSize()) {
        OrcTranscript(vm, threadId, Modifier.weight(1f))
        OrcControls(vm, threadId)
    }
}

/** Composer + quick steer + Autonomy Dial (lower pane in tabletop). */
@Composable
fun OrcControls(vm: CompanionViewModel, threadId: String, modifier: Modifier = Modifier) {
    Column(modifier.fillMaxWidth().padding(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        QuickSteerBar(vm, threadId)
        OrcComposer(vm, threadId)
        AutonomyDialControl(vm)
    }
}

@Composable
fun QuickSteerBar(vm: CompanionViewModel, threadId: String) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    val steerBlocked = vm.orc.steerUnavailableReason(thread)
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

@Composable
fun OrcComposer(vm: CompanionViewModel, threadId: String) {
    vm.version
    val thread = vm.orc.threads.firstOrNull { it.id == threadId } ?: return
    val online = vm.route.online
    SingleChoiceSegmentedButtonRow {
        ComposerMode.entries.forEachIndexed { i, mode ->
            SegmentedButton(
                selected = vm.composerMode == mode,
                onClick = { vm.composerMode = mode },
                shape = SegmentedButtonDefaults.itemShape(i, ComposerMode.entries.size),
                enabled = mode == ComposerMode.Queue || vm.orc.steerUnavailableReason(thread) == null,
            ) { Text(stringResource(if (mode == ComposerMode.Queue) R.string.composer_mode_queue else R.string.composer_mode_steer)) }
        }
    }
    val voiceState = vm.voice.state
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(
            value = (voiceState as? VoicePromptState.Review)?.text ?: vm.session.orcDraft,
            onValueChange = { text ->
                if (voiceState is VoicePromptState.Review) vm.mutate { vm.voice.edit(text) } else vm.setDraft(text)
            },
            placeholder = { Text(stringResource(R.string.composer_hint, thread.projectName)) },
            supportingText = if (voiceState is VoicePromptState.Review) ({ Text(stringResource(R.string.voice_review)) }) else null,
            modifier = Modifier.weight(1f),
        )
        // Push-to-talk: press records, release transcribes; the transcript is reviewed, never auto-sent.
        Box(
            Modifier
                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                .semantics { contentDescription = "Hold to talk" }
                .pointerInput(Unit) {
                    detectTapGestures(onPress = {
                        vm.mutate { vm.voice.press() }
                        tryAwaitRelease()
                        vm.mutate { vm.voice.release() }
                    })
                },
            contentAlignment = Alignment.Center,
        ) { Icon(TammaIcons.Mic, contentDescription = null) }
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
            enabled = vm.session.orcDraft.isNotBlank() || voiceState is VoicePromptState.Review,
        ) {
            Icon(TammaIcons.Send, contentDescription = stringResource(if (online) R.string.composer_send else R.string.composer_queue))
        }
    }
}

/** 70–100 dial; shows the daemon's value and a separate pending edit (never optimistic). */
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
        Text(dial.disabledReason ?: dial.effectLine, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
