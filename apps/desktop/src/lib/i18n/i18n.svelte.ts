/**
 * String catalog runtime (Story D6-6). Every new user-facing string goes
 * through `t(key, params)`; the English catalog is the source of truth and the
 * Arabic catalog is typed against it, so a missing key fails `svelte-check`
 * and the parity test fails CI. Switching locale syncs
 * `document.documentElement` (`lang` + `dir`) and is mirrored into Lawh
 * content frames as `data-lawh-lang` through `@tamma/lawh-viewer`'s bridge.
 */
import { ar } from "./catalog.ar";
import { en, type MessageKey } from "./catalog.en";

export type Locale = "en" | "ar";
export type Direction = "ltr" | "rtl";
export const LOCALES: readonly Locale[] = ["en", "ar"];
export const LOCALE_STORAGE_KEY = "tamma.desktop.locale.v1";

export const CATALOGS: Record<Locale, Record<MessageKey, string>> = { en, ar };

export type Params = Record<string, string | number>;

/**
 * `{name}` interpolation with a single linear scan (no regex over untrusted
 * values). Unknown placeholders render verbatim so a missing param is visible.
 */
export function format(template: string, params: Params = {}): string {
  let out = "";
  let i = 0;
  while (i < template.length) {
    const open = template.indexOf("{", i);
    if (open < 0) break;
    const close = template.indexOf("}", open + 1);
    if (close < 0) break;
    const name = template.slice(open + 1, close);
    out += template.slice(i, open);
    const value = Object.prototype.hasOwnProperty.call(params, name) ? params[name] : undefined;
    out += value === undefined ? template.slice(open, close + 1) : String(value);
    i = close + 1;
  }
  return out + template.slice(i);
}

/** Placeholder names in a template, in order (parity test + catalog lint). */
export function placeholders(template: string): string[] {
  const names: string[] = [];
  let i = 0;
  for (;;) {
    const open = template.indexOf("{", i);
    if (open < 0) return names;
    const close = template.indexOf("}", open + 1);
    if (close < 0) return names;
    names.push(template.slice(open + 1, close));
    i = close + 1;
  }
}

export function directionOf(locale: Locale): Direction {
  return locale === "ar" ? "rtl" : "ltr";
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export class I18nStore {
  locale = $state<Locale>("en");
  experimental = $state<readonly string[]>([]);
  arabicEnabled = $derived(this.experimental.includes("arabic"));
  jevEnabled = $derived(this.experimental.includes("jev"));
  browserEnabled = $derived(this.experimental.includes("browser"));
  simulatorEnabled = $derived(this.experimental.includes("simulator"));
  availableLocales = $derived<readonly Locale[]>(this.arabicEnabled ? LOCALES : ["en"]);
  dir = $derived<Direction>(directionOf(this.locale));

  constructor(
    private readonly storage: Storage | null = safeStorage(),
    experimental: readonly string[] = [],
  ) {
    this.setExperimental(experimental);
  }

  /**
   * Applies the host-supplied read-only experimental flag set.
   * When `"arabic"` is disabled (the default), a saved `"ar"` locale is ignored
   * and coerced to English/LTR.
   */
  setExperimental(flags: readonly string[]): void {
    const next = [...new Set(flags.map((f) => f.trim().toLowerCase()).filter(Boolean))];
    this.experimental = next;
    const allowArabic = next.includes("arabic");
    let saved: string | null = null;
    try {
      saved = this.storage?.getItem(LOCALE_STORAGE_KEY) ?? null;
    } catch {
      saved = null;
    }
    if (!allowArabic) {
      this.locale = "en";
    } else if (saved === "ar" || saved === "en") {
      this.locale = saved;
    }
    this.apply();
  }

  /** Reactive lookup: reading `locale` makes every caller re-render on switch. */
  t(key: MessageKey, params?: Params): string {
    const catalog = CATALOGS[this.locale];
    return format(catalog[key] ?? en[key] ?? key, params);
  }

  setLocale(locale: Locale): void {
    if (!this.availableLocales.includes(locale)) return;
    this.locale = locale;
    try {
      this.storage?.setItem(LOCALE_STORAGE_KEY, locale);
    } catch {
      // Storage unavailable: the switch still applies for this session.
    }
    this.apply();
  }

  /** Mirror the locale onto the document root (`lang` + `dir`). */
  apply(): void {
    if (typeof document === "undefined") return;
    const root = document.documentElement;
    root.lang = this.locale;
    root.dir = directionOf(this.locale);
  }

  /** Locale-aware clock time ("16:02"); digits stay Latin for code-adjacent UI. */
  time(at: number): string {
    return new Date(at).toLocaleTimeString(this.locale === "ar" ? "ar-u-nu-latn" : "en-GB", { hour: "2-digit", minute: "2-digit" });
  }
}

export const i18n = new I18nStore();

/** Shorthand used by components and pure modules. */
export const t = (key: MessageKey, params?: Params): string => i18n.t(key, params);

export type { MessageKey };
