package app.tamma.companion.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.Quotas
import app.tamma.companion.ui.CompanionViewModel

/** Limits: pooled 5h / 7d / monthly bars with refill preview and hatched unknown (main pane). */
@Composable
fun QuotaLimits(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val nowMs = System.currentTimeMillis()
    val accounts = vm.quotaProjection.accounts
    val bars = Quotas.bars(accounts, nowMs)
    val unknownLabel = stringResource(R.string.quotas_unknown)

    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader("${stringResource(R.string.quotas_limits)} · ${routeLabel(vm.route.route)}") }
        if (bars.isEmpty()) {
            item {
                Text(
                    text = stringResource(if (vm.route.online) R.string.quotas_empty else R.string.quotas_offline_limits),
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }
        } else {
            items(bars, key = { "${it.provider}:${it.tier.name}" }) { bar ->
                QuotaBar(bar, unknownLabel)
            }
            items(accounts, key = { "acct-${it.id}" }) { acct ->
                val recovered = Quotas.recoveredBadge(acct, nowMs)
                if (recovered != null) {
                    Row(Modifier.padding(horizontal = 16.dp, vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(acct.displayName, style = MaterialTheme.typography.bodySmall)
                        Chip(stringResource(R.string.quota_recovered_badge), emphasis = true)
                    }
                }
            }
        }
    }
}

@Composable
fun UsageAndSpend(vm: CompanionViewModel, modifier: Modifier = Modifier) {
    vm.version
    val proj = vm.quotaProjection
    val kpis = Quotas.kpis(proj.models, proj.requests)
    val breakdown = Quotas.modelBreakdown(proj.models)
    val spend = Quotas.spend(proj.spendEntries)

    LazyColumn(modifier.fillMaxSize()) {
        item { SectionHeader(stringResource(R.string.quotas_usage)) }
        if (proj.accounts.isEmpty() && proj.models.isEmpty() && proj.spendEntries.isEmpty()) {
            item {
                Text(
                    text = stringResource(if (vm.route.online) R.string.quotas_empty else R.string.quotas_offline_usage),
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }
        } else {
            item {
                QuietCard {
                    KeyValue("Requests", kpis.requests.toString())
                    KeyValue("Input tokens", kpis.inputTokens.toString())
                    KeyValue("Output tokens", kpis.outputTokens.toString())
                    KeyValue("Total cost", Quotas.formatMicros(kpis.costMicros))
                }
            }
            if (breakdown.isNotEmpty()) {
                item { SectionHeader("Models") }
                items(breakdown, key = { it.model }) { share ->
                    KeyValue(share.model, "${Quotas.formatMicros(share.costMicros)} (${(share.share * 100).toInt()}%)")
                }
            }
            item { SectionHeader(stringResource(R.string.quotas_spend)) }
            item {
                QuietCard {
                    KeyValue(stringResource(R.string.spend_actual), Quotas.formatMicros(spend.actualMicros))
                    KeyValue(stringResource(R.string.spend_estimated), Quotas.formatMicros(spend.estimatedMicros))
                    KeyValue(stringResource(R.string.spend_imputed), Quotas.formatMicros(spend.imputedMicros))
                }
            }
        }
    }
}
