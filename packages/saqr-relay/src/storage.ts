/**
 * Per-host Durable Object SQLite state.
 *
 * Every column is routing metadata, a timestamp, a count or a state name,
 * except `held_frames.body`: the original opaque frame bytes, stored only while
 * a frame is `held` and set to NULL as soon as it is delivered (host ack),
 * expires, or is refused. There is no plaintext column by construction.
 */

import type {
  ExpiredAuditItem,
  FrameType,
  HoldState,
  HoldStateItem,
  RelayErrorCode,
  RelayLimits,
} from "@tamma/saqr-protocol/protocol";
import type { SqlRow, SqlStorageLike, SqlValue } from "./runtime.js";

export const SCHEMA_STATEMENTS: readonly string[] = [
  `CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS held_frames (
     seq INTEGER PRIMARY KEY AUTOINCREMENT,
     device_id TEXT NOT NULL,
     dedupe_key TEXT NOT NULL,
     command_id TEXT,
     frame_type TEXT NOT NULL,
     byte_length INTEGER NOT NULL,
     arrived_at INTEGER NOT NULL,
     expires_at INTEGER NOT NULL,
     state TEXT NOT NULL CHECK (state IN ('held','delivered','expired','refused')),
     reason TEXT,
     sent_count INTEGER NOT NULL DEFAULT 0,
     delivered_at INTEGER,
     expired_at INTEGER,
     host_notified_at INTEGER,
     receipt_acked_at INTEGER,
     body BLOB,
     UNIQUE (device_id, dedupe_key)
   )`,
  `CREATE INDEX IF NOT EXISTS held_frames_state ON held_frames (state, expires_at)`,
  // Covering index: queue-cap checks aggregate held counts/bytes index-only.
  `CREATE INDEX IF NOT EXISTS held_frames_totals ON held_frames (state, device_id, byte_length)`,
  `CREATE TABLE IF NOT EXISTS allowlist (device_id TEXT PRIMARY KEY, jkt TEXT NOT NULL, added_at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS revoked (device_id TEXT PRIMARY KEY, revoked_at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS pairing_intents (
     handle TEXT PRIMARY KEY,
     expires_at INTEGER NOT NULL,
     attempts INTEGER NOT NULL DEFAULT 0,
     consumed_at INTEGER
   )`,
  `CREATE TABLE IF NOT EXISTS dpop_jti (
     jkt TEXT NOT NULL,
     jti TEXT NOT NULL,
     expires_at INTEGER NOT NULL,
     PRIMARY KEY (jkt, jti)
   )`,
];

export interface HeldRow {
  readonly seq: number;
  readonly deviceId: string;
  readonly dedupeKey: string;
  readonly commandId: string | null;
  readonly frameType: FrameType;
  readonly byteLength: number;
  readonly arrivedAt: number;
  readonly expiresAt: number;
  readonly state: HoldState;
  readonly reason: RelayErrorCode | null;
  readonly deliveredAt: number | null;
  readonly expiredAt: number | null;
  readonly deliveryAttempts: number;
}

export interface HeldFrameForDelivery {
  readonly seq: number;
  readonly deviceId: string;
  readonly dedupeKey: string;
  readonly arrivedAt: number;
  /** The original frame bytes, passed through unchanged (never read). */
  readonly opaqueFrame: ArrayBuffer;
}

const ROW_COLUMNS = `seq, device_id, dedupe_key, command_id, frame_type, byte_length, arrived_at, expires_at,
  state, reason, delivered_at, expired_at, sent_count`;

/**
 * Eviction priority for tombstones (lower = evicted first): refusals, then
 * delivered tombstones, then expiry/refusal receipts the phone or host has
 * not seen yet (those are the honest record and go last).
 */
const KEEP_SCORE = `(CASE
    WHEN state = 'refused' AND reason = 'QUEUE_FULL' THEN 0
    WHEN state = 'delivered' THEN 1
    WHEN state = 'expired' AND (receipt_acked_at IS NULL OR host_notified_at IS NULL) THEN 3
    WHEN state = 'refused' AND receipt_acked_at IS NULL THEN 3
    ELSE 2 END)`;

