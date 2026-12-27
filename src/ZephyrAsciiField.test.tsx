// @vitest-environment happy-dom

import { cleanup, render } from "@testing-library/preact";
import { afterEach, expect, it, vi } from "vitest";
import { ZephyrAsciiField } from "./ZephyrAsciiField";

const draw = vi.hoisted(() => vi.fn());
vi.mock("./zephyrLogoSurface", () => ({
  createLogoSurface: () => ({
    canvas: document.createElement("canvas"),
    draw,
    resize: vi.fn(),
    dispose: vi.fn(),
  }),
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("draws only sampled frames and suspends both animation loops when hidden", async () => {
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  const now = vi.spyOn(performance, "now").mockReturnValue(100);
  const startTimer = vi.spyOn(window, "setInterval");
  const stopTimer = vi.spyOn(window, "clearInterval");
  const frames = new Map<number, FrameRequestCallback>();
  let id = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    frames.set(++id, callback);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (key: number) => frames.delete(key));
  const { unmount } = render(
    <ZephyrAsciiField state="idle" muted={false} shortcut="Space" triggerMode="hold" />,
  );
  await Promise.resolve();
  expect(draw).toHaveBeenCalledTimes(1);
  for (const time of [108, 116, 124, 132, 140]) {
    now.mockReturnValue(time);
    expect(frames.size).toBe(1);
    const [callback] = frames.values();
    frames.clear();
    callback(time);
  }
  expect(draw).toHaveBeenCalledTimes(2);
  visibility.mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  expect(frames.size).toBe(0);
  expect(stopTimer).toHaveBeenCalledWith(startTimer.mock.results[0].value);
  now.mockReturnValue(900);
  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  document.dispatchEvent(new Event("visibilitychange"));
  expect(draw).toHaveBeenCalledTimes(3);
  expect(frames.size).toBe(1);
  expect(startTimer).toHaveBeenCalledTimes(2);
  unmount();
  expect(frames.size).toBe(0);
  expect(stopTimer).toHaveBeenCalledTimes(2);
});
