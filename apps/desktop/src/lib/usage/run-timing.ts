/**
 * Run timing (`workflow.timing`): where one run's wall time went, read by tammad
 * from its event store. Every millisecond of the run is in exactly one bucket
 * (agent, tools, person, repair, Tamma's own steps, unexplained), per phase and
 * step; delays name their cause, and each turn names its agent, account, CLI
 * and model. Untrusted JSON: every field is checked.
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
  brainRole: string | null;
  workRole: string | null;
  routingRole: string | null;
  inputsRole: string | null;
  roleFlag: string | null;
  account: string | null;
  provider: string | null;
  /** The model routing asked for; never filled from the actual model. */
  requestedModel: string | null;
  /** The model the tool reported running, or `null` (unknown); never a guess. */
  actualModel: string | null;
  modelSource: string | null;
  /** The provider CLI the turn ran; `null` for a turn recorded before session starts named it. */
  cli: TimingCli | null;
  resumed: boolean | null;
  fellBack: boolean | null;
  fallbackReason: string | null;
  tokens: { input: number | null; cacheRead: number | null; cacheWrite: number | null; output: number | null };
  costUsd: string | null;
  ms: number;
  repair: string | null;
}

export interface TimingCli {
  /** `program`, `bundled` (the Agent SDK's own CLI) or `none` (the account runs no CLI). */
  kind: string | null;
  name: string | null;
  /** `unknown` when the CLI's version couldn't be read. */
  version: string | null;
  /** Where it was found, the home folder shown as `~`. */
  path: string | null;
}

export interface TimingAnswer {
  kind: string;
  subject: string;
  phase: string;
  answeredBy: string;
  askedAtMs: number;
  waitMs: number;
}

export interface TimingNote {
  code: string;
  detail: string;
}

/** One test run with one point of an asked exact string changed (its runtime evidence). */
export interface TimingMutation {
  recordedAtMs: number;
  origin: string;
  occurrence: number;
  point: string;
  caught: boolean;
  failedTests: number;
  ms: number;
}