function num(value: SqlValue | undefined): number {
  return typeof value === "number" ? value : Number(value ?? 0);
}

function numOrNull(value: SqlValue | undefined): number | null {
  return value === null || value === undefined ? null : num(value);
}

function strOrNull(value: SqlValue | undefined): string | null {
  return typeof value === "string" ? value : null;
}

function toRow(r: SqlRow): HeldRow {
  return {
    seq: num(r["seq"]),
    deviceId: String(r["device_id"]),
    dedupeKey: String(r["dedupe_key"]),
    commandId: strOrNull(r["command_id"]),
    frameType: String(r["frame_type"]) as FrameType,
    byteLength: num(r["byte_length"]),
    arrivedAt: num(r["arrived_at"]),
    expiresAt: num(r["expires_at"]),
    state: String(r["state"]) as HoldState,
    reason: strOrNull(r["reason"]) as RelayErrorCode | null,
    deliveredAt: numOrNull(r["delivered_at"]),
    expiredAt: numOrNull(r["expired_at"]),
    deliveryAttempts: num(r["sent_count"]),
  };
}

export function toHoldStateItem(row: HeldRow): HoldStateItem {
  return {
    dedupeKey: row.dedupeKey,
    commandId: row.commandId,
    frameType: row.frameType,
    state: row.state,
    arrivedAt: row.arrivedAt,
    expiresAt: row.expiresAt,
    deliveredAt: row.deliveredAt,
    expiredAt: row.expiredAt,
    reason: row.reason,
    deliveryAttempts: row.deliveryAttempts,
  };
}

export class RelayStore {
  constructor(private readonly sql: SqlStorageLike) {}

  /** Read-only probe: has a host ever bound this object (i.e. was the schema created)? */
  schemaExists(): boolean {
    return (
      this.sql.exec(`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'meta'`).toArray().length > 0
    );
  }

  migrate(): void {
    for (const statement of SCHEMA_STATEMENTS) this.sql.exec(statement);
  }

  // -- meta -----------------------------------------------------------------

  getMeta(key: string): string | null {
    const rows = this.sql.exec<{ v: string }>(`SELECT v FROM meta WHERE k = ?`, key).toArray();
    return rows[0]?.v ?? null;
  }

  setMeta(key: string, value: string): void {
    this.sql.exec(`INSERT INTO meta (k, v) VALUES (?, ?) ON CONFLICT (k) DO UPDATE SET v = excluded.v`, key, value);
  }

  deleteMeta(key: string): void {
    this.sql.exec(`DELETE FROM meta WHERE k = ?`, key);
  }

  // -- counters -------------------------------------------------------------
  // One JSON row: a handler flushes all of its counter deltas with a single
  // row write (DO SQLite bills rows written; per-counter upserts would cost
  // ~6 writes per frame).

  loadCounters(): Record<string, number> {
    const raw = this.getMeta("counters");
    if (!raw) return {};
    try {
      const parsed: unknown = JSON.parse(raw);
      const out: Record<string, number> = {};
      if (typeof parsed === "object" && parsed !== null) {
        for (const [key, value] of Object.entries(parsed)) if (typeof value === "number") out[key] = value;
      }
      return out;
    } catch {
      return {};
    }
  }

  saveCounters(counters: Readonly<Record<string, number>>): void {
    this.setMeta("counters", JSON.stringify(counters));
  }

  // -- DPoP jti replay cache ------------------------------------------------

  /** Returns false if this (jkt, jti) was already seen inside its window. */
  recordJti(jkt: string, jti: string, expiresAt: number, maxEntries: number): boolean {
    const seen = this.sql.exec(`SELECT 1 AS x FROM dpop_jti WHERE jkt = ? AND jti = ?`, jkt, jti).toArray();
    if (seen.length > 0) return false;
    this.sql.exec(`INSERT INTO dpop_jti (jkt, jti, expires_at) VALUES (?, ?, ?)`, jkt, jti, expiresAt);
    this.sql.exec(
      `DELETE FROM dpop_jti WHERE rowid IN (
         SELECT rowid FROM dpop_jti ORDER BY expires_at DESC LIMIT -1 OFFSET ?)`,
      maxEntries,
    );
    return true;
  }

