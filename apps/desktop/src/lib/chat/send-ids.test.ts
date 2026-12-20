import { expect, it } from "vitest";
import { SendIds, addedSince } from "./send-ids";

it("keeps one id for the same content until it is acknowledged, per slot", () => {
  const ids = new SendIds();
  const first = ids.idFor("shop", "hello");
  expect(ids.idFor("shop", "hello")).toBe(first);
  expect(ids.idFor("blog", "hello")).not.toBe(first);
  expect(ids.idFor("shop", "hello!")).not.toBe(first);
  const second = ids.idFor("shop", "hello!");
  ids.acknowledged("shop");
  expect(ids.idFor("shop", "hello!")).not.toBe(second);
});

it("keeps an unacknowledged id across an app restart, and never the words", () => {
  localStorage.clear();
  const id = new SendIds(localStorage).idFor("shop", "deploy to production");
  expect(JSON.stringify({ ...localStorage })).not.toContain("deploy");
  const restarted = new SendIds(localStorage);
  expect(restarted.idFor("shop", "deploy to production")).toBe(id);
  restarted.acknowledged("shop");
  expect(new SendIds(localStorage).idFor("shop", "deploy to production")).not.toBe(id);
});

it.each([
  ["nothing added", "Ship it", "Ship it", ""],
  ["typed on", "Ship it", "Ship it\nand tell the team", "and tell the team"],
  ["typed before", "Ship it", "Now: Ship it", "Now: "],
  ["typed in the middle", "Ship it", "Ship all of it", "all of "],
  ["cleared", "Ship it", "", ""],
  ["rewritten", "Ship it", "Hold on", "Hold on"],
  ["repeated letters", "aa", "aaa", "a"],
])("keeps only what was added: %s", (_, sent, current, added) => {
  expect(addedSince(sent, current)).toBe(added);
});
