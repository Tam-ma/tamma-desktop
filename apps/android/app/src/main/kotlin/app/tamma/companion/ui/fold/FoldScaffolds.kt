package app.tamma.companion.ui.fold

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import app.tamma.companion.domain.foldable.AdaptiveLayoutState

object FoldTags {
    const val PANE_LEFT = "fold-pane-left"
    const val PANE_RIGHT = "fold-pane-right"
    const val PANE_TOP = "fold-pane-top"
    const val PANE_BOTTOM = "fold-pane-bottom"
    const val GUTTER = "fold-gutter"
}

/**
 * Half-opened vertical hinge (book). Pane widths come straight from the domain
 * engine, so nothing ever straddles the crease: the gutter is an empty,
 * non-interactive strip covering the hinge.
 *
 * The hinge is *physical*, so geometry is laid out in forced LTR; each pane then
 * restores the ambient direction. Under Arabic RTL, the [start] (list) content
 * therefore lands on the physical right pane — reading order is mirrored while
 * the hinge stays where the hardware put it.
 */
@Composable
fun BookFoldScaffold(
    layout: AdaptiveLayoutState.BookPosture,
    start: @Composable () -> Unit,
    end: @Composable () -> Unit,
    modifier: Modifier = Modifier,
) {
    val ambient = LocalLayoutDirection.current
    val (physicalLeft, physicalRight) = if (ambient == LayoutDirection.Rtl) end to start else start to end
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        Row(modifier.fillMaxSize()) {
            if (layout.leftPaneWidthDp > 0) {
                Pane(ambient, Modifier.width(layout.leftPaneWidthDp.dp).fillMaxHeight().testTag(FoldTags.PANE_LEFT)) {
                    // A collapsed layout shows only one side, which then hosts both.
                    if (layout.rightPaneWidthDp == 0) start() else physicalLeft()
                }
            }
            Gutter(Modifier.width(layout.hingeGutterDp.dp).fillMaxHeight())
            if (layout.rightPaneWidthDp > 0) {
                Pane(ambient, Modifier.width(layout.rightPaneWidthDp.dp).fillMaxHeight().testTag(FoldTags.PANE_RIGHT)) {
                    if (layout.leftPaneWidthDp == 0) start() else physicalRight()
                }
            }
        }
    }
}

/**
 * Half-opened horizontal hinge (tabletop): glanceable content above the hinge,
 * touch controls below it (composer, Autonomy Dial, steer bar, decision actions).
 */
@Composable
fun TabletopFoldScaffold(
    layout: AdaptiveLayoutState.TabletopPosture,
    upper: @Composable () -> Unit,
    lower: @Composable () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(modifier.fillMaxSize()) {
        if (layout.topPaneHeightDp > 0) {
            Box(Modifier.fillMaxWidth().height(layout.topPaneHeightDp.dp).testTag(FoldTags.PANE_TOP)) {
                if (layout.bottomPaneHeightDp == 0) Column { upper(); lower() } else upper()
            }
        }
        Gutter(Modifier.fillMaxWidth().height(layout.hingeGutterDp.dp))
        if (layout.bottomPaneHeightDp > 0) {
            Box(Modifier.fillMaxWidth().height(layout.bottomPaneHeightDp.dp).testTag(FoldTags.PANE_BOTTOM)) {
                if (layout.topPaneHeightDp == 0) Column { upper(); lower() } else lower()
            }
        }
    }
}

@Composable
private fun Pane(direction: LayoutDirection, modifier: Modifier, content: @Composable () -> Unit) {
    Box(modifier) {
        CompositionLocalProvider(LocalLayoutDirection provides direction) { content() }
    }
}

/** Empty, non-focusable, invisible to accessibility: nothing lives on the crease. */
@Composable
private fun Gutter(modifier: Modifier) {
    Box(
        modifier
            .clearAndSetSemantics { testTag = FoldTags.GUTTER }
            .background(MaterialTheme.colorScheme.background),
    )
}
