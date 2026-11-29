import { ScrollView, StyleSheet, Text, View } from "react-native";

import type { DiffFileVM } from "../surfaces/workflows";
import { Touchable } from "./Touchable";
import { MONO_FONT, tammaTheme } from "./theme";

/** One file of a turn diff: summary row first, hunks only once expanded (word-wrap off, horizontal scroll). */
export function DiffFile({ file, onToggle, onLoadMore }: { file: DiffFileVM; onToggle: () => void; onLoadMore: () => void }) {
  return (
    <View style={styles.file}>
      <Touchable control={file.toggle} onPress={onToggle} variant="plain" style={styles.header}>
        <View style={styles.headerRow} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
          <Text style={styles.path}>{file.path}</Text>
          <Text style={styles.stat}>
            {file.stat} {"▊".repeat(file.barAdd)}
          </Text>
        </View>
      </Touchable>
      {file.loading && <Text style={styles.muted}>Loading hunks…</Text>}
      {file.error && (
        <Text accessibilityRole="alert" style={styles.error}>
          {file.error}
        </Text>
      )}
      {file.hunks.map((hunk) => (
        <ScrollView key={hunk.key} horizontal style={styles.hunk}>
          <View>
            <Text style={styles.hunkHeader}>{hunk.header}</Text>
            {hunk.lines.map((line) => (
              <Text key={line.key} style={[styles.line, line.kind === "add" && styles.add, line.kind === "del" && styles.del]} numberOfLines={1}>
                {line.gutter} {line.text}
              </Text>
            ))}
          </View>
        </ScrollView>
      ))}
      {file.loadMore && <Touchable control={file.loadMore} onPress={onLoadMore} />}
    </View>
  );
}

const styles = StyleSheet.create({
  file: { borderColor: tammaTheme.colors.border, borderWidth: 1, borderRadius: tammaTheme.radius.md, marginBottom: tammaTheme.spacing.sm, overflow: "hidden" },
  header: { alignItems: "stretch" },
  headerRow: { flexDirection: "row", justifyContent: "space-between", gap: tammaTheme.spacing.sm },
  path: { color: tammaTheme.colors.foreground, fontFamily: MONO_FONT, fontSize: tammaTheme.type.sm, flexShrink: 1 },
  stat: { color: tammaTheme.colors.muted, fontFamily: MONO_FONT, fontSize: tammaTheme.type.xs },
  muted: { color: tammaTheme.colors.muted, padding: tammaTheme.spacing.sm },
  error: { color: tammaTheme.colors.destructive, padding: tammaTheme.spacing.sm },
  hunk: { backgroundColor: tammaTheme.colors.codeBackground },
  hunkHeader: { color: tammaTheme.colors.info, fontFamily: MONO_FONT, fontSize: tammaTheme.type.xs, padding: tammaTheme.spacing.xs },
  line: { color: tammaTheme.colors.foreground, fontFamily: MONO_FONT, fontSize: tammaTheme.type.xs, paddingHorizontal: tammaTheme.spacing.xs },
  add: { backgroundColor: tammaTheme.colors.diffAdd },
  del: { backgroundColor: tammaTheme.colors.diffDel },
});
