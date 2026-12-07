/**
 * Server-rendered web UI on the app origin: sign-in, inbox and page views where a signed-in
 * workspace member reads a page, answers its decisions and comments.
 *
 * The app pages run **no script** (`script-src 'none'`): forms post back to the app origin and
 * redirect (POST → 303 → GET). Published HTML never renders here; it renders only inside a
 * `sandbox="allow-scripts"` iframe pointed at a short-lived signed URL on the separate content
 * origin (`@tamma/lawh-viewer` sandbox + CSP rules). Every value from the catalog, and every
 * comment, is escaped as untrusted text.
 */

import { SANDBOX, REFERRER_POLICY } from "@tamma/lawh-viewer";

export function esc(v: unknown): string {
  return String(v ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/** Strict headers for every app-origin HTML page. */
export function pageHeaders(contentOrigin: string): Record<string, string> {
  return {
    "content-type": "text/html; charset=utf-8",
    "content-security-policy": [
      "default-src 'none'",
      "script-src 'none'",
      "style-src 'self'",
      "img-src 'self' data:",
      `frame-src ${contentOrigin}`,
      "form-action 'self'",
      "base-uri 'none'",
      "frame-ancestors 'none'",
    ].join("; "),
    "x-frame-options": "DENY",
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "cache-control": "no-store",
    "cross-origin-opener-policy": "same-origin",
    "cross-origin-resource-policy": "same-origin",
    "permissions-policy": "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
  };
}

export function htmlResponse(body: string, contentOrigin: string, status = 200, extra: Record<string, string> = {}): Response {
  return new Response(body, { status, headers: { ...pageHeaders(contentOrigin), ...extra } });
}

export const CSS_PATH = "/assets/lawh.css";

export const CSS = `:root{color-scheme:light dark;--bg:#f7f7f5;--surface:#fff;--line:#e4e4e0;--fg:#1d1d1b;--muted:#6b6b66;--accent:#4f46e5;--accent-fg:#fff;--ok:#15803d;--warn:#b45309;--radius:10px}
@media (prefers-color-scheme:dark){:root{--bg:#141413;--surface:#1d1d1b;--line:#2e2e2b;--fg:#ececea;--muted:#9a9a94;--accent:#8b85ff;--accent-fg:#0b0b0a;--ok:#4ade80;--warn:#fbbf24}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif}
a{color:var(--accent)}header.top{display:flex;align-items:center;gap:12px;padding:12px 20px;border-bottom:1px solid var(--line);background:var(--surface)}
header.top .brand{font-weight:600;letter-spacing:.2px}header.top .crumbs{color:var(--muted);flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
main{max-width:1200px;margin:0 auto;padding:20px}
.layout{display:grid;grid-template-columns:minmax(0,1fr) 360px;gap:20px}@media (max-width:900px){.layout{grid-template-columns:1fr}}
.card{background:var(--surface);border:1px solid var(--line);border-radius:var(--radius);padding:16px}
.frame{width:100%;height:70vh;min-height:420px;border:1px solid var(--line);border-radius:var(--radius);background:var(--surface)}
h1{font-size:20px;margin:0 0 12px}h2{font-size:15px;margin:0 0 10px}.muted{color:var(--muted)}.small{font-size:12px}
.chip{display:inline-block;border:1px solid var(--line);border-radius:999px;padding:1px 8px;font-size:12px;color:var(--muted)}
.chip.ok{color:var(--ok);border-color:currentColor}.chip.open{color:var(--warn);border-color:currentColor}
.decision{border-top:1px solid var(--line);padding-top:12px;margin-top:12px}.decision:first-of-type{border-top:0;margin-top:0;padding-top:0}
.option{display:flex;gap:8px;align-items:flex-start;padding:8px;border:1px solid var(--line);border-radius:8px;margin:6px 0;cursor:pointer}
.option input{margin-top:3px}.option.recommended .label::after{content:" · recommended";color:var(--muted);font-size:12px}
textarea{width:100%;min-height:64px;padding:8px;border:1px solid var(--line);border-radius:8px;background:var(--bg);color:var(--fg);font:inherit;resize:vertical}
button{border:0;border-radius:8px;padding:8px 14px;background:var(--accent);color:var(--accent-fg);font:inherit;font-weight:600;cursor:pointer}
button.ghost{background:transparent;color:var(--muted);border:1px solid var(--line);font-weight:500}
.comment{border-top:1px solid var(--line);padding:8px 0}.comment .who{font-size:12px;color:var(--muted)}.comment p{margin:4px 0 0;white-space:pre-wrap;overflow-wrap:anywhere}
.notice{padding:8px 12px;border-radius:8px;border:1px solid var(--line);margin-bottom:12px}
table.pages{width:100%;border-collapse:collapse}table.pages td{padding:10px 8px;border-top:1px solid var(--line);vertical-align:top}
.center{max-width:460px;margin:12vh auto;text-align:center}.stack{margin-top:16px}`;

function shell(title: string, crumbs: string, body: string, signOut: boolean): string {
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>${esc(title)} · Tamma Lawh</title><link rel="stylesheet" href="${CSS_PATH}"></head><body><header class="top"><span class="brand">Tamma Lawh</span><span class="crumbs">${crumbs}</span>${
    signOut ? `<form method="post" action="/auth/sign-out"><button class="ghost" type="submit">Sign out</button></form>` : ""
  }</header>${body}</body></html>`;
}

export function signInPage(message?: string): string {
  return shell(
    "Sign in",
    "",
    `<main><div class="card center"><h1>Sign in with your Tamma account</h1>${message ? `<p class="notice">${esc(message)}</p>` : ""}<p class="muted">Open a page from Tamma Desktop: in the Decisions tab choose <strong>Open in browser</strong>. Tamma signs this browser in to your workspace with your Tamma account for 12 hours.</p></div></main>`,
    false,
  );
}

export interface InboxPage {
  readonly project: string;
  readonly page: string;
  readonly version: number;
  readonly decisions: number;
  readonly open: number;
  readonly comments: number;
  readonly questions: readonly string[];
}

export function pageHref(tenant: string, project: string, page: string): string {
  return `/t/${tenant}/p/${project}/pages/${page}`;
}

export function inboxPage(tenant: string, pages: readonly InboxPage[]): string {
  const rows = pages.length
    ? pages
        .map(
          (p) => `<tr><td><a href="${esc(pageHref(tenant, p.project, p.page))}">${esc(p.project)} / ${esc(p.page)}</a><div class="small muted">${p.questions.map((q) => esc(q)).join(" · ")}</div></td><td>${
            p.open > 0 ? `<span class="chip open">${p.open} open</span>` : p.decisions > 0 ? `<span class="chip ok">decided</span>` : `<span class="chip">no decisions</span>`
          }</td><td class="small muted">v${p.version} · ${p.comments} comment${p.comments === 1 ? "" : "s"}</td></tr>`,
        )
        .join("")
    : `<tr><td class="muted">Nothing published to this workspace yet. Pages Tamma Desktop publishes appear here.</td></tr>`;
  return shell("Inbox", "Inbox", `<main><div class="card"><h1>Decisions and pages</h1><table class="pages">${rows}</table></div></main>`, true);
}

export interface WebDecision {
  readonly decisionId: string;
  readonly key: string;
  readonly question: string;
  readonly context: string;
  readonly optionLabels: readonly { id: string; label: string; detail: string; recommended?: boolean }[];
  readonly answerSeq: number;
  readonly settledOption: string | null;
  readonly myVote: string | null;
  readonly history: readonly { account: string; optionId: string; seq: number; notes: string; at: number }[];
}

export interface WebComment {
  readonly commentId: string;
  readonly author: string;
  readonly body: string;
  readonly at: number;
}

export interface PageView {
  readonly tenant: string;
  readonly project: string;
  readonly page: string;
  readonly version: number;
  readonly account: string;
  readonly role: string;
  readonly contentUrl: string;
  readonly csrf: string;
  readonly decisions: readonly WebDecision[];
  readonly comments: readonly WebComment[];
  readonly notice?: string;
}

const RANK = ["viewer", "commenter", "decider", "manager", "admin", "owner"];

function who(account: string, me: string): string {
  return account === me ? "You" : `Teammate ${account.slice(2, 8)}`;
}

function when(ms: number): string {
  return new Date(ms).toISOString().replace("T", " ").slice(0, 16) + " UTC";
}

const NOTICES: Record<string, string> = {
  answered: "Your answer is recorded. Tamma Desktop picks it up and continues the workflow.",
  conflict: "Someone answered first. Review the current answer below and answer again if needed.",
  commented: "Comment posted.",
  invalid: "That didn't go through. Check the form and try again.",
  secret: "That looks like it contains a secret (a key or token), so it was not saved. Remove it and try again.",
};

export function noticeText(code: string | null): string | undefined {
  return code ? NOTICES[code] : undefined;
}

export function pageView(v: PageView): string {
  const base = pageHref(v.tenant, v.project, v.page);
  const canDecide = RANK.indexOf(v.role) >= RANK.indexOf("decider");
  const canComment = RANK.indexOf(v.role) >= RANK.indexOf("commenter");
  const decisions = v.decisions.length
    ? v.decisions
        .map((d) => {
          const label = (id: string | null) => d.optionLabels.find((o) => o.id === id)?.label ?? id ?? "";
          const status = d.settledOption ? `<span class="chip ok">Answered: ${esc(label(d.settledOption))}</span>` : `<span class="chip open">Open</span>`;
          const options = d.optionLabels
            .map(
              (o) =>
                `<label class="option${o.recommended === true ? " recommended" : ""}"><input type="radio" name="optionId" value="${esc(o.id)}" required${d.myVote === o.id ? " checked" : ""}${canDecide ? "" : " disabled"}><span><span class="label">${esc(o.label)}</span>${o.detail ? `<div class="small muted">${esc(o.detail)}</div>` : ""}</span></label>`,
            )
            .join("");
          const history = d.history.length
            ? `<details class="small muted"><summary>History</summary>${d.history.map((a) => `<div>${esc(who(a.account, v.account))} chose ${esc(label(a.optionId))} · ${esc(when(a.at))}${a.notes ? ` — ${esc(a.notes)}` : ""}</div>`).join("")}</details>`
            : "";
          return `<section class="decision" id="d-${esc(d.key)}"><h2>${esc(d.question)}</h2><div>${status}</div>${d.context ? `<p class="small muted">${esc(d.context)}</p>` : ""}<form method="post" action="${esc(base)}/answer"><input type="hidden" name="csrf" value="${esc(v.csrf)}"><input type="hidden" name="decisionId" value="${esc(d.decisionId)}"><input type="hidden" name="expectedSeq" value="${d.answerSeq}">${options}${
            canDecide ? `<textarea name="notes" maxlength="4000" placeholder="Notes for Tamma (optional)"></textarea><p><button type="submit">${d.settledOption ? "Change answer" : "Submit answer"}</button></p>` : `<p class="small muted">Your role can read this decision but not answer it.</p>`
          }</form>${history}</section>`;
        })
        .join("")
    : `<p class="muted">This page has no decisions.</p>`;
  const comments = v.comments.length
    ? v.comments.map((c) => `<div class="comment"><div class="who">${esc(who(c.author, v.account))} · ${esc(when(c.at))}</div><p>${esc(c.body)}</p></div>`).join("")
    : `<p class="small muted">No comments yet.</p>`;
  const commentForm = canComment
    ? `<form method="post" action="${esc(base)}/comment"><input type="hidden" name="csrf" value="${esc(v.csrf)}"><textarea name="body" maxlength="4000" required placeholder="Add a comment"></textarea><p><button type="submit">Comment</button></p></form>`
    : "";
  const crumbs = `<a href="/t/${esc(v.tenant)}/inbox">Inbox</a> / ${esc(v.project)} / ${esc(v.page)} <span class="chip">v${v.version}</span>`;
  const notice = v.notice ? `<p class="notice" role="status">${esc(v.notice)}</p>` : "";
  return shell(
    `${v.project} / ${v.page}`,
    crumbs,
    `<main>${notice}<div class="layout"><div><iframe class="frame" title="${esc(v.page)}" src="${esc(v.contentUrl)}" sandbox="${SANDBOX}" referrerpolicy="${REFERRER_POLICY}" allow="" credentialless loading="lazy"></iframe></div><aside><div class="card"><h2>Decisions</h2>${decisions}</div><div class="card stack"><h2>Comments</h2>${comments}${commentForm}</div></aside></div></main>`,
    true,
  );
}

/** Parses an `application/x-www-form-urlencoded` body with a hard size cap. */
export async function readForm(request: Request, maxBytes: number): Promise<URLSearchParams | null> {
  const type = request.headers.get("content-type") ?? "";
  if (!type.toLowerCase().startsWith("application/x-www-form-urlencoded")) return null;
  const declared = request.headers.get("content-length");
  if (declared !== null && (!/^\d{1,15}$/.test(declared) || Number(declared) > maxBytes)) return null;
  const text = await request.text();
  if (text.length > maxBytes) return null;
  return new URLSearchParams(text);
}
