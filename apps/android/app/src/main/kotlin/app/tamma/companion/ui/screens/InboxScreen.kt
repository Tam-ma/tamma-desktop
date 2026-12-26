package app.tamma.companion.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.surfaces.CardStatus
import app.tamma.companion.domain.surfaces.DecisionCardView
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.WorkflowState
import app.tamma.companion.domain.transport.UserFacingErrors
import app.tamma.companion.reading.ReadingRoom
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.theme.QuietStudio

/**
 * Polished Inbox home: decisions float to the top with a coloured status word at row end,
 * small grey monospace `subject · workstation` metadata, a visible "Unsent — sends on reconnect"
 * section backed by the offline queue, and collapsed Snoozed / Settled disclosures.
 */
@Composable
fun InboxList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val palette = QuietStudio.statusPalette()
    val computerName = vm.computerDisplayName(stringResource(R.string.your_computer))
    val allCards = vm.inbox.view()
    val snoozedIds = vm.snoozedDecisionIds

    val pendingCards = allCards.filter {
        it.status in setOf(CardStatus.Pending, CardStatus.Submitting, CardStatus.Queued) && it.card.id !in snoozedIds
    }
    val snoozedCards = allCards.filter { it.card.id in snoozedIds && it.status == CardStatus.Pending }
    val settledCards = allCards.filter {
        it.status in setOf(CardStatus.Applied, CardStatus.Resolved, CardStatus.ResolvedElsewhere, CardStatus.Failed)
    }
    val activeWorkflows = vm.workflows.workflows.filter {
        it.state in setOf(WorkflowState.Running, WorkflowState.WaitingInput, WorkflowState.Escalated)
    }
    val unsentQueue = vm.session.queue.items.filter { !it.state.terminal }
    val bulk = pendingCards.count { it.bulkSelectable }

    var snoozedExpanded by rememberSaveable { mutableStateOf(false) }
    var settledExpanded by rememberSaveable { mutableStateOf(false) }
    var menuOpen by rememberSaveable { mutableStateOf(false) }

    LazyColumn(modifier.fillMaxSize()) {
        item {
            InboxHeader(
                vm = vm,
                menuOpen = menuOpen,
                onMenuToggle = { menuOpen = !menuOpen },
                onMenuDismiss = { menuOpen = false },
            )
        }

        if (bulk > 1) {
            item {
                FilledTonalButton(
                    onClick = vm::bulkApprove,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                ) {
                    Text(stringResource(R.string.action_bulk_approve, bulk))
                }
            }
        }

        if (pendingCards.isEmpty() && activeWorkflows.isEmpty() && unsentQueue.isEmpty()) {
            item {
                SectionHeader(
                    if (vm.route.online) stringResource(R.string.inbox_empty) else "${stringResource(R.string.inbox_empty)} · ${routeLabel(vm.route.route)}",
                )
            }
        }

        items(pendingCards, key = { it.card.id }) { card ->
            InboxDecisionRow(
                view = card,
                machineLabel = computerName,
                selected = vm.session.selectedDecisionId == card.card.id,
                approvalColor = palette.approval,
                onOpen = { vm.selectDecision(card.card.id) },
            )
        }

        items(activeWorkflows, key = { "wf-${it.id}" }) { w ->
            val (statusWord, statusColor) = when (w.state) {
                WorkflowState.Running -> stringResource(R.string.status_working) to palette.working
                WorkflowState.WaitingInput -> stringResource(R.string.status_input) to palette.input
                WorkflowState.Escalated -> stringResource(R.string.status_approval) to palette.approval
                else -> stringResource(R.string.status_done) to palette.done
            }
            InboxRowSurface(selected = vm.session.diff?.workflowId == w.id, onClick = { vm.openDiff(w.id, w.phase) }) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        w.phase,
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f),
                    )
                    Text(statusWord, style = MaterialTheme.typography.labelMedium, color = statusColor)
                }
                Text(w.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text(
                    "${w.phase} · $computerName",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        if (unsentQueue.isNotEmpty()) {
            item { SectionHeader(stringResource(R.string.inbox_unsent_header)) }
            items(unsentQueue, key = { "unsent-${it.commandId}" }) { q ->
                UnsentQueueRow(q, computerName)
            }
        }

        if (snoozedCards.isNotEmpty()) {
            item {
                CollapsibleSectionRow(
                    title = stringResource(R.string.inbox_snoozed, snoozedCards.size),
                    expanded = snoozedExpanded,
                    onToggle = { snoozedExpanded = !snoozedExpanded },
                )
            }
            if (snoozedExpanded) {
                items(snoozedCards, key = { "snoozed-${it.card.id}" }) { card ->
                    InboxDecisionRow(
                        view = card,
                        machineLabel = computerName,
                        selected = vm.session.selectedDecisionId == card.card.id,
                        approvalColor = MaterialTheme.colorScheme.onSurfaceVariant,
                        onOpen = { vm.selectDecision(card.card.id) },
                    )
                }
            }
        }

        if (settledCards.isNotEmpty()) {
            item {
                CollapsibleSectionRow(
                    title = stringResource(R.string.inbox_settled, settledCards.size),
                    expanded = settledExpanded,
                    onToggle = { settledExpanded = !settledExpanded },
                )
            }
            if (settledExpanded) {
                items(settledCards, key = { "settled-${it.card.id}" }) { card ->
                    InboxDecisionRow(
                        view = card,
                        machineLabel = computerName,
                        selected = vm.session.selectedDecisionId == card.card.id,
                        approvalColor = palette.done,
                        onOpen = { vm.selectDecision(card.card.id) },
                    )
                }
            }
        }
    }
}

