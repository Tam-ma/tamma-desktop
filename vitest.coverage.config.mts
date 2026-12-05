import { readdirSync } from "node:fs";
import { join } from "node:path";
import { defineConfig } from "vitest/config";

const packages = readdirSync(join(import.meta.dirname, "packages"), { withFileTypes: true })
  .filter(entry => entry.isDirectory())
  .map(entry => `packages/${entry.name}`);
const projects = ["apps/desktop", "apps/relay", ...packages];

export default defineConfig({
  root: import.meta.dirname,
  test: {
    projects: ["apps/desktop/vite.config.ts", "apps/relay/vitest.config.ts", "packages/*/vitest.config.ts"],
    coverage: {
      provider: "v8",
      processingConcurrency: 2,
      include: projects.flatMap(project => ["src", "scripts"].map(dir =>
        join(import.meta.dirname, project, dir, "**/*.{ts,svelte}")
      )),
      exclude: ["**/node_modules/**", "**/target/**", "**/dist/**", "**/*.test.ts", "**/*.d.ts", "**/__tests__/**", "**/src/test/**"],
      reportOnFailure: true,
      reporter: ["lcovonly", "json-summary"],
      reportsDirectory: "target/coverage/typescript",
    },
  },
});
