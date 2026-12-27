import { describe, expect, it } from "vitest";
import { changedSuffixLength, getPreInputTextSegments } from "./preInputModel";

describe("getPreInputTextSegments", () => {
  it("keeps confirmed and pending text separated", () => {
    expect(getPreInputTextSegments("已经确认等待识别", 4)).toEqual({
      hiddenPrefix: false,
      confirmedText: "已经确认",
      pendingText: "等待识别",
    });
  });

  it("keeps the newest characters and adjusts the confirmed boundary", () => {
    expect(getPreInputTextSegments("一二三四五六七八", 6, 4)).toEqual({
      hiddenPrefix: true,
      confirmedText: "五六",
      pendingText: "七八",
    });
  });

  it("counts Unicode code points instead of UTF-16 units", () => {
    expect(getPreInputTextSegments("A🌹BC", 2, 3)).toEqual({
      hiddenPrefix: true,
      confirmedText: "🌹",
      pendingText: "BC",
    });
  });

  it("preserves the visible tail and confirmation boundary across long mixed text", () => {
    for (const text of ["中文a".repeat(128), "🌷a𠮷文".repeat(128)]) {
      const chars = Array.from(text);
      for (const limit of [0, 1, 5, 180, chars.length + 2]) {
        const start = Math.max(0, chars.length - limit);
        for (const confirmed of [-1, 0, start - 1, start, start + 1, chars.length + 1]) {
          const end = Math.max(start, confirmed);
          expect(getPreInputTextSegments(text, confirmed, limit)).toEqual({
            hiddenPrefix: start > 0,
            confirmedText: chars.slice(start, end).join(""),
            pendingText: chars.slice(end).join(""),
          });
        }
      }
    }
  });
});

it("reveals only the changed UTF-16 suffix without cutting surrogate pairs", () => {
  expect(changedSuffixLength("文🌹", "文🌷字")).toBe("🌷字".length);
  expect(changedSuffixLength("文🌹", "文🌹𠮷")).toBe("𠮷".length);
  expect(changedSuffixLength("文🌹", "文")).toBe(0);
  expect(changedSuffixLength("文🌹", "文🌹")).toBe(0);
});
