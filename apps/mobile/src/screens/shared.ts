import { StyleSheet } from "react-native";

import { tammaTheme } from "../components/theme";

export const screen = StyleSheet.create({
  root: { flex: 1, backgroundColor: tammaTheme.colors.background },
  content: { padding: tammaTheme.spacing.lg, paddingBottom: tammaTheme.spacing.xxl },
  title: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.xl, fontWeight: "700", marginBottom: tammaTheme.spacing.md },
  section: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.sm, fontWeight: "700", marginTop: tammaTheme.spacing.lg, marginBottom: tammaTheme.spacing.sm, textTransform: "uppercase" },
  body: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md },
  muted: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.sm },
  empty: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.lg, textAlign: "center", marginTop: tammaTheme.spacing.xxl },
  card: { backgroundColor: tammaTheme.colors.card, borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, padding: tammaTheme.spacing.md, marginBottom: tammaTheme.spacing.md, gap: tammaTheme.spacing.xs },
  row: { flexDirection: "row", flexWrap: "wrap", gap: tammaTheme.spacing.sm, alignItems: "center" },
  input: { minHeight: 44, color: tammaTheme.colors.foreground, borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, paddingHorizontal: tammaTheme.spacing.md, fontSize: tammaTheme.type.lg },
});
