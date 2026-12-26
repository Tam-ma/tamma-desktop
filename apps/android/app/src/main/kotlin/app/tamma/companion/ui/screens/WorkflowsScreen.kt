package app.tamma.companion.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.foldable.DiffCursor
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.LineKind
import app.tamma.companion.domain.surfaces.StageStatus
import app.tamma.companion.domain.surfaces.StopFlow
import app.tamma.companion.domain.surfaces.WorkflowFormat
import app.tamma.companion.domain.surfaces.WorkflowState
import app.tamma.companion.domain.transport.UserFacingErrors
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.theme.QuietStudio

@Composable
fun WorkflowList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val palette = QuietStudio.statusPalette()
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("${stringResource(R.string.workflows_count, vm.workflows.workflows.size)} · ${routeLabel(vm.route.route)}") }
        if (vm.workflows.workflows.isEmpty()) {
            item {
                SectionHeader(
                    stringResource(if (vm.route.online) R.string.workflows_empty else R.string.workflows_offline),
                )
            }
        }
        items(vm.workflows.workflows, key = { it.id }) { w ->
            val statusColor = when (w.state) {
                WorkflowState.Running -> palette.working
                WorkflowState.WaitingInput -> palette.input
                WorkflowState.Escalated -> palette.approval
                WorkflowState.Done -> palette.done
                WorkflowState.Error -> MaterialTheme.colorScheme.error
                WorkflowState.Suspended -> MaterialTheme.colorScheme.onSurfaceVariant
            }
            QuietCard(Modifier.clickable { vm.openDiff(w.id, w.phase) }) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Text(w.title, style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(w.state.label, style = MaterialTheme.typography.labelMedium, color = statusColor)
                }
                Text("${w.phase} · ${WorkflowFormat.progress(w)}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                w.providerChain.lastOrNull()?.let { activeModel ->
                    val failoverSuffix = if (w.failovers > 0) " · ${stringResource(R.string.workflow_switched, w.failovers)}" else ""
                    Text("$activeModel$failoverSuffix", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    w.stages.forEach { s -> Chip(s.name, emphasis = s.status == StageStatus.Active) }
                }
                WorkflowFormat.prStatus(w)?.let { Text(it.label, style = MaterialTheme.typography.labelMedium) }
                if (w.state == WorkflowState.Running) {
                    OutlinedButton(onClick = { vm.mutate { vm.workflows.requestStop(w.id) } }) {
                        Icon(TammaIcons.Stop, contentDescription = null)
                        Text(stringResource(R.string.workflow_stop), Modifier.padding(start = 8.dp))
                    }
                }
            }
        }
    }
    StopDialog(vm)
}

@Composable
private fun StopDialog(vm: CompanionViewModel) {
    val flow = vm.workflows.stop
    val target = vm.workflows.workflows.firstOrNull { it.state == WorkflowState.Running } ?: return
    when (flow) {
        is StopFlow.Confirming -> AlertDialog(
            onDismissRequest = { vm.mutate { vm.workflows.cancelStop() } },
            title = { Text(flow.title) },
            text = { Text(stringResource(R.string.workflow_stop_body)) },
            confirmButton = { TextButton(onClick = { vm.confirmWorkflowStop(target.id) }) { Text(stringResource(R.string.workflow_stop_confirm), color = QuietStudio.Danger) } },
            dismissButton = { TextButton(onClick = { vm.mutate { vm.workflows.cancelStop() } }) { Text(stringResource(R.string.workflow_keep_running)) } },
        )
        is StopFlow.Unreachable -> AlertDialog(
            onDismissRequest = { vm.mutate { vm.workflows.cancelStop() } },
            title = { Text(target.title) },
            text = { FriendlyErrorBanner(UserFacingErrors.fromCode("REMOTE.LIVE_ONLY", flow.reason)) },
            confirmButton = { TextButton(onClick = { vm.mutate { vm.workflows.cancelStop() } }) { Text(stringResource(R.string.cancel)) } },
        )
        else -> Unit
    }
}

/**
 * Summary-first diff reader:
 * - Collapsible per-file rounded cards with `−del +add` counts and viewed checkboxes.
 * - Line-numbered diff rows with WCAG AA red/green background tints.
 * - One sticky bottom decision card carrying summary + Request changes / Approve mapped to `task.respond`.
 * - Restores the exact scroll position across folds.
 */
