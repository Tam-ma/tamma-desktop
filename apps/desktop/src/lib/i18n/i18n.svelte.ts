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
  dir = $derived<Direction>(directionOf(this.locale));

  constructor(private readonly storage: Storage | null = safeStorage()) {
    let saved: string | null = null;
    try {
      saved = this.storage?.getItem(LOCALE_STORAGE_KEY) ?? null;
    } catch {
      saved = null;
    }
    if (saved === "en" || saved === "ar") this.locale = saved;
    this.apply();
  }

  /** Reactive lookup: reading `locale` makes every caller re-render on switch. */
  t(key: MessageKey, params?: Params): string {
    const catalog = CATALOGS[this.locale];
    return format(catalog[key] ?? en[key] ?? key, params && this.localized(params));
  }

  /** Numbers passed to a message are written in the active locale's digits; pass a string to keep an id or version as it is. */
  private localized(params: Params): Params {
    const out: Params = {};
    for (const [name, value] of Object.entries(params)) out[name] = typeof value === "number" && Number.isFinite(value) ? this.number(value) : value;
    return out;
  }

  setLocale(locale: Locale): void {
    if (!LOCALES.includes(locale)) return;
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

  /**
   * The BCP 47 tag handed to `Intl`. It is the system's own variant of the
   * chosen language when there is one (`ar-EG`, `ar-AE`, `en-GB`), so digits,
   * separators and calendars follow what that region expects: Arabic-Indic
   * digits in Egypt or Saudi Arabia, Western digits in the Emirates or Morocco.
   */
  get formatLocale(): string {
    return regionalTag(this.locale);
  }

  /** A number in the active locale's digits and separators. */
  number(value: number, options?: Intl.NumberFormatOptions): string {
    return new Intl.NumberFormat(this.formatLocale, options).format(value);
  }

  /** A share of one (`0.42`) as a percentage ("42%", "٤٢٪"). */
  percent(fraction: number, digits = 0): string {
    return this.number(fraction, { style: "percent", minimumFractionDigits: digits, maximumFractionDigits: digits });
  }

  /** A date and/or time in the active locale. */
  date(at: number | Date, options: Intl.DateTimeFormatOptions = { dateStyle: "medium" }): string {
    return new Intl.DateTimeFormat(this.formatLocale, options).format(at);
  }

  /** Locale-aware clock time ("16:02", "١٦:٠٢"). */
  time(at: number | Date): string {
    return this.date(at, { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  }

  /** "a, b and c" in the active locale. */
  list(items: readonly string[], type: Intl.ListFormatType = "conjunction"): string {
    return new Intl.ListFormat(this.formatLocale, { style: "long", type }).format(items);
  }

  /**
   * Keep code, a file path, a command or a model id reading left to right when
   * it is dropped into a right-to-left sentence. In a left-to-right locale the
   * text is returned untouched, so copied text and assertions stay clean.
   */
  ltr(text: string | number): string {
    return this.dir === "rtl" ? `\u2066${text}\u2069` : String(text);
  }

  /** Picks the `.one` or `.other` form of a counted message and fills `{count}`. */
  count(base: CountKey, count: number, params?: Params): string {
    return this.t(`${base}.${count === 1 ? "one" : "other"}` as MessageKey, { ...params, count });
  }
}

/** Message families that come as a `.one` / `.other` pair. */
export type CountKey = { [K in MessageKey]: K extends `${infer Base}.one` ? (`${Base}.other` extends MessageKey ? Base : never) : never }[MessageKey];

function regionalTag(locale: Locale): string {
  const preferred = typeof navigator === "undefined" ? [] : (navigator.languages ?? [navigator.language]);
  const regional = preferred.find((tag) => typeof tag === "string" && (tag === locale || tag.toLowerCase().startsWith(`${locale}-`)));
  return regional ?? locale;
}

export const i18n = new I18nStore();

/** Shorthand used by components and pure modules. */
export const t = (key: MessageKey, params?: Params): string => i18n.t(key, params);

export type { MessageKey };