  pruneJti(now: number): void {
    this.sql.exec(`DELETE FROM dpop_jti WHERE expires_at <= ?`, now);
  }

  jtiCount(): number {
    return num(this.sql.exec<{ c: number }>(`SELECT COUNT(*) AS c FROM dpop_jti`).one().c);
  }

  // -- allowlist mirror -----------------------------------------------------

  getDevice(deviceId: string): { deviceId: string; jkt: string } | null {
    const row = this.sql
      .exec<{ device_id: string; jkt: string }>(`SELECT device_id, jkt FROM allowlist WHERE device_id = ?`, deviceId)
      .toArray()[0];
    return row ? { deviceId: row.device_id, jkt: row.jkt } : null;
  }

  listDeviceIds(): string[] {
    return this.sql.exec<{ device_id: string }>(`SELECT device_id FROM allowlist`).toArray().map((r) => r.device_id);
  }

  upsertDevice(deviceId: string, jkt: string, now: number): void {
    this.sql.exec(
      `INSERT INTO allowlist (device_id, jkt, added_at) VALUES (?, ?, ?)
       ON CONFLICT (device_id) DO UPDATE SET jkt = excluded.jkt`,
      deviceId,
      jkt,
      now,
    );
    this.sql.exec(`DELETE FROM revoked WHERE device_id = ?`, deviceId);
  }

  removeDevice(deviceId: string, now: number, maxRevoked: number): void {
    this.sql.exec(`DELETE FROM allowlist WHERE device_id = ?`, deviceId);
    this.sql.exec(
      `INSERT INTO revoked (device_id, revoked_at) VALUES (?, ?)
       ON CONFLICT (device_id) DO UPDATE SET revoked_at = excluded.revoked_at`,
      deviceId,
      now,
    );
    this.sql.exec(
      `DELETE FROM revoked WHERE device_id IN (
         SELECT device_id FROM revoked ORDER BY revoked_at DESC LIMIT -1 OFFSET ?)`,
      maxRevoked,
    );
  }

  isRevoked(deviceId: string): boolean {
    return this.sql.exec(`SELECT 1 AS x FROM revoked WHERE device_id = ?`, deviceId).toArray().length > 0;
  }

  // -- pairing intents ------------------------------------------------------

  openPairingIntent(handle: string, expiresAt: number): void {
    this.sql.exec(
      `INSERT INTO pairing_intents (handle, expires_at, attempts, consumed_at) VALUES (?, ?, 0, NULL)
       ON CONFLICT (handle) DO NOTHING`,
      handle,
      expiresAt,
    );
  }

  getPairingIntent(handle: string): { expiresAt: number; attempts: number; consumedAt: number | null } | null {
    const row = this.sql
      .exec(`SELECT expires_at, attempts, consumed_at FROM pairing_intents WHERE handle = ?`, handle)
      .toArray()[0];
    return row
      ? { expiresAt: num(row["expires_at"]), attempts: num(row["attempts"]), consumedAt: numOrNull(row["consumed_at"]) }
      : null;
  }

  countOpenPairingIntents(now: number): number {
    return num(
      this.sql
        .exec<{ c: number }>(
          `SELECT COUNT(*) AS c FROM pairing_intents WHERE consumed_at IS NULL AND expires_at > ?`,
          now,
        )
        .one().c,
    );
  }

  bumpPairingAttempts(handle: string): void {
    this.sql.exec(`UPDATE pairing_intents SET attempts = attempts + 1 WHERE handle = ?`, handle);
  }

  consumePairingIntent(handle: string, now: number): void {
    this.sql.exec(`UPDATE pairing_intents SET consumed_at = ? WHERE handle = ?`, now, handle);
  }

