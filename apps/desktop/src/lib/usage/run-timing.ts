/**
 * Run timing (`workflow.timing`): where one run's wall time went, read by tammad
 * from its event store. Every millisecond of the run is in exactly one bucket
 * (agent, tools, person, repair, Tamma's own steps, unexplained), per phase and
 * step; delays name their cause, and each turn names its agent, account and
 * model. Untrusted JSON: every field is checked.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { MessageKey } from "../i18n/catalog.en";

export interface TimingBuckets {
  agentMs: number;
  toolsMs: number;
  personMs: number;
  repairMs: number;
  tammaMs: number;
  unexplainedMs: number;
}

export interface TimingStep {
  id: string;
  startedAtMs: number;
  wallMs: number;
  buckets: TimingBuckets;
}

export interface TimingPhase {
  kind: string;
  id: string;
  title: string | null;
  agent: string | null;
  actor: string | null;
  startedAtMs: number;
  wallMs: number;
  buckets: TimingBuckets;
  turns: number;
  autoAllowed: number;
  steps: TimingStep[];
}

export interface TimingDelay {
  kind: string;
  phase: string;
  step: string | null;
  startedAtMs: number;
  ms: number;
  cause: string;
  answeredBy: string | null;
}

export interface TimingTurn {
  index: number;
  phase: string;
  step: string | null;
  subThread: string | null;
  agent: string | null;
  role: string | null;
  workRole: string | null;
  routingRole: string | null;
  inputsRole: string | null;
  roleFlag: string | null;
  account: string | null;
  provider: string | null;
  requestedModel: string | null;
  actualModel: string | null;
  resumed: boolean | null;
  fellBack: boolean | null;
  fallbackReason: string | null;
  tokens: { input: number | null; cacheRead: number | null; cacheWrite: number | null; output: number | null };
  costUsd: string | null;
  ms: number;
  repair: string | null;
}

export interface TimingNote {
  code: string;
  detail: string;
}

export interface RunTiming {
  workflowId: string;
  status: string;
  startedAtMs: number;
  endedAtMs: number;
  wallMs: number;
  buckets: TimingBuckets;
  person: { toolApprovals: number; toolApprovalMs: number; cards: number; cardMs: number };
  toolsSeparable: boolean;
  phases: TimingPhase[];
  delays: TimingDelay[];
  turns: TimingTurn[];
  notes: TimingNote[];
}

function buckets(raw: unknown): TimingBuckets {
  const o = obj(raw);
  return {
    agentMs: n(o["agent_ms"]),
    toolsMs: n(o["tools_ms"]),
    personMs: n(o["person_ms"]),
    repairMs: n(o["repair_ms"]),
    tammaMs: n(o["tamma_ms"]),
    unexplainedMs: n(o["unexplained_ms"]),
  };
}

const boolOrNull = (v: unknown): boolean | null => (typeof v === "boolean" ? v : null);

/** Parses a `workflow.timing` result. */
export function parseRunTiming(raw: unknown): RunTiming {
  const o = obj(raw);
  const p = obj(o["person"]);
  return {
    workflowId: s(o["workflow_id"]),
    status: s(o["status"]),
    startedAtMs: n(o["started_at_ms"]),
    endedAtMs: n(o["ended_at_ms"]),
    wallMs: n(o["wall_ms"]),
    buckets: buckets(o["buckets"]),
    person: {
      toolApprovals: n(p["tool_approvals"]),
      toolApprovalMs: n(p["tool_approval_ms"]),
      cards: n(p["cards"]),
      cardMs: n(p["card_ms"]),
    },
    toolsSeparable: b(o["tools_separable"]),
    phases: arr(o["phases"]).map((raw) => {
      const ph = obj(raw);
      return {
        kind: s(ph["kind"]),
        id: s(ph["id"]),
        title: sOrNull(ph["title"]),
        agent: sOrNull(ph["agent"]),
        actor: sOrNull(ph["actor"]),
        startedAtMs: n(ph["started_at_ms"]),
        wallMs: n(ph["wall_ms"]),
        buckets: buckets(ph["buckets"]),
        turns: n(ph["turns"]),
        autoAllowed: n(ph["auto_allowed_tool_calls"]),
        steps: arr(ph["steps"]).map((raw) => {
          const st = obj(raw);
          return { id: s(st["id"]), startedAtMs: n(st["started_at_ms"]), wallMs: n(st["wall_ms"]), buckets: buckets(st["buckets"]) };
        }),
      };
    }),
    delays: arr(o["delays"]).map((raw) => {
      const d = obj(raw);
      return {
        kind: s(d["kind"]),
        phase: s(d["phase"]),
        step: sOrNull(d["step"]),
        startedAtMs: n(d["started_at_ms"]),
        ms: n(d["ms"]),
        cause: s(d["cause"]),
        answeredBy: sOrNull(d["answered_by"]),
      };
    }),
    turns: arr(o["turns"]).map((raw) => {
      const t = obj(raw);
      const tk = obj(t["tokens"]);
      return {
        index: n(t["index"]),
        phase: s(t["phase"]),
        step: sOrNull(t["step"]),
        subThread: sOrNull(t["sub_thread"]),
        agent: sOrNull(t["agent"]),
        role: sOrNull(t["role"]),
        workRole: sOrNull(t["work_role"]),
        routingRole: sOrNull(t["routing_role"]),
        inputsRole: sOrNull(t["inputs_role"]),
        roleFlag: sOrNull(t["role_flag"]),
        account: sOrNull(t["account"]),
        provider: sOrNull(t["provider"]),
        requestedModel: sOrNull(t["requested_model"]),
        actualModel: sOrNull(t["actual_model"]),
        resumed: boolOrNull(t["resumed"]),
        fellBack: boolOrNull(t["fell_back"]),
        fallbackReason: sOrNull(t["fallback_reason"]),
        tokens: {
          input: nOrNull(tk["input"]),
          cacheRead: nOrNull(tk["cache_read"]),
          cacheWrite: nOrNull(tk["cache_write"]),
          output: nOrNull(tk["output"]),
        },
        costUsd: sOrNull(t["cost_usd"]),
        ms: n(t["ms"]),
        repair: sOrNull(t["repair"]),
      };
    }),
    notes: arr(o["notes"]).map((raw) => {
      const x = obj(raw);
      return { code: s(x["code"]), detail: s(x["detail"]) };
    }),
  };
}

