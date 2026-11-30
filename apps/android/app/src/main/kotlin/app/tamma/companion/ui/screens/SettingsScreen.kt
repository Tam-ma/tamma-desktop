package app.tamma.companion.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.queue.QueueState
import app.tamma.companion.domain.surfaces.QuietHours
import app.tamma.companion.domain.surfaces.RelayPrivacyStatement
import app.tamma.companion.domain.transport.PairingProgress
import app.tamma.companion.domain.transport.TransportState
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.icons.TammaIcons
import app.tamma.companion.ui.pairing.QrScannerDialog
import app.tamma.companion.ui.theme.QuietStudio

@Composable
private fun SwitchRow(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

@Composable
fun SettingsScreen(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val s = vm.settings
    var scannerOpen by rememberSaveable { mutableStateOf(false) }

    LazyColumn(modifier.fillMaxSize()) {
        item {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    stringResource(R.string.settings_machines),
                    style = MaterialTheme.typography.titleLarge,
                    modifier = Modifier.weight(1f),
                )
                Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surface) {
                    IconButton(onClick = { scannerOpen = true }) {
                        Icon(TammaIcons.Plus, contentDescription = stringResource(R.string.pairing_scan_button))
                    }
                }
            }
        }
        item { MachinesSection(vm, onRepair = { scannerOpen = true }) }

        item { SectionHeader(stringResource(R.string.settings_pairing)) }
        item { PairingSection(vm, onOpenScanner = { scannerOpen = true }) }

        item { SectionHeader(stringResource(R.string.settings_devices)) }
        if (s.devices.isEmpty()) {
            item {
                Text(
                    if (vm.route.online) "No paired devices reported." else "Connect to view paired devices.",
                    Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        } else {
            items(s.devices, key = { it.id }) { d ->
                RevokeRow(vm, d.id, if (d.isThisDevice) "${d.label} (this device)" else d.label, d.label)
            }
        }

        item { SectionHeader(stringResource(R.string.settings_quiet_hours)) }
        item { SwitchRow("22:00 – 07:00", s.notifications.quietHours != null) { on -> vm.mutate { s.setQuietHours(if (on) QuietHours(22 * 60, 7 * 60) else null) } } }
        item { SwitchRow(stringResource(R.string.settings_time_sensitive), s.notifications.timeSensitiveEscalations) { vm.mutate { s.setTimeSensitive(it) } } }

        item { SectionHeader(stringResource(R.string.settings_voice)) }
        item { SwitchRow(s.voice.engineLabel, s.voice.cloudDictationOptIn) { vm.mutate { s.setCloudDictation(it) } } }
        item { SwitchRow(stringResource(R.string.settings_dynamic_color), vm.dynamicColor) { vm.dynamicColor = it } }

        item { SectionHeader(stringResource(R.string.settings_queue)) }
        items(vm.session.queue.items, key = { "q-" + it.commandId }) { q ->
            val failure = q.failure
            val statusText = when {
                q.state == QueueState.Failed && failure != null -> "Failed: ${failure.reason}"
                q.heldByRelay -> "${q.state.copy} · held by relay"
                else -> q.state.copy
            }
            KeyValue(q.text.take(40), statusText)
        }

        item { SectionHeader("${stringResource(R.string.settings_privacy)} v${RelayPrivacyStatement.VERSION}") }
        item { Text(RelayPrivacyStatement.SUMMARY, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodyMedium) }
        items(RelayPrivacyStatement.CANNOT_SEE) { line -> Text("· $line", Modifier.padding(horizontal = 16.dp, vertical = 2.dp), style = MaterialTheme.typography.bodyMedium) }
    }

    if (scannerOpen) {
        QrScannerDialog(
            onScanned = { uri ->
                scannerOpen = false
                vm.startPairing(uri)
            },
            onDismiss = { scannerOpen = false },
        )
    }
}

