import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  ALWAYS_ASK_WARNING_ACK,
  RESOLVE_AMBIGUITY_ACTION_ID,
} from "../../policy/action-overrides";
import { daemon } from "../../stores/daemon.svelte";
import RequirementsQuestionsSetting from "./RequirementsQuestionsSetting.svelte";

describe("RequirementsQuestionsSetting", () => {
  beforeEach(() => {
    daemon.actionOverrides = {};
  });

  afterEach(() => {
    vi.restoreAllMocks();
    daemon.actionOverrides = {};
  });

  it("offers only Always ask (101) and Full Auto (100) — never under 100", () => {
    render(RequirementsQuestionsSetting);
    const select = screen.getByTestId("requirements-questions-level") as HTMLSelectElement;
    const values = Array.from(select.options).map((o) => Number(o.value));
    expect(values).toEqual([101, 100]);
    expect(values.every((v) => v >= 100)).toBe(true);
    expect(select.value).toBe("101");
  });

  it("requires always-ask warning confirmation before saving 100, and clears on Always ask", async () => {
    const spy = vi.spyOn(daemon, "setActionOverride").mockResolvedValue(undefined);
    render(RequirementsQuestionsSetting);
    const select = screen.getByTestId("requirements-questions-level") as HTMLSelectElement;

    await fireEvent.change(select, { target: { value: "100" } });
    expect(spy).not.toHaveBeenCalled();
    expect(screen.getByTestId("requirements-questions-confirm")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("requirements-questions-allow"));
    await waitFor(() => {
      expect(spy).toHaveBeenCalledWith(RESOLVE_AMBIGUITY_ACTION_ID, 100, ALWAYS_ASK_WARNING_ACK);
    });

    // Once set to 100, switching back to Always ask clears immediately without confirmation.
    daemon.actionOverrides = {
      [RESOLVE_AMBIGUITY_ACTION_ID]: { level: 100, shippedLevel: 101, minLevel: 100 },
    };
    await waitFor(() => expect(select.value).toBe("100"));
    await fireEvent.change(select, { target: { value: "101" } });
    await waitFor(() => {
      expect(spy).toHaveBeenCalledWith(RESOLVE_AMBIGUITY_ACTION_ID, null, undefined);
    });
  });

  it("treats a stored level below 100 as 100", () => {
    daemon.actionOverrides = {
      [RESOLVE_AMBIGUITY_ACTION_ID]: { level: 50, shippedLevel: 101, minLevel: 100 },
    };
    render(RequirementsQuestionsSetting);
    const select = screen.getByTestId("requirements-questions-level") as HTMLSelectElement;
    expect(select.value).toBe("100");
  });
});
