/**
 * The cost mark shown after a model's name in a model picker: `$`, `$$` or `$$$`, from the
 * model's API output price per million tokens. Tamma resolves the price (the shipped price
 * table, aliases included, the same lookup every turn's cost uses) and sends it with each
 * account (`model_prices`); this only turns that price into a mark and its tooltip. A model
 * with no known price gets no mark: it is never guessed.
 *
 * On a subscription account nothing is billed per token, so the mark reads as how much of the
 * plan's quota the model uses compared with the others; the tooltip says so.
 */
import type { MessageKey } from "../i18n/catalog.en";

/** USD per million tokens, as the account view carries them (`null`: not billed separately). */
export interface ModelPrice {
  input: number | null;
  output: number | null;
}

export type CostTier = 1 | 2 | 3;

/** Highest output price (USD per million tokens) of the `$` and `$$` tiers; above is `$$$`. */
export const COST_TIER_LIMITS = { low: 5, mid: 20 } as const;

const MARKS = { 1: "$", 2: "$$", 3: "$$$" } as const satisfies Record<CostTier, string>;

export interface CostMark {
  tier: CostTier | null;
  /** `""` when the price is unknown. */
  mark: "" | "$" | "$$" | "$$$";
  tooltip: string;
}

type Translate = (key: MessageKey, params?: Record<string, string | number>) => string;

const known = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0;

/** The tier of an output price: `$` up to $5, `$$` up to $20, `$$$` above. `null` when unknown. */
export function costTier(output: number | null | undefined): CostTier | null {
  if (!known(output)) return null;
  return output <= COST_TIER_LIMITS.low ? 1 : output <= COST_TIER_LIMITS.mid ? 2 : 3;
}

/** "$4", "$0.50", "$2.50". */
export function formatPerMillion(usd: number): string {
  return Number.isInteger(usd) ? `$${usd}` : `$${usd.toFixed(2)}`;
}

/** The mark and tooltip for a model's price (`undefined` when Tamma knows no price for it). */
export function costMark(price: ModelPrice | null | undefined, options: { subscription?: boolean }, t: Translate): CostMark {
  const tier = costTier(price?.output);
  if (tier === null || !price || !known(price.output)) return { tier: null, mark: "", tooltip: t("cost.unknown") };
  const mark = MARKS[tier];
  const output = formatPerMillion(price.output);
  const rates = known(price.input)
    ? t("cost.rates", { input: formatPerMillion(price.input), output })
    : t("cost.outputRate", { output });
  return { tier, mark, tooltip: options.subscription ? t("cost.subscription", { mark, rates }) : rates };
}