@Composable
private fun InboxHeader(
    vm: CompanionViewModel,
    menuOpen: Boolean,
    onMenuToggle: () -> Unit,
    onMenuDismiss: () -> Unit,
) {
    val palette = QuietStudio.statusPalette()
    val dotColor = when (vm.route.route) {
        RouteKind.Lan, RouteKind.Tailscale, RouteKind.Tunnel -> palette.done
        RouteKind.Relay -> palette.working
        RouteKind.Offline -> MaterialTheme.colorScheme.onSurfaceVariant
    }
    Row(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(stringResource(R.string.app_name), style = MaterialTheme.typography.titleLarge)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(dotColor))
                val subtitle = if (vm.pairedHostId != null) {
                    "${vm.computerDisplayName(stringResource(R.string.your_computer))} · ${routeLabel(vm.route.route)}"
                } else {
                    routeLabel(vm.route.route)
                }
                Text(
                    subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Box {
            Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surface) {
                IconButton(onClick = onMenuToggle) {
                    Icon(TammaIcons.MoreHoriz, contentDescription = stringResource(R.string.nav_settings))
                }
            }
            DropdownMenu(expanded = menuOpen, onDismissRequest = onMenuDismiss) {
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.settings_reconnect)) },
                    onClick = {
                        onMenuDismiss()
                        vm.reconnectNow()
                    },
                )
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.nav_settings)) },
                    onClick = {
                        onMenuDismiss()
                        vm.select(CompanionSurface.Settings)
                    },
                )
            }
        }
    }
}

@Composable
private fun InboxRowSurface(
    selected: Boolean,
    escalated: Boolean = false,
    onClick: () -> Unit,
    content: @Composable () -> Unit,
) {
    val bg = if (selected) MaterialTheme.colorScheme.primary.copy(alpha = 0.12f) else MaterialTheme.colorScheme.surface
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 4.dp)
            .clip(RoundedCornerShape(16.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
        color = bg,
        border = if (escalated) androidx.compose.foundation.BorderStroke(1.5.dp, QuietStudio.Amber) else null,
    ) {
        Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            content()
        }
    }
}