@Composable
fun DiffReader(vm: CompanionViewModel, cursor: DiffCursor, modifier: Modifier = Modifier) {
    vm.version
    val palette = QuietStudio.statusPalette()
    val pager = vm.diffPager
    if (pager == null) {
        when {
            vm.diffLoading -> SectionHeader(stringResource(R.string.diff_loading_initial), modifier)
            vm.diffError != null -> Box(modifier.fillMaxWidth().padding(16.dp)) {
                FriendlyErrorBanner(
                    error = UserFacingErrors.fromRaw(vm.diffError),
                    actionLabel = stringResource(R.string.diff_retry),
                    onAction = { vm.openDiff(cursor.workflowId, cursor.turnId) },
                )
            }
            else -> SectionHeader(stringResource(R.string.diff_empty), modifier)
        }
        return
    }
    val listState = rememberLazyListState(initialFirstVisibleItemIndex = cursor.fileIndex, initialFirstVisibleItemScrollOffset = cursor.scrollOffsetPx)
    LaunchedEffect(listState) {
        snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
            .collect { (i, o) -> vm.onDiffScroll(i, o) }
    }

    var requestChangesDialogOpen by rememberSaveable(cursor.workflowId) { mutableStateOf(false) }
    var feedbackText by rememberSaveable(cursor.workflowId) { mutableStateOf("") }
    val pendingDecision = vm.pendingDecisionForWorkflow(cursor.workflowId)
    val totalAdds = pager.diff.files.sumOf { it.additions }
    val totalDels = pager.diff.files.sumOf { it.deletions }

    Column(modifier.fillMaxSize()) {
        // Header: turn label + coloured +add −del totals
        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp)) {
            Text(pager.diff.turnLabel, style = MaterialTheme.typography.titleMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("+$totalAdds", style = MaterialTheme.typography.bodySmall, color = palette.done)
                Text("−$totalDels", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                Text("· ${stringResource(R.string.diff_files_count, pager.diff.files.size)}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.35f))

        LazyColumn(Modifier.weight(1f).fillMaxWidth(), state = listState) {
            items(pager.diff.files, key = { it.fileId }) { f ->
                val st = pager.file(f.fileId)
                val viewed = f.fileId in vm.viewedDiffFiles
                val viewedDesc = stringResource(R.string.diff_viewed)
                Surface(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 5.dp),
                    shape = RoundedCornerShape(16.dp),
                    color = MaterialTheme.colorScheme.surface,
                ) {
                    Column(Modifier.fillMaxWidth()) {
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .clickable { vm.toggleDiffFile(f.fileId) }
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Icon(
                                if (st.expanded) TammaIcons.ChevronDown else TammaIcons.ChevronRight,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.size(18.dp),
                            )
                            Text(
                                f.path,
                                style = MaterialTheme.typography.bodySmall,
                                modifier = Modifier.weight(1f),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text("−${f.deletions}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                            Text("+${f.additions}", style = MaterialTheme.typography.bodySmall, color = palette.done)
                            Checkbox(
                                checked = viewed,
                                onCheckedChange = { vm.toggleDiffFileViewed(f.fileId) },
                                modifier = Modifier.semantics { contentDescription = "$viewedDesc ${f.path}" },
                            )
                        }
                        if (st.expanded) {
                            HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.3f))
                            st.hunks.forEach { h ->
                                Text(
                                    h.header,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
                                )
                                h.lines.forEach { l ->
                                    val rowBg = when (l.kind) {
                                        LineKind.Add -> palette.diffAddBg
                                        LineKind.Del -> palette.diffDelBg
                                        LineKind.Ctx -> Color.Transparent
                                    }
                                    val rowFg = when (l.kind) {
                                        LineKind.Add -> palette.diffAddFg
                                        LineKind.Del -> palette.diffDelFg
                                        LineKind.Ctx -> MaterialTheme.colorScheme.onSurface
                                    }
                                    val sign = when (l.kind) {
                                        LineKind.Add -> "+"
                                        LineKind.Del -> "−"
                                        LineKind.Ctx -> " "
                                    }
                                    val lineNo = (l.newNo ?: l.oldNo)?.toString().orEmpty()
                                    Row(
                                        Modifier.fillMaxWidth().background(rowBg).padding(horizontal = 10.dp, vertical = 1.dp),
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Text(
                                            lineNo,
                                            style = MaterialTheme.typography.bodySmall,
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            modifier = Modifier.widthIn(min = 28.dp),
                                        )
                                        Text(
                                            "$sign ${l.text}",
                                            style = MaterialTheme.typography.bodySmall,
                                            color = rowFg,
                                            modifier = Modifier.weight(1f),
                                        )
                                    }
                                }
                            }
                            if (st.loading) {
                                Row(
                                    Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                                    Text(
                                        stringResource(R.string.diff_loading),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                            st.error?.let { errMsg ->
                                FriendlyErrorBanner(
                                    error = UserFacingErrors.fromRaw(errMsg),
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                                    actionLabel = stringResource(R.string.diff_retry),
                                    onAction = { vm.loadMoreDiffHunks(f.fileId) },
                                )
                            }
                            if (!st.loading && st.error == null && st.hasMore) {
                                TextButton(onClick = { vm.loadMoreDiffHunks(f.fileId) }, modifier = Modifier.padding(horizontal = 8.dp)) {
                                    Text(stringResource(R.string.diff_load_more))
                                }
                            }
                        }
                    }
                }
            }
        }

        // Sticky bottom decision card: summary + Request changes / Approve mapping to `task.respond`.
        Surface(
            modifier = Modifier.fillMaxWidth().padding(12.dp),
            shape = RoundedCornerShape(20.dp),
            color = MaterialTheme.colorScheme.surface,
            tonalElevation = 4.dp,
            shadowElevation = 4.dp,
        ) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                val decisionTitle = pendingDecision?.card?.title ?: stringResource(R.string.diff_no_pending_decision)
                Text(decisionTitle, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(stringResource(R.string.diff_files_count, pager.diff.files.size), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text("+$totalAdds", style = MaterialTheme.typography.bodySmall, color = palette.done)
                    Text("−$totalDels", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    Text("· ${stringResource(R.string.diff_viewed_count, vm.viewedDiffFiles.size, pager.diff.files.size)}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (pendingDecision != null) {
                    val actionable = pendingDecision.blockReason == null && vm.route.online
                    val computerOnly = pendingDecision.card.computerOnlyKind
                    if (computerOnly != null) {
                        Text(
                            "${computerOnly.label} · ${stringResource(R.string.action_approve_on_computer)}",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        OutlinedButton(
                            onClick = { requestChangesDialogOpen = true },
                            enabled = actionable,
                            modifier = Modifier.weight(1f),
                            shape = RoundedCornerShape(24.dp),
                        ) {
                            Text(stringResource(R.string.diff_request_changes))
                        }
                        if (computerOnly != null) {
                            OutlinedButton(
                                onClick = { vm.respond(pendingDecision.card.id, DecisionResponse.Reject(null)) },
                                enabled = actionable,
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(24.dp),
                            ) {
                                Text(stringResource(R.string.action_decline_or_stop))
                            }
                        } else {
                            Button(
                                onClick = { vm.respond(pendingDecision.card.id, DecisionResponse.Approve) },
                                enabled = actionable,
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(24.dp),
                            ) {
                                Text(stringResource(R.string.action_approve))
                            }
                        }
                    }
                }
            }
        }
    }

    if (requestChangesDialogOpen && pendingDecision != null) {
        AlertDialog(
            onDismissRequest = { requestChangesDialogOpen = false },
            title = { Text(stringResource(R.string.diff_request_changes)) },
            text = {
                OutlinedTextField(
                    value = feedbackText,
                    onValueChange = { feedbackText = it },
                    label = { Text(stringResource(R.string.diff_request_changes_hint)) },
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        vm.requestChanges(pendingDecision.card.id, feedbackText)
                        feedbackText = ""
                        requestChangesDialogOpen = false
                    },
                    enabled = feedbackText.isNotBlank(),
                ) {
                    Text(stringResource(R.string.diff_request_changes))
                }
            },
            dismissButton = {
                TextButton(onClick = { requestChangesDialogOpen = false }) { Text(stringResource(R.string.cancel)) }
            },
        )
    }
}

/** Wide-screen inspector column showing changed files, +/- stats, and viewed status. */
@Composable
fun ChangedFilesInspector(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val palette = QuietStudio.statusPalette()
    val pager = vm.diffPager
    LazyColumn(modifier.fillMaxSize().padding(vertical = 8.dp)) {
        item {
            SectionHeader(
                "${stringResource(R.string.diff_changed_files)} (${pager?.diff?.files?.size ?: 0})",
            )
        }
        if (pager != null) {
            items(pager.diff.files, key = { "insp-${it.fileId}" }) { f ->
                val viewed = f.fileId in vm.viewedDiffFiles
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clickable { vm.toggleDiffFile(f.fileId) }
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            f.path,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (viewed) {
                            Icon(TammaIcons.Check, contentDescription = stringResource(R.string.diff_viewed), tint = palette.done, modifier = Modifier.size(16.dp))
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("+${f.additions}", style = MaterialTheme.typography.bodySmall, color = palette.done)
                        Text("−${f.deletions}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    }
                }
            }
        }
    }
}
