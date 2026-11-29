import { StyleSheet, Text, View } from "react-native";

import type { DecisionCardVM } from "../surfaces/inbox";
import { Touchable } from "./Touchable";
import { tammaTheme } from "./theme";

export interface DecisionCardHandlers {
  readonly onApprove: () => void;
  readonly onReject: () => void;
  readonly onVote: (optionId: string) => void;
  readonly onEscalate: () => void;
  readonly onAcknowledge: () => void;
  readonly onOpenDiff: () => void;
}

export function DecisionCard({ card, handlers }: { card: DecisionCardVM; handlers: DecisionCardHandlers }) {
  const { controls } = card;
  return (
    <View style={[styles.card, card.alwaysEscalate && styles.alwaysEscalate]}>
      <View accessible accessibilityRole="header" accessibilityLabel={card.accessibilityLabel}>
        <Text style={[styles.heading, card.alwaysEscalate && styles.headingDanger]}>{card.heading}</Text>
        <Text style={styles.meta}>
          {card.sourceLabel} · {card.ageLabel}
        </Text>
        <Text style={styles.title}>{card.title}</Text>
        <Text style={styles.body}>{card.subject}</Text>
        <Text style={styles.why}>{card.whyLine}</Text>
        <Text style={styles.meta}>{card.chips.join(" · ")}</Text>
      </View>
      {card.alwaysEscalate && <Text style={styles.classLabel}>Always-escalate class: {card.alwaysEscalate.classLabel}</Text>}
      {card.notice && (
        <Text accessibilityRole={card.notice.role === "alert" ? "alert" : "text"} accessibilityLiveRegion="polite" style={[styles.notice, card.notice.role === "alert" && styles.noticeAlert]}>
          {card.notice.text}
        </Text>
      )}
      {controls.acknowledge && (
        <Touchable control={controls.acknowledge} onPress={handlers.onAcknowledge} variant="plain" style={styles.ack}>
          <Text style={styles.body}>
            {controls.acknowledge.checked ? "☑" : "☐"} {controls.acknowledge.label}
          </Text>
        </Touchable>
      )}
      <View style={styles.actions}>
        {controls.approve && <Touchable control={controls.approve} onPress={handlers.onApprove} variant="primary" />}
        {controls.reject && <Touchable control={controls.reject} onPress={handlers.onReject} variant="destructive" />}
        {card.controls.votes.map((vote, i) => (
          <Touchable key={vote.id} control={vote} onPress={() => handlers.onVote(vote.id.split(":vote:")[1] ?? String(i))} />
        ))}
        <Touchable control={controls.escalate} onPress={handlers.onEscalate} />
        {controls.diff && <Touchable control={controls.diff} onPress={handlers.onOpenDiff} variant="plain" />}
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  card: { backgroundColor: tammaTheme.colors.card, borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, padding: tammaTheme.spacing.md, marginBottom: tammaTheme.spacing.md, gap: tammaTheme.spacing.sm },
  alwaysEscalate: { borderColor: tammaTheme.colors.destructive, borderWidth: 2 },
  heading: { color: tammaTheme.colors.warning, fontSize: tammaTheme.type.xs, fontWeight: "700" },
  headingDanger: { color: tammaTheme.colors.destructive },
  meta: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs },
  title: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.lg, fontWeight: "600" },
  body: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md },
  why: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.sm, fontStyle: "italic" },
  classLabel: { color: tammaTheme.colors.destructive, fontSize: tammaTheme.type.sm, fontWeight: "600" },
  notice: { color: tammaTheme.colors.info, fontSize: tammaTheme.type.sm },
  noticeAlert: { color: tammaTheme.colors.destructive },
  ack: { alignItems: "flex-start", paddingHorizontal: 0 },
  actions: { flexDirection: "row", flexWrap: "wrap", gap: tammaTheme.spacing.sm },
});
