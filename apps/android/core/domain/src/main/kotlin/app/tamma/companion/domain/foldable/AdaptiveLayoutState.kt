package app.tamma.companion.domain.foldable

/**
 * Deterministic pane geometry for each [DevicePosture].
 *
 * The invariant every layout upholds — and the unit tests sweep — is:
 * **no pane rect ever intersects the hinge keep-out zone**. Cards, text and
 * buttons are laid out *inside* panes, so nothing interactive can straddle the
 * physical fold or crease.
 */

/** Navigation chrome chosen for the posture. */
public enum class NavigationChrome { BottomBar, Rail }

/** What a tabletop pane hosts. Upper = glanceable content; lower = touch controls. */
public enum class TabletopSlot {
    // Upper pane (above the hinge): read-only, glanceable.
    OrcThreadTranscript,
    LawhDecisionArtifact,
    TurnDiff,
    UsageCharts,

    // Lower pane (below the hinge): within thumb reach on the desk.
    OrcComposer,
    AutonomyDial,
    QuickSteerBar,
    DecisionActions,
    ;

    public companion object {
        public val UPPER: List<TabletopSlot> = listOf(OrcThreadTranscript, LawhDecisionArtifact, TurnDiff, UsageCharts)
        public val LOWER: List<TabletopSlot> = listOf(OrcComposer, AutonomyDial, QuickSteerBar, DecisionActions)
    }
}

/** Tunables shared with the Compose layer (kept here so tests pin them). */
public object FoldMetrics {
    /** Minimum keep-out around a zero-width crease: content stays this far apart. */
    public const val MIN_CREASE_GUTTER_DP: Int = 24

    /** A pane narrower/shorter than this is not usable; the layout collapses to one side. */
    public const val MIN_PANE_EXTENT_DP: Int = 280

    /** List pane width in ExpandedDualPane (Material list-detail guidance). */
    public const val LIST_PANE_WIDTH_DP: Int = 360

    /** Navigation rail width. */
    public const val RAIL_WIDTH_DP: Int = 80

    /** Minimum interactive target (Material / WCAG). */
    public const val MIN_TOUCH_TARGET_DP: Int = 48
}

/** Which side survives when a hinge sits too close to an edge to split usefully. */
public enum class SurvivingSide { START, END, TOP, BOTTOM }

public sealed interface AdaptiveLayoutState {
    public val posture: DevicePosture
    public val window: WindowGeometry
    public val navigation: NavigationChrome

    /** Every rect content may be drawn into. */
    public val panes: List<DpRect>

    /** The keep-out zone (empty rect when there is no fold). */
    public val keepOut: DpRect?

    public data class CompactSinglePane(
        override val window: WindowGeometry,
    ) : AdaptiveLayoutState {
        override val posture: DevicePosture get() = DevicePosture.CompactSinglePane
        override val navigation: NavigationChrome get() = NavigationChrome.BottomBar
        override val panes: List<DpRect> get() = listOf(window.bounds)
        override val keepOut: DpRect? get() = null
    }

    /**
     * Rail + list/detail. When a FLAT separating hinge exists (dual-screen), the
     * split is aligned to it — [keepOut] is then the hinge gutter.
     */
    public data class ExpandedDualPane(
        override val window: WindowGeometry,
        val railWidthDp: Int,
        val listPaneWidthDp: Int,
        val gutterDp: Int,
        val detailPaneWidthDp: Int,
        override val keepOut: DpRect?,
    ) : AdaptiveLayoutState {
        override val posture: DevicePosture get() = DevicePosture.ExpandedDualPane
        override val navigation: NavigationChrome get() = NavigationChrome.Rail
        val listPane: DpRect get() = DpRect(railWidthDp, 0, railWidthDp + listPaneWidthDp, window.heightDp)
        val detailPane: DpRect
            get() = DpRect(railWidthDp + listPaneWidthDp + gutterDp, 0, window.widthDp, window.heightDp)
        override val panes: List<DpRect> get() = listOf(listPane, detailPane)
    }

