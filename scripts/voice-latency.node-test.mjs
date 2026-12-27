import assert from "node:assert/strict";
import test from "node:test";
import { summarizeLatency } from "./voice-latency.mjs";

function line(level, final, receipt) {
  return `[INFO] voice_latency session_id=9 polish_level=${level} begin_to_audio_ready_us=1000 begin_to_first_text_us=2000 finish_to_final_us=${final} finish_to_receipt_us=${receipt}`;
}

test("keeps polish levels separate and computes per-session differences in ms", async () => {
  const rows = await summarizeLatency([line(2, 3000, 8000), line(0, 1000, 3500), line(2, 6000, 7000)]);
  assert.deepEqual(rows.map((row) => [row.polishLevel, row.samples]), [[0, 1], [2, 2]]);
  assert.deepEqual(rows[0].milliseconds.finishToReceipt, { p50: 3.5, p95: 3.5 });
  assert.deepEqual(rows[1].milliseconds.finalToReceipt, { p50: 1, p95: 5 });
});

test("ignores unrelated log data, truncated records and impossible times", async () => {
  assert.deepEqual(await summarizeLatency([
    "unrelated content",
    line(2, 100, 10),
    line(2, 100, 200).slice(0, -4),
    line(1, 0, "9007199254740992"),
    line(1, 20, 30) + " extra content",
  ]), []);
});

test("uses nearest-rank p95 across repeated session IDs from separate runs", async () => {
  const [row] = await summarizeLatency(Array.from({ length: 20 }, (_, i) => line(0, 0, 1000 * (20 - i))));
  assert.deepEqual(row.milliseconds.finishToReceipt, { p50: 10, p95: 19 });
});

test("splits final text selection, validation and injection by actual output origin", async () => {
  const [row] = await summarizeLatency([
    line(2, 1000, 8000) + " origin=smart_processed finish_to_selected_us=5000 finish_to_inject_us=6000",
    line(2, 1000, 3000) + " origin=asr_fallback finish_to_selected_us=1000 finish_to_inject_us=1100",
    line(2, 1200, 4400),
  ]);
  assert.equal(row.samples, 3);
  assert.equal(row.byOrigin.asr_fallback.samples, 1);
  assert.equal(row.byOrigin.asr_fallback.milliseconds.finalToSelection.p50, 0);
  assert.deepEqual(row.byOrigin.smart_processed.milliseconds, {
    finalToSelection: { p50: 4, p95: 4 },
    selectionToInject: { p50: 1, p95: 1 },
    injectToReceipt: { p50: 2, p95: 2 },
    finishToReceipt: { p50: 8, p95: 8 },
  });
});

test("requires a complete and ordered breakdown consistent with the selected mode", async () => {
  const prefix = line(0, 100, 200);
  const [row] = await summarizeLatency([
    prefix + " origin=asr_direct finish_to_selected_us=100 finish_to_inject_us=200",
    prefix + " origin=asr_direct finish_to_selected_us=101",
    prefix + " origin=asr_direct finish_to_selected_us=99 finish_to_inject_us=120",
    prefix + " origin=asr_direct finish_to_selected_us=121 finish_to_inject_us=120",
    prefix + " origin=asr_direct finish_to_selected_us=120 finish_to_inject_us=201",
    prefix + " origin=asr_fallback finish_to_selected_us=120 finish_to_inject_us=180",
    line(2, 100, 200) + " origin=asr_direct finish_to_selected_us=120 finish_to_inject_us=180",
  ]);
  assert.equal(row.samples, 1);
  assert.equal(row.byOrigin.asr_direct.samples, 1);
});

test("separates the submission event from restoration without inferring it on older receipts", async () => {
  const prefix = line(0, 10000, 550000) + " origin=asr_direct finish_to_selected_us=10000 finish_to_inject_us=12000";
  const observed = (time) => prefix + " finish_to_submit_observed_us=" + time;
  const [row] = await summarizeLatency([
    prefix, observed(49000), observed(10000), observed(550001), observed("9007199254740992"),
    line(0, 100, 200) + " finish_to_submit_observed_us=120",
  ]);
  assert.equal(row.samples, 2);
  assert.equal(row.byOrigin.asr_direct.samples, 2);
  assert.deepEqual(row.byOrigin.asr_direct.submission, {
    samples: 1,
    milliseconds: {
      finishToSubmitObserved: { p50: 49, p95: 49 },
      injectToSubmitObserved: { p50: 37, p95: 37 },
      submitObservedToReceipt: { p50: 501, p95: 501 },
    },
  });
});

test("splits capture and ASR time only for complete, ordered observations", async () => {
  const base = line(0, 30000, 550000) + " origin=asr_direct finish_to_selected_us=31000 finish_to_inject_us=32000";
  const submit = " finish_to_submit_observed_us=45000";
  const capture = " begin_to_first_input_us=800 finish_to_input_closed_us=100 finish_to_tail_queued_us=600";
  const [row] = await summarizeLatency([
    base, base + capture, base + submit + capture,
    base + submit + capture.replace("=600", "=99"),
    base + submit + capture.replace("=600", "=30001"),
    base + submit + capture.replace("=800", "=2100"),
    base + submit + capture.replace("=800", "=9007199254740992"),
    base + submit + capture.replace("_us=600", ""),
    base + submit.replace("=45000", "=1") + capture,
  ]);
  assert.equal(row.samples, 3);
  assert.equal(row.byOrigin.asr_direct.submission.samples, 1);
  assert.deepEqual(row.capture, {
    samples: 2,
    milliseconds: {
      beginToFirstInput: { p50: 0.8, p95: 0.8 },
      finishToInputClosed: { p50: 0.1, p95: 0.1 },
      inputClosedToTailQueued: { p50: 0.5, p95: 0.5 },
      tailQueuedToFinal: { p50: 29.4, p95: 29.4 },
    },
  });
});
