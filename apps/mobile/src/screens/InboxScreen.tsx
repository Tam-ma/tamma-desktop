import { ScrollView, Text } from "react-native";

import type { AppModel } from "../app/AppModel";
import { DecisionCard } from "../components/DecisionCard";
import { Touchable } from "../components/Touchable";
import { useStore } from "../components/useStore";
import { buildInboxVM } from "../surfaces/inbox";
import { screen } from "./shared";

export function InboxScreen({ model, focusDecisionId, onOpenDiff }: { model: AppModel; focusDecisionId: string | null; onOpenDiff: (workflowId: string, turnId: string) => void }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const vm = buildInboxVM({ cache, local: ui.cardStates, acknowledged: model.inbox.acknowledged, queue: ui.queue, nowMs: Date.now(), tzOffsetMinutes: model.tzOffsetMinutes });
  const cards = focusDecisionId ? [...vm.cards].sort((a, b) => Number(b.id === focusDecisionId) - Number(a.id === focusDecisionId)) : vm.cards;
  return (
    <ScrollView style={screen.root} contentContainerStyle={screen.content}>
      <Text accessibilityRole="header" style={screen.title}>
        {vm.title} · {vm.pendingCount} pending
      </Text>
      {vm.bulkApprove && (
        <Touchable
          control={vm.bulkApprove}
          onPress={() => void model.inbox.bulkApprove(vm.cards.filter((c) => c.bulkSelectable).map((c) => c.id))}
        />
      )}
      {vm.emptyState && <Text style={screen.empty}>{vm.emptyState}</Text>}
      {cards.map((card) => (
        <DecisionCard
          key={card.key}
          card={card}
          handlers={{
            onApprove: () => void model.inbox.respond(card.id, { action: "approve" }),
            onReject: () => void model.inbox.respond(card.id, { action: "reject", note: null }),
            onVote: (optionId) => void model.inbox.respond(card.id, { action: "vote", optionId }),
            onEscalate: () => void model.inbox.respond(card.id, { action: "escalate", until: null, reason: "decide later from mobile" }),
            onAcknowledge: () => {
              model.inbox.acknowledge(card.id);
              model.ui.set((s) => ({ ...s }));
            },
            onOpenDiff: () => {
              const ref = cache.decisions.find((d) => d.id === card.id)?.diffRef;
              if (ref) onOpenDiff(ref.workflowId, ref.turnId);
            },
          }}
        />
      ))}
    </ScrollView>
  );
}
