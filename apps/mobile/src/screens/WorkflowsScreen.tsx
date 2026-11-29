import { useEffect, useState } from "react";
import { FlatList, ScrollView, Text, View } from "react-native";

import { control } from "../a11y/controls";
import type { AppModel } from "../app/AppModel";
import { DiffFile } from "../components/DiffFile";
import { StatePill } from "../components/twins";
import { Touchable } from "../components/Touchable";
import { useStore } from "../components/useStore";
import { buildDiffReaderVM, buildWorkflowCards, DiffLoader, stopConfirmation, stopWorkflow, type DiffFileState } from "../surfaces/workflows";
import { screen } from "./shared";

export interface WorkflowsRoute {
  readonly workflowId: string | null;
  readonly view: "detail" | "pr" | "diff" | null;
  readonly turnId: string | null;
}

export function WorkflowsScreen({ model, route, onNavigate }: { model: AppModel; route: WorkflowsRoute; onNavigate: (route: WorkflowsRoute) => void }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const cards = buildWorkflowCards(cache, ui.bookmarks, Date.now());

  if (!route.workflowId) {
    return (
      <FlatList
        style={screen.root}
        contentContainerStyle={screen.content}
        data={cards}
        keyExtractor={(c) => c.key}
        ListHeaderComponent={<Text accessibilityRole="header" style={screen.title}>Workflows</Text>}
        ListEmptyComponent={<Text style={screen.empty}>No workflows yet.</Text>}
        renderItem={({ item }) => (
          <Touchable control={item.open} onPress={() => onNavigate({ workflowId: item.key, view: "detail", turnId: null })} variant="plain" style={screen.card}>
            <View style={{ alignSelf: "stretch", gap: 4 }} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
              <StatePill pill={item.pill} />
              <Text style={screen.body}>{item.title}</Text>
              <Text style={screen.muted}>{item.phaseLine}</Text>
              <Text style={screen.muted}>{item.providerChain}</Text>
              {item.pr && <Text style={screen.muted}>{item.pr.label}</Text>}
            </View>
          </Touchable>
        )}
      />
    );
  }

  const workflow = cache.workflows.find((w) => w.id === route.workflowId);
  const card = cards.find((c) => c.key === route.workflowId);
  if (!workflow || !card) return <Text style={screen.empty}>This workflow is not in the local cache yet — pull to sync.</Text>;
  const turnId = route.turnId ?? workflow.turnIds.at(-1) ?? null;
  const diff = cache.diffs.find((d) => d.workflowId === workflow.id && d.turnId === turnId) ?? null;
  return <WorkflowDetail model={model} workflowId={workflow.id} turnId={turnId} hasDiff={diff !== null} onNavigate={onNavigate} />;
}

