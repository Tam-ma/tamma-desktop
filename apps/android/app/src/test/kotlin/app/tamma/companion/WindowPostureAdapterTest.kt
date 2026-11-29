package app.tamma.companion

import android.graphics.Rect
import androidx.window.layout.FoldingFeature
import app.tamma.companion.domain.foldable.AdaptiveLayoutState
import app.tamma.companion.domain.foldable.DevicePosture
import app.tamma.companion.domain.foldable.FoldOrientation
import app.tamma.companion.domain.foldable.FoldState
import app.tamma.companion.domain.foldable.OcclusionType
import app.tamma.companion.window.WindowPostureAdapter
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class WindowPostureAdapterTest {
    private class FakeFold(
        override val bounds: Rect,
        override val state: FoldingFeature.State,
        override val orientation: FoldingFeature.Orientation,
        override val isSeparating: Boolean = state == FoldingFeature.State.HALF_OPENED,
        override val occlusionType: FoldingFeature.OcclusionType = FoldingFeature.OcclusionType.NONE,
    ) : FoldingFeature

    @Test
    fun halfOpenedVerticalFoldBecomesBookPosture() {
        val fold = FakeFold(Rect(1104, 0, 1104, 1840), FoldingFeature.State.HALF_OPENED, FoldingFeature.Orientation.VERTICAL)
        val input = WindowPostureAdapter.toDomain(2208, 1840, 2.625f, fold)
        assertEquals(841, input.window.widthDp)
        val spec = requireNotNull(input.fold)
        assertEquals(FoldState.HALF_OPENED, spec.state)
        assertEquals(FoldOrientation.VERTICAL, spec.orientation)
        assertEquals(OcclusionType.NONE, spec.occlusionType)
        assertEquals(DevicePosture.BookPosture, AdaptiveLayoutState.compute(input).posture)
    }

    @Test
    fun halfOpenedHorizontalFoldBecomesTabletop() {
        val fold = FakeFold(Rect(0, 920, 2208, 920), FoldingFeature.State.HALF_OPENED, FoldingFeature.Orientation.HORIZONTAL)
        assertEquals(DevicePosture.TabletopPosture, AdaptiveLayoutState.compute(WindowPostureAdapter.toDomain(2208, 1840, 2.625f, fold)).posture)
    }

    @Test
    fun fullOcclusionFlatHingeIsModelled() {
        val fold = FakeFold(Rect(1350, 0, 1434, 1800), FoldingFeature.State.FLAT, FoldingFeature.Orientation.VERTICAL, true, FoldingFeature.OcclusionType.FULL)
        val input = WindowPostureAdapter.toDomain(2784, 1800, 2.5f, fold)
        assertEquals(OcclusionType.FULL, input.fold?.occlusionType)
        assertEquals(DevicePosture.ExpandedDualPane, AdaptiveLayoutState.compute(input).posture)
    }

    @Test
    fun coverScreenWithoutFoldIsCompact() {
        val input = WindowPostureAdapter.toDomain(1080, 2400, 2.625f, null)
        assertNull(input.fold)
        assertEquals(DevicePosture.CompactSinglePane, AdaptiveLayoutState.compute(input).posture)
    }
}