  prunePairingIntents(now: number, retentionMs: number): void {
    this.sql.exec(`DELETE FROM pairing_intents WHERE expires_at + ? <= ?`, retentionMs, now);
  }

  // -- held frames ----------------------------------------------------------

  findByKey(deviceId: string, dedupeKey: string): HeldRow | null {
    const row = this.sql
      .exec(`SELECT ${ROW_COLUMNS} FROM held_frames WHERE device_id = ? AND dedupe_key = ?`, deviceId, dedupeKey)
      .toArray()[0];
    return row ? toRow(row) : null;
  }

  deleteRow(seq: number): void {
    this.sql.exec(`DELETE FROM held_frames WHERE seq = ?`, seq);
  }

  heldTotals(deviceId?: string): { frames: number; bytes: number } {
    const totals = this.heldTotalsFor(deviceId ?? "");
    return deviceId === undefined ? totals.host : totals.device;
  }

  /** Host-wide and per-device held totals (index-only range scans). */
  heldTotalsFor(deviceId: string): { host: { frames: number; bytes: number }; device: { frames: number; bytes: number } } {
    const host = this.sql
      .exec(
        `SELECT COUNT(*) AS c, COALESCE(SUM(byte_length), 0) AS b FROM held_frames INDEXED BY held_frames_totals
         WHERE state = 'held'`,
      )
      .one();
    const device = this.sql
      .exec(
        `SELECT COUNT(*) AS c, COALESCE(SUM(byte_length), 0) AS b FROM held_frames INDEXED BY held_frames_totals
         WHERE state = 'held' AND device_id = ?`,
        deviceId,
      )
      .one();
    return {
      host: { frames: num(host["c"]), bytes: num(host["b"]) },
      device: { frames: num(device["c"]), bytes: num(device["b"]) },
    };
  }

  insertHeld(input: {
    deviceId: string;
    dedupeKey: string;
    commandId: string | null;
    frameType: FrameType;
    arrivedAt: number;
    expiresAt: number;
    frame: ArrayBuffer;
  }): HeldRow {
    this.sql.exec(
      `INSERT INTO held_frames (device_id, dedupe_key, command_id, frame_type, byte_length, arrived_at, expires_at, state, body)
       VALUES (?, ?, ?, ?, ?, ?, ?, 'held', ?)`,
      input.deviceId,
      input.dedupeKey,
      input.commandId,
      input.frameType,
      input.frame.byteLength,
      input.arrivedAt,
      input.expiresAt,
      input.frame,
    );
    return this.findByKey(input.deviceId, input.dedupeKey) as HeldRow;
  }

  /** A refusal tombstone (no body) so the phone can query an honest `refused`. */
  insertRefused(input: {
    deviceId: string;
    dedupeKey: string;
    commandId: string | null;
    frameType: FrameType;
    byteLength: number;
    arrivedAt: number;
    reason: RelayErrorCode;
  }): HeldRow {
    this.sql.exec(
      `INSERT INTO held_frames (device_id, dedupe_key, command_id, frame_type, byte_length, arrived_at, expires_at, state, reason, body)
       VALUES (?, ?, ?, ?, ?, ?, ?, 'refused', ?, NULL)`,
      input.deviceId,
      input.dedupeKey,
      input.commandId,
      input.frameType,
      input.byteLength,
      input.arrivedAt,
      input.arrivedAt,
      input.reason,
    );
    return this.findByKey(input.deviceId, input.dedupeKey) as HeldRow;
  }

  /** A page of held frames in arrival order (global seq preserves per-device FIFO). */
  listHeldForDelivery(afterSeq: number, limit: number): HeldFrameForDelivery[] {
    return this.sql
      .exec(
        `SELECT seq, device_id, dedupe_key, arrived_at, body FROM held_frames
         WHERE state = 'held' AND body IS NOT NULL AND seq > ? ORDER BY seq ASC LIMIT ?`,
        afterSeq,
        limit,
      )
      .toArray()
      .map((r) => ({
        seq: num(r["seq"]),
        deviceId: String(r["device_id"]),
        dedupeKey: String(r["dedupe_key"]),
        arrivedAt: num(r["arrived_at"]),
        opaqueFrame: r["body"] as ArrayBuffer,
      }));
  }