function WorkflowDetail({ model, workflowId, turnId, hasDiff, onNavigate }: { model: AppModel; workflowId: string; turnId: string | null; hasDiff: boolean; onNavigate: (route: WorkflowsRoute) => void }) {
  const cache = useStore(model.cache);
  const ui = useStore(model.ui);
  const [confirmingStop, setConfirmingStop] = useState(false);
  const [stopResult, setStopResult] = useState<string | null>(null);
  const [files, setFiles] = useState<ReadonlyMap<string, DiffFileState>>(new Map());
  const [focused, setFocused] = useState(0);
  const workflow = cache.workflows.find((w) => w.id === workflowId);
  const diff = cache.diffs.find((d) => d.workflowId === workflowId && d.turnId === turnId) ?? null;
  const [loader, setLoader] = useState<DiffLoader | null>(null);

  useEffect(() => {
    const hunks = model.hunks;
    setLoader(diff && hunks ? new DiffLoader(diff, hunks) : null);
    setFiles(new Map());
  }, [diff?.turnId, hasDiff, model]);

  if (!workflow) return null;
  const card = buildWorkflowCards(cache, ui.bookmarks, Date.now()).find((c) => c.key === workflowId);
  if (!card) return null;
  const sheet = stopConfirmation(workflow);
  const reader = diff ? buildDiffReaderVM(diff, files, focused, ui.bookmarks.has(`${diff.workflowId}/${diff.turnId}`)) : null;
  const back = control("workflow:back", "button", "Back to workflows");
  const stop = control(`workflow:${workflow.id}:stop`, "button", `Stop ${workflow.title}`, {
    destructive: true,
    disabledReason: !model.online ? "workstation unreachable — stop needs a live connection" : workflow.state === "done" || workflow.state === "error" ? `workflow already ${workflow.state}` : null,
  });
  const run = async (fn: (l: DiffLoader) => Promise<void>) => {
    if (!loader) return;
    await fn(loader);
    setFiles(loader.files);
  };

  return (
    <ScrollView style={screen.root} contentContainerStyle={screen.content}>
      <Touchable control={back} onPress={() => onNavigate({ workflowId: null, view: null, turnId: null })} variant="plain" style={{ alignSelf: "flex-start" }} />
      <StatePill pill={card.pill} />
      <Text accessibilityRole="header" style={screen.title}>
        {workflow.title}
      </Text>
      <Text style={screen.muted}>{card.phaseLine}</Text>
      <Text style={screen.muted}>{card.providerChain}</Text>

      <Text style={screen.section}>Stages</Text>
      {card.stages.map((s) => (
        <Text key={s.key} style={screen.body} accessibilityLabel={`stage ${s.label}, ${s.status}`}>
          {s.icon} {s.label}
        </Text>
      ))}

      {card.pr && (
        <>
          <Text style={screen.section}>Pull request</Text>
          <Text style={screen.body}>{card.pr.label}</Text>
          {workflow.pr?.checks.map((c) => (
            <Text key={c.name} style={screen.muted}>
              {c.status === "pass" ? "✓" : c.status === "fail" ? "✗" : "…"} {c.name}
            </Text>
          ))}
        </>
      )}

      <Text style={screen.section}>Controls</Text>
      {confirmingStop ? (
        <View style={screen.card} accessibilityViewIsModal>
          <Text style={screen.body}>{sheet.title}</Text>
          <Text style={screen.muted}>{sheet.body}</Text>
          <View style={screen.row}>
            <Touchable
              control={sheet.confirm}
              onPress={() => {
                setConfirmingStop(false);
                void stopWorkflow(model.commands, workflow.id, model.online).then((r) =>
                  setStopResult(r.kind === "unreachable" ? r.reason : r.receipt.status === "applied" ? `Stopped — receipt ${r.receipt.receiptId}` : r.receipt.status === "rejected" || r.receipt.status === "conflict" ? `Not stopped: ${r.receipt.reason}` : "Delivered to workstation"),
                );
              }}
              variant="destructive"
            />
            <Touchable control={sheet.cancel} onPress={() => setConfirmingStop(false)} />
          </View>
        </View>
      ) : (
        <Touchable control={stop} onPress={() => setConfirmingStop(true)} variant="destructive" />
      )}
      {stopResult && (
        <Text accessibilityRole="alert" style={screen.muted}>
          {stopResult}
        </Text>
      )}

      <Text style={screen.section}>Turns</Text>
      <View style={screen.row}>
        {workflow.turnIds.map((t) => (
          <Touchable
            key={t}
            control={control(`turn:${t}`, "tab", `Turn ${t}${ui.bookmarks.has(`${workflow.id}/${t}`) ? ", bookmarked" : ""}`, { selected: t === turnId })}
            onPress={() => onNavigate({ workflowId: workflow.id, view: "diff", turnId: t })}
            variant={t === turnId ? "primary" : "secondary"}
          />
        ))}
      </View>

      {reader && diff ? (
        <>
          <Text style={screen.section}>
            {reader.title} · {reader.totals}
          </Text>
          <View style={screen.row}>
            <Touchable control={reader.bookmark} onPress={() => model.toggleBookmark(diff.workflowId, diff.turnId)} />
            <Touchable control={reader.prevFile} onPress={() => setFocused((i) => Math.max(0, i - 1))} />
            <Touchable control={reader.nextFile} onPress={() => setFocused((i) => Math.min(reader.files.length - 1, i + 1))} />
          </View>
          {reader.files.map((file, i) => (
            <View key={file.key} style={i === focused ? { borderLeftWidth: 2, borderLeftColor: "#6ea8fe", paddingLeft: 4 } : undefined}>
              <DiffFile file={file} onToggle={() => void run((l) => l.toggle(file.key))} onLoadMore={() => void run((l) => l.loadMore(file.key))} />
            </View>
          ))}
          {!loader && <Text style={screen.muted}>Offline — hunks load when the workstation is reachable; summaries are from cache.</Text>}
        </>
      ) : (
        <Text style={screen.muted}>No diff for this turn in the local cache.</Text>
      )}
    </ScrollView>
  );
}
