package app.tamma.companion

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertHeightIsEqualTo
import androidx.compose.ui.test.assertLeftPositionInRootIsEqualTo
import androidx.compose.ui.test.assertWidthIsEqualTo
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import app.tamma.companion.domain.foldable.AdaptiveLayoutState
import app.tamma.companion.domain.foldable.DpRect
import app.tamma.companion.domain.foldable.FoldOrientation
import app.tamma.companion.domain.foldable.FoldState
import app.tamma.companion.domain.foldable.FoldingFeatureSpec
import app.tamma.companion.domain.foldable.OcclusionType
import app.tamma.companion.domain.foldable.WindowGeometry
import app.tamma.companion.domain.foldable.WindowPostureInput
import app.tamma.companion.ui.fold.BookFoldScaffold
import app.tamma.companion.ui.fold.FoldTags
import app.tamma.companion.ui.fold.TabletopFoldScaffold
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(qualifiers = "w841dp-h701dp-xhdpi")
class FoldScaffoldUiTest {
    @get:Rule
    val compose = createComposeRule()

    private val window = WindowGeometry(841, 701)
    private val book = AdaptiveLayoutState.compute(
        WindowPostureInput(window, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.VERTICAL, true, OcclusionType.NONE, DpRect(420, 0, 420, 701))),
    ) as AdaptiveLayoutState.BookPosture

    private fun setBook(direction: LayoutDirection) = compose.setContent {
        CompositionLocalProvider(LocalLayoutDirection provides direction) {
            BookFoldScaffold(
                book,
                start = { Box(Modifier.fillMaxSize().testTag("list")) { Text("list") } },
                end = { Box(Modifier.fillMaxSize().testTag("detail")) { Text("detail") } },
            )
        }
    }

    @Test
    fun bookPanesMatchTheDomainWidthsExactly() {
        setBook(LayoutDirection.Ltr)
        compose.onNodeWithTag(FoldTags.PANE_LEFT).assertWidthIsEqualTo(book.leftPaneWidthDp.dp).assertLeftPositionInRootIsEqualTo(0.dp)
        compose.onNodeWithTag(FoldTags.GUTTER, useUnmergedTree = true).assertWidthIsEqualTo(book.hingeGutterDp.dp).assertLeftPositionInRootIsEqualTo(book.leftPaneWidthDp.dp)
        compose.onNodeWithTag(FoldTags.PANE_RIGHT).assertWidthIsEqualTo(book.rightPaneWidthDp.dp)
        val list = compose.onNodeWithTag("list").getBoundsInRoot()
        val detail = compose.onNodeWithTag("detail").getBoundsInRoot()
        assertTrue("list must end before the crease", list.right.value <= book.leftPaneWidthDp)
        assertTrue("detail must start after the gutter", detail.left.value >= book.leftPaneWidthDp + book.hingeGutterDp)
    }

    @Test
    fun rtlMirrorsReadingOrderButNotTheHinge() {
        setBook(LayoutDirection.Rtl)
        // The gutter stays on the physical hinge…
        compose.onNodeWithTag(FoldTags.GUTTER, useUnmergedTree = true).assertLeftPositionInRootIsEqualTo(book.leftPaneWidthDp.dp)
        // …while the start (list) content moves to the physical right pane.
        val list = compose.onNodeWithTag("list").getBoundsInRoot()
        val detail = compose.onNodeWithTag("detail").getBoundsInRoot()
        assertTrue("RTL list on the right", list.left.value >= book.leftPaneWidthDp + book.hingeGutterDp)
        assertTrue("RTL detail on the left", detail.right.value <= book.leftPaneWidthDp)
    }

    @Test
    fun tabletopSplitsAboveAndBelowTheHinge() {
        val tabletop = AdaptiveLayoutState.compute(
            WindowPostureInput(window, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.HORIZONTAL, true, OcclusionType.NONE, DpRect(0, 350, 841, 350))),
        ) as AdaptiveLayoutState.TabletopPosture
        compose.setContent {
            TabletopFoldScaffold(tabletop, upper = { Text("thread") }, lower = { Text("composer") })
        }
        compose.onNodeWithTag(FoldTags.PANE_TOP).assertHeightIsEqualTo(tabletop.topPaneHeightDp.dp)
        compose.onNodeWithTag(FoldTags.GUTTER, useUnmergedTree = true).assertHeightIsEqualTo(tabletop.hingeGutterDp.dp)
        compose.onNodeWithTag(FoldTags.PANE_BOTTOM).assertHeightIsEqualTo(tabletop.bottomPaneHeightDp.dp)
    }
}
