/**
 * What a person types is sent as typed. Every text field in the app spreads these attributes
 * (`<input {...plainText} />`), so the web view never rewrites commands or code: no smart
 * quotes (`"lint"` → `“lint”`), no smart dashes (`--` → `—`), no spelling correction and no
 * automatic capitals.
 *
 * WKWebView on macOS skips its substitutions in a field marked `spellcheck="false"`
 * (`autocorrect="off"` alone does not stop them); WebView2 and WebKitGTK read all three.
 * The macOS host also turns the substitutions off for the whole app before the first web
 * view (`src-tauri/src/text_substitution.rs`). `text-entry.test.ts` checks every field.
 */
export const plainText = {
  spellcheck: "false",
  autocorrect: "off",
  autocapitalize: "off",
} as const;
