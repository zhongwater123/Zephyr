# Contributing

Thanks for considering a contribution.

## Development Environment

Current target platform is Windows.

Install:

- Node.js and npm
- Rust with the `x86_64-pc-windows-msvc` toolchain
- Visual Studio Build Tools or Visual Studio Community with the C++ desktop workload

Recommended PowerShell setup:

```powershell
$env:CARGO_TARGET_DIR = "E:\cargo-target"
```

If MSVC tools are not available in the shell, load the Visual Studio developer shell before running Cargo commands.

## Install And Run

```powershell
npm install
npm run tauri dev
```

## Checks

Frontend build:

```powershell
npm run build
```

Rust tests:

```powershell
cd src-tauri
cargo test
```

Tauri build:

```powershell
npm run tauri build
```

## Coding Notes

- Keep the realtime input path in Rust.
- Keep the WebView UI out of the recording and provider critical path.
- Do not log API keys, audio content, recognized text, or history body text.
- Keep ASR protocol changes covered by provider tests.
- Keep history and hotword database changes covered by focused tests.
- Do not commit generated output such as `node_modules/`, `dist/`, `target/`, or local provider demo packages.

## Agent Delivery And Workspaces

The maintainer controls Git integration. Agents normally deliver a tested, unstaged, uncommitted workspace diff and a concise handoff. This is a complete delivery even though the worktree is dirty.

[AGENTS.md](AGENTS.md#human-controlled-version-control-and-parallel-agent-delivery) owns the authorization and workspace rules: preserve existing changes, use one writer per checkout, and carry explicit action-specific authorization through the same continuing task. See the [authorization examples](docs/architecture/maintenance.md#版本控制授权边界) when a follow-up changes the scope or delivery endpoint.

Small changes do not need architecture-document edits. Follow the context levels in [the maintenance guide](docs/architecture/maintenance.md#最小上下文分级): local work reads code and tests; cross-component/high-risk work normally adds one primary Feature Dossier; Current Views and ADRs are conditional on actual boundary changes.

## Optional Pull Requests

The maintainer may choose a PR; an Agent creates one only when authorized for that action. When a change uses a PR, please include:

- What changed.
- How you tested it.
- Any provider/configuration assumptions.
- Screenshots or short clips for UI changes when possible.
- The primary Feature Dossier, if the task is cross-component or high-risk.
- Whether the change alters a product contract, component/timing boundary, long-lived ADR decision, validation claim, or none of these.

Keep routine test results in the handoff and, after integration, commit/CI or an optional PR. Follow the [document permissions](docs/architecture/maintenance.md#项目状态与文档权限) for validation, Current View review, and ADR acceptance.
