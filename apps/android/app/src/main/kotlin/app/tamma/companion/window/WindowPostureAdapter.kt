package app.tamma.companion.window

import android.app.Activity
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import androidx.window.layout.WindowMetricsCalculator
import app.tamma.companion.domain.foldable.FoldOrientation
import app.tamma.companion.domain.foldable.FoldState
import app.tamma.companion.domain.foldable.FoldingFeatureSpec
import app.tamma.companion.domain.foldable.OcclusionType
import app.tamma.companion.domain.foldable.WindowPostureInput
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.map

/**
 * Bridges Jetpack WindowManager to the pure `:core:domain` posture engine.
 * `FoldingFeature` bounds are window-relative pixels; the domain works in dp.
 */
object WindowPostureAdapter {

    /** Stream of posture inputs for [activity] — one per WindowManager emission. */
    fun postureInputs(activity: Activity): Flow<WindowPostureInput> =
        WindowInfoTracker.getOrCreate(activity)
            .windowLayoutInfo(activity)
            .map { info -> toDomain(activity, info) }

    fun toDomain(activity: Activity, info: WindowLayoutInfo): WindowPostureInput {
        val bounds = WindowMetricsCalculator.getOrCreate().computeCurrentWindowMetrics(activity).bounds
        val density = activity.resources.displayMetrics.density
        return toDomain(bounds.width(), bounds.height(), density, info.displayFeatures.filterIsInstance<FoldingFeature>().firstOrNull())
    }

    /** Pure conversion — unit-tested without a device. */
    fun toDomain(widthPx: Int, heightPx: Int, density: Float, feature: FoldingFeature?): WindowPostureInput {
        val window = FoldingFeatureSpec.windowFromPx(widthPx, heightPx, density)
        val fold = feature?.let { f ->
            FoldingFeatureSpec.fromPx(
                state = if (f.state == FoldingFeature.State.HALF_OPENED) FoldState.HALF_OPENED else FoldState.FLAT,
                orientation = if (f.orientation == FoldingFeature.Orientation.VERTICAL) FoldOrientation.VERTICAL else FoldOrientation.HORIZONTAL,
                isSeparating = f.isSeparating,
                occlusionType = if (f.occlusionType == FoldingFeature.OcclusionType.FULL) OcclusionType.FULL else OcclusionType.NONE,
                leftPx = f.bounds.left,
                topPx = f.bounds.top,
                rightPx = f.bounds.right,
                bottomPx = f.bounds.bottom,
                density = density,
            )
        }
        return WindowPostureInput(window, fold)
    }
}
