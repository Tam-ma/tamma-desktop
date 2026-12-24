/**
 * Finds text a person would read that is written straight into a source file
 * instead of going through the string catalog (`i18n.t(key)`).
 *
 * It parses every component with the Svelte compiler, so it sees what the
 * browser would: text between tags, the attributes people read or hear
 * (`title`, `aria-label`, `placeholder`, `alt`, …), and the strings an
 * expression can render (`{ok ? "Saved" : "Failed"}`). In `<script>` blocks and
 * plain `.ts` modules it looks for sentence-like strings, for fields that are
 * always shown (`label: "Input"`) and for label maps (`const X_LABEL = {…}`).
 *
 * What it deliberately leaves alone (the allowlist, in one place):
 *
 * - **Code and symbols.** Text inside `<code>`, `<kbd>`, `<pre>`, `<samp>` and
 *   `<var>`; class lists, CSS values, selectors, paths, URLs, ids, catalog
 *   keys and anything else made of tokens that are not words (`isCodeLike`,
 *   `isPlumbing`).
 * - **Names.** Product and company names (`NAMES`) are the same in every
 *   language, so a string made only of names is not a translation gap.
 * - **Plumbing.** Arguments of catalog lookups, logging, DOM and IPC calls
 *   (`PLUMBING_CALLS`), comparisons, object keys, imports, types, and fields
 *   that hold commands or example values (`CODE_FIELDS`).
 *
 * Anything else that must stay as written is listed, with its reason, in
 * `ALLOWED_TEXT` next to the test (`src/lib/i18n/no-hardcoded-text.test.ts`).
 *
 * Test-only: this lives under `src/test/` so the Svelte compiler never reaches
 * the product bundle.
 */
import { parse } from "svelte/compiler";

export interface Finding {
  /** 1-based line in the file. */
  line: number;
  /** Where it was found. */
  kind: "text" | "attribute" | "expression" | "script";
  text: string;
}

/** Attributes (and component props) whose value is always shown or read out. */
export const READABLE_ATTRIBUTES: ReadonlySet<string> = new Set([
  "title",
  "aria-label",
  "aria-description",
  "aria-placeholder",
  "aria-roledescription",
  "aria-valuetext",
  "placeholder",
  "alt",
  "label",
  "subtitle",
  "heading",
  "caption",
  "hint",
  "description",
  "message",
  "tooltip",
  "emptyText",
]);

/** Object fields whose value is always shown, even when it is one word (`label: "Input"`). */
export const READABLE_FIELDS: ReadonlySet<string> = new Set([
  "title",
  "subtitle",
  "label",
  "short",
  "ariaLabel",
  "placeholder",
  "alt",
  "hint",
  "blurb",
  "summary",
  "heading",
  "caption",
  "message",
  "description",
  "detail",
  "tooltip",
  "headline",
  "note",
]);

/** Object fields that hold a command, an example value or search terms: code, not prose. */
export const CODE_FIELDS: ReadonlySet<string> = new Set(["loginCommandDisplay", "customModelPlaceholder", "docsUrl", "match", "cls", "class", "w", "icon", "op"]);

/** Elements whose content is code, a key cap or sample output rather than prose. */
const CODE_ELEMENTS: ReadonlySet<string> = new Set(["code", "kbd", "pre", "samp", "var"]);

/**
 * Product, company and model names. They are written the same in every
 * language (and stay in Latin script in Arabic), so they are removed before a
 * string is judged.
 */
export const NAMES: readonly string[] = [
  "Tamma Desktop",
  "Tamma AI",
  "Tamma",
  "Claude Code",
  "Claude",
  "Anthropic",
  "Opus",
  "Sonnet",
  "ChatGPT",
  "OpenAI",
  "Codex",
  "GPT",
  "Astra",
  "Gemini CLI",
  "Gemini Pro",
  "Gemini",
  "Google",
  "Antigravity",
  "Cursor Agent",
  "Cursor",
  "OpenCode",
  "Kimi",
  "GLM",
  "Sol",
  "Pi",
  "GitHub",
  "GitLab",
  "Gitea",
  "Linear",
  "Jira",
];
const NAME_PATTERN = new RegExp(`(?<![\\p{L}\\p{N}])(?:${NAMES.join("|")})(?![\\p{L}])`, "gu");

