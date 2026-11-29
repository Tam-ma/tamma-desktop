import { useRef, useState } from "react";
import { ScrollView, Text, TextInput, View } from "react-native";

import type { AppModel } from "../app/AppModel";
import { AutonomyDial } from "../components/AutonomyDial";
import { QueueChip } from "../components/twins";
import { Touchable } from "../components/Touchable";
import { useStore } from "../components/useStore";
import { buildOrcThreadVM, buildThreadListVM } from "../surfaces/orc";
import { VoicePromptSession, type SpeechTranscriber, type VoiceRecorder, type VoiceStage } from "../voice/voicePrompt";
import { control } from "../a11y/controls";
import { screen } from "./shared";

export interface VoiceKit {
  readonly recorder: VoiceRecorder;
  readonly transcriber: SpeechTranscriber;
}

export function OrcScreen({ model, threadId, onOpenThread, voice }: { model: AppModel; threadId: string | null; onOpenThread: (id: string | null) => void; voice: VoiceKit | null }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const [draft, setDraft] = useState("");
  const [mode, setMode] = useState<"queue" | "steer">("queue");
  const [expanded, setExpanded] = useState(false);
  const [voiceStage, setVoiceStage] = useState<VoiceStage>({ stage: "idle" });
  const [reply, setReply] = useState<{ subThreadId: string; text: string } | null>(null);

  const thread = cache.threads.find((t) => t.id === threadId) ?? null;
  const sessionRef = useRef<VoicePromptSession | null>(null);
  const session = sessionRef.current;
  /** One session per hold-to-talk gesture; never auto-sends. */
  const startVoice = (forThread: string) => {
    if (!voice) return;
    try {
      const next = new VoicePromptSession(forThread, {
        recorder: voice.recorder,
        transcriber: voice.transcriber,
        prefs: () => model.ui.get().voice,
        submit: async (p) => {
          await model.orc.sendPrompt({ threadId: p.threadId, text: p.text, mode: p.mode, source: "voice" });
        },
      });
      sessionRef.current = next;
      void next.pressIn().then(() => setVoiceStage(next.stage));
    } catch (error) {
      setVoiceStage({ stage: "error", message: error instanceof Error ? error.message : "voice unavailable" });
    }
  };

  if (!thread) {
    const list = buildThreadListVM(cache);
    return (
      <ScrollView style={screen.root} contentContainerStyle={screen.content}>
        <Text accessibilityRole="header" style={screen.title}>
          orc threads
        </Text>
        {list.length === 0 && <Text style={screen.empty}>No projects yet — orc threads appear once your workstation syncs.</Text>}
        {list.map((item) => (
          <Touchable key={item.key} control={item.open} onPress={() => onOpenThread(item.key)} variant="plain" style={screen.card}>
            <View style={{ alignSelf: "stretch" }} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
              <Text style={screen.body}>
                {item.title}
                {item.interventionCount > 0 ? `  ⚑ ${item.interventionCount}` : ""}
              </Text>
              <Text style={screen.muted} numberOfLines={2}>
                {item.preview}
              </Text>
            </View>
          </Touchable>
        ))}
      </ScrollView>
    );
  }

  const vm = buildOrcThreadVM({
    thread,
    policy: cache.autonomy,
    queue: ui.queue,
    expanded,
    mode,
    draft,
    pendingDial: ui.pendingDial,
    online: model.online,
    voiceUnavailableReason: voice ? null : "on-device speech is not available in this build",
    tzOffsetMinutes: model.tzOffsetMinutes,
  });
  const back = control("thread:back", "button", "Back to orc threads");

  const send = async () => {
    const text = draft;
    setDraft("");
    await model.orc.sendPrompt({ threadId: thread.id, text, mode, source: "keyboard" });
  };

  return (
    <ScrollView style={screen.root} contentContainerStyle={screen.content} keyboardShouldPersistTaps="handled">
      <Touchable control={back} onPress={() => onOpenThread(null)} variant="plain" style={{ alignSelf: "flex-start" }} />
      <Text accessibilityRole="header" style={screen.title}>
        {vm.title}
      </Text>
      {vm.messages.map((m) => (
        <View key={m.key} style={[screen.card, m.role === "user" && { alignSelf: "flex-end", maxWidth: "88%" }]}>
          <Text style={screen.muted}>
            {m.role === "orc" ? "orc" : "you"} · {m.timeLabel}
          </Text>
          <Text style={screen.body}>{m.text}</Text>
          {m.delivery && (
            <Text accessibilityLiveRegion="polite" style={screen.muted}>
              {m.delivery}
            </Text>
          )}
        </View>
      ))}

      <Touchable control={vm.subThreads.toggle} onPress={() => setExpanded((e) => !e)} variant="plain" style={{ alignSelf: "flex-start" }}>
        <Text style={screen.muted}>
          {vm.subThreads.expanded ? "▾" : "▸"} {vm.subThreads.summaryLine}
        </Text>
      </Touchable>
      {vm.subThreads.cards.map((card) => (
        <View key={card.key} style={screen.card}>
          <Text style={screen.body}>
            {card.title} · {card.statusLabel}
          </Text>
          <Text style={screen.muted}>{card.summary}</Text>
          {card.question && <Text style={screen.body}>orc asks: {card.question}</Text>}
          {reply?.subThreadId === card.key ? (
            <View style={screen.row}>
              <TextInput
                accessibilityLabel={`Reply to ${card.title}`}
                style={[screen.input, { flex: 1 }]}
                value={reply.text}
                onChangeText={(text) => setReply({ subThreadId: card.key, text })}
              />
              <Touchable
                control={control(`sub:${card.key}:send`, "button", `Send reply to ${card.title}`, { disabledReason: reply.text.trim() ? null : "type a reply first" })}
                onPress={() => {
                  void model.orc.intervene(thread.id, card.key, reply.text);
                  setReply(null);
                }}
                variant="primary"
              />
            </View>
          ) : (
            card.intervene && <Touchable control={card.intervene} onPress={() => setReply({ subThreadId: card.key, text: "" })} />
          )}
        </View>
      ))}

      {vm.queueChip && <QueueChip text={vm.queueChip} />}

      <View style={[screen.row, { marginTop: 12 }]}>
        <Touchable control={vm.composer.queueMode} onPress={() => setMode("queue")} variant={mode === "queue" ? "primary" : "secondary"} />
        <Touchable control={vm.composer.steerMode} onPress={() => setMode("steer")} variant={mode === "steer" ? "primary" : "secondary"} />
      </View>
      <TextInput accessibilityLabel={vm.composer.placeholder} placeholder={vm.composer.placeholder} placeholderTextColor="#6b7380" style={[screen.input, { marginTop: 8 }]} value={draft} onChangeText={setDraft} multiline />
      <View style={[screen.row, { marginTop: 8 }]}>
        <Touchable control={vm.composer.send} onPress={() => void send()} variant="primary" />
        <Touchable
          control={vm.composer.voice}
          onPressIn={() => startVoice(thread.id)}
          onPressOut={() => {
            const active = sessionRef.current;
            if (active && active.stage.stage === "recording") void active.pressOut().then(setVoiceStage);
          }}
        >
          <Text style={screen.body}>🎙 {vm.composer.voice.label}</Text>
        </Touchable>
      </View>
      {voiceStage.stage === "error" && (
        <Text accessibilityRole="alert" style={screen.muted}>
          Voice: {voiceStage.message}
        </Text>
      )}
      {voiceStage.stage === "reviewing" && session && (
        <View style={screen.card}>
          <Text style={screen.muted}>Review before sending — transcribed on this phone</Text>
          <TextInput
            accessibilityLabel="Edit transcribed prompt"
            style={screen.input}
            value={voiceStage.draft}
            onChangeText={(text) => {
              session.edit(text);
              setVoiceStage(session.stage);
            }}
            multiline
          />
          <View style={screen.row}>
            <Touchable control={control("voice:send", "button", "Send reviewed voice prompt")} onPress={() => void session.send(mode).then(() => setVoiceStage(session.stage))} variant="primary" />
            <Touchable
              control={control("voice:discard", "button", "Discard voice prompt")}
              onPress={() => {
                session.cancel();
                setVoiceStage(session.stage);
              }}
            />
          </View>
        </View>
      )}

      <Text style={screen.section}>Autonomy</Text>
      <AutonomyDial dial={vm.dial} onChange={(value) => void model.setDial(value)} />
    </ScrollView>
  );
}
