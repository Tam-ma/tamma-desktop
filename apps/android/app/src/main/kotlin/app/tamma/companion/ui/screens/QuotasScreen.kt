package app.tamma.companion.ui.screens

import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.CostProvenance
import app.tamma.companion.domain.surfaces.Quotas
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.ui.DemoFixtures

/** Limits: pooled 5h / 7d / monthly bars with refill preview and hatched unknown (main pane). */
@Composable
fun QuotaLimits(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val now = System.currentTimeMillis()
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.quotas_limits)) }
        items(Quotas.bars(DemoFixtures.accounts, now), key = { "${it.provider}-${it.tier}" }) { bar ->
            QuotaBar(bar, stringResource(R.string.quotas_unknown))
        }
        items(DemoFixtures.accounts, key = { "badge-" + it.id }) { a ->
            Quotas.recoveredBadge(a, now)?.let { badge -> KeyValue(a.displayName, badge) }
        }
    }
}

/** Usage KPIs, model breakdown and three-bucket spend (supporting pane / usage charts). */
@Composable
fun UsageAndSpend(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val kpis = Quotas.kpis(DemoFixtures.models, requests = 1_284)
    val spend = Quotas.spend(DemoFixtures.spend)
    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.quotas_usage)) }
        item { KeyValue("Requests", kpis.requests.toString()) }
        item { KeyValue("Tokens in / out", "${kpis.inputTokens} / ${kpis.outputTokens}") }
        item { KeyValue("Cost", Quotas.formatMicros(kpis.costMicros)) }
        items(Quotas.modelBreakdown(DemoFixtures.models), key = { it.model }) { m ->
            KeyValue(m.model, "${Quotas.formatMicros(m.costMicros)} · ${(m.share * 100).toInt()}%")
        }
        item { SectionHeader(stringResource(R.string.quotas_spend)) }
        item { KeyValue(stringResource(R.string.spend_actual), "${Quotas.formatMicros(spend.actualMicros)} · ${(spend.share(CostProvenance.Actual) * 100).toInt()}%") }
        item { KeyValue(stringResource(R.string.spend_estimated), "${Quotas.formatMicros(spend.estimatedMicros)} · ${(spend.share(CostProvenance.Estimated) * 100).toInt()}%") }
        item { KeyValue(stringResource(R.string.spend_imputed), "${Quotas.formatMicros(spend.imputedMicros)} · ${(spend.share(CostProvenance.Imputed) * 100).toInt()}%") }
        item { Text("Total ${Quotas.formatMicros(spend.totalMicros)}", style = MaterialTheme.typography.titleMedium) }
    }
}