export interface RunTiming {
  startedAtMs: number;
  endedAtMs: number;
  wallMs: number;
  buckets: TimingBuckets;
  person: {
    toolApprovals: number;
    toolApprovalMs: number;
    cards: number;
    cardMs: number;
    pauses: number;
    pauseMs: number;
    replies: number;
    replyMs: number;
  };
  toolsSeparable: boolean;
  phases: TimingPhase[];
  delays: TimingDelay[];
  turns: TimingTurn[];
  answers: TimingAnswer[];
  mutations: TimingMutation[];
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
function cli(raw: unknown): TimingCli | null {
  if (raw === null || typeof raw !== "object") return null;
  const c = obj(raw);
  return { kind: sOrNull(c["kind"]), name: sOrNull(c["name"]), version: sOrNull(c["version"]), path: sOrNull(c["path"]) };
}

export function parseRunTiming(raw: unknown): RunTiming {
  const o = obj(raw);
  const p = obj(o["person"]);
  return {
    startedAtMs: n(o["started_at_ms"]),
    endedAtMs: n(o["ended_at_ms"]),
    wallMs: n(o["wall_ms"]),
    buckets: buckets(o["buckets"]),
    person: {
      toolApprovals: n(p["tool_approvals"]),
      toolApprovalMs: n(p["tool_approval_ms"]),
      cards: n(p["cards"]),
      cardMs: n(p["card_ms"]),
      pauses: n(p["pauses"]),
      pauseMs: n(p["pause_ms"]),
      replies: n(p["replies"]),
      replyMs: n(p["reply_ms"]),
    },
    toolsSeparable: b(o["tools_separable"]),
    phases: arr(o["phases"]).map((raw) => {
      const ph = obj(raw);
      return {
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
        brainRole: sOrNull(t["brain_role"]),
        workRole: sOrNull(t["work_role"]),
        routingRole: sOrNull(t["routing_role"]),
        inputsRole: sOrNull(t["inputs_role"]),
        roleFlag: sOrNull(t["role_flag"]),
        account: sOrNull(t["account"]),
        provider: sOrNull(t["provider"]),
        requestedModel: sOrNull(t["requested_model"]),
        actualModel: sOrNull(t["actual_model"]),
        modelSource: sOrNull(t["model_source"]),
        cli: cli(t["cli"]),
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
    answers: arr(o["answers"]).map((raw) => {
      const a = obj(raw);
      return {
        kind: s(a["kind"]),
        subject: s(a["subject"]),
        phase: s(a["phase"]),
        answeredBy: s(a["answered_by"]),
        askedAtMs: n(a["asked_at_ms"]),
        waitMs: n(a["wait_ms"]),
      };
    }),
    mutations: arr(o["mutations"]).map((raw) => {
      const m = obj(raw);
      return {
        recordedAtMs: n(m["recorded_at_ms"]),
        origin: s(m["origin"]),
        occurrence: n(m["occurrence"]),
        point: s(m["point"]),
        caught: b(m["caught"]),
        failedTests: n(m["failed_tests"]),
        ms: n(m["ms"]),
      };
    }),
    notes: arr(o["notes"]).map((raw) => {
      const x = obj(raw);
      return { code: s(x["code"]), detail: s(x["detail"]) };
    }),
  };
}

/** `1h 04m 09s`, `21m 05s`, `7s`, `<1s`, or `–` for nothing. Always Latin digits. */
export function fmtDuration(ms: number): string {
  if (ms <= 0) return "–";
  if (ms < 1000) return "<1s";
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const sec = total % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m ${String(sec).padStart(2, "0")}s`;
  if (m > 0) return `${m}m ${String(sec).padStart(2, "0")}s`;
  return `${sec}s`;
}

/** `HH:MM:SS` in UTC. */
export function fmtClock(ms: number): string {
  const d = new Date(ms);
  const two = (v: number) => String(v).padStart(2, "0");
  return `${two(d.getUTCHours())}:${two(d.getUTCMinutes())}:${two(d.getUTCSeconds())}`;
}

export type BucketKey = keyof TimingBuckets;

/**
 * Splits `units` whole units over `parts` (which add up to `whole`) in proportion, by largest
 * remainder, so the cells shown add up to the total shown.
 */
export function apportion(parts: readonly number[], whole: number, units: number): number[] {
  if (whole <= 0) return parts.map(() => 0);
  const exact = parts.map((p) => (Math.max(p, 0) * units) / whole);
  const out = exact.map(Math.floor);
  let short = units - out.reduce((a, b) => a + b, 0);
  const order = parts
    .map((p, i) => ({ i, rest: exact[i]! - out[i]!, p }))
    .filter((x) => x.p > 0)
    .sort((a, b) => b.rest - a.rest);
  for (const { i } of order) {
    if (short <= 0) break;
    out[i]! += 1;
    short -= 1;
  }
  return out;
}

/**
 * Each bucket's length and share of `wall`, rounded so they add up to the shown total and
 * 100%. A bucket under half a second that rounds away shows `<1s`.
 */
export function bucketCells(buckets: TimingBuckets, wall: number): Record<BucketKey, { time: string; share: string }> {
  const keys = BUCKETS.map((b) => b.key);
  const parts = keys.map((k) => buckets[k]);
  const secs = apportion(parts, wall, Math.floor(wall / 1000));
  const shares = apportion(parts, wall, 100);
  const out = {} as Record<BucketKey, { time: string; share: string }>;
  keys.forEach((k, i) => {
    const time = secs[i] === 0 && parts[i]! > 0 ? "<1s" : fmtDuration(secs[i]! * 1000);
    out[k] = { time, share: wall > 0 ? `${shares[i]}%` : "–" };
  });
  return out;
}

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
  reply: "runTiming.delay.reply",
  card: "runTiming.delay.card",
  gate: "runTiming.delay.gate",
  repair: "runTiming.delay.repair",
  retry: "runTiming.delay.retry",
  paused: "runTiming.delay.paused",
  acceptance: "runTiming.delay.acceptance",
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

const POINT_KEYS: Record<string, MessageKey> = {
  first: "runTiming.point.first",
  last: "runTiming.point.last",
  inner: "runTiming.point.inner",
};

/** Which character of an asked exact string a mutation run changed; an unknown one shows as sent. */
export function mutationPointLabel(point: string, t: (key: MessageKey) => string): string {
  const key = POINT_KEYS[point];
  return key ? t(key) : point;
}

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
  unpaired_tool_call: "runTiming.note.unpairedToolCall",
  truncated: "runTiming.note.truncated",
};

/** A note in words, or the daemon's own detail for a code this build does not know. */
export function noteLabel(note: TimingNote, t: (key: MessageKey) => string): string {
  const key = NOTE_KEYS[note.code];
  return key ? t(key) : note.detail;
}

/** Tokens as `3.9M`, `2.7K`, or `?` when the tool did not report them. */
export function fmtTokenCount(v: number | null): string {
  if (v === null) return "?";
  if (v >= 1e6) return `${(v / 1e6).toFixed(1)}M`;
  if (v >= 1e3) return `${(v / 1e3).toFixed(1)}K`;
  return String(v);
}
