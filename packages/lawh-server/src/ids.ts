const CROCKFORD = "0123456789abcdefghjkmnpqrstvwxyz";

/** Lowercase ULID (time-ordered, 80 random bits). */
export function ulid(now: number): string {
  let time = "";
  let t = Math.max(0, Math.floor(now));
  for (let i = 0; i < 10; i += 1) {
    time = (CROCKFORD[t % 32] ?? "0") + time;
    t = Math.floor(t / 32);
  }
  const rnd = crypto.getRandomValues(new Uint8Array(16));
  let tail = "";
  for (let i = 0; i < 16; i += 1) tail += CROCKFORD[(rnd[i] ?? 0) % 32] ?? "0";
  return time + tail;
}

export const ID = /^[a-z0-9_-]{1,64}$/;

export function newId(prefix: string, now: number): string {
  return `${prefix}_${ulid(now)}`;
}