  oldestHeldArrival(): number | null {
    return numOrNull(this.sql.exec(`SELECT MIN(arrived_at) AS m FROM held_frames WHERE state = 'held'`).one()["m"]);
  }

  markSent(seq: number): void {
    this.sql.exec(`UPDATE held_frames SET sent_count = sent_count + 1 WHERE seq = ?`, seq);
  }

  /** Host ack: held → delivered, ciphertext purged. Returns the row if it changed. */
  markDelivered(deviceId: string, dedupeKey: string, now: number): HeldRow | null {
    const row = this.findByKey(deviceId, dedupeKey);
    if (!row || row.state !== "held") return null;
    this.sql.exec(
      `UPDATE held_frames SET state = 'delivered', delivered_at = ?, body = NULL WHERE seq = ?`,
      now,
      row.seq,
    );
    return { ...row, state: "delivered", deliveredAt: now };
  }

  /** TTL sweep: held → expired, ciphertext purged. Returns newly expired rows. */
  expireDue(now: number): HeldRow[] {
    const due = this.sql
      .exec(`SELECT ${ROW_COLUMNS} FROM held_frames WHERE state = 'held' AND expires_at <= ? ORDER BY seq`, now)
      .toArray()
      .map(toRow);
    if (due.length > 0) {
      // Sent-but-never-acked frames expire as DELIVERY_UNCONFIRMED: the host may have them.
      this.sql.exec(
        `UPDATE held_frames SET state = 'expired', expired_at = ?, body = NULL,
           reason = CASE WHEN sent_count > 0 THEN 'DELIVERY_UNCONFIRMED' ELSE NULL END
         WHERE state = 'held' AND expires_at <= ?`,
        now,
        now,
      );
    }
    return due.map((row) => ({
      ...row,
      state: "expired" as const,
      expiredAt: now,
      reason: row.deliveryAttempts > 0 ? ("DELIVERY_UNCONFIRMED" as const) : null,
    }));
  }

  /** Held frames of a revoked device become honest `refused` rows. */
  refuseDevice(deviceId: string, reason: RelayErrorCode): number {
    return this.sql
      .exec(
        `UPDATE held_frames SET state = 'refused', reason = ?, body = NULL
         WHERE state = 'held' AND device_id = ? RETURNING seq`,
        reason,
        deviceId,
      )
      .toArray().length;
  }

  listExpiredForHostAudit(limit: number): ExpiredAuditItem[] {
    return this.sql
      .exec(
        `SELECT device_id, dedupe_key, command_id, frame_type, arrived_at, expired_at FROM held_frames
         WHERE state = 'expired' AND host_notified_at IS NULL ORDER BY seq LIMIT ?`,
        limit,
      )
      .toArray()
      .map((r) => ({
        deviceId: String(r["device_id"]),
        dedupeKey: String(r["dedupe_key"]),
        commandId: strOrNull(r["command_id"]),
        frameType: String(r["frame_type"]) as FrameType,
        arrivedAt: num(r["arrived_at"]),
        expiredAt: num(r["expired_at"]),
      }));
  }

  markHostNotified(items: readonly ExpiredAuditItem[], now: number): void {
    for (const item of items) {
      this.sql.exec(
        `UPDATE held_frames SET host_notified_at = ? WHERE device_id = ? AND dedupe_key = ?`,
        now,
        item.deviceId,
        item.dedupeKey,
      );
    }
  }

