import { resolve } from "node:path";
import { defineConfig } from "vitest/config";

// Consume the document contracts from source (same approach as apps/desktop) so
// tests never depend on a prior package build. `@tamma/saqr-protocol` resolves
// through its workspace package `exports`, which already point at source.
const contracts = resolve(import.meta.dirname, "../../packages/document-contracts/src/index.ts");

export default defineConfig({
  resolve: {
    alias: [
      { find: "@tamma/document-contracts", replacement: contracts },
    ],
  },
  test: {
    include: ["test/**/*.test.ts"],
    environment: "node",
    restoreMocks: true,
  },
});
