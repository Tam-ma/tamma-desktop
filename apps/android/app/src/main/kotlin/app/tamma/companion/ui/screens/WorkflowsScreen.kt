package app.tamma.companion.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.foldable.DiffCursor
import app.tamma.companion.domain.surfaces.LineKind
import app.tamma.companion.domain.surfaces.StageStatus
import app.tamma.companion.domain.surfaces.StopFlow
import app.tamma.companion.domain.surfaces.WorkflowFormat
import app.tamma.companion.domain.surfaces.WorkflowState
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.theme.QuietStudio

@Composable
fun WorkflowList(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("${vm.workflows.workflows.size} workflows · ${vm.route.label}") }
        if (vm.workflows.workflows.isEmpty()) {
            item {
                SectionHeader(
                    stringResource(if (vm.route.online) R.string.workflows_empty else R.string.workflows_offline),
                )
            }
        }
        items(vm.workflows.workflows, key = { it.id }) { w ->
            QuietCard(Modifier.clickable { vm.openDiff(w.id, w.phase) }) {
                Text(w.title, style = MaterialTheme.typography.titleMedium)
                Text("${w.state.label} · ${w.phase} · ${WorkflowFormat.progress(w)}", style = MaterialTheme.typography.bodyMedium)
                if (w.providerChain.isNotEmpty()) {
                    Text(WorkflowFormat.providerChain(w), style = MaterialTheme.typography.bodySmall)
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
            text = { Text(flow.body) },
            confirmButton = { TextButton(onClick = { vm.confirmWorkflowStop(target.id) }) { Text(stringResource(R.string.workflow_stop_confirm), color = QuietStudio.Danger) } },
            dismissButton = { TextButton(onClick = { vm.mutate { vm.workflows.cancelStop() } }) { Text(stringResource(R.string.workflow_keep_running)) } },
        )
        is StopFlow.Unreachable -> AlertDialog(
            onDismissRequest = { vm.mutate { vm.workflows.cancelStop() } },
            title = { Text(target.title) },
            text = { Text(flow.reason) },
            confirmButton = { TextButton(onClick = { vm.mutate { vm.workflows.cancelStop() } }) { Text(stringResource(R.string.cancel)) } },
        )
        else -> Unit
    }
}

/** Summary-first diff reader; restores the exact scroll position across folds. */
@Composable
fun DiffReader(vm: CompanionViewModel, cursor: DiffCursor, modifier: Modifier = Modifier) {
    vm.version
    val pager = vm.diffPager ?: run {
        val message = when {
            vm.diffLoading -> "Loading worktree diff…"
            vm.diffError != null -> "Could not load worktree diff (${vm.diffError})."
            else -> "No worktree diff available."
        }
        SectionHeader(message, modifier)
        return
    }
    val listState = rememberLazyListState(initialFirstVisibleItemIndex = cursor.fileIndex, initialFirstVisibleItemScrollOffset = cursor.scrollOffsetPx)
    LaunchedEffect(listState) {
        snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
            .collect { (i, o) -> vm.onDiffScroll(i, o) }
    }
    LazyColumn(modifier.fillMaxSize(), state = listState) {
        item { SectionHeader("${pager.diff.turnLabel} · ${pager.diff.totals}") }
        items(pager.diff.files, key = { it.fileId }) { f ->
            val st = pager.file(f.fileId)
            QuietCard(Modifier.clickable { vm.mutate { pager.toggle(f.fileId) } }) {
                Text(f.path, style = MaterialTheme.typography.bodySmall)
                Text("+${f.additions} −${f.deletions}", style = MaterialTheme.typography.labelMedium)
                if (st.expanded) {
                    st.hunks.forEach { h ->
                        Text(h.header, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        h.lines.forEach { l ->
                            val color = when (l.kind) {
                                LineKind.Add -> MaterialTheme.colorScheme.primary
                                LineKind.Del -> MaterialTheme.colorScheme.error
                                LineKind.Ctx -> MaterialTheme.colorScheme.onSurface
                            }
                            val sign = when (l.kind) { LineKind.Add -> "+"; LineKind.Del -> "−"; LineKind.Ctx -> " " }
                            Text("$sign ${l.text}", style = MaterialTheme.typography.bodySmall, color = color, modifier = Modifier.fillMaxWidth())
                        }
                    }
                    st.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    if (st.hasMore) TextButton(onClick = { vm.mutate { pager.loadMore(f.fileId) } }) { Text(stringResource(R.string.diff_load_more)) }
                }
            }
        }
    }
}
