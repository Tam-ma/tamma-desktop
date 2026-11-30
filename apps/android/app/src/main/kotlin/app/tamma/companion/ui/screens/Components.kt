package app.tamma.companion.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.queue.QueueState
import app.tamma.companion.domain.surfaces.QuotaBarState
import app.tamma.companion.domain.surfaces.QuotaBarView
import app.tamma.companion.domain.transport.FriendlyError
import app.tamma.companion.ui.theme.QuietStudio

@Composable
fun routeLabel(route: RouteKind): String = stringResource(
    when (route) {
        RouteKind.Lan -> R.string.route_lan_label
        RouteKind.Tailscale -> R.string.route_tailscale_label
        RouteKind.Tunnel -> R.string.route_tunnel_label
        RouteKind.Relay -> R.string.route_relay_label
        RouteKind.Offline -> R.string.route_offline_label
    },
)

@Composable
fun queueStateLabel(state: QueueState, heldByRelay: Boolean = false): String = when {
    heldByRelay -> stringResource(R.string.delivery_held_relay)
    state == QueueState.QueuedLocal -> stringResource(R.string.inbox_sends_on_reconnect)
    state == QueueState.Sending -> stringResource(R.string.delivery_sending)
    state == QueueState.Delivered -> stringResource(R.string.delivery_delivered)
    state == QueueState.Acked -> stringResource(R.string.delivery_applied)
    state == QueueState.Failed -> stringResource(R.string.status_failed)
    else -> stringResource(R.string.delivery_waiting)
}

@Composable
fun SectionHeader(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = modifier.padding(horizontal = 16.dp, vertical = 8.dp),
    )
}

@Composable
fun Chip(text: String, emphasis: Boolean = false) {
    val bg = if (emphasis) MaterialTheme.colorScheme.tertiary.copy(alpha = 0.18f) else MaterialTheme.colorScheme.surfaceVariant
    Text(
        text,
        style = MaterialTheme.typography.labelMedium,
        modifier = Modifier.clip(RoundedCornerShape(6.dp)).background(bg).padding(horizontal = 8.dp, vertical = 4.dp),
    )
}

@Composable
fun QuietCard(modifier: Modifier = Modifier, escalated: Boolean = false, content: @Composable () -> Unit) {
    Card(
        modifier = modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = if (escalated) androidx.compose.foundation.BorderStroke(1.5.dp, QuietStudio.Amber) else null,
    ) { Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) { content() } }
}

/** Diagonal hatch: used for "unknown" (never 0 %) and the refill preview. */
private fun DrawScope.hatch(color: Color, fromX: Float, toX: Float) {
    clipRect(left = fromX, right = toX) {
        var x = fromX - size.height
        while (x < toX) {
            drawLine(color, Offset(x, size.height), Offset(x + size.height, 0f), strokeWidth = 2f)
            x += 7f
        }
    }
}

/** A pooled quota bar: solid fill, hatched refill preview, or a fully hatched unknown state. */
@Composable
fun QuotaBar(bar: QuotaBarView, unknownLabel: String) {
    val fillColor = when (bar.state) {
        QuotaBarState.Exhausted -> QuietStudio.Danger
        QuotaBarState.Approaching -> QuietStudio.Amber
        else -> MaterialTheme.colorScheme.primary
    }
    val track = MaterialTheme.colorScheme.surfaceVariant
    val hatchColor = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f)
    val label = "${bar.provider} ${bar.tier.label}: ${if (bar.fillPercent == null) unknownLabel else bar.valueText}"
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp).semantics { contentDescription = label }) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text("${bar.provider} · ${bar.tier.label}", style = MaterialTheme.typography.labelMedium)
            Text(if (bar.fillPercent == null) unknownLabel else bar.valueText, style = MaterialTheme.typography.labelMedium)
        }
        Box(Modifier.fillMaxWidth().height(10.dp).clip(RoundedCornerShape(5.dp))) {
            Canvas(Modifier.matchParentSize()) {
                drawRect(track)
                val fill = bar.fillPercent
                if (fill == null) {
                    hatch(hatchColor, 0f, size.width)
                } else {
                    val used = size.width * (fill / 100.0).toFloat()
                    val after = bar.refillPreviewPercent?.let { size.width * (it / 100.0).toFloat() }
                    drawRect(fillColor, size = size.copy(width = after ?: used))
                    if (after != null && after < used) hatch(fillColor, after, used)
                }
            }
        }
    }
}

@Composable
fun KeyValue(key: String, value: String) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
        Text(key, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(value, style = MaterialTheme.typography.bodyMedium)
    }
}

/**
 * Calm, plain-language error card with a clear next step and an optional
 * collapsible "Details" line for technical diagnostics.
 */
@Composable
fun FriendlyErrorBanner(
    error: FriendlyError,
    modifier: Modifier = Modifier,
    actionLabel: String? = null,
    onAction: (() -> Unit)? = null,
) {
    val details = error.details?.takeIf { it.isNotBlank() }
    var showDetails by rememberSaveable(error.message, details) { mutableStateOf(false) }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(error.message, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error)
        Text(error.nextStep, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (actionLabel != null && onAction != null) {
                TextButton(onClick = onAction) { Text(actionLabel) }
            }
            if (details != null) {
                Text(
                    text = stringResource(if (showDetails) R.string.error_hide_details else R.string.error_details),
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.clickable { showDetails = !showDetails }.padding(vertical = 4.dp),
                )
            }
        }
        if (showDetails && details != null) {
            Text(
                details,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