/** `21m 05s`, `1h 04m`, `7s`, `<1s`, or `–` for nothing. Always Latin digits. */
export function fmtDuration(ms: number): string {
  if (ms <= 0) return "–";
  if (ms < 1000) return "<1s";
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const sec = total % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
  if (m > 0) return `${m}m ${String(sec).padStart(2, "0")}s`;
  return `${sec}s`;
}

/** `HH:MM:SS` in UTC. */
export function fmtClock(ms: number): string {
  const d = new Date(ms);
  const two = (v: number) => String(v).padStart(2, "0");
  return `${two(d.getUTCHours())}:${two(d.getUTCMinutes())}:${two(d.getUTCSeconds())}`;
}

/** Whole percent of `whole`, or `–`. */
export function fmtShare(part: number, whole: number): string {
  return whole > 0 ? `${Math.round((part * 100) / whole)}%` : "–";
}

export type BucketKey = keyof TimingBuckets;

export const BUCKETS: readonly { key: BucketKey; label: MessageKey }[] = [
  { key: "agentMs", label: "runTiming.bucket.agent" },
  { key: "toolsMs", label: "runTiming.bucket.tools" },
  { key: "personMs", label: "runTiming.bucket.person" },
  { key: "repairMs", label: "runTiming.bucket.repair" },
  { key: "tammaMs", label: "runTiming.bucket.tamma" },
  { key: "unexplainedMs", label: "runTiming.bucket.unexplained" },
];

const DELAY_KEYS: Record<string, MessageKey> = {
  tool_approval: "runTiming.delay.toolApproval",
  question: "runTiming.delay.question",
  card: "runTiming.delay.card",
  gate: "runTiming.delay.gate",
  repair: "runTiming.delay.repair",
  retry: "runTiming.delay.retry",
  tamma: "runTiming.delay.tamma",
  unexplained: "runTiming.delay.unexplained",
};

/** The delay kind's words; an unknown kind shows as sent. */
export function delayLabel(kind: string, t: (key: MessageKey) => string): string {
  const key = DELAY_KEYS[kind];
  return key ? t(key) : kind;
}

const ANSWER_KEYS: Record<string, MessageKey> = {
  person: "runTiming.by.person",
  orchestrator: "runTiming.by.orchestrator",
  rules: "runTiming.by.rules",
};

/** Who answered, in words; an unknown answerer shows as sent. */
export function answeredByLabel(by: string, t: (key: MessageKey) => string): string {
  const key = ANSWER_KEYS[by];
  return key ? t(key) : by;
}

const NOTE_KEYS: Record<string, MessageKey> = {
  no_tool_events: "runTiming.note.noToolEvents",
  stage_start_inferred: "runTiming.note.stageStartInferred",
  unpaired_wait: "runTiming.note.unpairedWait",
  chat_turns_in_window: "runTiming.note.chatTurns",
  turn_without_duration: "runTiming.note.turnWithoutDuration",
  bad_timestamp: "runTiming.note.badTimestamp",
  still_running: "runTiming.note.stillRunning",
};

/** A note in words, or the daemon's own detail for a code this build does not know. */
export function noteLabel(note: TimingNote, t: (key: MessageKey) => string): string {
  const key = NOTE_KEYS[note.code];
  return key ? t(key) : note.detail;
}

/** "requested → actual" when they differ, else the one model known. */
export function modelLabel(turn: TimingTurn): string {
  const { requestedModel: r, actualModel: a } = turn;
  if (r && a && r !== a) return `${r} → ${a}`;
  return a ?? r ?? "–";
}

/** Tokens as `3.9M`, `2.7K`, or `?` when the tool did not report them. */
export function fmtTokenCount(v: number | null): string {
  if (v === null) return "?";
  if (v >= 1e6) return `${(v / 1e6).toFixed(1)}M`;
  if (v >= 1e3) return `${(v / 1e3).toFixed(1)}K`;
  return String(v);
}
