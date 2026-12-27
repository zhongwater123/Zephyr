import { createReadStream } from "node:fs";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

// Accept the original format and the complete, bounded set of stage fields.
const sample = new RegExp([
  /(?:^|\s)voice_latency session_id=\d+ polish_level=([0-3])/.source,
  / begin_to_audio_ready_us=(\d+) begin_to_first_text_us=(\d+) finish_to_final_us=(\d+) finish_to_receipt_us=(\d+)/.source,
  "(?:",
  / origin=(asr_direct|asr_fallback|smart_processed) finish_to_selected_us=(\d+) finish_to_inject_us=(\d+)/.source,
  /(?: finish_to_submit_observed_us=(\d+))?/.source,
  /(?: begin_to_first_input_us=(\d+) finish_to_input_closed_us=(\d+) finish_to_tail_queued_us=(\d+))?/.source,
  ")?",
  /\s*$/.source,
].join(""));
const metrics = ["beginToAudioReady", "beginToFirstText", "finishToFinal", "finalToReceipt", "finishToReceipt"];
const stages = ["finalToSelection", "selectionToInject", "injectToReceipt", "finishToReceipt"];
const submissionStages = ["finishToSubmitObserved", "injectToSubmitObserved", "submitObservedToReceipt"];
const captureStages = ["beginToFirstInput", "finishToInputClosed", "inputClosedToTailQueued", "tailQueuedToFinal"];

function percentiles(values) {
  values.sort((a, b) => a - b);
  const ms = (p) => values[Math.ceil(p * values.length) - 1] / 1000;
  return { p50: ms(0.5), p95: ms(0.95) };
}

function record(groups, key, values) {
  if (!groups.has(key)) groups.set(key, values.map(() => []));
  const columns = groups.get(key);
  values.forEach((value, i) => columns[i].push(value));
}

function summary(names, columns) {
  return {
    samples: columns[0].length,
    milliseconds: Object.fromEntries(names.map((name, i) => [name, percentiles(columns[i])])),
  };
}

export async function summarizeLatency(lines) {
  const groups = new Map();
  const breakdowns = new Map();
  const observations = new Map();
  const captures = new Map();
  for await (const line of lines) {
    const match = sample.exec(line);
    if (!match) continue;
    const [level, audio, text, final, receipt] = match.slice(1, 6).map(Number);
    if (![audio, text, final, receipt].every(Number.isSafeInteger) || text < audio || receipt < final) {
      continue;
    }
    // Subtract paired measurements before computing the percentile.
    const origin = match[6];
    if (origin) {
      const [selected, inject] = match.slice(7, 9).map(Number);
      if ((level === 0) !== (origin === "asr_direct") || !Number.isSafeInteger(selected)
          || !Number.isSafeInteger(inject) || selected < final || inject < selected || receipt < inject) {
        continue;
      }
      const submitted = Number(match[9]);
      if (match[9] !== undefined && (!Number.isSafeInteger(submitted) || submitted < inject || submitted > receipt)) continue;
      if (match[10] !== undefined) {
        const [first, closed, tail] = match.slice(10).map(Number);
        if (![first, closed, tail].every(Number.isSafeInteger) || first > text || closed > tail || tail > final) continue;
        record(captures, level, [first, closed, tail - closed, final - tail]);
      }
      if (match[9] !== undefined) {
        if (!observations.has(level)) observations.set(level, new Map());
        record(observations.get(level), origin, [submitted, submitted - inject, receipt - submitted]);
      }
      if (!breakdowns.has(level)) breakdowns.set(level, new Map());
      record(breakdowns.get(level), origin, [selected - final, inject - selected, receipt - inject, receipt]);
    }
    record(groups, level, [audio, text, final, receipt - final, receipt]);
  }
  return [...groups].sort(([a], [b]) => a - b).map(([polishLevel, columns]) => {
    const row = { polishLevel, ...summary(metrics, columns) };
    if (captures.has(polishLevel)) row.capture = summary(captureStages, captures.get(polishLevel));
    const detailed = breakdowns.get(polishLevel);
    if (detailed) {
      row.byOrigin = Object.fromEntries([...detailed].map(([origin, data]) => {
        const detail = summary(stages, data);
        const observed = observations.get(polishLevel)?.get(origin);
        if (observed) detail.submission = summary(submissionStages, observed);
        return [origin, detail];
      }));
    }
    return row;
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const input = process.argv[2] ? createReadStream(process.argv[2]) : process.stdin;
  const rows = await summarizeLatency(createInterface({ input, crlfDelay: Infinity }));
  if (rows.length === 0) {
    console.error("No complete voice_latency samples found.");
    process.exitCode = 1;
  } else {
    console.log(JSON.stringify(rows, null, 2));
  }
}
