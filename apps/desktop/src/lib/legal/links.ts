/**
 * Where people read the privacy policy and terms, and where they download or delete their data.
 * These are fixed published pages: they never follow a self-hosted sign-in override, so the
 * policy people read is always the one Tamma publishes.
 */
import type { MessageKey } from "../i18n/catalog.en";

export const PRIVACY_POLICY_URL = "https://tamma.dev/privacy";
export const TERMS_URL = "https://tamma.dev/terms";
export const YOUR_DATA_URL = "https://desktop.tamma.dev/account#your-data";

export type LegalLinkId = "privacy" | "terms" | "your-data";

export interface LegalLink {
  id: LegalLinkId;
  url: string;
  label: MessageKey;
}

export const LEGAL_LINKS: Readonly<Record<LegalLinkId, LegalLink>> = {
  privacy: { id: "privacy", url: PRIVACY_POLICY_URL, label: "legal.privacy" },
  terms: { id: "terms", url: TERMS_URL, label: "legal.terms" },
  "your-data": { id: "your-data", url: YOUR_DATA_URL, label: "legal.yourData" },
};

/**
 * What the computer sends to Tamma AI, in the order the privacy policy lists it. The in-app
 * notice renders exactly these items, and a test pins their wording, so the policy and the app
 * change together.
 */
export const TAMMA_AI_SENT_ITEMS: readonly MessageKey[] = [
  "tammaAi.sent.request",
  "tammaAi.sent.results",
  "tammaAi.sent.fingerprints",
  "tammaAi.sent.steps",
  "tammaAi.sent.ids",
  "tammaAi.sent.times",
  "tammaAi.sent.version",
  "tammaAi.sent.device",
];
