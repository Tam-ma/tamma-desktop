package app.tamma.companion.domain.foldable

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class HingeGutterTest {
    private fun book(window: WindowGeometry, hinge: DpRect, occlusion: OcclusionType = OcclusionType.NONE) =
        AdaptiveLayoutState.compute(
            WindowPostureInput(window, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.VERTICAL, true, occlusion, hinge)),
        ) as AdaptiveLayoutState.BookPosture

    private fun tabletop(window: WindowGeometry, hinge: DpRect) =
        AdaptiveLayoutState.compute(
            WindowPostureInput(window, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.HORIZONTAL, true, OcclusionType.NONE, hinge)),
        ) as AdaptiveLayoutState.TabletopPosture

    @Test
    fun `book posture splits a zero-width crease with an exact 24dp gutter`() {
        val l = book(WindowGeometry(841, 701), DpRect(420, 0, 420, 701))
        assertEquals(408, l.leftPaneWidthDp)
        assertEquals(24, l.hingeGutterDp)
        assertEquals(409, l.rightPaneWidthDp)
        assertEquals(841, l.leftPaneWidthDp + l.hingeGutterDp + l.rightPaneWidthDp)
        assertNull(l.survivingSide)
        assertEquals(2, l.panes.size)
    }

    @Test
    fun `book posture gutter covers a full occluding hinge exactly`() {
        val l = book(WindowGeometry(1114, 720), DpRect(540, 0, 574, 720), OcclusionType.FULL)
        assertEquals(540, l.leftPaneWidthDp)
        assertEquals(34, l.hingeGutterDp)
        assertEquals(540, l.rightPaneWidthDp)
        assertEquals(DpRect(540, 0, 574, 720), l.keepOut)
    }

    @Test
    fun `no pane ever intersects the hinge - exhaustive sweep of hinge positions and widths`() {
        for (width in listOf(600, 673, 841, 882, 1114)) {
            val window = WindowGeometry(width, 700)
            for (hingeWidth in listOf(0, 1, 8, 24, 34, 60)) {
                for (x in 0..(width - hingeWidth) step 7) {
                    val hinge = DpRect(x, 0, x + hingeWidth, 700)
                    val l = book(window, hinge)
                    assertEquals(width, l.leftPaneWidthDp + l.hingeGutterDp + l.rightPaneWidthDp, "sum @w=$width x=$x hw=$hingeWidth")
                    assertTrue(l.leftPaneWidthDp >= 0 && l.rightPaneWidthDp >= 0)
                    for (pane in l.panes) {
                        assertFalse(pane.intersects(hinge), "pane $pane intersects hinge $hinge")
                        assertFalse(pane.straddlesX(hinge.left) || pane.straddlesX(hinge.right), "pane $pane straddles crease line")
                        if (l.survivingSide == null) assertTrue(pane.width >= FoldMetrics.MIN_PANE_EXTENT_DP, "pane $pane too narrow")
                    }
                    // The keep-out zone always contains the physical hinge.
                    assertTrue(l.keepOut.left <= hinge.left && l.keepOut.right >= hinge.right)
                }
            }
        }
    }

    @Test
    fun `an off-centre hinge collapses to the larger side instead of a sliver pane`() {
        val l = book(WindowGeometry(841, 701), DpRect(100, 0, 100, 701))
        assertEquals(SurvivingSide.END, l.survivingSide)
        assertEquals(0, l.leftPaneWidthDp)
        assertEquals(1, l.panes.size)
        assertEquals(841, l.leftPaneWidthDp + l.hingeGutterDp + l.rightPaneWidthDp)
        assertFalse(l.panes.single().intersects(DpRect(100, 0, 101, 701)))
    }

    @Test
    fun `cards placed by the UI are checked against the fold`() {
        val l = book(WindowGeometry(841, 701), DpRect(420, 0, 420, 701))
        assertTrue(l.wouldStraddleFold(DpRect(380, 100, 460, 148)), "a card across the crease must be flagged")
        assertFalse(l.wouldStraddleFold(DpRect(16, 100, 392, 148)))
        assertFalse(l.wouldStraddleFold(DpRect(448, 100, 825, 148)))
        val touchTarget = DpRect(l.leftPaneWidthDp - FoldMetrics.MIN_TOUCH_TARGET_DP, 0, l.leftPaneWidthDp, FoldMetrics.MIN_TOUCH_TARGET_DP)
        assertFalse(l.wouldStraddleFold(touchTarget), "a 48dp target flush with the gutter edge is safe")
    }

    @Test
    fun `tabletop puts content above and controls below the hinge`() {
        val t = tabletop(WindowGeometry(841, 701), DpRect(0, 350, 841, 350))
        assertEquals(338, t.topPaneHeightDp)
        assertEquals(24, t.hingeGutterDp)
        assertEquals(339, t.bottomPaneHeightDp)
        assertEquals(701, t.topPaneHeightDp + t.hingeGutterDp + t.bottomPaneHeightDp)
        assertEquals(
            listOf(TabletopSlot.OrcThreadTranscript, TabletopSlot.LawhDecisionArtifact, TabletopSlot.TurnDiff, TabletopSlot.UsageCharts),
            t.upperSlots,
        )
        assertEquals(listOf(TabletopSlot.OrcComposer, TabletopSlot.AutonomyDial, TabletopSlot.QuickSteerBar, TabletopSlot.DecisionActions), t.lowerSlots)
        assertTrue(t.panes.none { it.intersects(DpRect(0, 350, 841, 351)) })
    }

    @Test
    fun `tabletop sweep never lets a pane cross the horizontal hinge`() {
        for (height in listOf(600, 701, 841, 1000)) {
            val window = WindowGeometry(841, height)
            for (hh in listOf(0, 12, 30)) {
                for (y in 0..(height - hh) step 9) {
                    val hinge = DpRect(0, y, 841, y + hh)
                    val t = tabletop(window, hinge)
                    assertEquals(height, t.topPaneHeightDp + t.hingeGutterDp + t.bottomPaneHeightDp)
                    t.panes.forEach { assertFalse(it.intersects(hinge)); assertFalse(it.straddlesY(hinge.top)) }
                    // Every slot is hosted somewhere, exactly once.
                    assertEquals(TabletopSlot.entries.toSet(), (t.upperSlots + t.lowerSlots).toSet())
                    assertEquals(TabletopSlot.entries.size, t.upperSlots.size + t.lowerSlots.size)
                }
            }
        }
    }

    @Test
    fun `flat dual-screen hinge aligns the expanded split to the hinge`() {
        val l = AdaptiveLayoutState.compute(
            WindowPostureInput(
                WindowGeometry(1114, 720),
                FoldingFeatureSpec(FoldState.FLAT, FoldOrientation.VERTICAL, true, OcclusionType.FULL, DpRect(540, 0, 574, 720)),
            ),
        )
        assertIs<AdaptiveLayoutState.ExpandedDualPane>(l)
        assertEquals(460, l.listPaneWidthDp)
        assertEquals(34, l.gutterDp)
        assertEquals(540, l.detailPaneWidthDp)
        assertEquals(DpRect(540, 0, 574, 720), l.keepOut)
        l.panes.forEach { assertFalse(it.intersects(DpRect(540, 0, 574, 720))) }
    }

    @Test
    fun `splitAt clamps a hinge at the window edge`() {
        assertEquals(Triple(0, 24, 976), AdaptiveLayoutState.splitAt(1000, 0, 0))
        assertEquals(Triple(976, 24, 0), AdaptiveLayoutState.splitAt(1000, 1000, 1000))
    }
}
