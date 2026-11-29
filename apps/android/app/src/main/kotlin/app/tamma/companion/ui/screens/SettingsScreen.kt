package app.tamma.companion.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.PairingStage
import app.tamma.companion.domain.surfaces.QuietHours
import app.tamma.companion.domain.surfaces.RelayPrivacyStatement
import app.tamma.companion.ui.CompanionViewModel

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
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.settings_route)) }
        item { KeyValue(vm.route.route.label, vm.route.label) }
        item { SwitchRow("Simulate offline (demo host)", !vm.route.online) { vm.setOffline(it) } }

        item { SectionHeader(stringResource(R.string.settings_pairing)) }
        item { PairingSection(vm) }

        item { SectionHeader(stringResource(R.string.settings_devices)) }
        items(s.devices, key = { it.id }) { d -> RevokeRow(vm, d.id, d.label) }

        item { SectionHeader(stringResource(R.string.settings_quiet_hours)) }
        item { SwitchRow("22:00 – 07:00", s.notifications.quietHours != null) { on -> vm.mutate { s.setQuietHours(if (on) QuietHours(22 * 60, 7 * 60) else null) } } }
        item { SwitchRow(stringResource(R.string.settings_time_sensitive), s.notifications.timeSensitiveEscalations) { vm.mutate { s.setTimeSensitive(it) } } }

        item { SectionHeader(stringResource(R.string.settings_voice)) }
        item { SwitchRow(s.voice.engineLabel, s.voice.cloudDictationOptIn) { vm.mutate { s.setCloudDictation(it) } } }
        item { SwitchRow(stringResource(R.string.settings_dynamic_color), vm.dynamicColor) { vm.dynamicColor = it } }

        item { SectionHeader(stringResource(R.string.settings_queue)) }
        items(vm.session.queue.items, key = { "q-" + it.commandId }) { q ->
            KeyValue(q.text.take(40), if (q.heldByRelay) "${q.state.copy} · held by relay" else q.state.copy)
        }

        item { SectionHeader("${stringResource(R.string.settings_privacy)} v${RelayPrivacyStatement.VERSION}") }
        item { Text(RelayPrivacyStatement.SUMMARY, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodyMedium) }
        items(RelayPrivacyStatement.CANNOT_SEE) { line -> Text("· $line", Modifier.padding(horizontal = 16.dp, vertical = 2.dp), style = MaterialTheme.typography.bodyMedium) }
    }
}

@Composable
private fun PairingSection(vm: CompanionViewModel) {
    val flow = vm.settings.pairing
    var typed by rememberSaveable { mutableStateOf("") }
    when (val stage = flow.stage) {
        PairingStage.Idle -> Text("Scan the QR shown in Tamma Desktop → Settings → Devices.", Modifier.padding(horizontal = 16.dp))
        is PairingStage.CompareSas -> Row(Modifier.padding(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(stage.sas, style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(typed, { typed = it.take(6) }, label = { Text(stringResource(R.string.settings_sas_prompt)) }, singleLine = true, modifier = Modifier.weight(1f))
            OutlinedButton(onClick = { vm.mutate { flow.confirmSas(typed) } }) { Text("OK") }
        }
        else -> Text(stage.toString().substringBefore('('), Modifier.padding(horizontal = 16.dp))
    }
}

@Composable
private fun RevokeRow(vm: CompanionViewModel, deviceId: String, label: String) {
    var typed by rememberSaveable(deviceId) { mutableStateOf("") }
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, Modifier.weight(1f))
        OutlinedTextField(typed, { typed = it }, placeholder = { Text(stringResource(R.string.settings_revoke_prompt)) }, singleLine = true, modifier = Modifier.weight(1.4f))
        OutlinedButton(onClick = { vm.mutate { vm.settings.revoke(deviceId, typed) } }, enabled = typed.trim() == label) { Text(stringResource(R.string.settings_revoke)) }
    }
}