@Composable
private fun InboxDecisionRow(
    view: DecisionCardView,
    machineLabel: String,
    selected: Boolean,
    approvalColor: Color,
    onOpen: () -> Unit,
) {
    val escalated = view.card.alwaysEscalateClass != null
    val statusText = when (view.status) {
        CardStatus.Pending -> stringResource(R.string.status_approval)
        CardStatus.Submitting -> stringResource(R.string.status_working)
        CardStatus.Queued -> stringResource(R.string.inbox_sends_on_reconnect)
        CardStatus.Applied, CardStatus.Resolved -> stringResource(R.string.status_done)
        CardStatus.ResolvedElsewhere -> stringResource(R.string.status_resolved_elsewhere)
        CardStatus.Failed -> stringResource(R.string.status_failed)
    }
    InboxRowSurface(selected = selected, escalated = escalated, onClick = onOpen) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Row(
                Modifier.weight(1f),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (escalated) {
                    Icon(TammaIcons.Escalate, contentDescription = null, tint = approvalColor, modifier = Modifier.size(16.dp))
                }
                Text(
                    view.card.source.label,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Text(statusText, style = MaterialTheme.typography.labelMedium, color = approvalColor)
        }
        Text(view.card.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Text(
            "${view.card.subject} · $machineLabel",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        view.notice?.let { rawNotice ->
            val displayNotice = if (view.noticeIsAlert && rawNotice.startsWith("Failed:")) {
                UserFacingErrors.fromRaw(rawNotice.removePrefix("Failed:").trim()).message
            } else {
                rawNotice
            }
            Text(
                displayNotice,
                style = MaterialTheme.typography.labelMedium,
                color = if (view.noticeIsAlert) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun UnsentQueueRow(item: QueueItem, machineLabel: String) {
    val kindLabel = stringResource(
        when (item.kind) {
            CommandKind.OrcPrompt -> R.string.kind_message
            CommandKind.OrcSubThreadIntervene -> R.string.kind_reply
            CommandKind.DecisionRespond -> R.string.kind_decision
            else -> R.string.kind_update
        },
    )
    val statusLabel = queueStateLabel(item.state, item.heldByRelay)
    Surface(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surface,
    ) {
        Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    kindLabel,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f),
                )
                Text(statusLabel, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Text(item.text, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
            Text(
                machineLabel,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun CollapsibleSectionRow(title: String, expanded: Boolean, onToggle: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(onClick = onToggle).padding(horizontal = 16.dp, vertical = 10.dp)) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(title, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
            Icon(
                if (expanded) TammaIcons.ChevronDown else TammaIcons.ChevronRight,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(18.dp),
            )
        }
        HorizontalDivider(Modifier.padding(top = 8.dp), color = MaterialTheme.colorScheme.outline.copy(alpha = 0.4f))
    }
}

/** Full card with actions (detail pane / compact detail). */
@Composable
fun DecisionDetail(vm: CompanionViewModel, decisionId: String, modifier: Modifier = Modifier) {
    vm.version
    val view = vm.inbox.view().firstOrNull { it.card.id == decisionId }
    if (view == null) {
        SectionHeader(stringResource(R.string.detail_placeholder), modifier)
        return
    }
    val isSnoozed = decisionId in vm.snoozedDecisionIds
    Column(modifier.fillMaxSize().padding(vertical = 8.dp)) {
        QuietCard(escalated = view.card.alwaysEscalateClass != null) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(view.card.title, style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
                if (view.status == CardStatus.Pending) {
                    TextButton(onClick = { vm.toggleSnoozeDecision(decisionId) }) {
                        Text(stringResource(if (isSnoozed) R.string.inbox_unsnooze_action else R.string.inbox_snooze_action))
                    }
                }
            }
            Text(view.card.whyLine, style = MaterialTheme.typography.bodyMedium)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) { view.chips.forEach { Chip(it) } }
            view.card.agreement?.let { LinearProgressIndicator(progress = { it.fraction }, modifier = Modifier.fillMaxWidth()) }
        }
        if (view.card.source.name == "Lawh") {
            ReadingRoom(
                html = "<article><h1>${view.card.title.escapeHtml()}</h1><p>${view.card.whyLine.escapeHtml()}</p></article>",
                modifier = Modifier.fillMaxWidth().weight(1f).padding(12.dp),
            )
        } else {
            Spacer(Modifier.weight(1f))
        }
        DecisionActions(vm, view)
    }
}

/** Decision controls — also hosted below the hinge in tabletop posture. */
@Composable
fun DecisionActions(vm: CompanionViewModel, view: DecisionCardView) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        view.notice?.let { rawNotice ->
            if (view.noticeIsAlert && rawNotice.startsWith("Failed:")) {
                FriendlyErrorBanner(
                    error = UserFacingErrors.fromRaw(rawNotice.removePrefix("Failed:").trim()),
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                )
            } else {
                Text(
                    rawNotice,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    color = if (view.noticeIsAlert) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface,
                )
            }
        }
        if (view.card.alwaysEscalateClass != null) {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.clickable { vm.acknowledge(view.card.id) }) {
                Checkbox(checked = view.acknowledged, onCheckedChange = { vm.acknowledge(view.card.id) })
                Text(stringResource(R.string.action_acknowledge))
            }
        }
        val enabled = view.blockReason == null
        view.blockReason?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        val computerOnly = view.card.computerOnlyKind
        if (computerOnly != null) {
            var changeNote by rememberSaveable(view.card.id) { mutableStateOf("") }
            Text(
                stringResource(R.string.action_approve_on_computer),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            OutlinedTextField(
                value = changeNote,
                onValueChange = { changeNote = it },
                label = { Text(stringResource(R.string.action_change_note_hint)) },
                enabled = enabled,
                singleLine = false,
                maxLines = 3,
                modifier = Modifier.fillMaxWidth(),
            )
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                FilledTonalButton(
                    onClick = {
                        vm.requestChanges(view.card.id, changeNote)
                        changeNote = ""
                    },
                    enabled = enabled,
                    modifier = Modifier.weight(1f),
                ) {
                    Text(stringResource(R.string.action_ask_for_change))
                }
                OutlinedButton(
                    onClick = { vm.respond(view.card.id, DecisionResponse.Reject(null)) },
                    enabled = enabled,
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(TammaIcons.Close, contentDescription = null)
                    Text(stringResource(R.string.action_decline_or_stop), Modifier.padding(start = 8.dp))
                }
            }
        } else if (view.card.isVote) {
            view.card.options.forEach { option ->
                OutlinedButton(onClick = { vm.respond(view.card.id, DecisionResponse.Vote(option.id)) }, enabled = enabled, modifier = Modifier.fillMaxWidth()) {
                    Text(option.label)
                }
            }
        } else {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = { vm.respond(view.card.id, DecisionResponse.Approve) }, enabled = enabled, modifier = Modifier.weight(1f)) {
                    Icon(TammaIcons.Check, contentDescription = null)
                    Text(stringResource(R.string.action_approve), Modifier.padding(start = 8.dp))
                }
                OutlinedButton(onClick = { vm.respond(view.card.id, DecisionResponse.Reject(null)) }, enabled = enabled, modifier = Modifier.weight(1f)) {
                    Icon(TammaIcons.Close, contentDescription = null)
                    Text(stringResource(R.string.action_reject), Modifier.padding(start = 8.dp))
                }
            }
        }
    }
}

internal fun String.escapeHtml(): String = buildString {
    for (c in this@escapeHtml) {
        when (c) {
            '<' -> append("&lt;")
            '>' -> append("&gt;")
            '&' -> append("&amp;")
            '"' -> append("&quot;")
            '\'' -> append("&#39;")
            else -> append(c)
        }
    }
}
