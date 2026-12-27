# Development Setup

This project currently targets Windows.

## Required Tools

- Node.js and npm
- Rust stable MSVC toolchain
- Visual Studio Build Tools or Visual Studio Community with C++ desktop workload
- WebView2 Runtime, normally already present on modern Windows

Check Rust:

```powershell
cargo --version
rustc --version
```

Check MSVC tools in a developer shell:

```powershell
where.exe cl
where.exe link
```

## Recommended PowerShell Profile

UTF-8 output helps avoid mojibake when reading Chinese text:

```powershell
chcp 65001 > $null
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
```

If you installed Visual Studio Community at the default path:

```powershell
$vsDevShell = "C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\Tools\Launch-VsDevShell.ps1"
if (Test-Path $vsDevShell) {
    & $vsDevShell -Arch amd64 -HostArch amd64
}
```

To keep Rust build artifacts off the system drive:

```powershell
$env:CARGO_TARGET_DIR = "E:\cargo-target"
```

## Install

```powershell
npm install
```

## Run In Development

```powershell
npm run tauri dev
```

Vite uses port `1420` by default.

## Build

```powershell
npm run build
npm run tauri build
```

## Tests

Rust tests:

```powershell
cd src-tauri
cargo test
```

Frontend type/build check:

```powershell
npm run build
```

## Voice latency measurements

Run the local summary on a log from a single build. Keep logs private because other entries can contain sensitive data.

```powershell
node scripts/voice-latency.mjs .\session.log
node --test scripts/voice-latency.node-test.mjs
```

The tool reports sample counts and nearest-rank p50 and p95 in milliseconds by polish level. Each `voice_latency` line covers a user-finished session with a confirmed input submission. A model timeout followed by successful submission of the original transcript counts as a fallback. Recording deadlines, cancellations, failed submissions and uncertain outcomes are excluded. Check their counts separately when comparing builds.

- Begin and finish start when the trigger adapter submits each command. Keyboard hook and OS dispatch time before submission are excluded.
- Audio ready means the audio actor acknowledged startup. First text means the earliest nonempty preview observed by the backend or the final transcript if it came first. This interval includes time before the user speaks.
- Final marks when the finalization workflow obtained the transcript. Receipt marks when the injection executor returned a submitted result, including any clipboard restoration wait. It precedes history storage. Actual editor rendering requires separate observation.
- For detailed logs, `byOrigin` separates Fast (`asr_direct`), successful polishing (`smart_processed`) and submission of the original after a processing failure (`asr_fallback`). Older samples contribute only to overall results.
- `finalToSelection` includes the choice of output text and any model wait. `selectionToInject` includes validation and actor authorization. `injectToReceipt` measures the delivery call through the executor receipt. Compare the same origin across builds so that a quick fallback cannot be mistaken for faster polishing.
- On Windows, `byOrigin.<origin>.submission` counts the subset with a validated `paste_submitted` stage. `finishToSubmitObserved` and `injectToSubmitObserved` end when the parent receives that event. They include helper scheduling, any journal checkpoint before notification and IPC. `submitObservedToReceipt` covers the remaining wait, including the 500 ms clipboard hold on the paste path and restoration. Older logs and receipts without an explicit stage do not contribute to this subset. These times cannot establish when an editor renders the text.
- The first recording starts an asynchronous self-check. A session can launch an empty helper while waiting for the final ASR response in Fast mode or for polishing in other modes. The helper receives the request only after authorization. The unused process expires after three seconds. Compare short waits and longer model calls separately.
- Compare like-for-like runs using the same utterance, microphone, target application, network and polish level. Separate cold launches from warmed sessions.

### Microphone lifetime

Every recording opens its own input stream. The first callback belongs to that recording. After the stop boundary the audio actor detaches the buffer, sends the tail, acknowledges Stop and releases the stream before accepting the next recording. There is no idle pre-roll. Device negotiation and teardown run on the blocking pool.

For a Windows comparison, check the microphone indicator after release, cancellation and disabling voice input. Repeat with both trigger modes. Use distinct sounds between sessions and at the start of each recording. Check that the inter-session sound does not appear in the next session, and check the first syllable for clipping. Record `beginToAudioReady` for repeated starts and after switching default devices. Opening the device on each activation can increase startup time. The backend acknowledgement alone cannot establish when the first physical sample arrived.

### History write timing

Run the SQLite benchmark against temporary databases. It alternates opening a new writer per record and reusing the delivery writer. Both paths use the same WAL and checkpoint policy. It reports p50 and p95 for 100 short inserts after a warm-up write and verifies that each database contains 101 rows.

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib measure_history_write_latency -- --ignored --nocapture
```

The measurement starts after the delivery receipt and excludes scheduling, automatic hotword organization and the controller's return to idle.

### Windows snapshot timing

Run the helper benchmark from a Windows developer shell. It uses synthetic buffers and temporary files without opening the clipboard or sending input.

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --release -p zephyr-paste-helper measure_snapshot_stages -- --ignored --nocapture
```

For each size, the benchmark prints the median of 11 runs in microseconds. `before_submit_us` covers the first three durable writes. `all_stages_us` covers all five writes. These timings exclude process launch, clipboard access, the 500 ms retention period, recovery reads and editor rendering.

## Common Local Artifacts

Do not commit:

- `node_modules/`
- `dist/`
- `target/`
- `target-check/`
- `.vs/`
- `.env*`
- `sauc_go/`
- `sauc_go.zip`
- `*.log`
