/**
 * Tamma mobile companion shell: honest connection header, five tabs
 * (Inbox · orc · Workflows · Quotas · Settings — no terminal), `tamma://`
 * deep links (cold + warm), content-free push wakes, and toasts for route
 * switches. Runs against the in-process demo host until paired.
 */

import { useEffect, useState } from "react";
import { Linking, SafeAreaView, StatusBar, StyleSheet, Text, View } from "react-native";

import { control } from "./src/a11y/controls";
import type { AppModel } from "./src/app/AppModel";
import { createDemoApp } from "./src/app/demo";
import { QrScanner } from "./src/components/QrScanner";
import { ConnectionStatusDot } from "./src/components/twins";
import { Touchable } from "./src/components/Touchable";
import { tammaTheme } from "./src/components/theme";
import { useStore } from "./src/components/useStore";
import { base64UrlEncode } from "./src/core/bytes";
import { parseDeepLink, TAB_LABELS, TABS, type Route, type TabId } from "./src/navigation/routes";
import { expoNotifier, expoRandomBytes, expoSha256, generateHardwareDeviceKeys, nativeLiveActivityBridge, subscribeToWakePushes } from "./src/platform/expo";
import { InboxScreen } from "./src/screens/InboxScreen";
import { OrcScreen } from "./src/screens/OrcScreen";
import { QuotasScreen } from "./src/screens/QuotasScreen";
import { SettingsScreen } from "./src/screens/SettingsScreen";
import { WorkflowsScreen } from "./src/screens/WorkflowsScreen";
import { connectionIndicator } from "./src/transport/connectionView";

const TAB_ROUTES: Readonly<Record<TabId, Route>> = {
  inbox: { tab: "inbox", decisionId: null },
  orc: { tab: "orc", threadId: null, subThreadId: null },
  workflows: { tab: "workflows", workflowId: null, view: null, turnId: null },
  quotas: { tab: "quotas", failoverId: null },
  settings: { tab: "settings", section: null },
};

export default function App() {
  const [model, setModel] = useState<AppModel | null>(null);

  useEffect(() => {
    let disposed = false;
    void createDemoApp({
      randomBytes: expoRandomBytes,
      notifier: expoNotifier,
      liveActivities: nativeLiveActivityBridge(),
      tzOffsetMinutes: -new Date().getTimezoneOffset(),
      pairing: {
        sha256: expoSha256,
        newNonce: () => base64UrlEncode(expoRandomBytes(16)),
        generateDeviceKeys: generateHardwareDeviceKeys,
      },
    }).then(async (demo) => {
      if (disposed) return;
      setModel(demo.model);
      await demo.model.start();
    });
    return () => {
      disposed = true;
    };
  }, []);

  if (!model) {
    return (
      <SafeAreaView style={styles.root}>
        <Text style={styles.loading}>Loading cached workspace…</Text>
      </SafeAreaView>
    );
  }
  return <Shell model={model} />;
}

