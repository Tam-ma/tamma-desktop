import { expect, it } from "vitest";
import { ContentBridge, type BridgeRequest } from "../src/bridge.js";
import { onKey, openAt, pan, renderMode, zoomBy, type MediaItem, type MediaKind } from "../src/lightbox.js";

const requests = {
  ready: { type: "ready" },
  scroll: { type: "scroll", anchor: "chapter" },
  outline: { type: "outline", entries: [{ id: "chapter", title: "Chapter", level: 2 }] },
  media: { type: "media", kind: "image", index: 1 },
  link: { type: "link", href: "https://example.org/next" },
} satisfies { [K in BridgeRequest["type"]]: Extract<BridgeRequest, { type: K }> };

it.each(Object.values(requests))("delivers $type to the shell at the current generation", (request) => {
  const frameWindow = {};
  const received: BridgeRequest[] = [];
  const bridge = new ContentBridge({
    frameWindow, now: () => 10, lastActivation: () => 5,
    onRequest: value => received.push(value), post: () => {},
  });
  const generation = bridge.rebind();
  bridge.handle({ source: frameWindow, origin: "null", data: { v: 1, generation, request } });
  expect(received).toEqual([request]);
});

const modes = { image: "img", svg: "img", video: "video" } satisfies Record<MediaKind, string>;
it.each(Object.entries(modes) as [MediaKind, string][])("selects the %s rendering element", (kind, expected) => {
  expect(renderMode({ kind, src: "sample", alt: "preview" })).toBe(expected);
});

it("resets pan on navigation and respects every zoom key", () => {
  const items: MediaItem[] = [{ kind: "image", src: "1.png", alt: "" }, { kind: "image", src: "2.png", alt: "" }];
  const start = openAt(items, 10, "gallery");
  expect(start.index).toBe(1);
  const zoomed = pan(zoomBy(start, 2), 1, 1, "rtl");
  expect(zoomed).toMatchObject({ zoom: 3, panX: -1, panY: 1 });
  for (const key of ["+", "="]) expect(onKey(zoomed, key, 2, "ltr").state.zoom).toBe(3.5);
  expect(onKey(zoomed, "-", 2, "ltr").state).toMatchObject({ zoom: 2.5, panX: -0.75, panY: 0.75 });
  expect(onKey(zoomed, "0", 2, "ltr").state).toEqual(start);
  expect(onKey(zoomed, "ArrowRight", 2, "ltr").state).toEqual({ ...start, index: 0 });
  expect(onKey(zoomed, "Enter", 2, "ltr").state).toEqual(zoomed);
});
