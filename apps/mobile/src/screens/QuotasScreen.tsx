import { useState } from "react";
import { ScrollView, Text } from "react-native";

import type { AppModel } from "../app/AppModel";
import { BudgetRing, FailoverNotice, ProviderAccountChip } from "../components/twins";
import { useStore } from "../components/useStore";
import { buildQuotasVM } from "../surfaces/quotas";
import { screen } from "./shared";

export function QuotasScreen({ model, focusFailoverId }: { model: AppModel; focusFailoverId: string | null }) {
  const cache = useStore(model.cache);
  const [inspecting, setInspecting] = useState<string | null>(null);
  const vm = buildQuotasVM(cache, Date.now(), focusFailoverId, model.tzOffsetMinutes);
  return (
    <ScrollView style={screen.root} contentContainerStyle={screen.content}>
      <Text accessibilityRole="header" style={screen.title}>
        Quotas &amp; cost
      </Text>
      {vm.budget ? <BudgetRing ring={vm.budget} /> : <Text style={screen.muted}>Budget: unknown until the workstation syncs</Text>}
      <Text style={screen.section}>Accounts</Text>
      {vm.accounts.map((a) => (
        <ProviderAccountChip key={a.key} account={a} />
      ))}
      <Text style={screen.section}>Failovers</Text>
      {vm.failovers.length === 0 && <Text style={screen.muted}>No failovers.</Text>}
      {vm.failovers.map((f) => (
        <FailoverNotice key={f.key} notice={f} onInspect={() => setInspecting(f.key)} />
      ))}
      {inspecting && (
        <Text accessibilityRole="alert" style={screen.muted}>
          Context handoff summaries open from the synced handoff document ({inspecting}).
        </Text>
      )}
    </ScrollView>
  );
}
