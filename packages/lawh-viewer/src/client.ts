/**
 * Typed decision / comment client SDK (Story D10-2). Transport-agnostic: the desktop shell
 * passes the daemon JSON-RPC call, the hosted app passes an authenticated fetch.
 */

export type Transport = (method: string, params: Record<string, unknown>) => Promise<unknown>;

export interface DecisionOption {
  readonly id: string;
  readonly label: string;
  readonly detail: string;
  readonly recommended: boolean;
}

export interface Decision {
  readonly decisionId: string;
  readonly key: string;
  readonly revision: number;
  readonly status: string;
  readonly settled: boolean;
  readonly answerSeq: number;
  readonly threshold: number;
  readonly myVote: string | null;
  readonly effectiveOption: string | null;
  readonly wording: { readonly question: string; readonly options: readonly DecisionOption[] };
}

export interface Comment {
  readonly commentId: string;
  readonly sectionId: string | null;
  readonly body: string;
  readonly author: string;
  readonly state: string;
  /** Always true: comment bodies are untrusted user content. */
  readonly untrusted: true;
}

export class LawhClientError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
    this.name = "LawhClientError";
  }
}

function idempotencyKey(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

function asRecord(v: unknown, what: string): Record<string, unknown> {
  if (typeof v !== "object" || v === null) throw new LawhClientError("LAWH.CLIENT.SHAPE", `unexpected ${what} response`);
  return v as Record<string, unknown>;
}

export interface PageRef {
  readonly workspace?: string;
  readonly project?: string;
  readonly page: string;
}

function ref(p: PageRef): Record<string, unknown> {
  const out: Record<string, unknown> = { page: p.page };
  if (p.workspace !== undefined) out["workspace"] = p.workspace;
  if (p.project !== undefined) out["project"] = p.project;
  return out;
}

export class LawhClient {
  constructor(private readonly transport: Transport) {}

  private async call(method: string, params: Record<string, unknown>): Promise<Record<string, unknown>> {
    try {
      return asRecord(await this.transport(method, params), method);
    } catch (e) {
      if (e instanceof LawhClientError) throw e;
      const code = typeof e === "object" && e !== null && typeof (e as { code?: unknown }).code === "string" ? (e as { code: string }).code : "LAWH.CLIENT.TRANSPORT";
      throw new LawhClientError(code, "request failed");
    }
  }

  async decisions(page: PageRef): Promise<Decision[]> {
    const r = await this.call("lawh.decisions", ref(page));
    return Array.isArray(r["decisions"]) ? (r["decisions"] as Decision[]) : [];
  }

  /** Compare-and-set answer: `expectedSeq` is the `answerSeq` the human saw. */
  async answer(d: Pick<Decision, "decisionId" | "revision" | "answerSeq">, optionId: string, notes?: string, workspace?: string): Promise<Decision> {
    const params: Record<string, unknown> = {
      decision_id: d.decisionId,
      revision: d.revision,
      option_id: optionId,
      expected_seq: d.answerSeq,
      idempotency_key: idempotencyKey(),
    };
    if (notes !== undefined) params["notes"] = notes.slice(0, 4000);
    if (workspace !== undefined) params["workspace"] = workspace;
    return (await this.call("lawh.decision_answer", params)) as unknown as Decision;
  }

  async comments(page: PageRef): Promise<Record<string, unknown>> {
    return this.call("lawh.comments", ref(page));
  }

  async post(page: PageRef, body: string, sectionId?: string): Promise<string> {
    const params = { ...ref(page), body, client_id: idempotencyKey() } as Record<string, unknown>;
    if (sectionId !== undefined) params["section_id"] = sectionId;
    const r = await this.call("lawh.comment_post", params);
    return String(r["commentId"] ?? "");
  }

  async reply(commentId: string, body: string, workspace?: string): Promise<string> {
    const params: Record<string, unknown> = { comment_id: commentId, body, client_id: idempotencyKey() };
    if (workspace !== undefined) params["workspace"] = workspace;
    const r = await this.call("lawh.comment_reply", params);
    return String(r["commentId"] ?? "");
  }
}
