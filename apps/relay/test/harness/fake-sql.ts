/**
 * `ctx.storage.sql` for the hermetic test runtime, backed by Node's built-in
 * SQLite (`node:sqlite`). Mirrors the Cloudflare semantics the relay relies
 * on: eager execution, `toArray()` / `one()` (throws unless exactly one row),
 * BLOBs as `ArrayBuffer`, and only `ArrayBuffer | string | number | null`
 * bindings.
 */
import { DatabaseSync } from "node:sqlite";

import type { SqlCursorLike, SqlRow, SqlStorageLike, SqlValue } from "@tamma/saqr-relay/runtime";

function toBinding(value: unknown): string | number | null | Uint8Array {
  if (value === null || typeof value === "string" || typeof value === "number") return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0));
  throw new TypeError(`unsupported SQL binding type: ${typeof value}`);
}

function fromColumn(value: unknown): SqlValue {
  if (value === null || typeof value === "string" || typeof value === "number") return value;
  if (typeof value === "bigint") return Number(value);
  if (value instanceof Uint8Array) return value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength) as ArrayBuffer;
  throw new TypeError("unsupported SQL column type");
}

export class FakeSqlStorage implements SqlStorageLike {
  readonly db = new DatabaseSync(":memory:");
  statements = 0;

  exec<T extends SqlRow>(query: string, ...bindings: unknown[]): SqlCursorLike<T> {
    this.statements += 1;
    const statement = this.db.prepare(query);
    const rows = statement.all(...bindings.map(toBinding)) as Record<string, unknown>[];
    const changes = /^\s*select\b/i.test(query)
      ? 0
      : Number((this.db.prepare("SELECT changes() AS c").get() as { c: number | bigint }).c);
    const mapped = rows.map((row) => {
      const out: SqlRow = {};
      for (const [key, value] of Object.entries(row)) out[key] = fromColumn(value);
      return out as T;
    });
    return {
      toArray: () => mapped,
      one: () => {
        if (mapped.length !== 1) throw new Error(`Expected exactly one result from SQL query, got ${mapped.length}`);
        return mapped[0] as T;
      },
      rowsWritten: changes,
    };
  }

  get databaseSize(): number {
    const pages = this.db.prepare("PRAGMA page_count").get() as { page_count: number };
    const size = this.db.prepare("PRAGMA page_size").get() as { page_size: number };
    return Number(pages.page_count) * Number(size.page_size);
  }

  transactionSync<T>(closure: () => T): T {
    this.db.exec("SAVEPOINT relay_tx");
    try {
      const result = closure();
      this.db.exec("RELEASE relay_tx");
      return result;
    } catch (error) {
      this.db.exec("ROLLBACK TO relay_tx");
      this.db.exec("RELEASE relay_tx");
      throw error;
    }
  }

  /** Every table, every row — for state-dump assertions. */
  dump(options: { includeBodies: boolean }): Record<string, Record<string, unknown>[]> {
    const tables = this.db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
      .all() as { name: string }[];
    const out: Record<string, Record<string, unknown>[]> = {};
    for (const { name } of tables) {
      const rows = this.db.prepare(`SELECT * FROM "${name}"`).all() as Record<string, unknown>[];
      out[name] = rows.map((row) => {
        const copy: Record<string, unknown> = {};
        for (const [key, value] of Object.entries(row)) {
          if (value instanceof Uint8Array) copy[key] = options.includeBodies ? Buffer.from(value).toString("latin1") : `<${value.byteLength} bytes>`;
          else copy[key] = value;
        }
        return copy;
      });
    }
    return out;
  }
}
