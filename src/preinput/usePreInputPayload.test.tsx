// @vitest-environment happy-dom

import { act, cleanup, render, waitFor } from "@testing-library/preact";
import { afterEach, expect, it, vi } from "vitest";
import type { PreInputPayload } from "../domain";
import { usePreInputPayload } from "./usePreInputPayload";

const { handlers, getPayload, unlisten } = vi.hoisted(() => ({
  handlers: new Map<string, (event: { payload: PreInputPayload }) => void>(),
  getPayload: vi.fn<() => Promise<PreInputPayload | null>>(),
  unlisten: vi.fn(),
}));

vi.mock("../ipc/client", () => ({ preinputApi: { getPayload } }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, callback: (event: { payload: PreInputPayload }) => void) => {
    handlers.set(name, callback);
    return unlisten;
  },
}));

function View() {
  const { visible, payload } = usePreInputPayload();
  return <span>{visible ? payload.text : "hidden"}</span>;
}

function event(name: string, sessionId: number, seq: number, text = "") {
  act(() => handlers.get(name)!({ payload: { sessionId, seq, text, state: "recording" } }));
}

afterEach(() => {
  cleanup();
  handlers.clear();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

it("subscribes before reading once and never starts per-show polling", async () => {
  let subscribed = 0;
  getPayload.mockImplementationOnce(async () => {
    subscribed = handlers.size;
    return { sessionId: 1, seq: 7, text: "restored", state: "recording" };
  });
  const { container, unmount } = render(<View />);
  await waitFor(() => expect(container.textContent).toBe("restored"));
  expect(subscribed).toBe(3);
  const interval = vi.spyOn(window, "setInterval");
  event("preinput_hide", 1, 8);
  event("preinput_show", 2, 1, "new");
  event("preinput_update", 2, 2, "newer");
  event("preinput_update", 2, 1, "duplicate");
  event("preinput_hide", 1, 9);
  expect(container.textContent).toBe("newer");
  expect(getPayload).toHaveBeenCalledTimes(1);
  expect(interval).not.toHaveBeenCalled();
  unmount();
  await Promise.resolve();
  expect(unlisten).toHaveBeenCalledTimes(3);
});

it("disposes late subscriptions without reading or updating an unmounted view", async () => {
  const { unmount } = render(<View />);
  unmount();
  event("preinput_show", 1, 1, "late");
  await waitFor(() => expect(unlisten).toHaveBeenCalledTimes(3));
  expect(getPayload).not.toHaveBeenCalled();
  expect(document.body.classList.contains("preinput-body")).toBe(false);
});

it("a delayed empty snapshot cannot hide a live session", async () => {
  let resolve!: (payload: null) => void;
  getPayload.mockReturnValueOnce(new Promise((done) => { resolve = done; }));
  const { container } = render(<View />);
  await act(async () => {});
  expect(getPayload).toHaveBeenCalledTimes(1);
  event("preinput_show", 1, 1, "live");
  await act(async () => resolve(null));
  expect(container.textContent).toBe("live");
});

it("a closed session stays hidden even when its snapshot and later updates arrive", async () => {
  let resolve!: (payload: PreInputPayload) => void;
  getPayload.mockReturnValueOnce(new Promise((done) => { resolve = done; }));
  const { container } = render(<View />);
  await act(async () => {});
  event("preinput_hide", 3, 8);
  await act(async () => resolve({ sessionId: 3, seq: 7, text: "old", state: "recording" }));
  event("preinput_update", 3, 9, "late");
  expect(container.textContent).toBe("hidden");
  event("preinput_update", 4, 1, "next");
  expect(container.textContent).toBe("next");
});
