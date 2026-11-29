import { StyleSheet, Text, View } from "react-native";

import type { AutonomyDialVM } from "../surfaces/orc";
import { Touchable } from "./Touchable";
import { tammaTheme } from "./theme";

/**
 * Full Autonomy Dial (DESIGN-SYSTEM §4.3): an adjustable control (VoiceOver /
 * TalkBack increment & decrement) plus explicit ±1 steppers. The value shown
 * is the daemon's; a pending edit is labelled, never displayed as applied.
 */
export function AutonomyDial({ dial, onChange }: { dial: AutonomyDialVM; onChange: (value: number) => void }) {
  return (
    <View style={styles.card}>
      <View
        accessible
        accessibilityRole={dial.slider.role}
        accessibilityLabel={dial.slider.label}
        accessibilityValue={dial.slider.value ?? undefined}
        accessibilityState={{ disabled: dial.slider.disabled }}
        accessibilityHint={dial.slider.disabledReason ?? undefined}
        accessibilityActions={[{ name: "increment" }, { name: "decrement" }]}
        onAccessibilityAction={(event) => {
          if (dial.slider.disabled) return;
          if (event.nativeEvent.actionName === "increment" && dial.value < dial.max) onChange(dial.value + 1);
          if (event.nativeEvent.actionName === "decrement" && dial.value > dial.min) onChange(dial.value - 1);
        }}
        style={styles.valueRow}
      >
        <Text style={styles.value}>{dial.value}</Text>
        <Text style={styles.range}>
          {dial.min}–{dial.max}
          {dial.pendingValue !== null ? ` · setting ${dial.pendingValue}…` : ""}
        </Text>
      </View>
      <Text style={styles.effect}>{dial.effectLine}</Text>
      <View style={styles.steppers}>
        <Touchable control={dial.decrement} onPress={() => onChange(dial.value - 1)}>
          <Text style={styles.stepper}>−</Text>
        </Touchable>
        <Touchable control={dial.increment} onPress={() => onChange(dial.value + 1)}>
          <Text style={styles.stepper}>+</Text>
        </Touchable>
      </View>
      {dial.ticks.map((t) => (
        <Text key={t.key} style={styles.tick}>
          {t.alwaysHuman ? `⛔ ${t.label}: always escalates` : `▏${t.at} ${t.label}`}
        </Text>
      ))}
      {dial.slider.disabledReason && <Text style={styles.tick}>{dial.slider.disabledReason}</Text>}
    </View>
  );
}

const styles = StyleSheet.create({
  card: { backgroundColor: tammaTheme.colors.card, borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, padding: tammaTheme.spacing.md, gap: tammaTheme.spacing.xs, marginBottom: tammaTheme.spacing.md },
  valueRow: { flexDirection: "row", alignItems: "baseline", gap: tammaTheme.spacing.sm, minHeight: 44 },
  value: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.xxl, fontWeight: "700" },
  range: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.sm },
  effect: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.sm },
  steppers: { flexDirection: "row", gap: tammaTheme.spacing.sm },
  stepper: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.xl, fontWeight: "700" },
  tick: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs },
});
