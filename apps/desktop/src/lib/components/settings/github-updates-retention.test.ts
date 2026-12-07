import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainStatus } from "../../brain/tamma-ai";
import { daemon } from "../../stores/daemon.svelte";
import GithubAppPanel from "./GithubAppPanel.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); tammaAi.status = null; });

it("retains the bound repository after keeping updates in the disconnect confirmation", async () => {
  tammaAi.status = normalizeBrainStatus({ tamma_ai_enabled: true, workflow_consent: true, device_registered: true,
    signed_in: true, seat_tier: "pro", tamma_ai_entitled: true, seat_refreshable: true });
  let bound = true;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "brain_github_disconnect") bound = false;
    return { connected: bound, installation_id: 7, updates: bound ? "live" : "off", repos: bound ? [
      { project_id: "project", repo: "team/docs", repo_id: 2, bound },
    ] : [] };
  });
  const panel = render(GithubAppPanel);
  await fireEvent.click(await screen.findByTestId("github-app-disconnect"));
  await fireEvent.click(screen.getByRole("button", { name: "Keep updates" }));
  expect(screen.queryByTestId("github-app-disconnect-yes")).toBeNull();
  panel.unmount();
  render(GithubAppPanel);
  expect(await screen.findByTestId("github-app-repo")).toHaveTextContent("team/docs");
  expect(screen.getByTestId("github-app-updates")).toHaveAttribute("data-updates", "live");
});
