import { render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import type { PeerMessageItem, StoredEvent } from "../../ipc/types";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { daemon } from "../../stores/daemon.svelte";
import PeerMessageRow from "../canvas/PeerMessageRow.svelte";

let seq = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `pe-${seq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-12-01T10:00:00Z",
    correlation_id: `pc-${seq}`,
    payload,
    tags: [],
  };
}

describe("peer channel projection and desktop rendering", () => {
  afterEach(() => {
    daemon.state.projects = [];
    seq = 0;
  });

  it("projects inbound peer events and renders 'From <project> on <computer>'", () => {
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(
      state,
      [
        ev("PROJECT.REGISTRATION.RECORDED", { projectId: "proj-api", name: "API Service" }),
        ev("PROJECT.REGISTRATION.RECORDED", { projectId: "proj-web", name: "Web App" }),
        ev("ORC.PEER.RECEIVED", {
          messageId: "pm-1",
          fromProjectId: "proj-api",
          fromComputer: "Mac Studio",
          toProjectId: "proj-web",
          toComputer: "MacBook Pro",
          remote: true,
          metadataKeys: ["topic"],
          status: "acked",
        }),
      ],
      false,
      effects,
    );

    const thread = state.threads["proj-web"] ?? [];
    expect(thread).toHaveLength(1);
    const item = thread[0] as PeerMessageItem;
    expect(item.kind).toBe("peer_message");
    expect(item.direction).toBe("inbound");
    expect(item.fromComputer).toBe("Mac Studio");
    expect(effects).toContainEqual({ type: "peer.hydrate", projectId: "proj-web" });

    daemon.state.projects = state.projects;
    render(PeerMessageRow, { props: { item: { ...item, text: "API v2 schema is ready." } } });
    expect(screen.getByTestId("peer-message-origin").textContent).toContain("From API Service on Mac Studio");
    expect(screen.getByTestId("peer-message-text").textContent).toContain("API v2 schema is ready.");
  });

  it("shows 'Waiting for <computer> to come online' for queued offline peers and updates when delivered", () => {
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(
      state,
      [
        ev("PROJECT.REGISTRATION.RECORDED", { projectId: "proj-api", name: "API Service" }),
        ev("PROJECT.REGISTRATION.RECORDED", { projectId: "proj-web", name: "Web App" }),
        ev("ORC.PEER.QUEUED", {
          messageId: "pm-off-1",
          fromProjectId: "proj-api",
          fromComputer: "MacBook Pro",
          toProjectId: "proj-web",
          toComputer: "Mac Studio",
          remote: true,
          metadataKeys: [],
          status: "queued_offline",
        }),
      ],
      false,
      effects,
    );

    const queued = state.threads["proj-api"]?.[0] as PeerMessageItem;
    expect(queued.status).toBe("queued_offline");

    daemon.state.projects = state.projects;
    const { unmount } = render(PeerMessageRow, { props: { item: queued } });
    expect(screen.getByTestId("peer-message-waiting").textContent).toContain(
      "Waiting for Mac Studio to come online",
    );
    unmount();

    // Once delivered on retry, ORC.PEER.SENT updates the same item in place.
    applyStoredEvents(
      state,
      [
        ev("ORC.PEER.SENT", {
          messageId: "pm-off-1",
          fromProjectId: "proj-api",
          fromComputer: "MacBook Pro",
          toProjectId: "proj-web",
          toComputer: "Mac Studio",
          remote: true,
          ackedAt: "2026-12-01T10:01:00Z",
          status: "acked",
        }),
      ],
      false,
      [],
    );
    expect(state.threads["proj-api"]).toHaveLength(1);
    const delivered = state.threads["proj-api"]?.[0] as PeerMessageItem;
    expect(delivered.status).toBe("acked");
    render(PeerMessageRow, { props: { item: delivered } });
    expect(screen.getByTestId("peer-message-status").textContent).toContain("Delivered");
  });
});
