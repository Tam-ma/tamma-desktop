package app.tamma.companion.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.DecisionCardView
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.reading.ReadingRoom
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.theme.QuietStudio

@Composable
fun InboxList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val cards = vm.inbox.view()
    val bulk = cards.count { it.bulkSelectable }
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("${vm.inbox.pendingCount} pending · ${vm.route.label}") }
        if (bulk > 1) {
            item {
                FilledTonalButton(onClick = vm::bulkApprove, modifier = Modifier.padding(horizontal = 12.dp)) {
                    Text(stringResource(R.string.action_bulk_approve, bulk))
                }
            }
        }
        if (cards.isEmpty()) item { SectionHeader(stringResource(R.string.inbox_empty)) }
        items(cards, key = { it.card.id }) { card ->
            DecisionSummaryCard(card, selected = vm.session.selectedDecisionId == card.card.id) { vm.selectDecision(card.card.id) }
        }
    }
}

@Composable
private fun DecisionSummaryCard(view: DecisionCardView, selected: Boolean, onOpen: () -> Unit) {
    val escalated = view.card.alwaysEscalateClass != null
    QuietCard(Modifier.clickable(onClick = onOpen), escalated = escalated) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (escalated) Icon(TammaIcons.Escalate, contentDescription = null, tint = QuietStudio.Amber, modifier = Modifier.size(20.dp))
            Text(
                stringResource(if (escalated) R.string.always_escalate else R.string.decision_required),
                style = MaterialTheme.typography.labelMedium,
                color = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Text(view.card.title, style = MaterialTheme.typography.titleMedium)
        Text("${view.card.source.label} · ${view.card.subject}", style = MaterialTheme.typography.bodyMedium)
        view.notice?.let { Text(it, color = if (view.noticeIsAlert) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant) }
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
    Column(modifier.fillMaxSize().padding(vertical = 8.dp)) {
        QuietCard(escalated = view.card.alwaysEscalateClass != null) {
            Text(view.card.title, style = MaterialTheme.typography.titleLarge)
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
        view.notice?.let {
            Text(it, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }, color = if (view.noticeIsAlert) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface)
        }
        if (view.card.alwaysEscalateClass != null) {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.clickable { vm.acknowledge(view.card.id) }) {
                Checkbox(checked = view.acknowledged, onCheckedChange = { vm.acknowledge(view.card.id) })
                Text(stringResource(R.string.action_acknowledge))
            }
        }
        val enabled = view.blockReason == null
        view.blockReason?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        if (view.card.isVote) {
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