function Shell({ model }: { model: AppModel }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const [route, setRoute] = useState<Route>(TAB_ROUTES.inbox);
  const [scanning, setScanning] = useState(false);

  // Deep links: cold start (initial URL) and warm (url events) land on the exact object.
  useEffect(() => {
    void Linking.getInitialURL().then((url) => {
      const parsed = url ? parseDeepLink(url) : null;
      if (parsed) setRoute(parsed);
    });
    const sub = Linking.addEventListener("url", ({ url }) => {
      const parsed = parseDeepLink(url);
      if (parsed) setRoute(parsed);
    });
    return () => sub.remove();
  }, []);

  // Content-free push wakes → E2EE sync → locally derived notifications.
  useEffect(() => subscribeToWakePushes((data) => void model.wake.handle(data)), [model]);

  const pendingQueue = ui.queue.filter((q) => q.state === "queued-local" || q.state === "sending").length;
  const indicator = connectionIndicator(ui.connection, cache.syncedAt, pendingQueue, model.tzOffsetMinutes);
  const badges: Readonly<Record<TabId, number>> = {
    inbox: cache.decisions.filter((d) => d.status === "pending").length,
    orc: cache.threads.reduce((n, t) => n + t.subThreads.filter((s) => s.status === "needs-intervention").length, 0),
    workflows: cache.workflows.filter((w) => w.state === "running").length,
    quotas: 0,
    settings: 0,
  };

  if (scanning) {
    return (
      <SafeAreaView style={styles.root}>
        <QrScanner
          onClose={() => setScanning(false)}
          onScanned={(data) => {
            setScanning(false);
            void model.scanPairingCode(data);
          }}
        />
      </SafeAreaView>
    );
  }

  return (
    <SafeAreaView style={styles.root}>
      <StatusBar barStyle="light-content" />
      <View style={styles.header}>
        <ConnectionStatusDot indicator={indicator} />
      </View>
      {ui.toast && (
        <Touchable control={control("toast:dismiss", "button", `${ui.toast}. Dismiss`)} onPress={() => model.dismissToast()} variant="plain" style={styles.toast}>
          <Text accessibilityLiveRegion="polite" style={styles.toastText}>
            {ui.toast}
          </Text>
        </Touchable>
      )}
      <View style={styles.body}>
        {route.tab === "inbox" && (
          <InboxScreen model={model} focusDecisionId={route.decisionId} onOpenDiff={(workflowId, turnId) => setRoute({ tab: "workflows", workflowId, view: "diff", turnId })} />
        )}
        {route.tab === "orc" && (
          <OrcScreen model={model} threadId={route.threadId} onOpenThread={(threadId) => setRoute({ tab: "orc", threadId, subThreadId: null })} voice={null} />
        )}
        {route.tab === "workflows" && <WorkflowsScreen model={model} route={route} onNavigate={(next) => setRoute({ tab: "workflows", ...next })} />}
        {route.tab === "quotas" && <QuotasScreen model={model} focusFailoverId={route.failoverId} />}
        {route.tab === "settings" && <SettingsScreen model={model} onScanQr={() => setScanning(true)} />}
      </View>
      <View accessibilityRole="tablist" style={styles.tabBar}>
        {TABS.map((tab) => {
          const badge = badges[tab];
          const selected = route.tab === tab;
          return (
            <Touchable
              key={tab}
              control={control(`tab:${tab}`, "tab", `${TAB_LABELS[tab]}${badge > 0 ? `, ${badge}` : ""}`, { selected })}
              onPress={() => setRoute(TAB_ROUTES[tab])}
              variant="plain"
              style={styles.tab}
            >
              <Text style={[styles.tabLabel, selected && styles.tabSelected]}>{TAB_LABELS[tab]}</Text>
              {badge > 0 && <Text style={[styles.badge, tab === "inbox" && styles.badgeAlert]}>{badge}</Text>}
            </Touchable>
          );
        })}
      </View>
    </SafeAreaView>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: tammaTheme.colors.background },
  loading: { color: tammaTheme.colors.muted, textAlign: "center", marginTop: 64 },
  header: { paddingHorizontal: tammaTheme.spacing.lg, paddingVertical: tammaTheme.spacing.sm, borderBottomWidth: 1, borderBottomColor: tammaTheme.colors.border },
  toast: { backgroundColor: tammaTheme.colors.card, marginHorizontal: tammaTheme.spacing.lg, marginTop: tammaTheme.spacing.sm },
  toastText: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.sm },
  body: { flex: 1 },
  tabBar: { flexDirection: "row", borderTopWidth: 1, borderTopColor: tammaTheme.colors.border, backgroundColor: tammaTheme.colors.card },
  tab: { flex: 1, paddingHorizontal: 0, borderRadius: 0 },
  tabLabel: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs, fontWeight: "600" },
  tabSelected: { color: tammaTheme.colors.primary },
  badge: { color: tammaTheme.colors.muted, fontSize: tammaTheme.type.xs },
  badgeAlert: { color: tammaTheme.colors.destructive },
});
