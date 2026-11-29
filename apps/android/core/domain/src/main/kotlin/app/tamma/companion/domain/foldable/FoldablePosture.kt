package app.tamma.companion.domain.foldable

import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.roundToInt

/**
 * A pure-Kotlin model of Jetpack WindowManager's `FoldingFeature` geometry.
 *
 * The `:app` module converts `androidx.window.layout.FoldingFeature` (pixel
 * bounds, `state`, `orientation`, `isSeparating`, `occlusionType`) into this
 * model with [FoldingFeatureSpec.fromPx]. Everything downstream (posture
 * classification, pane math, continuity) is deterministic and JVM-testable.
 */

/** Mirrors `FoldingFeature.State`. */
public enum class FoldState { FLAT, HALF_OPENED }

/** Mirrors `FoldingFeature.Orientation`. VERTICAL = book fold; HORIZONTAL = tabletop fold. */
public enum class FoldOrientation { VERTICAL, HORIZONTAL }

/** Mirrors `FoldingFeature.OcclusionType`. FULL = a physical hinge hides pixels (dual-screen). */
public enum class OcclusionType { NONE, FULL }

/** An axis-aligned rectangle in window-relative dp; `right`/`bottom` are exclusive. */
public data class DpRect(val left: Int, val top: Int, val right: Int, val bottom: Int) {
    init {
        require(right >= left && bottom >= top) { "inverted rect" }
    }

    val width: Int get() = right - left
    val height: Int get() = bottom - top

    /** Strict overlap of interiors: touching edges do not intersect. */
    public fun intersects(other: DpRect): Boolean =
        left < other.right && other.left < right && top < other.bottom && other.top < bottom

    /** True when this rect crosses (or touches the interior of) a vertical line at [x]. */
    public fun straddlesX(x: Int): Boolean = left < x && x < right

    /** True when this rect crosses a horizontal line at [y]. */
    public fun straddlesY(y: Int): Boolean = top < y && y < bottom
}

/** The window the companion is drawn into, in dp. */
public data class WindowGeometry(val widthDp: Int, val heightDp: Int) {
    init {
        require(widthDp > 0 && heightDp > 0) { "window must be non-empty" }
    }

    val bounds: DpRect get() = DpRect(0, 0, widthDp, heightDp)
}

/**
 * One folding feature, exactly as WindowManager reports it (converted to dp).
 *
 * A Pixel Fold / Galaxy Z Fold crease reports zero-width `hingeBounds` with
 * `occlusionType = NONE`; a dual-screen hinge reports a non-zero `FULL`
 * occluding strip.
 */
public data class FoldingFeatureSpec(
    val state: FoldState,
    val orientation: FoldOrientation,
    val isSeparating: Boolean,
    val occlusionType: OcclusionType,
    val hingeBounds: DpRect,
) {
    /** Centre line of the hinge along its separating axis. */
    val hingeCenterDp: Int
        get() = when (orientation) {
            FoldOrientation.VERTICAL -> (hingeBounds.left + hingeBounds.right) / 2
            FoldOrientation.HORIZONTAL -> (hingeBounds.top + hingeBounds.bottom) / 2
        }

    public companion object {
        /**
         * Converts pixel bounds with conservative rounding: the hinge's leading
         * edge is floored and its trailing edge ceiled, so rounding can only ever
         * *grow* the keep-out zone, never shrink it into the crease.
         */
        public fun fromPx(
            state: FoldState,
            orientation: FoldOrientation,
            isSeparating: Boolean,
            occlusionType: OcclusionType,
            leftPx: Int,
            topPx: Int,
            rightPx: Int,
            bottomPx: Int,
            density: Float,
        ): FoldingFeatureSpec {
            require(density > 0f) { "density must be positive" }
            return FoldingFeatureSpec(
                state = state,
                orientation = orientation,
                isSeparating = isSeparating,
                occlusionType = occlusionType,
                hingeBounds = DpRect(
                    left = floor(leftPx / density).toInt(),
                    top = floor(topPx / density).toInt(),
                    right = ceil(rightPx / density).toInt(),
                    bottom = ceil(bottomPx / density).toInt(),
                ),
            )
        }

        /** Converts a window's pixel size to dp (nearest, matching `WindowMetrics` → `DpSize`). */
        public fun windowFromPx(widthPx: Int, heightPx: Int, density: Float): WindowGeometry {
            require(density > 0f) { "density must be positive" }
            return WindowGeometry(
                (widthPx / density).roundToInt().coerceAtLeast(1),
                (heightPx / density).roundToInt().coerceAtLeast(1),
            )
        }
    }
}

/** What WindowManager told us at one instant: the window plus zero or one fold. */
public data class WindowPostureInput(
    val window: WindowGeometry,
    val fold: FoldingFeatureSpec?,
)

/** The four companion postures. */
public enum class DevicePosture {
    /** Folded cover screen / standard phone: bottom navigation bar, single pane. */
    CompactSinglePane,

    /** Unfolded flat foldable or tablet: navigation rail + list/detail split. */
    ExpandedDualPane,

    /** Half-opened vertical hinge: hinge-aware left/right split. */
    BookPosture,

    /** Half-opened horizontal hinge: content above the hinge, controls below. */
    TabletopPosture,
}

/** Material 3 width breakpoints (dp). */
public object WindowBreakpoints {
    public const val MEDIUM_MIN_WIDTH_DP: Int = 600
    public const val EXPANDED_MIN_WIDTH_DP: Int = 840
}

/**
 * Classifies a [WindowPostureInput] into a [DevicePosture].
 *
 * Rules (in order):
 * 1. A HALF_OPENED fold decides the posture by orientation — VERTICAL → Book,
 *    HORIZONTAL → Tabletop — because the user has physically bent the device.
 * 2. Otherwise the window width decides: `< 600dp` → Compact, else Expanded.
 *    A FLAT *separating* fold (dual-screen) is still Expanded, but the pane math
 *    in [AdaptiveLayoutState] then aligns the split to the hinge.
 */
public object PostureClassifier {
    public fun classify(input: WindowPostureInput): DevicePosture {
        val fold = input.fold
        if (fold != null && fold.state == FoldState.HALF_OPENED) {
            return when (fold.orientation) {
                FoldOrientation.VERTICAL -> DevicePosture.BookPosture
                FoldOrientation.HORIZONTAL -> DevicePosture.TabletopPosture
            }
        }
        return if (input.window.widthDp < WindowBreakpoints.MEDIUM_MIN_WIDTH_DP) {
            DevicePosture.CompactSinglePane
        } else {
            DevicePosture.ExpandedDualPane
        }
    }
}
