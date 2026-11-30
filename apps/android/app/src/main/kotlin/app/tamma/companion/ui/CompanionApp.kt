package app.tamma.companion.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.layout.AnimatedPane
import androidx.compose.material3.adaptive.layout.ListDetailPaneScaffold
import androidx.compose.material3.adaptive.layout.SupportingPaneScaffold
import androidx.compose.material3.adaptive.navigation.rememberListDetailPaneScaffoldNavigator
import androidx.compose.material3.adaptive.navigation.rememberSupportingPaneScaffoldNavigator
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteScaffold
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteType
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.foldable.AdaptiveLayoutState
import app.tamma.companion.domain.foldable.Destination
import app.tamma.companion.domain.foldable.NavigationChrome
import app.tamma.companion.domain.foldable.TabletopSlot
import app.tamma.companion.ui.fold.BookFoldScaffold
import app.tamma.companion.ui.fold.TabletopFoldScaffold
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.screens.AutonomyDialControl
import app.tamma.companion.ui.screens.ChangedFilesInspector
import app.tamma.companion.ui.screens.DecisionActions
import app.tamma.companion.ui.screens.DecisionDetail
import app.tamma.companion.ui.screens.DiffReader
import app.tamma.companion.ui.screens.InboxList
import app.tamma.companion.ui.screens.OrcComposer
import app.tamma.companion.ui.screens.OrcInspector
import app.tamma.companion.ui.screens.OrcThreadDetail
import app.tamma.companion.ui.screens.OrcThreadList
import app.tamma.companion.ui.screens.OrcTranscript
import app.tamma.companion.ui.screens.QuickSteerBar
import app.tamma.companion.ui.screens.QuotaLimits
import app.tamma.companion.ui.screens.SectionHeader
import app.tamma.companion.ui.screens.SettingsScreen
import app.tamma.companion.ui.screens.UsageAndSpend
import app.tamma.companion.ui.screens.WorkflowList
import app.tamma.companion.ui.theme.QuietStudioTheme

private val CompanionSurface.icon: ImageVector
    get() = when (this) {
        CompanionSurface.Inbox -> TammaIcons.Inbox
        CompanionSurface.Orc -> TammaIcons.Orc
        CompanionSurface.Workflows -> TammaIcons.Workflows
        CompanionSurface.Quotas -> TammaIcons.Quotas
        CompanionSurface.Settings -> TammaIcons.Settings
    }

private val CompanionSurface.labelRes: Int
    get() = when (this) {
        CompanionSurface.Inbox -> R.string.nav_inbox
        CompanionSurface.Orc -> R.string.nav_orc
        CompanionSurface.Workflows -> R.string.nav_workflows
        CompanionSurface.Quotas -> R.string.nav_quotas
        CompanionSurface.Settings -> R.string.nav_settings
    }

@Composable
fun CompanionApp(vm: CompanionViewModel) {
    vm.version
    QuietStudioTheme(dynamicColor = vm.dynamicColor) {
        Surface(color = MaterialTheme.colorScheme.background) {
            val layout = vm.layout ?: return@Surface
            NavigationSuiteScaffold(
                layoutType = if (layout.navigation == NavigationChrome.BottomBar) NavigationSuiteType.NavigationBar else NavigationSuiteType.NavigationRail,
                navigationSuiteItems = {
                    CompanionSurface.entries.forEach { s ->
                        item(
                            selected = vm.session.surface == s,
                            onClick = { vm.select(s) },
                            icon = { Icon(s.icon, contentDescription = null) },
                            label = { Text(stringResource(s.labelRes)) },
                        )
                    }
                },
            ) {
                when (layout) {
                    is AdaptiveLayoutState.CompactSinglePane -> CompactContent(vm)
                    is AdaptiveLayoutState.ExpandedDualPane -> ExpandedContent(vm, layout)
                    is AdaptiveLayoutState.BookPosture -> BookFoldScaffold(
                        layout,
                        start = { ListPane(vm) },
                        end = { DetailWithInspector(vm, showInspector = layout.rightPaneWidthDp >= 520) },
                    )
                    is AdaptiveLayoutState.TabletopPosture -> TabletopFoldScaffold(
                        layout,
                        upper = { TabletopUpper(vm, layout.upperSlots) },
                        lower = { TabletopLower(vm, layout.lowerSlots) },
                    )
                }
            }
            if (vm.paletteOpen) CommandPalette(vm)
        }
    }
}

/** Compact: exactly one destination — the deepest selection, with system back to the list. */
@Composable
private fun CompactContent(vm: CompanionViewModel) {
    val detail = vm.session.let { app.tamma.companion.domain.foldable.ContinuityController.detailFor(it) }
    BackHandler(enabled = detail != null) { vm.closeDetail() }
    if (detail == null) ListPane(vm) else DetailPane(vm)
}

