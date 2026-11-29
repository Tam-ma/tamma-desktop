import { resolve } from "node:path";
import { defineConfig } from "vitest/config";

// Consume the relay protocol and the document contracts from source (same
// approach as apps/desktop) so tests never depend on a prior package build.
const contracts = resolve(import.meta.dirname, "../../packages/document-contracts/src/index.ts");
const relaySrc = resolve(import.meta.dirname, "../relay/src");

export default defineConfig({
  resolve: {
    alias: [
      { find: "@tamma/document-contracts", replacement: contracts },
      { find: /^@tamma\/relay\/(.+)$/, replacement: `${relaySrc}/$1.ts` },
    ],
  },
  test: {
    include: ["test/**/*.test.ts"],
    environment: "node",
    restoreMocks: true,
  },
});
