#!/usr/bin/env node
/**
 * `tamma-claude-sdk-bridge` entrypoint. Speaks the NDJSON protocol in
 * `protocol.ts` on stdio; stdout carries protocol frames only, diagnostics go
 * to stderr. Launched by the Rust Claude driver inside the instance's isolated
 * environment (private `CLAUDE_CONFIG_DIR`, no ambient provider tokens).
 */
import { createInterface } from "node:readline";
import { runBridge } from "./bridge.js";
import { encodeOutbound } from "./protocol.js";
import { loadInstalledSdk } from "./sdk.js";

const input = createInterface({ input: process.stdin, crlfDelay: Infinity });

const code = await runBridge(
  {
    lines: input,
    write: (frame) => {
      process.stdout.write(encodeOutbound(frame));
    },
  },
  { loadSdk: loadInstalledSdk },
);

input.close();
process.exitCode = code;
