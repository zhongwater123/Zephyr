export const MAX_OVERLAY_CHARACTERS = 180;

export type PreInputTextSegments = {
  confirmedText: string;
  hiddenPrefix: boolean;
  pendingText: string;
};

export function getPreInputTextSegments(
  text: string,
  confirmedChars = 0,
  maxCharacters = MAX_OVERLAY_CHARACTERS,
): PreInputTextSegments {
  // Rust counts Unicode code points. Keep slice offsets in UTF-16 without
  // materializing a character array for every partial transcript.
  let start = Math.max(0, text.length - maxCharacters);
  let end = Math.max(0, confirmedChars);
  if (/[\uD800-\uDBFF]/.test(text)) {
    start = 0;
    end = 0;
    let count = 0;
    for (const char of text) {
      if (count < confirmedChars) end += char.length;
      if (count >= maxCharacters) start += text.codePointAt(start)! > 0xffff ? 2 : 1;
      count++;
    }
  }
  end = Math.max(start, end);

  return {
    hiddenPrefix: start > 0,
    confirmedText: text.slice(start, end),
    pendingText: text.slice(end),
  };
}

export function changedSuffixLength(previous: string, current: string) {
  if (current.startsWith(previous)) return current.length - previous.length;
  let offset = 0;
  while (offset < current.length) {
    const point = current.codePointAt(offset)!;
    if (point !== previous.codePointAt(offset)) break;
    offset += point > 0xffff ? 2 : 1;
  }
  return current.length - offset;
}