/** Workstations list with live dot, route (LAN / Tailscale / Tunnel / Relay), address, and on/off switch. */
@Composable
private fun MachinesSection(vm: CompanionViewModel, onRepair: () -> Unit) {
    val palette = QuietStudio.statusPalette()
    val state = vm.transportState
    val dotColor = when (state) {
        is TransportState.Connected -> if (state.route == RouteKind.Relay) palette.working else palette.done
        is TransportState.Connecting, is TransportState.Reconnecting -> palette.approval
        is TransportState.Revoked, is TransportState.KeyMismatch, is TransportState.RepairRequired -> MaterialTheme.colorScheme.error
        TransportState.Unpaired, is TransportState.Offline -> MaterialTheme.colorScheme.onSurfaceVariant
    }
    val statusSubtitle = when (state) {
        TransportState.Unpaired -> "Not paired — tap + to scan desktop QR"
        is TransportState.Connecting -> "Connecting via ${state.route.label} (attempt ${state.attempt})…"
        is TransportState.Connected -> "Connected · ${state.route.label}" + (state.latencyMs?.let { " · ${it} ms" } ?: "")
        is TransportState.Reconnecting -> "Reconnecting · retry in ${(state.nextRetryMs / 1000L).coerceAtLeast(1L)}s"
        is TransportState.Offline -> "Offline · ${state.reason}"
        is TransportState.Revoked -> state.reason
        is TransportState.KeyMismatch -> "Key mismatch (${state.code})"
        is TransportState.RepairRequired -> state.reason
    }
    val activeAddress = (state as? TransportState.Connected)?.address
    val hints = vm.pairedRouteHints

    Surface(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surface,
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Box(Modifier.size(10.dp).clip(CircleShape).background(dotColor))
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        vm.pairedHostId?.let { "Workstation · ${vm.pairedHostLabel}" } ?: "No workstation paired",
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (activeAddress != null) {
                        Text(
                            activeAddress,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Text(
                        statusSubtitle,
                        style = MaterialTheme.typography.labelMedium,
                        color = if (state.isTerminalFailure) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (vm.pairedHostId != null && !state.isTerminalFailure) {
                    Switch(
                        checked = vm.connectionEnabled,
                        onCheckedChange = vm::toggleConnection,
                    )
                }
            }

            if (hints.isNotEmpty()) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.35f))
                hints.forEach { hint ->
                    val isCurrent = state is TransportState.Connected && state.route == hint.kind
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Box(
                            Modifier.size(7.dp).clip(CircleShape).background(
                                when {
                                    isCurrent && hint.kind == RouteKind.Relay -> palette.working
                                    isCurrent -> palette.done
                                    else -> MaterialTheme.colorScheme.outline
                                },
                            ),
                        )
                        Text(hint.kind.label, style = MaterialTheme.typography.labelMedium)
                        Text(
                            hint.address,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }

            if (vm.pairedHostId != null) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (state.isTerminalFailure) {
                        Button(onClick = onRepair) { Text(stringResource(R.string.pairing_scan_button)) }
                    } else {
                        OutlinedButton(onClick = vm::reconnectNow) { Text(stringResource(R.string.settings_reconnect)) }
                    }
                    OutlinedButton(onClick = vm::unpair) { Text(stringResource(R.string.settings_unpair)) }
                }
            }
        }
    }
}

@Composable
private fun PairingSection(vm: CompanionViewModel, onOpenScanner: () -> Unit) {
    val progress = vm.pairingProgress
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        when (progress) {
            PairingProgress.Idle -> {
                if (vm.pairedHostId == null) {
                    Text("Scan the QR shown in Tamma Desktop → Settings → Devices.", style = MaterialTheme.typography.bodyMedium)
                    Button(onClick = onOpenScanner) { Text(stringResource(R.string.pairing_scan_button)) }
                } else {
                    OutlinedButton(onClick = onOpenScanner) { Text(stringResource(R.string.pairing_scan_button)) }
                }
            }
            is PairingProgress.Connecting -> {
                Text("Connecting over ${progress.route.label} to verify workstation keys…", style = MaterialTheme.typography.bodyMedium)
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.ShowingSas -> {
                QuietCard(escalated = true) {
                    Text("Verification code (SAS)", style = MaterialTheme.typography.labelMedium)
                    Text(progress.sas, style = MaterialTheme.typography.displaySmall)
                    Text(stringResource(R.string.pairing_sas_instruction), style = MaterialTheme.typography.bodyMedium)
                }
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.AwaitingApproval -> {
                QuietCard(escalated = true) {
                    Text("Verification code (SAS)", style = MaterialTheme.typography.labelMedium)
                    Text(progress.sas, style = MaterialTheme.typography.displaySmall)
                    Text(
                        "${stringResource(R.string.pairing_awaiting_approval)} (check #${progress.attempt})",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.Paired -> {
                Text("Paired with ${progress.config.hostId.take(16)}… via ${progress.route.label}.", style = MaterialTheme.typography.bodyMedium)
            }
            is PairingProgress.Failed -> {
                Text(
                    progress.reason,
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodyMedium,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = onOpenScanner) { Text(stringResource(R.string.pairing_retry)) }
                    OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
                }
            }
        }
    }
}

@Composable
private fun RevokeRow(vm: CompanionViewModel, deviceId: String, displayLabel: String, exactLabel: String) {
    var typed by rememberSaveable(deviceId) { mutableStateOf("") }
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(displayLabel, Modifier.weight(1f))
        OutlinedTextField(typed, { typed = it }, placeholder = { Text(stringResource(R.string.settings_revoke_prompt)) }, singleLine = true, modifier = Modifier.weight(1.4f))
        OutlinedButton(onClick = { vm.revokeDevice(deviceId, typed) }, enabled = typed.trim() == exactLabel) { Text(stringResource(R.string.settings_revoke)) }
    }
}
