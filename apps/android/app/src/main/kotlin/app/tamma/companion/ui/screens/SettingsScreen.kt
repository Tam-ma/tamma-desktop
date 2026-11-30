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
import app.tamma.companion.domain.transport.UserFacingErrors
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
                    stringResource(if (vm.route.online) R.string.settings_devices_empty else R.string.settings_devices_offline),
                    Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        } else {
            items(s.devices, key = { it.id }) { d ->
                RevokeRow(
                    vm,
                    d.id,
                    if (d.isThisDevice) stringResource(R.string.settings_this_device, d.label) else d.label,
                    d.label,
                )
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
                q.state == QueueState.Failed && failure != null -> UserFacingErrors.fromRaw(failure.reason).message
                else -> queueStateLabel(q.state, q.heldByRelay)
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

/** Paired computer card with live dot, friendly route (Local network / Relay), and on/off switch. */
@Composable
private fun MachinesSection(vm: CompanionViewModel, onRepair: () -> Unit) {
    val palette = QuietStudio.statusPalette()
    val state = vm.transportState
    val computerName = vm.computerDisplayName(stringResource(R.string.your_computer))
    val dotColor = when (state) {
        is TransportState.Connected -> if (state.route == RouteKind.Relay) palette.working else palette.done
        is TransportState.Connecting, is TransportState.Reconnecting -> palette.approval
        is TransportState.Revoked, is TransportState.KeyMismatch, is TransportState.RepairRequired -> MaterialTheme.colorScheme.error
        TransportState.Unpaired, is TransportState.Offline -> MaterialTheme.colorScheme.onSurfaceVariant
    }
    val terminalError = when (state) {
        is TransportState.Revoked -> UserFacingErrors.fromCode("DEVICE.REVOKED", state.reason)
        is TransportState.KeyMismatch -> UserFacingErrors.fromCode(state.code, null)
        is TransportState.RepairRequired -> UserFacingErrors.fromCode("DEVICE.REPAIR_REQUIRED", state.reason)
        else -> null
    }
    val statusSubtitle = when (state) {
        TransportState.Unpaired -> stringResource(R.string.status_not_paired)
        is TransportState.Connecting -> stringResource(R.string.status_connecting, routeLabel(state.route))
        is TransportState.Connected -> stringResource(R.string.status_connected, routeLabel(state.route)) +
            (state.latencyMs?.let { " · $it ms" } ?: "")
        is TransportState.Reconnecting -> stringResource(R.string.status_reconnecting, (state.nextRetryMs / 1000L).coerceAtLeast(1L))
        is TransportState.Offline -> stringResource(if (!vm.connectionEnabled) R.string.status_paused else R.string.route_offline_label)
        is TransportState.Revoked, is TransportState.KeyMismatch, is TransportState.RepairRequired -> null
    }
    val routeKinds = vm.pairedRouteHints.map { it.kind }.distinct()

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
                        if (vm.pairedHostId != null) computerName else stringResource(R.string.settings_no_computer_paired),
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (statusSubtitle != null) {
                        Text(
                            statusSubtitle,
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                if (vm.pairedHostId != null && !state.isTerminalFailure) {
                    Switch(
                        checked = vm.connectionEnabled,
                        onCheckedChange = vm::toggleConnection,
                    )
                }
            }

            if (terminalError != null) {
                FriendlyErrorBanner(terminalError)
            }

            if (routeKinds.isNotEmpty()) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.35f))
                routeKinds.forEach { kind ->
                    val isCurrent = state is TransportState.Connected && state.route == kind
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Box(
                            Modifier.size(7.dp).clip(CircleShape).background(
                                when {
                                    isCurrent && kind == RouteKind.Relay -> palette.working
                                    isCurrent -> palette.done
                                    else -> MaterialTheme.colorScheme.outline
                                },
                            ),
                        )
                        Text(routeLabel(kind), style = MaterialTheme.typography.labelMedium)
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
    val computerName = vm.computerDisplayName(stringResource(R.string.your_computer))
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        when (progress) {
            PairingProgress.Idle -> {
                if (vm.pairedHostId == null) {
                    Text(stringResource(R.string.pairing_idle_hint), style = MaterialTheme.typography.bodyMedium)
                    Button(onClick = onOpenScanner) { Text(stringResource(R.string.pairing_scan_button)) }
                } else {
                    OutlinedButton(onClick = onOpenScanner) { Text(stringResource(R.string.pairing_scan_button)) }
                }
            }
            is PairingProgress.Connecting -> {
                Text(stringResource(R.string.pairing_connecting_hint), style = MaterialTheme.typography.bodyMedium)
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.ShowingSas -> {
                QuietCard(escalated = true) {
                    Text(stringResource(R.string.pairing_verification_code), style = MaterialTheme.typography.labelMedium)
                    Text(progress.sas, style = MaterialTheme.typography.displaySmall)
                    Text(stringResource(R.string.pairing_sas_instruction), style = MaterialTheme.typography.bodyMedium)
                }
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.AwaitingApproval -> {
                QuietCard(escalated = true) {
                    Text(stringResource(R.string.pairing_verification_code), style = MaterialTheme.typography.labelMedium)
                    Text(progress.sas, style = MaterialTheme.typography.displaySmall)
                    Text(stringResource(R.string.pairing_awaiting_check), style = MaterialTheme.typography.bodyMedium)
                }
                OutlinedButton(onClick = vm::cancelPairing) { Text(stringResource(R.string.cancel)) }
            }
            is PairingProgress.Paired -> {
                Text(
                    stringResource(R.string.pairing_paired_with, computerName, routeLabel(progress.route)),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            is PairingProgress.Failed -> {
                FriendlyErrorBanner(UserFacingErrors.fromCode(progress.code, progress.reason))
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