/**
 * Unfolded flat / tablet: Material 3 Adaptive list-detail, adding a third
 * Inspector column ("Changed files" for diffs, sub-threads for `orc`) on wide
 * layouts (>= 900 dp) so wide screens show List + Detail + Inspector.
 * Quotas use the supporting-pane scaffold (limits main, usage & spend supporting).
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
private fun ExpandedContent(vm: CompanionViewModel, layout: AdaptiveLayoutState.ExpandedDualPane) {
    if (vm.session.surface == CompanionSurface.Quotas) {
        val nav = rememberSupportingPaneScaffoldNavigator()
        SupportingPaneScaffold(
            directive = nav.scaffoldDirective,
            value = nav.scaffoldValue,
            mainPane = { AnimatedPane { QuotaLimits(vm) } },
            supportingPane = { AnimatedPane { UsageAndSpend(vm) } },
        )
        return
    }
    val showInspector = layout.detailPaneWidthDp >= 520
    val nav = rememberListDetailPaneScaffoldNavigator<Any>()
    ListDetailPaneScaffold(
        directive = nav.scaffoldDirective,
        value = nav.scaffoldValue,
        listPane = { AnimatedPane { ListPane(vm) } },
        detailPane = { AnimatedPane { DetailWithInspector(vm, showInspector = showInspector) } },
    )
}

/** Detail pane with optional trailing Inspector column on wide / unfolded layouts. */
@Composable
private fun DetailWithInspector(vm: CompanionViewModel, showInspector: Boolean) {
    val d = app.tamma.companion.domain.foldable.ContinuityController.detailFor(vm.session)
    if (!showInspector || (d !is Destination.Diff && d !is Destination.Thread)) {
        DetailPane(vm)
        return
    }
    Row(Modifier.fillMaxSize()) {
        Box(Modifier.weight(1f).fillMaxHeight()) {
            DetailPane(vm)
        }
        VerticalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.35f))
        Box(Modifier.width(240.dp).fillMaxHeight()) {
            when (d) {
                is Destination.Diff -> ChangedFilesInspector(vm)
                is Destination.Thread -> OrcInspector(vm, d.threadId)
            }
        }
    }
}

@Composable
private fun ListPane(vm: CompanionViewModel) {
    when (vm.session.surface) {
        CompanionSurface.Inbox -> InboxList(vm)
        CompanionSurface.Orc -> OrcThreadList(vm)
        CompanionSurface.Workflows -> WorkflowList(vm)
        CompanionSurface.Quotas -> QuotaLimits(vm)
        CompanionSurface.Settings -> SettingsScreen(vm)
    }
}

@Composable
private fun DetailPane(vm: CompanionViewModel) {
    when (val d = app.tamma.companion.domain.foldable.ContinuityController.detailFor(vm.session)) {
        is Destination.Decision -> DecisionDetail(vm, d.decisionId)
        is Destination.Thread -> OrcThreadDetail(vm, d.threadId)
        is Destination.Diff -> DiffReader(vm, d.cursor)
        else -> when (vm.session.surface) {
            CompanionSurface.Quotas -> UsageAndSpend(vm)
            else -> Box(Modifier.fillMaxSize()) { SectionHeader(stringResource(R.string.detail_placeholder)) }
        }
    }
}

/** Above the hinge: live thread, Lawh decision artifact, turn diff, usage charts. */
@Composable
private fun TabletopUpper(vm: CompanionViewModel, slots: List<TabletopSlot>) {
    val s = vm.session
    val decisionId = s.selectedDecisionId
    val diff = s.diff
    val threadId = s.threadId
    Column(Modifier.fillMaxSize()) {
        when {
            TabletopSlot.LawhDecisionArtifact in slots && s.surface == CompanionSurface.Inbox && decisionId != null -> DecisionDetail(vm, decisionId)
            TabletopSlot.TurnDiff in slots && s.surface == CompanionSurface.Workflows && diff != null -> DiffReader(vm, diff)
            TabletopSlot.UsageCharts in slots && s.surface == CompanionSurface.Quotas -> QuotaLimits(vm)
            TabletopSlot.OrcThreadTranscript in slots && threadId != null -> OrcTranscript(vm, threadId)
            else -> ListPane(vm)
        }
    }
}

/** Below the hinge: composer, Autonomy Dial, quick steer, decision actions. */
@Composable
private fun TabletopLower(vm: CompanionViewModel, slots: List<TabletopSlot>) {
    vm.version
    val s = vm.session
    Column(Modifier.fillMaxSize().padding(8.dp)) {
        val decision = s.selectedDecisionId?.let { id -> vm.inbox.view().firstOrNull { it.card.id == id } }
        if (TabletopSlot.DecisionActions in slots && s.surface == CompanionSurface.Inbox && decision != null) {
            DecisionActions(vm, decision)
        }
        val thread = s.threadId
        if (thread != null) {
            if (TabletopSlot.QuickSteerBar in slots) QuickSteerBar(vm, thread)
            if (TabletopSlot.OrcComposer in slots) OrcComposer(vm, thread)
        }
        if (TabletopSlot.AutonomyDial in slots) AutonomyDialControl(vm)
    }
}

/** Ctrl+K palette: jump to any surface (Ctrl+1..5 shown as hints). */
@Composable
private fun CommandPalette(vm: CompanionViewModel) {
    AlertDialog(
        onDismissRequest = { vm.paletteOpen = false },
        icon = { Icon(TammaIcons.Search, contentDescription = null) },
        title = { Text(stringResource(R.string.palette_title)) },
        text = {
            Column {
                CompanionSurface.entries.forEach { s ->
                    TextButton(onClick = { vm.paletteOpen = false; vm.select(s) }) {
                        Text("${stringResource(s.labelRes)}   Ctrl+${s.shortcutDigit}")
                    }
                }
                Text(stringResource(R.string.palette_hint), style = MaterialTheme.typography.labelMedium)
            }
        },
        confirmButton = { TextButton(onClick = { vm.paletteOpen = false }) { Text(stringResource(R.string.cancel)) } },
    )
}