    /**
     * Half-opened vertical hinge. `leftPaneWidthDp + hingeGutterDp +
     * rightPaneWidthDp == window.widthDp` always holds. If one side is too narrow,
     * [survivingSide] names the single pane used and the other width is 0.
     */
    public data class BookPosture(
        override val window: WindowGeometry,
        val leftPaneWidthDp: Int,
        val hingeGutterDp: Int,
        val rightPaneWidthDp: Int,
        val survivingSide: SurvivingSide?,
    ) : AdaptiveLayoutState {
        override val posture: DevicePosture get() = DevicePosture.BookPosture
        override val navigation: NavigationChrome get() = NavigationChrome.Rail
        val leftPane: DpRect get() = DpRect(0, 0, leftPaneWidthDp, window.heightDp)
        val rightPane: DpRect get() = DpRect(window.widthDp - rightPaneWidthDp, 0, window.widthDp, window.heightDp)
        override val keepOut: DpRect
            get() = DpRect(leftPaneWidthDp, 0, leftPaneWidthDp + hingeGutterDp, window.heightDp)
        override val panes: List<DpRect>
            get() = listOfNotNull(leftPane.takeIf { it.width > 0 }, rightPane.takeIf { it.width > 0 })
    }

    /**
     * Half-opened horizontal hinge. `topPaneHeightDp + hingeGutterDp +
     * bottomPaneHeightDp == window.heightDp` always holds.
     */
    public data class TabletopPosture(
        override val window: WindowGeometry,
        val topPaneHeightDp: Int,
        val hingeGutterDp: Int,
        val bottomPaneHeightDp: Int,
        val survivingSide: SurvivingSide?,
        val upperSlots: List<TabletopSlot>,
        val lowerSlots: List<TabletopSlot>,
    ) : AdaptiveLayoutState {
        override val posture: DevicePosture get() = DevicePosture.TabletopPosture
        override val navigation: NavigationChrome get() = NavigationChrome.Rail
        val topPane: DpRect get() = DpRect(0, 0, window.widthDp, topPaneHeightDp)
        val bottomPane: DpRect get() = DpRect(0, window.heightDp - bottomPaneHeightDp, window.widthDp, window.heightDp)
        override val keepOut: DpRect
            get() = DpRect(0, topPaneHeightDp, window.widthDp, topPaneHeightDp + hingeGutterDp)
        override val panes: List<DpRect>
            get() = listOfNotNull(topPane.takeIf { it.height > 0 }, bottomPane.takeIf { it.height > 0 })
    }

