/**
 * An account's agent variables (Settings → the account → Environment).
 *
 * The daemon returns plain variables with their values and secret ones only as "set": a
 * secret value never comes back to the app. Known agents get friendly fields at the top
 * (GLM's API key and base URL, ...); everything else is the generic list.
 */
import type { MessageKey } from "../../../i18n/catalog.en";
import { arr, obj } from "../../../ipc/daemon-ops";

export interface AccountEnvRow {
  readonly name: string;
  readonly secret: boolean;
  /** Plain variables only. */
  readonly value?: string;
}

export interface AgentEnvField {
  /** The variable the agent reads. */
  readonly name: string;
  readonly label: MessageKey;
  readonly secret: boolean;
  readonly optional?: boolean;
}

const apiKey = (name: string): AgentEnvField => ({ name, label: "accountEnv.field.apiKey", secret: true });
const baseUrl = (name: string, secret = false): AgentEnvField => ({ name, label: "accountEnv.field.baseUrl", secret, optional: true });
const model = (name: string, secret = false): AgentEnvField => ({ name, label: "accountEnv.field.model", secret, optional: true });

/**
 * Agents from the ACP catalog that read a key (or token) from one documented variable when
 * they start. Qwen Code's OpenAI-compatible base URL and model live in the keychain too:
 * `OPENAI_*` names are never kept as plain values.
 */
export const AGENT_ENV_FIELDS: Readonly<Record<string, readonly AgentEnvField[]>> = {
  "acpRegistry:glm-acp-agent": [apiKey("Z_AI_API_KEY"), baseUrl("ACP_GLM_BASE_URL")],
  "acpRegistry:mistral-vibe": [apiKey("MISTRAL_API_KEY")],
  "acpRegistry:qwen-code": [apiKey("OPENAI_API_KEY"), baseUrl("OPENAI_BASE_URL", true), model("OPENAI_MODEL", true)],
  "acpRegistry:kimi-code": [
    apiKey("KIMI_MODEL_API_KEY"),
    { name: "KIMI_MODEL_NAME", label: "accountEnv.field.modelName", secret: false },
    baseUrl("KIMI_MODEL_BASE_URL"),
  ],
  "acpRegistry:stakpak": [apiKey("STAKPAK_API_KEY")],
  "acpRegistry:poolside": [
    apiKey("POOLSIDE_API_KEY"),
    { name: "POOLSIDE_STANDALONE_BASE_URL", label: "accountEnv.field.baseUrlRequired", secret: false },
    model("POOLSIDE_STANDALONE_MODEL"),
  ],
  "acpRegistry:amp-acp": [apiKey("AMP_API_KEY")],
  "acpRegistry:auggie": [{ name: "AUGMENT_SESSION_AUTH", label: "accountEnv.field.session", secret: true }],
  "acpRegistry:factory-droid": [apiKey("FACTORY_API_KEY")],
  "acpRegistry:github-copilot-cli": [{ name: "COPILOT_GITHUB_TOKEN", label: "accountEnv.field.token", secret: true }],
  "acpRegistry:grok-build": [apiKey("XAI_API_KEY")],
  "acpRegistry:codebuddy-code": [apiKey("CODEBUDDY_API_KEY")],
  "acpRegistry:devin": [apiKey("WINDSURF_API_KEY")],
  "acpRegistry:junie": [apiKey("JUNIE_API_KEY")],
  "acpRegistry:qoder": [{ name: "QODER_PERSONAL_ACCESS_TOKEN", label: "accountEnv.field.token", secret: true }],
  "acpRegistry:kimchi": [apiKey("KIMCHI_API_KEY")],
  "acpRegistry:bob": [apiKey("BOB_API_KEY")],
};

export function agentEnvFields(driver: string): readonly AgentEnvField[] {
  return AGENT_ENV_FIELDS[driver] ?? [];
}

const NAME = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;

export function validEnvName(name: string): boolean {
  return NAME.test(name);
}

/** The `environment` rows of an account view. Drops anything malformed, and any value sent
 * for a secret row. */
export function normalizeEnvironment(raw: unknown): AccountEnvRow[] {
  const rows: AccountEnvRow[] = [];
  for (const item of arr(raw)) {
    const o = obj(item);
    const name = typeof o["name"] === "string" ? o["name"] : "";
    if (!validEnvName(name)) continue;
    if (o["secret"] === true) rows.push({ name, secret: true });
    else rows.push({ name, secret: false, value: typeof o["value"] === "string" ? o["value"] : "" });
  }
  return rows;
}

/** Rows not shown as a friendly field. */
export function otherRows(rows: readonly AccountEnvRow[], driver: string): AccountEnvRow[] {
  const known = new Set(agentEnvFields(driver).map((f) => f.name.toUpperCase()));
  return rows.filter((r) => !known.has(r.name.toUpperCase()));
}
