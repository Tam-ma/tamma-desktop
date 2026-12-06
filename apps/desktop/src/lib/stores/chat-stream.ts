/**
 * Ordered streaming segments for an in-flight chat reply.
 *
 * A single reply can emit text, run one or more tool steps (either inside one
 * harness turn or across multi-step tool turns), and emit more text. Segments
 * preserve earlier prose and place each tool line between the text segments
 * instead of clearing and rewriting the reply between steps.
 */
import { i18n } from "../i18n/i18n.svelte";
import type { OrcItem } from "../ipc/types";
import type { TurnStreamEvent } from "../usage/provider-setup";

export type ChatStreamSegment =
  | { kind: "text"; id: string; turn: string; text: string; at: number }
  | {
      kind: "tool";
      id: string;
      turn: string;
      callId: string;
      name: string;
      summary: string;
      status: "running" | "done" | "error";
      at: number;
    };

export interface ChatStream {
  turn: string;
  after: number;
  text: string;
  segments?: ChatStreamSegment[];
  sealed?: boolean;
  startedAt?: number;
}

/** Filters out raw `{"tool": ...}` JSON proposals until the daemon emits an activity row. */
export function visibleProse(raw: string): string {
  return raw
    .split("\n")
    .filter((line) => {
      const trimmed = line.trimStart();
      return trimmed.length > 0 && !'{"tool"'.startsWith(trimmed) && !/^\{\s*"tool"\s*:/.test(trimmed);
    })
    .join("\n")
    .trim();
}

export function formatToolStep(seg: Extract<ChatStreamSegment, { kind: "tool" }>): string {
  const base = seg.summary ? `${seg.name} · ${seg.summary}` : seg.name;
  if (seg.status === "running") return `${base}…`;
  // A step that failed is the agent's to handle: nothing here asks the person to act.
  if (seg.status === "error") return i18n.t("chat.tool.failed", { step: base });
  return base;
}

function normalizeSegments(stream: ChatStream | undefined, now: number): ChatStreamSegment[] {
  if (!stream) return [];
  if (stream.segments) return stream.segments.map((seg) => ({ ...seg }));
  if (!stream.text) return [];
  return [{ kind: "text", id: `${stream.turn}-t0`, turn: stream.turn, text: stream.text, at: stream.startedAt ?? now }];
}

/** Appends a page of live turn events while keeping all earlier segments of the same reply. */
export function appendChatTurnEvents(
  prev: ChatStream | undefined,
  turn: string,
  nextAfterSeq: number,
  events: readonly TurnStreamEvent[],
  now = Date.now(),
): ChatStream {
  const segments = normalizeSegments(prev, now);
  let sealed = prev ? (prev.turn !== turn ? true : Boolean(prev.sealed)) : false;

  for (const e of events) {
    if (e.type === "text_delta" && e.text) {
      const last = segments.at(-1);
      if (!sealed && last?.kind === "text" && last.turn === turn) {
        last.text += e.text;
      } else {
        segments.push({
          kind: "text",
          id: `${turn}-t${segments.length}`,
          turn,
          text: e.text,
          at: now,
        });
        sealed = false;
      }
    } else if (e.type === "tool_call_started") {
      sealed = true;
      const callId = e.callId ?? "";
      const existing = callId
        ? segments.find(
            (s): s is Extract<ChatStreamSegment, { kind: "tool" }> =>
              s.kind === "tool" && s.turn === turn && s.callId === callId,
          )
        : undefined;
      if (existing) {
        existing.name = e.toolName || existing.name;
        existing.summary = e.toolSummary ?? existing.summary;
      } else {
        segments.push({
          kind: "tool",
          id: `${turn}-tool-${callId || segments.length}`,
          turn,
          callId,
          name: e.toolName || "Tool",
          summary: e.toolSummary ?? "",
          status: "running",
          at: now,
        });
      }
    } else if (e.type === "tool_call_completed") {
      sealed = true;
      const callId = e.callId ?? "";
      const target = callId
        ? segments.find(
            (s): s is Extract<ChatStreamSegment, { kind: "tool" }> =>
              s.kind === "tool" && s.turn === turn && s.callId === callId,
          ) ??
          segments.find(
            (s): s is Extract<ChatStreamSegment, { kind: "tool" }> => s.kind === "tool" && s.callId === callId,
          )
        : [...segments].reverse().find(
          (s): s is Extract<ChatStreamSegment, { kind: "tool" }> => s.kind === "tool" && s.status === "running",
        );
      if (target) target.status = e.isError ? "error" : "done";
    }
  }

  const text = segments
    .filter((s): s is Extract<ChatStreamSegment, { kind: "text" }> => s.kind === "text")
    .map((s) => s.text)
    .join("\n");

  return {
    turn,
    after: nextAfterSeq,
    text,
    segments,
    sealed,
    startedAt: prev?.startedAt ?? now,
  };
}

/**
 * Converts a project's live chat stream into ordered conversation rows:
 * prose paragraphs interleaved with muted tool-step activity lines.
 */
export function streamToOrcItems(projectId: string, stream: ChatStream | null | undefined, now = Date.now()): OrcItem[] {
  if (!stream) return [];
  const segments = normalizeSegments(stream, now);
  const items: OrcItem[] = [];
  for (const seg of segments) {
    if (seg.kind === "text") {
      const prose = visibleProse(seg.text);
      if (!prose) continue;
      items.push({
        kind: "message",
        id: seg.id,
        role: "orc",
        author: "Tamma",
        at: seg.at,
        streaming: false,
        text: prose,
      });
    } else {
      items.push({
        kind: "activity",
        id: seg.id,
        projectId,
        label: formatToolStep(seg),
        details: [],
        proposalId: null,
        runId: null,
        at: seg.at,
      });
    }
  }
  const last = items.at(-1);
  if (last?.kind === "message") last.streaming = true;
  return items;
}

/**
 * Called when `ORC.MESSAGE.APPENDED` commits one step/turn of a reply.
 *
 * Returns any pre-tool text + tool items from the committed turn that should be
 * retained in the thread above the committed message, plus the remaining stream
 * (if a subsequent turn is already streaming).
 */
export function settleCommittedTurn(
  projectId: string,
  stream: ChatStream | undefined,
  activeTurn: string | undefined,
  committedText: string,
): { preserve: OrcItem[]; next: ChatStream | undefined } {
  if (!stream) return { preserve: [], next: undefined };
  const segments = normalizeSegments(stream, Date.now());
  if (segments.length === 0) return { preserve: [], next: undefined };

  // Identify the oldest turn represented in the stream (the one whose committed
  // message just arrived). If the active turn is the only turn and its final
  // prose matches the committed message, settle it too (DCB can beat poll).
  const firstTurn = segments[0]!.turn;
  const turnSegs = segments.filter((s) => s.turn === firstTurn);
  const restSegs = segments.filter((s) => s.turn !== firstTurn);

  const isFinished = activeTurn !== firstTurn;
  const lastTextSeg = [...turnSegs].reverse().find((s): s is Extract<ChatStreamSegment, { kind: "text" }> => s.kind === "text");
  const matchesCommitted =
    committedText.trim().length > 0 &&
    ((lastTextSeg && visibleProse(lastTextSeg.text) === committedText.trim()) ||
      visibleProse(turnSegs.filter((s) => s.kind === "text").map((s) => s.text).join("\n")) === committedText.trim());

  if (!isFinished && !matchesCommitted) {
    return { preserve: [], next: stream };
  }

  // If this turn had tool steps, preserve every item before the final prose
  // segment (since the final prose segment is what ORC.MESSAGE.APPENDED carries).
  const hasTools = turnSegs.some((s) => s.kind === "tool");
  const preserve: OrcItem[] = [];
  if (hasTools) {
    const lastTextIdx = turnSegs.map((s) => s.kind).lastIndexOf("text");
    const prefix = lastTextIdx > 0 ? turnSegs.slice(0, lastTextIdx) : turnSegs;
    for (const seg of prefix) {
      if (seg.kind === "text") {
        const prose = visibleProse(seg.text);
        if (!prose) continue;
        preserve.push({
          kind: "message",
          id: seg.id,
          role: "orc",
          author: "Tamma",
          at: seg.at,
          streaming: false,
          text: prose,
        });
      } else {
        preserve.push({
          kind: "activity",
          id: seg.id,
          projectId,
          label: formatToolStep({ ...seg, status: seg.status === "running" ? "done" : seg.status }),
          details: [],
          proposalId: null,
          runId: null,
          at: seg.at,
        });
      }
    }
  }

  if (restSegs.length === 0) {
    return { preserve, next: undefined };
  }
  const text = restSegs
    .filter((s): s is Extract<ChatStreamSegment, { kind: "text" }> => s.kind === "text")
    .map((s) => s.text)
    .join("\n");
  return {
    preserve,
    next: {
      ...stream,
      segments: restSegs,
      text,
    },
  };
}