    public companion object {
        /** The single entry point used by the Compose layer and the tests. */
        public fun compute(input: WindowPostureInput): AdaptiveLayoutState {
            val window = input.window
            val fold = input.fold
            return when (PostureClassifier.classify(input)) {
                DevicePosture.CompactSinglePane -> CompactSinglePane(window)
                DevicePosture.ExpandedDualPane -> expanded(window, fold)
                DevicePosture.BookPosture -> book(window, requireNotNull(fold))
                DevicePosture.TabletopPosture -> tabletop(window, requireNotNull(fold))
            }
        }

        /**
         * Splits an extent at a hinge: returns (leading, gutter, trailing).
         * The gutter covers the full hinge, widened symmetrically to at least
         * [FoldMetrics.MIN_CREASE_GUTTER_DP], and clamped to the window.
         */
        internal fun splitAt(extent: Int, hingeStart: Int, hingeEnd: Int): Triple<Int, Int, Int> {
            val start = hingeStart.coerceIn(0, extent)
            val end = hingeEnd.coerceIn(start, extent)
            val deficit = (FoldMetrics.MIN_CREASE_GUTTER_DP - (end - start)).coerceAtLeast(0)
            var gutterStart = start - deficit / 2
            var gutterEnd = end + (deficit - deficit / 2)
            // Shift (never shrink) a gutter that runs off either window edge.
            if (gutterStart < 0) {
                gutterEnd -= gutterStart
                gutterStart = 0
            }
            if (gutterEnd > extent) {
                gutterStart -= gutterEnd - extent
                gutterEnd = extent
            }
            gutterStart = gutterStart.coerceAtLeast(0)
            return Triple(gutterStart, gutterEnd - gutterStart, extent - gutterEnd)
        }

        /** If one side is unusably small, give its space to the gutter so nothing renders there. */
        private fun collapseIfNarrow(
            leading: Int,
            gutter: Int,
            trailing: Int,
            leadingSide: SurvivingSide,
            trailingSide: SurvivingSide,
        ): Pair<Triple<Int, Int, Int>, SurvivingSide?> {
            val min = FoldMetrics.MIN_PANE_EXTENT_DP
            return when {
                leading >= min && trailing >= min -> Triple(leading, gutter, trailing) to null
                leading >= trailing -> Triple(leading, gutter + trailing, 0) to leadingSide
                else -> Triple(0, leading + gutter, trailing) to trailingSide
            }
        }

        private fun book(window: WindowGeometry, fold: FoldingFeatureSpec): BookPosture {
            val (l, g, r) = splitAt(window.widthDp, fold.hingeBounds.left, fold.hingeBounds.right)
            val (split, side) = collapseIfNarrow(l, g, r, SurvivingSide.START, SurvivingSide.END)
            return BookPosture(window, split.first, split.second, split.third, side)
        }

        private fun tabletop(window: WindowGeometry, fold: FoldingFeatureSpec): TabletopPosture {
            val (t, g, b) = splitAt(window.heightDp, fold.hingeBounds.top, fold.hingeBounds.bottom)
            val (split, side) = collapseIfNarrow(t, g, b, SurvivingSide.TOP, SurvivingSide.BOTTOM)
            // When only one half survives, it must host both content and controls.
            val all = TabletopSlot.UPPER + TabletopSlot.LOWER
            val (upper, lower) = when (side) {
                null -> TabletopSlot.UPPER to TabletopSlot.LOWER
                SurvivingSide.TOP -> all to emptyList()
                else -> emptyList<TabletopSlot>() to all
            }
            return TabletopPosture(window, split.first, split.second, split.third, side, upper, lower)
        }

        private fun expanded(window: WindowGeometry, fold: FoldingFeatureSpec?): ExpandedDualPane {
            val rail = FoldMetrics.RAIL_WIDTH_DP
            if (fold != null && fold.isSeparating && fold.orientation == FoldOrientation.VERTICAL) {
                // Dual-screen: list fills the leading screen (minus rail), detail the trailing one.
                val (l, g, r) = splitAt(window.widthDp, fold.hingeBounds.left, fold.hingeBounds.right)
                if (l - rail >= FoldMetrics.MIN_PANE_EXTENT_DP && r >= FoldMetrics.MIN_PANE_EXTENT_DP) {
                    return ExpandedDualPane(
                        window = window,
                        railWidthDp = rail,
                        listPaneWidthDp = l - rail,
                        gutterDp = g,
                        detailPaneWidthDp = r,
                        keepOut = DpRect(l, 0, l + g, window.heightDp),
                    )
                }
            }
            val list = FoldMetrics.LIST_PANE_WIDTH_DP.coerceAtMost((window.widthDp - rail) / 2)
            return ExpandedDualPane(
                window = window,
                railWidthDp = rail,
                listPaneWidthDp = list,
                gutterDp = 0,
                detailPaneWidthDp = window.widthDp - rail - list,
                keepOut = null,
            )
        }
    }
}

/** True when [rect] (a card/button placed by the UI) would cross the layout's keep-out zone. */
public fun AdaptiveLayoutState.wouldStraddleFold(rect: DpRect): Boolean = keepOut?.let { rect.intersects(it) } ?: false
