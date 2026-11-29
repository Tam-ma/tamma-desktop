package app.tamma.companion.domain.foldable

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Reference geometries (dp) for real devices, so the tests read like the hardware. */
internal object Devices {
    /** Standard phone / folded cover screen. */
    val phone = WindowGeometry(411, 914)

    /** Pixel Fold-class inner display, landscape, unfolded flat. */
    val foldInner = WindowGeometry(841, 701)

    /** Galaxy Z Fold-class inner display, portrait. */
    val foldInnerPortrait = WindowGeometry(673, 841)

    /** 11" tablet. */
    val tablet = WindowGeometry(1280, 800)

    fun crease(window: WindowGeometry, state: FoldState, orientation: FoldOrientation, separating: Boolean = state == FoldState.HALF_OPENED): FoldingFeatureSpec {
        val bounds = when (orientation) {
            FoldOrientation.VERTICAL -> DpRect(window.widthDp / 2, 0, window.widthDp / 2, window.heightDp)
            FoldOrientation.HORIZONTAL -> DpRect(0, window.heightDp / 2, window.widthDp, window.heightDp / 2)
        }
        return FoldingFeatureSpec(state, orientation, separating, OcclusionType.NONE, bounds)
    }
}

class FoldablePostureTest {
    private fun classify(window: WindowGeometry, fold: FoldingFeatureSpec? = null) =
        PostureClassifier.classify(WindowPostureInput(window, fold))

    @Test
    fun `phone and folded cover screen are compact single pane`() {
        assertEquals(DevicePosture.CompactSinglePane, classify(Devices.phone))
        val layout = AdaptiveLayoutState.compute(WindowPostureInput(Devices.phone, null))
        assertIs<AdaptiveLayoutState.CompactSinglePane>(layout)
        assertEquals(NavigationChrome.BottomBar, layout.navigation)
        assertEquals(listOf(Devices.phone.bounds), layout.panes)
        assertNull(layout.keepOut)
    }

    @Test
    fun `unfolded flat foldables and tablets are expanded dual pane with a rail`() {
        val flatFold = Devices.crease(Devices.foldInner, FoldState.FLAT, FoldOrientation.VERTICAL)
        assertEquals(DevicePosture.ExpandedDualPane, classify(Devices.foldInner, flatFold))
        assertEquals(DevicePosture.ExpandedDualPane, classify(Devices.foldInnerPortrait, Devices.crease(Devices.foldInnerPortrait, FoldState.FLAT, FoldOrientation.HORIZONTAL)))
        assertEquals(DevicePosture.ExpandedDualPane, classify(Devices.tablet))

        val layout = AdaptiveLayoutState.compute(WindowPostureInput(Devices.tablet, null))
        assertIs<AdaptiveLayoutState.ExpandedDualPane>(layout)
        assertEquals(NavigationChrome.Rail, layout.navigation)
        assertEquals(FoldMetrics.RAIL_WIDTH_DP + layout.listPaneWidthDp + layout.gutterDp + layout.detailPaneWidthDp, Devices.tablet.widthDp)
        assertEquals(FoldMetrics.LIST_PANE_WIDTH_DP, layout.listPaneWidthDp)
    }

    @Test
    fun `half-opened vertical hinge is book posture`() {
        val fold = Devices.crease(Devices.foldInner, FoldState.HALF_OPENED, FoldOrientation.VERTICAL)
        assertEquals(DevicePosture.BookPosture, classify(Devices.foldInner, fold))
    }

    @Test
    fun `half-opened horizontal hinge is tabletop posture`() {
        val fold = Devices.crease(Devices.foldInner, FoldState.HALF_OPENED, FoldOrientation.HORIZONTAL)
        assertEquals(DevicePosture.TabletopPosture, classify(Devices.foldInner, fold))
    }

    @Test
    fun `half-opened wins over width - even a narrow half-opened window is book`() {
        val narrow = WindowGeometry(560, 700)
        assertEquals(DevicePosture.BookPosture, classify(narrow, Devices.crease(narrow, FoldState.HALF_OPENED, FoldOrientation.VERTICAL)))
    }

    @Test
    fun `600dp is the expanded boundary`() {
        assertEquals(DevicePosture.CompactSinglePane, classify(WindowGeometry(599, 900)))
        assertEquals(DevicePosture.ExpandedDualPane, classify(WindowGeometry(600, 900)))
    }

    @Test
    fun `pixel conversion rounds the hinge outward, never into the crease`() {
        // 2.625 density (420dpi): a 0-width crease at px 1104 → dp 420.57.
        val spec = FoldingFeatureSpec.fromPx(FoldState.HALF_OPENED, FoldOrientation.VERTICAL, true, OcclusionType.NONE, 1104, 0, 1104, 1840, 2.625f)
        assertEquals(420, spec.hingeBounds.left)
        assertEquals(421, spec.hingeBounds.right)
        assertTrue(spec.hingeBounds.left * 2.625f <= 1104f && spec.hingeBounds.right * 2.625f >= 1104f)
        val window = FoldingFeatureSpec.windowFromPx(2208, 1840, 2.625f)
        assertEquals(WindowGeometry(841, 701), window)
    }

    @Test
    fun `occlusion and separating flags are modelled exactly`() {
        val dual = FoldingFeatureSpec(FoldState.FLAT, FoldOrientation.VERTICAL, true, OcclusionType.FULL, DpRect(540, 0, 574, 720))
        assertEquals(557, dual.hingeCenterDp)
        assertEquals(OcclusionType.FULL, dual.occlusionType)
        assertTrue(dual.isSeparating)
    }
}
