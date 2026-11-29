import { useState } from "react";
import { ScrollView, Text, TextInput, View } from "react-native";

import { control } from "../a11y/controls";
import type { AppModel } from "../app/AppModel";
import { ConnectionStatusDot } from "../components/twins";
import { Touchable } from "../components/Touchable";
import { useStore } from "../components/useStore";
import { NOTIFICATION_CATEGORIES } from "../push/evaluate";
import { buildSettingsVM, revokeDevice } from "../surfaces/settings";
import { connectionIndicator } from "../transport/connectionView";
import { screen } from "./shared";

export function SettingsScreen({ model, onScanQr }: { model: AppModel; onScanQr: () => void }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const [revoking, setRevoking] = useState<{ deviceId: string; typed: string } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const pending = ui.queue.filter((q) => q.state === "queued-local" || q.state === "sending").length;
  const vm = buildSettingsVM({
    cache,
    connection: connectionIndicator(ui.connection, cache.syncedAt, pending, model.tzOffsetMinutes),
    online: model.online,
    pairing: ui.pairing,
    notifications: ui.notifications,
    voice: ui.voice,
    queue: ui.queue,
    notEditableReason: (item) => model.queue.notEditableReason(item),
    nowMs: Date.now(),
    tzOffsetMinutes: model.tzOffsetMinutes,
  });

  return (
    <ScrollView style={screen.root} contentContainerStyle={screen.content}>
      <Text accessibilityRole="header" style={screen.title}>
        Settings
      </Text>

      <Text style={screen.section}>Connection · {vm.connection.routeLabel}</Text>
      <ConnectionStatusDot indicator={vm.connection} />
      <Touchable control={vm.syncNow} onPress={() => void model.syncNow()} style={{ alignSelf: "flex-start", marginTop: 8 }} />

      <Text style={screen.section}>Pairing</Text>
      <View style={screen.card}>
        <Text style={screen.body}>{vm.pairing.stageLabel}</Text>
        <Text style={screen.muted}>{vm.pairing.instructions}</Text>
        {vm.pairing.sas && (
          <Text accessibilityLabel={`Code ${vm.pairing.sas.split("").join(" ")}`} style={[screen.title, { letterSpacing: 8 }]}>
            {vm.pairing.sas}
          </Text>
        )}
        <View style={screen.row}>
          {vm.pairing.controls.map((c) => (
            <Touchable key={c.id} control={c} onPress={c.id === "pairing:scan" || c.id === "pairing:restart" ? onScanQr : () => void model.pairingAction(c.id)} />
          ))}
        </View>
      </View>

      <Text style={screen.section}>Paired devices</Text>
      {vm.devices.map((d) => (
        <View key={d.key} style={screen.card}>
          <Text style={screen.body}>{d.label}</Text>
          <Text style={screen.muted}>{d.detail}</Text>
          {revoking?.deviceId === d.key ? (
            <View style={{ gap: 8 }}>
              <Text style={screen.muted}>Type “{cache.devices.find((x) => x.id === d.key)?.label}” to revoke. Its sockets close immediately and reconnects are rejected.</Text>
              <TextInput accessibilityLabel="Type the device name to confirm revocation" style={screen.input} value={revoking.typed} onChangeText={(typed) => setRevoking({ deviceId: d.key, typed })} autoCapitalize="none" />
              <View style={screen.row}>
                <Touchable
                  control={control(`device:${d.key}:revoke:confirm`, "button", `Confirm revoking ${d.label}`, { destructive: true })}
                  onPress={() => {
                    const device = cache.devices.find((x) => x.id === d.key);
                    if (!device) return;
                    void revokeDevice(model.commands, device, revoking.typed, model.online).then((r) => {
                      setNotice(r.kind === "confirmation-mismatch" ? "The name did not match — nothing was revoked." : r.kind === "unreachable" ? `Not revoked — ${r.reason}` : r.receipt.status === "applied" ? `Revoked — receipt ${r.receipt.receiptId}` : `Not revoked: ${"reason" in r.receipt ? r.receipt.reason : r.receipt.status}`);
                      setRevoking(null);
                      void model.syncNow();
                    });
                  }}
                  variant="destructive"
                />
                <Touchable control={control(`device:${d.key}:revoke:cancel`, "button", "Cancel revocation")} onPress={() => setRevoking(null)} />
              </View>
            </View>
          ) : (
            d.revoke && <Touchable control={d.revoke} onPress={() => setRevoking({ deviceId: d.key, typed: "" })} variant="destructive" style={{ alignSelf: "flex-start" }} />
          )}
        </View>
      ))}
      {notice && (
        <Text accessibilityRole="alert" style={screen.muted}>
          {notice}
        </Text>
      )}

      <Text style={screen.section}>Notifications</Text>
      {vm.notificationToggles.map((t, i) => {
        const category = NOTIFICATION_CATEGORIES[i];
        return (
          <Toggle
            key={t.id}
            control={t}
            onPress={() => {
              if (!category) return;
              model.updateNotifications({ categories: { ...ui.notifications.categories, [category]: !ui.notifications.categories[category] } });
            }}
          />
        );
      })}
      <Toggle control={vm.quietHours} onPress={() => model.updateNotifications({ quietHours: ui.notifications.quietHours ? null : { startMinute: 22 * 60, endMinute: 7 * 60 } })} />
      <Toggle control={vm.timeSensitive} onPress={() => model.updateNotifications({ timeSensitiveEscalations: !ui.notifications.timeSensitiveEscalations })} />
      <Toggle control={vm.liveActivities} onPress={() => model.updateNotifications({ liveActivities: !ui.notifications.liveActivities })} />

      <Text style={screen.section}>Voice</Text>
      <Text style={screen.muted}>{vm.voice.engineLabel}</Text>
      <Toggle control={vm.voice.cloudOptIn} onPress={() => model.updateVoice({ cloudDictationOptIn: !ui.voice.cloudDictationOptIn })} />
      <Text style={screen.muted}>{vm.voice.privacyCopy}</Text>

      <Text style={screen.section}>Offline queue</Text>
      {vm.queue.length === 0 && <Text style={screen.muted}>Nothing queued on this phone.</Text>}
      {vm.queue.map((row) => (
        <View key={row.key} style={screen.card}>
          <Text style={screen.muted}>{row.kindLabel}</Text>
          <Text style={screen.body}>{row.preview}</Text>
          <Text accessibilityLiveRegion="polite" style={screen.muted}>
            {row.stateCopy}
          </Text>
          {row.holdNote && <Text style={screen.muted}>{row.holdNote}</Text>}
          <View style={screen.row}>
            {row.retry && <Touchable control={row.retry} onPress={() => void model.queue.retry(row.key).then(() => model.drainQueue())} />}
            <Touchable control={row.remove} onPress={() => void model.queue.remove(row.key)} variant="destructive" />
          </View>
        </View>
      ))}

      <Text style={screen.section}>Relay privacy</Text>
      <View style={screen.card}>
        <Text accessibilityRole="header" style={screen.body}>
          {vm.privacy.heading}
        </Text>
        <Text style={screen.muted}>{vm.privacy.version}</Text>
        <Text style={screen.body}>{vm.privacy.summary}</Text>
        {vm.privacy.sections.map((section) => (
          <View key={section.title} style={{ marginTop: 8 }}>
            <Text style={screen.body}>{section.title}</Text>
            {section.items.map((item) => (
              <Text key={item} style={screen.muted}>
                • {item}
              </Text>
            ))}
          </View>
        ))}
      </View>
    </ScrollView>
  );
}

function Toggle({ control: c, onPress }: { control: ReturnType<typeof control>; onPress: () => void }) {
  return (
    <Touchable control={c} onPress={onPress} variant="plain" style={{ alignItems: "stretch" }}>
      <View style={[screen.row, { justifyContent: "space-between" }]} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
        <Text style={[screen.body, { flex: 1 }]}>{c.label}</Text>
        <Text style={screen.body}>{c.checked ? "On" : "Off"}</Text>
      </View>
    </Touchable>
  );
}
