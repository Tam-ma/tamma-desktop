package app.tamma.companion.ui.screens

import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import app.tamma.companion.R
import app.tamma.companion.ui.CompanionViewModel

/** Limits: pooled 5h / 7d / monthly bars with refill preview and hatched unknown (main pane). */
@Composable
fun QuotaLimits(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.quotas_limits)) }
        item { Text("Connect a workstation to view provider limits.") }
    }
}

@Composable
fun UsageAndSpend(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.quotas_usage)) }
        item { Text("Connect a workstation to view usage and spend.") }
    }
}
