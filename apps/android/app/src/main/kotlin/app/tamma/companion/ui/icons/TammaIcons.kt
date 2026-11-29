package app.tamma.companion.ui.icons

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathBuilder
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.unit.dp

/**
 * Bespoke 24dp stroke icons (no emoji, no icon-font dependency). Directional
 * glyphs set `autoMirror` so they flip under Arabic RTL.
 */
object TammaIcons {
    private fun icon(name: String, autoMirror: Boolean = false, block: PathBuilder.() -> Unit): ImageVector =
        ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f, autoMirror = autoMirror).apply {
            path(
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 1.75f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
                pathBuilder = block,
            )
        }.build()

    /** Tray with a notch: decisions arrive here. */
    val Inbox: ImageVector = icon("Inbox") {
        moveTo(4f, 13f); lineTo(4f, 19f); lineTo(20f, 19f); lineTo(20f, 13f)
        moveTo(4f, 13f); lineTo(7f, 5f); lineTo(17f, 5f); lineTo(20f, 13f)
        moveTo(4f, 13f); lineTo(9f, 13f); lineTo(10.5f, 15.5f); lineTo(13.5f, 15.5f); lineTo(15f, 13f); lineTo(20f, 13f)
    }

    /** Orchestrator: a hub with three spokes. */
    val Orc: ImageVector = icon("Orc") {
        moveTo(12f, 9f); arcTo(3f, 3f, 0f, true, true, 11.99f, 9f)
        moveTo(12f, 9f); lineTo(12f, 3.5f)
        moveTo(14.6f, 13.5f); lineTo(19.5f, 16.5f)
        moveTo(9.4f, 13.5f); lineTo(4.5f, 16.5f)
    }

    /** Stages: three nodes on a line. */
    val Workflows: ImageVector = icon("Workflows", autoMirror = true) {
        moveTo(3f, 12f); lineTo(21f, 12f)
        moveTo(6f, 9.5f); lineTo(6f, 14.5f)
        moveTo(12f, 8f); lineTo(12f, 16f)
        moveTo(18f, 9.5f); lineTo(18f, 14.5f)
    }

    /** Gauge. */
    val Quotas: ImageVector = icon("Quotas") {
        moveTo(4f, 17f); arcTo(8f, 8f, 0f, false, true, 20f, 17f)
        moveTo(12f, 17f); lineTo(16f, 11f)
    }

    /** Sliders. */
    val Settings: ImageVector = icon("Settings") {
        moveTo(4f, 7f); lineTo(20f, 7f); moveTo(4f, 17f); lineTo(20f, 17f)
        moveTo(9f, 5f); lineTo(9f, 9f); moveTo(15f, 15f); lineTo(15f, 19f)
    }

    val Send: ImageVector = icon("Send", autoMirror = true) {
        moveTo(4f, 12f); lineTo(20f, 4f); lineTo(14f, 20f); lineTo(11f, 13f); close()
    }

    val Mic: ImageVector = icon("Mic") {
        moveTo(9f, 6f); arcTo(3f, 3f, 0f, false, true, 15f, 6f); lineTo(15f, 11f); arcTo(3f, 3f, 0f, false, true, 9f, 11f); close()
        moveTo(6f, 11f); arcTo(6f, 6f, 0f, false, false, 18f, 11f)
        moveTo(12f, 17f); lineTo(12f, 20f)
    }

    val Stop: ImageVector = icon("Stop") {
        moveTo(7f, 7f); lineTo(17f, 7f); lineTo(17f, 17f); lineTo(7f, 17f); close()
    }

    val Check: ImageVector = icon("Check") {
        moveTo(5f, 12.5f); lineTo(10f, 17f); lineTo(19f, 7f)
    }

    val Close: ImageVector = icon("Close") {
        moveTo(6f, 6f); lineTo(18f, 18f); moveTo(18f, 6f); lineTo(6f, 18f)
    }

    /** Shield with a bang: always-escalate. */
    val Escalate: ImageVector = icon("Escalate") {
        moveTo(12f, 3f); lineTo(19f, 6f); lineTo(19f, 12f); curveTo(19f, 16f, 16f, 19f, 12f, 21f)
        curveTo(8f, 19f, 5f, 16f, 5f, 12f); lineTo(5f, 6f); close()
        moveTo(12f, 8f); lineTo(12f, 12.5f); moveTo(12f, 15.5f); lineTo(12f, 16f)
    }

    /** Two panes and a hinge: posture indicator. */
    val Hinge: ImageVector = icon("Hinge") {
        moveTo(3f, 5f); lineTo(10.5f, 5f); lineTo(10.5f, 19f); lineTo(3f, 19f); close()
        moveTo(13.5f, 5f); lineTo(21f, 5f); lineTo(21f, 19f); lineTo(13.5f, 19f); close()
    }

    val Search: ImageVector = icon("Search") {
        moveTo(10.5f, 4f); arcTo(6.5f, 6.5f, 0f, true, true, 10.49f, 4f)
        moveTo(15.5f, 15.5f); lineTo(20f, 20f)
    }
}
