/**
 * The English wording of a catalog entry, for tests. Looking the text up here
 * (instead of repeating it) keeps a test about behaviour from breaking when
 * the wording is edited, and keeps one source of truth for copy.
 */
import { en, type MessageKey } from "../lib/i18n/catalog.en";
import { format, type Params } from "../lib/i18n/i18n.svelte";

const escape = (text: string): string => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** The English text for a key, with its placeholders filled. */
export const copy = (key: MessageKey, params?: Params): string => format(en[key], params);

/** A pattern that matches that text anywhere in a longer string. */
export const copyRe = (key: MessageKey, params?: Params): RegExp => new RegExp(escape(copy(key, params)));

/** A pattern for the part of the text before its first placeholder ("Show or hide the sidebar"). */
export const copyStart = (key: MessageKey): RegExp => {
  const text = en[key];
  const cut = text.indexOf("{");
  return new RegExp(escape((cut < 0 ? text : text.slice(0, cut)).replace(/[\s(·:]+$/, "")));
};