/** Function calls whose string arguments are never shown: catalog lookups, logging, DOM and IPC plumbing. */
const PLUMBING_CALLS =
  /^(?:i18n\.(?:t|count)|t|console\.\w+|document\.\w+|x\.(?:querySelector|querySelectorAll|closest|matches|getAttribute|setAttribute|removeAttribute|hasAttribute|addEventListener|removeEventListener|dispatchEvent|getItem|setItem|removeItem|request|call|invoke|emit|listen|startsWith|endsWith|includes|indexOf|split|join|replace|replaceAll|match|test|padStart|padEnd|localeCompare|getPropertyValue|setProperty|add|remove|toggle|contains|has|get|set|delete)|new (?:\w*Error|RegExp|Intl\.x|URL|CustomEvent|Event|Set|Map)|invoke|listen|emit|fetch|matchMedia|getContext|setContext)$/;

const LETTERS = /\p{L}{2,}/u;
const ARABIC = /\p{Script=Arabic}/u;

/** A token that reads as a utility class, CSS value, path, selector, id, key or number rather than a word. */
const NOT_A_WORD = /[-_:/[\]().,#=@%<>{}\\|*~^$&+;`'"0-9]/;
/** The same, without the hyphen and the apostrophe: "Sign-in" and "isn't" are words, `text-xs` is a class. */
const CODE_MARK = /[_:/[\]().#=@%<>{}\\|*~^$&+;`0-9]/;
/** One-word utility classes (no hyphen to give them away). */
const CLASS_WORDS: ReadonlySet<string> = new Set(
  "flex grid block inline hidden contents relative absolute fixed sticky static truncate border rounded italic underline uppercase lowercase capitalize shrink grow chip btn card group peer container isolate invisible visible outline ring shadow transition antialiased resize table prose sr dark light field kbd seg eyebrow".split(
    " ",
  ),
);

const withoutNames = (text: string): string => text.replace(NAME_PATTERN, " ");
const tokens = (text: string): string[] => text.trim().split(/\s+/).filter(Boolean);

/** True when a script string is a class list, CSS value, selector, path or identifier: something nobody reads as text. */
export function isPlumbing(text: string): boolean {
  return tokens(text).every((tok) => NOT_A_WORD.test(tok) || CLASS_WORDS.has(tok) || !LETTERS.test(tok));
}

/** True when markup text is code or an example value (`#2563eb`, `localhost:5173`, `path/to/file.ts`) rather than words. */
export function isCodeLike(text: string): boolean {
  return tokens(text).every((tok) => CODE_MARK.test(tok) || /^[a-z]+(?:-[a-z]+)+$/.test(tok) || !LETTERS.test(tok));
}

/** True when the text, names aside, has words a person would read. */
export function isReadable(text: string): boolean {
  const rest = withoutNames(text);
  return ARABIC.test(rest) || (LETTERS.test(rest) && !isCodeLike(rest));
}

/** True when a script string reads as a sentence or phrase (two or more words, not plumbing). */
export function isProse(text: string): boolean {
  const rest = withoutNames(text);
  if (ARABIC.test(rest)) return true;
  const words = tokens(text).filter((tok) => LETTERS.test(tok));
  return words.length >= 2 && LETTERS.test(rest) && !isPlumbing(text);
}

// The Svelte parser returns ESTree-shaped nodes with per-type fields; a generic
// walker over them is clearer with a loose type than with a union of every node.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Node = any;

const isNode = (v: unknown): v is Node => typeof v === "object" && v !== null && typeof (v as { type?: unknown }).type === "string";

function calleeName(callee: Node): string {
  if (callee.type === "Identifier") return String(callee.name);
  if (callee.type === "MemberExpression" && isNode(callee.property)) {
    const object = isNode(callee.object) && callee.object.type === "Identifier" ? String(callee.object.name) : "";
    const head = object === "i18n" || object === "console" || object === "document" || object === "Intl" ? object : "x";
    return `${head}.${callee.property.type === "Identifier" ? String(callee.property.name) : "x"}`;
  }
  return "";
}

function isPlumbingCall(node: Node): boolean {
  if (node.type !== "CallExpression" && node.type !== "NewExpression") return false;
  if (!isNode(node.callee)) return false;
  const name = calleeName(node.callee);
  return PLUMBING_CALLS.test(node.type === "NewExpression" ? `new ${name.startsWith("Intl.") ? "Intl.x" : name}` : name);
}

function literalText(node: Node): string | null {
  if (node.type === "Literal" && typeof node.value === "string") return node.value;
  if (node.type === "TemplateLiteral" && Array.isArray(node.quasis)) {
    return (node.quasis as Node[]).map((q) => String(q.value?.cooked ?? q.value?.raw ?? "")).join(" … ");
  }
  return null;
}

/**
 * Strings an expression can evaluate to, i.e. the ones that would be drawn if
 * the expression sits in a text position: both arms of `?:`, either side of
 * `??` / `||` / `&&` / `+`, and template literals. It does not look inside
 * function calls, comparisons or property lookups, whose strings are inputs
 * rather than output.
 */
function renderedStrings(node: unknown, out: Node[] = []): Node[] {
  if (!isNode(node)) return out;
  switch (node.type) {
    case "Literal":
      if (typeof node.value === "string") out.push(node);
      break;
    case "TemplateLiteral":
      out.push(node);
      for (const e of node.expressions as unknown[]) renderedStrings(e, out);
      break;
    case "ConditionalExpression":
      renderedStrings(node.consequent, out);
      renderedStrings(node.alternate, out);
      break;
    case "LogicalExpression":
      renderedStrings(node.left, out);
      renderedStrings(node.right, out);
      break;
    case "BinaryExpression":
      if (node.operator === "+") {
        renderedStrings(node.left, out);
        renderedStrings(node.right, out);
      }
      break;
    case "TSAsExpression":
    case "TSNonNullExpression":
    case "TSSatisfiesExpression":
    case "ParenthesizedExpression":
      renderedStrings(node.expression, out);
      break;
    case "SequenceExpression":
      renderedStrings((node.expressions as unknown[]).at(-1), out);
      break;
  }
  return out;
}

const RUNTIME_TS_NODES = new Set(["TSAsExpression", "TSNonNullExpression", "TSSatisfiesExpression", "TSEnumDeclaration", "TSEnumMember", "TSModuleDeclaration", "TSModuleBlock", "TSParameterProperty"]);
/** `const STATUS_LABEL = {…}`, `SHORTCUT_TITLES`, `PROVIDER_NAMES`: every value in such a map is shown. */
const LABEL_MAP = /(?:LABELS?|TITLES?|NAMES?|Labels?|Titles?)$/;

type Report = (node: Node, kind: Finding["kind"], text: string) => void;

/** Sentence-like strings, always-shown fields and label maps anywhere in a script (a component's `<script>` or a `.ts` module). */
function scanScript(root: unknown, report: Report): void {
  const visit = (node: unknown, parent: Node | null, key: string, labelMap: boolean): void => {
    if (Array.isArray(node)) {
      for (const child of node) visit(child, parent, key, labelMap);
      return;
    }
    if (!isNode(node)) return;
    if (node.type === "ImportDeclaration" || node.type === "ExportAllDeclaration" || node.type === "ImportExpression") return;
    if (node.type === "ExportNamedDeclaration" && node.source) return;
    // A directive such as "use strict" is an instruction to the engine.
    if (node.type === "ExpressionStatement" && typeof node.directive === "string") return;
    // Types are erased; a string in a type is a discriminant, not text.
    if (String(node.type).startsWith("TS") && !RUNTIME_TS_NODES.has(node.type)) return;
    if (isPlumbingCall(node)) {
      // Still look inside callbacks and nested expressions, but not at the string arguments themselves.
      visit(node.callee, node, "callee", false);
      for (const arg of (node.arguments as unknown[]) ?? []) {
        if (isNode(arg) && arg.type === "Literal") continue;
        if (isNode(arg) && arg.type === "TemplateLiteral") visit(arg.expressions, arg, "expressions", false);
        else if (isNode(arg) && arg.type === "ObjectExpression") continue;
        else visit(arg, node, "arguments", false);
      }
      return;
    }
    if (node.type === "VariableDeclarator" && isNode(node.id) && node.id.type === "Identifier" && LABEL_MAP.test(String(node.id.name))) {
      visit(node.init, node, "init", true);
      return;
    }
    const text = literalText(node);
    if (text !== null) {
      const isValue = parent?.type === "Property" && key === "value";
      const field = isValue && isNode(parent.key) ? String(parent.key.name ?? parent.key.value ?? "") : "";
      const comparison = parent?.type === "BinaryExpression" && ["===", "!==", "==", "!="].includes(String(parent.operator));
      const lookup = (parent?.type === "MemberExpression" && key === "property") || (parent?.type === "Property" && key === "key") || parent?.type === "SwitchCase";
      if (!comparison && !lookup && !CODE_FIELDS.has(field)) {
        const shown = READABLE_FIELDS.has(field) || (labelMap && (isValue || parent?.type === "ArrayExpression"));
        if (shown ? isReadable(text) : isProse(text)) report(node, "script", text);
      }
      if (node.type === "TemplateLiteral") visit(node.expressions, node, "expressions", false);
      return;
    }
    for (const [k, value] of Object.entries(node)) {
      if (k === "parent" || k === "loc" || k === "leadingComments" || k === "trailingComments") continue;
      if (typeof value === "object" && value !== null) visit(value, node, k, labelMap && (node.type === "ObjectExpression" || node.type === "Property" || node.type === "ArrayExpression" || RUNTIME_TS_NODES.has(node.type)));
    }
  };
  visit(root, null, "", false);
}

function lineOf(source: string, offset: number): number {
  let line = 1;
  for (let i = 0; i < offset && i < source.length; i += 1) if (source.charCodeAt(i) === 10) line += 1;
  return line;
}

const clean = (text: string): string => text.replace(/\s+/g, " ").trim();

/** Every hard-coded readable string in one `.svelte` component. */
export function findInSvelte(source: string): Finding[] {
  const ast = parse(source, { modern: true }) as unknown as { fragment: Node; instance: Node | null; module: Node | null };
  const found: Finding[] = [];
  const add: Report = (node, kind, text) => {
    found.push({ line: lineOf(source, Number(node.start ?? 0)), kind, text: clean(text) });
  };
  const rendered = (expression: unknown, kind: Finding["kind"]): void => {
    for (const s of renderedStrings(expression)) {
      const text = literalText(s) ?? "";
      if (isReadable(text)) add(s, kind, text);
    }
  };

  const walk = (node: unknown, inCode: boolean): void => {
    if (Array.isArray(node)) {
      for (const child of node) walk(child, inCode);
      return;
    }
    if (!isNode(node)) return;
    switch (node.type) {
      case "Comment":
        return;
      case "Text":
        if (!inCode && isReadable(String(node.data))) add(node, "text", String(node.data));
        return;
      case "ExpressionTag":
      case "HtmlTag":
        if (!inCode) rendered(node.expression, "expression");
        scanScript(node.expression, add);
        return;
      case "Attribute": {
        const name = String(node.name);
        const parts: Node[] = Array.isArray(node.value) ? node.value : isNode(node.value) ? [node.value] : [];
        for (const part of parts) {
          if (part.type === "Text") {
            if (READABLE_ATTRIBUTES.has(name) && isReadable(String(part.data))) add(part, "attribute", String(part.data));
          } else if (part.type === "ExpressionTag") {
            if (READABLE_ATTRIBUTES.has(name)) rendered(part.expression, "attribute");
            // Handlers and nested values can still build a sentence.
            if (name !== "class" && name !== "style") scanScript(part.expression, add);
          }
        }
        return;
      }
      case "RenderTag":
        // `{@render heading("General")}`: a snippet draws its arguments.
        // A lone lower-case word is an id handed to the snippet, not a caption.
        if (isNode(node.expression)) {
          for (const arg of (node.expression.arguments as unknown[]) ?? []) {
            for (const str of renderedStrings(arg)) {
              const text = literalText(str) ?? "";
              if (isReadable(text) && !/^[a-z][a-z0-9_-]*$/.test(text)) add(str, "expression", text);
            }
          }
        }
        scanScript(node.expression, add);
        return;
      case "StyleDirective":
      case "ClassDirective":
        // `style:width="{n}px"`: the literal parts are CSS, not text.
        return;
      case "RegularElement":
      case "SvelteElement": {
        const code = inCode || CODE_ELEMENTS.has(String(node.name));
        walk(node.attributes, code);
        walk(node.fragment, code);
        return;
      }
      default:
        for (const [k, value] of Object.entries(node)) {
          if (k === "parent" || k === "loc") continue;
          if (k === "expression" || k === "test" || k === "key" || k === "context" || k === "index" || k === "parameters" || k === "declaration") {
            scanScript(value, add);
            continue;
          }
          if (typeof value === "object" && value !== null) walk(value, inCode);
        }
    }
  };
  walk(ast.fragment, false);
  for (const script of [ast.module, ast.instance]) if (script) scanScript(script.content, add);

  // One string can be reached twice (as a rendered value and as a sentence); keep one report per place.
  const seen = new Set<string>();
  return found.filter((f) => {
    const id = `${f.line}:${f.text}`;
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

const WRAP = '<script lang="ts">';

/** Every hard-coded readable string in a plain `.ts` module (label maps, notices, error text). */
export function findInTs(source: string): Finding[] {
  // The Svelte parser already speaks TypeScript; wrapping the module in a script tag reuses it.
  const ast = parse(`${WRAP}${source}\n</script>`, { modern: true }) as unknown as { instance: Node | null };
  const found: Finding[] = [];
  if (ast.instance) {
    scanScript(ast.instance.content, (node, kind, text) => {
      found.push({ line: lineOf(source, Number(node.start ?? 0) - WRAP.length), kind, text: clean(text) });
    });
  }
  return found;
}
