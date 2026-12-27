# sqad

**Run a coding task in its own Git worktree and review the result from a local dashboard.** sqad keeps the task, chat, dependencies and project notes together. The Rust binary embeds the offline UI and has no third-party Cargo dependencies.

![A simulated team fixes a C++ search bug, reviews the patch and saves a note for future tasks](demo/sqad-demo-en.gif)

[Watch the 30-second video](demo/sqad-demo-en.mp4) · [Download the interactive HTML demo](https://github.com/WELLdone1111/sqad/raw/refs/heads/main/demo/sqad-demo-en.html)

The demo uses scripted agent messages. Open the downloaded HTML locally, skip to **Result** and try your own query when playback ends. The encoding checks run in your browser without a provider account.

## Quick start on Windows

Install Rust with a working linker and Git. Build from source in PowerShell, then replace the example path with a trusted project directory.

```powershell
git clone https://github.com/WELLdone1111/sqad.git
Set-Location sqad
cargo build --release --offline
Copy-Item .\target\release\sqad.exe .\sqad.exe
.\sqad.exe --project 'D:\my-project' --open
```

By default sqad listens on `http://127.0.0.1:4747`. Only local clients can connect. The default mode uses manual scheduler steps and does not run provider CLIs. Use `--port` to change the port, `--local` to request loopback explicitly or `--help` for options.

State lives in `.sqad/` under the project root. Add that directory to your Git ignore rules. Stop the server with Ctrl+C before switching modes. A project lock prevents simultaneous instances. If loading fails, back up the directory and inspect `state.json` before restoring a known good copy.

## Phone access

On a trusted network, stop the local server and run this command from the sqad folder.

```powershell
.\start-phone.bat 'D:\my-project'
```

The launcher prompts for a project directory if you omit it, then asks for a 6–12 digit PIN and opens port 4748. The console shows your input. For direct launch use `--lan` with `SQAD_PIN` in the environment or `--pin` on the command line. A command-line PIN can appear in shell history or process listings.

- LAN binds all IPv4 interfaces. Restrict the firewall to trusted devices. HTTP is unencrypted. Use a private network or an encrypted VPN and avoid public port forwarding.
- Select the PC address reachable from the phone and scan the QR code. It contains the URL only. Enter the PIN separately on the phone. Network discovery cannot verify reachability.
- Anyone with access can see project data and modify tasks. Remote sessions last up to eight hours. Rotating the PIN revokes existing sessions and event streams. Local loopback access requires no PIN.

## Running agents

```powershell
.\sqad.exe --project 'D:\my-project' --local --live --open
```

Live mode requires a trusted Git repository root with a committed HEAD and an authenticated native provider executable on PATH. Select a supported preset such as `codex exec`, `claude -p` or `gemini -p`. On Windows the runner looks for .exe files. Arbitrary shell commands are disabled.

1. Complete setup and inspect queued tasks, including any created during a previous session. Live mode starts paused and cannot be combined with LAN.
2. Choose **Resume** or send `/resume` locally. A single worker dispatches eligible tasks. Providers may receive project data and charge for usage. Pause stops new dispatches. A running CLI can continue until completion or the 15-minute timeout.
3. Each task uses a Git worktree at `.sqad/worktrees/tNNNN` on branch `sqad/tNNNN`, initially based on HEAD. Commit needed files before starting. A worktree separates edits but does not sandbox a process. Provider permissions still apply.
4. Inspect changes in the task worktree. Review uses a different agent name from the worker and relies on the operator's decision. Two returns escalate to the owner. Approval does not automatically commit or merge changes.

## Dashboard and memory

- Board and Graph show tasks, plans, sub-plans and dependencies. The server sends a full SSE snapshot on connection and changes, with small telemetry updates between snapshots.
- Tier 0 uses `.sqad/brief.md` with a default limit of 450 estimated tokens. Tier 1 includes a repository index and up to five recent completed tasks. Tier 2 adds relevant facts, validated paths and up to three relevant chat messages. Token and savings figures are estimates.
- Code & Diff shows the selected project. The tree and aggregate diff cover up to 400 visible files through four directory levels. Review live worktrees separately.

## Build and test

```powershell
cargo fmt -- --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
cargo build --release --offline
```

Use a Rust toolchain with a working linker. This Windows build was tested with `cargo +stable-x86_64-pc-windows-gnu`. Cargo writes the executable to `target/release/`. The phone launcher uses the copy alongside the batch file.

## License

sqad is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE). The license permits noncommercial purposes and lists specific permitted organizations. For commercial use outside those permissions, obtain a separate written license first. [Contact the maintainer](https://github.com/WELLdone1111/sqad/issues/new?title=Commercial%20license%20request) without posting confidential details.

Required Notice: Copyright (c) 2026 sqad contributors
