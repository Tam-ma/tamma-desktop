/**
 * The only pressable in the app. It renders a view-model `Control`, so every
 * tappable element gets an explicit role + label, a ≥ 44 pt hit area, and its
 * disabled reason exposed to screen readers (a source-scan test forbids raw
 * `Pressable`/`Touchable*` anywhere else).
 */

import type { ReactNode } from "react";
import { Pressable, StyleSheet, Text, type StyleProp, type ViewStyle } from "react-native";

import { MIN_TOUCH_TARGET, rnAccessibilityProps, type Control } from "../a11y/controls";
import { tammaTheme } from "./theme";

export interface TouchableProps {
  readonly control: Control;
  readonly onPress?: (() => void) | undefined;
  readonly onLongPress?: (() => void) | undefined;
  readonly onPressIn?: (() => void) | undefined;
  readonly onPressOut?: (() => void) | undefined;
  readonly children?: ReactNode | undefined;
  readonly style?: StyleProp<ViewStyle> | undefined;
  readonly variant?: "primary" | "secondary" | "destructive" | "plain";
}

export function Touchable({ control, onPress, onLongPress, onPressIn, onPressOut, children, style, variant = "secondary" }: TouchableProps) {
  const isDestructive = variant === "destructive" || control.destructive;
  return (
    <Pressable
      {...rnAccessibilityProps(control)}
      disabled={control.disabled}
      onPress={onPress}
      onLongPress={onLongPress}
      onPressIn={onPressIn}
      onPressOut={onPressOut}
      hitSlop={4}
      style={({ pressed }) => [
        styles.base,
        variant === "primary" && styles.primary,
        variant !== "plain" && variant !== "primary" && styles.secondary,
        isDestructive && variant !== "plain" && styles.destructive,
        control.disabled && styles.disabled,
        pressed && styles.pressed,
        style,
      ]}
    >
      {children ?? (
        <Text style={[styles.label, variant === "primary" && styles.primaryLabel, isDestructive && styles.destructiveLabel]}>{control.label}</Text>
      )}
    </Pressable>
  );
}

const styles = StyleSheet.create({
  base: {
    minHeight: MIN_TOUCH_TARGET,
    minWidth: MIN_TOUCH_TARGET,
    justifyContent: "center",
    alignItems: "center",
    paddingHorizontal: tammaTheme.spacing.md,
    borderRadius: tammaTheme.radius.md,
  },
  primary: { backgroundColor: tammaTheme.colors.primary },
  secondary: { borderWidth: 1, borderColor: tammaTheme.colors.border },
  destructive: { borderColor: tammaTheme.colors.destructive },
  disabled: { opacity: 0.45 },
  pressed: { opacity: 0.7 },
  label: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md, fontWeight: "600" },
  primaryLabel: { color: tammaTheme.colors.primaryForeground },
  destructiveLabel: { color: tammaTheme.colors.destructive },
});