  queryStates(
    deviceId: string,
    options: { dedupeKeys?: readonly string[]; cursor?: number; limit: number },
  ): { items: HeldRow[]; unknown: string[]; nextCursor: number | null } {
    if (options.dedupeKeys && options.dedupeKeys.length > 0) {
      const items: HeldRow[] = [];
      const unknown: string[] = [];
      // Key mode answers every requested key (the caller already bounded the list).
      for (const key of options.dedupeKeys) {
        const row = this.findByKey(deviceId, key);
        if (row) items.push(row);
        else unknown.push(key);
      }
      return { items, unknown, nextCursor: null };
    }
    const rows = this.sql
      .exec(
        `SELECT ${ROW_COLUMNS} FROM held_frames WHERE device_id = ? AND seq > ? ORDER BY seq LIMIT ?`,
        deviceId,
        options.cursor ?? 0,
        options.limit + 1,
      )
      .toArray()
      .map(toRow);
    const page = rows.slice(0, options.limit);
    const last = page[page.length - 1];
    return { items: page, unknown: [], nextCursor: rows.length > options.limit && last ? last.seq : null };
  }

  listUnackedReceipts(deviceId: string, limit: number): HeldRow[] {
    return this.sql
      .exec(
        `SELECT ${ROW_COLUMNS} FROM held_frames
         WHERE device_id = ? AND state IN ('expired', 'refused') AND receipt_acked_at IS NULL
         ORDER BY seq LIMIT ?`,
        deviceId,
        limit,
      )
      .toArray()
      .map(toRow);
  }

  ackReceipts(deviceId: string, dedupeKeys: readonly string[], now: number): number {
    let acked = 0;
    for (const key of dedupeKeys) {
      acked += this.sql.exec(
        `UPDATE held_frames SET receipt_acked_at = ?
         WHERE device_id = ? AND dedupe_key = ? AND state != 'held' AND receipt_acked_at IS NULL RETURNING seq`,
        now,
        deviceId,
        key,
      ).toArray().length;
    }
    return acked;
  }

  /**
   * Bound storage: drop delivered tombstones after the retry window, receipts
   * after ack + retention (or a hard bound), and cap total tombstones.
   */
  prune(now: number, limits: RelayLimits): number {
    let removed = 0;
    removed += this.sql.exec(
      `DELETE FROM held_frames WHERE state = 'delivered' AND arrived_at + ? <= ? RETURNING seq`,
      limits.deliveredRetentionMs,
      now,
    ).toArray().length;
    removed += this.sql.exec(
      `DELETE FROM held_frames WHERE state IN ('expired', 'refused') AND (
         (receipt_acked_at IS NOT NULL AND receipt_acked_at + ? <= ?
            AND (state = 'refused' OR host_notified_at IS NOT NULL))
         OR arrived_at + ? <= ?) RETURNING seq`,
      limits.receiptRetentionAfterAckMs,
      now,
      limits.receiptHardRetentionMs,
      now,
    ).toArray().length;
    // Per-device cap first: an abusive device only churns its own tombstones.
    removed += this.sql.exec(
      `DELETE FROM held_frames WHERE seq IN (
         SELECT seq FROM (
           SELECT seq, ROW_NUMBER() OVER (PARTITION BY device_id ORDER BY ${KEEP_SCORE} DESC, seq DESC) AS rn
           FROM held_frames WHERE state != 'held')
         WHERE rn > ?) RETURNING seq`,
      limits.maxTombstonesPerDevice,
    ).toArray().length;
    // Host-wide backstop, lowest-priority and oldest first.
    removed += this.sql.exec(
      `DELETE FROM held_frames WHERE seq IN (
         SELECT seq FROM held_frames WHERE state != 'held'
         ORDER BY ${KEEP_SCORE} DESC, seq DESC LIMIT -1 OFFSET ?) RETURNING seq`,
      limits.maxTombstonesPerHost,
    ).toArray().length;
    return removed;
  }

  tombstoneCount(): number {
    return num(this.sql.exec(`SELECT COUNT(*) AS c FROM held_frames WHERE state != 'held'`).one()["c"]);
  }

  rowCount(): number {
    return num(this.sql.exec(`SELECT COUNT(*) AS c FROM held_frames`).one()["c"]);
  }

  nextHeldExpiry(): number | null {
    const row = this.sql.exec(`SELECT MIN(expires_at) AS m FROM held_frames WHERE state = 'held'`).one();
    return numOrNull(row["m"]);
  }
}
