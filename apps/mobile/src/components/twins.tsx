/**
 * RN twins of the shared design-system primitives (DESIGN-SYSTEM §4): they
 * render view-models only — all state logic lives in `src/surfaces`.
 */

import { StyleSheet, Text, View } from "react-native";

import type { ConnectionIndicator } from "../transport/connectionView";
import type { AccountChipVM, BudgetRingVM, FailoverNoticeVM, QuotaBarVM } from "../surfaces/quotas";
import type { StatePillVM } from "../surfaces/workflows";
import { Touchable } from "./Touchable";
import { color, tammaTheme } from "./theme";

const DOT_COLOR = { green: "dotGreen", blue: "dotBlue", amber: "dotAmber", gray: "dotGray", red: "dotRed" } as const;

export function ConnectionStatusDot({ indicator }: { indicator: ConnectionIndicator }) {
  return (
    <View accessible accessibilityRole="text" accessibilityLabel={indicator.accessibilityLabel} accessibilityLiveRegion="polite" style={styles.row}>
      <View style={[styles.dot, { backgroundColor: color(DOT_COLOR[indicator.color]) }]} />
      <Text style={styles.text}>{indicator.label}</Text>
      <Text style={styles.muted}> · {indicator.detail}</Text>
    </View>
  );
}

export function StatePill({ pill }: { pill: StatePillVM }) {
  // Re-keyed only on state change, so the only blink is a real transition.
  return (
    <View key={pill.animationKey} style={[styles.pill, { borderColor: color(pill.colorToken) }]}>
      <Text style={[styles.pillText, { color: color(pill.colorToken) }]}>
        {pill.icon} {pill.label}
      </Text>
    </View>
  );
}

const BAR_TOKEN = { ok: "success", approaching: "warning", exhausted: "destructive", unknown: "stateUnknown" } as const;

export function QuotaBar({ bar }: { bar: QuotaBarVM }) {
  return (
    <View
      accessible
      accessibilityRole="progressbar"
      accessibilityLabel={bar.accessibilityLabel}
      accessibilityValue={bar.fillPercent === null ? { text: "unknown" } : { min: 0, max: 100, now: Math.round(bar.fillPercent) }}
      style={styles.barRow}
    >
      <Text style={styles.barLabel}>{bar.label}</Text>
      <View style={[styles.track, bar.fillPercent === null && styles.hatched]}>
        {bar.fillPercent !== null && <View style={[styles.fill, { width: `${bar.fillPercent}%`, backgroundColor: color(BAR_TOKEN[bar.state]) }]} />}
      </View>
      <Text style={styles.barValue}>{bar.valueText}</Text>
      {bar.resetsCaption && <Text style={styles.muted}>{bar.resetsCaption}</Text>}
    </View>
  );
}

export function ProviderAccountChip({ account, onOpen }: { account: AccountChipVM; onOpen?: () => void }) {
  return (
    <View style={styles.card}>
      <Touchable control={account.open} onPress={onOpen} variant="plain" style={styles.chipHeader}>
        <View style={styles.row} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
          <View style={[styles.dot, { backgroundColor: color(account.accentToken) }]} />
          <Text style={styles.text}>
            {account.name} {account.stateIcon} {account.state}
          </Text>
          {account.inUseLabel && <Text style={styles.muted}> · {account.inUseLabel}</Text>}
        </View>
      </Touchable>
      {account.recoveredBadge && (
        <Text accessibilityLabel={`${account.recoveredBadge.label} (${account.recoveredBadge.eventType})`} style={styles.badge}>
          ↺ {account.recoveredBadge.label}
        </Text>
      )}
      {account.bars.map((bar) => (
        <QuotaBar key={bar.key} bar={bar} />
      ))}
    </View>
  );
}

export function FailoverNotice({ notice, onInspect }: { notice: FailoverNoticeVM; onInspect?: () => void }) {
  return (
    <View accessibilityRole="summary" style={[styles.card, notice.focused && styles.focused]}>
      <Text style={styles.text}>{notice.line}</Text>
      <Text style={styles.muted}>
        {notice.reason} · {notice.statusLabel}
        {notice.resetsNote ? ` · ${notice.resetsNote}` : ""}
      </Text>
      {notice.inspect && <Touchable control={notice.inspect} onPress={onInspect} />}
    </View>
  );
}

const RING_TOKEN = { ok: "success", approaching: "warning", exceeded: "destructive" } as const;

export function BudgetRing({ ring }: { ring: BudgetRingVM }) {
  return (
    <View accessible accessibilityRole="image" accessibilityLabel={ring.accessibilityLabel} style={styles.ringRow}>
      <View style={[styles.ring, { borderColor: color(RING_TOKEN[ring.state]) }]}>
        <Text style={styles.ringCenter}>{ring.centerText}</Text>
      </View>
      <View style={styles.flex}>
        <Text style={styles.text}>{ring.periodCaption}</Text>
        {ring.segments.map((s) => (
          <Text key={s.provenance} style={styles.muted}>
            {s.label} ({s.percentOfCap}%)
          </Text>
        ))}
      </View>
    </View>
  );
}

export function QueueChip({ text }: { text: string }) {
  return (
    <View accessible accessibilityRole="text" accessibilityLabel={text} style={styles.chip}>
      <Text style={styles.chipText}>{text}</Text>
    </View>
  );
}

const styles = StyleSheet.create({
  row: { flexDirection: "row", alignItems: "center", flexWrap: "wrap" },
  flex: { flex: 1 },
  dot: { width: 10, height: 10, borderRadius: 5, marginRight: tammaTheme.spacing.sm },
  text: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md },
  muted: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs },
  pill: { borderWidth: 1, borderRadius: tammaTheme.radius.pill, paddingHorizontal: tammaTheme.spacing.sm, paddingVertical: 2, alignSelf: "flex-start" },
  pillText: { fontSize: tammaTheme.type.xs, fontWeight: "600" },
  barRow: { flexDirection: "row", alignItems: "center", gap: tammaTheme.spacing.sm, marginTop: tammaTheme.spacing.xs, flexWrap: "wrap" },
  barLabel: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs, width: 56 },
  track: { flex: 1, minWidth: 80, height: 8, borderRadius: 4, backgroundColor: tammaTheme.colors.border, overflow: "hidden" },
  hatched: { backgroundColor: "transparent", borderWidth: 1, borderStyle: "dashed", borderColor: tammaTheme.colors.stateUnknown },
  fill: { height: "100%" },
  barValue: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.xs, width: 64, textAlign: "right" },
  card: { backgroundColor: tammaTheme.colors.card, borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, padding: tammaTheme.spacing.md, marginBottom: tammaTheme.spacing.md, gap: tammaTheme.spacing.xs },
  focused: { borderColor: tammaTheme.colors.primary },
  chipHeader: { alignItems: "flex-start", paddingHorizontal: 0 },
  badge: { color: tammaTheme.colors.success, fontSize: tammaTheme.type.xs },
  ringRow: { flexDirection: "row", alignItems: "center", gap: tammaTheme.spacing.lg, marginBottom: tammaTheme.spacing.md },
  ring: { width: 88, height: 88, borderRadius: 44, borderWidth: 8, alignItems: "center", justifyContent: "center" },
  ringCenter: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md, fontWeight: "700" },
  chip: { alignSelf: "flex-start", backgroundColor: tammaTheme.colors.codeBackground, borderRadius: tammaTheme.radius.pill, paddingHorizontal: tammaTheme.spacing.md, paddingVertical: tammaTheme.spacing.xs },
  chipText: { color: tammaTheme.colors.warning, fontSize: tammaTheme.type.xs },
});
