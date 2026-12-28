# sqad

**One project, one task board, several coding agents.** sqad is a local Rust app for developers who use more than one coding assistant on the same repository. Ask a question, turn a decision into a task, and inspect the resulting patch before it reaches your main checkout.

**[Download sqad.exe for Windows x64](https://github.com/WELLdone1111/sqad/releases/latest/download/sqad.exe)** · [Release notes and checksums](https://github.com/WELLdone1111/sqad/releases/latest)

[Українською](docs/guide-uk.md) · [Quick start](#quick-start-on-windows) · [How tasks run](#from-a-bug-report-to-a-reviewed-patch) · [Phone access](#phone-access)

![Scripted demo showing a C++ search bug, the task graph, a patch and review](demo/sqad-demo-en.gif)

[Watch the 30-second video](demo/sqad-demo-en.mp4) · [Download the interactive demo](https://github.com/WELLdone1111/sqad/raw/refs/heads/main/demo/sqad-demo-en.html)

The demo uses scripted replies. Open the HTML file locally and skip to **Result**. When playback ends, try a search term of your own. The encoding check runs in your browser.

## What sqad coordinates

Imagine a search box that turns `C++` into `C` followed by two spaces. You want a second opinion on the cause, a small fix and a regression test. With sqad you can keep the discussion, relevant files, dependencies and review decision together under one task number.

| Your goal | What to use | What happens |
| --- | --- | --- |
| Understand the bug | **Team Chat** | Ask one available agent or compare several replies. A message does not create a coding task. |
| Assign work | **Board** | Choose a task type, files, assignee and prerequisites. Approve one card or explicitly start an automatic queue. |
| See what is waiting | **Detective Graph** | Trace dependencies, plans and subtasks. A dependent task waits until its prerequisites are done. |
| Preserve a lesson | **Brain & Memory** | Keep a short project brief and save facts that apply to a file or task. |
| Check the result | **Code & Diff** and Git | Browse the selected project in the dashboard. Inspect each live task's changes in its own Git worktree. |

The executable includes the HTTP server and browser UI. It has **zero third-party Cargo dependencies**. You can plan work offline. For AI work, sqad starts a supported command-line tool on your computer. Each tool uses its own account, permissions and billing. Project context may leave your machine during AI calls.

## Quick start on Windows

1. Download the unsigned Windows executable above. Put it in the root of a **trusted** project and double-click it. You can also drop a project folder onto the executable. Keep the console running. Exclude `sqad.exe` and `.sqad/` from your project commits.
2. The board opens in your browser. Check the project name and detected CLIs. Choose **Message team** or **Create task**. Setup is optional.
3. For coding tasks, use a Git repository with a commit and a supported, signed-in CLI. Click **Run task** on a queued card. Confirm the task and permissions. You decide when to run the next card.

If you prefer to keep the executable outside the project, use `.\sqad.exe --project 'D:\my-project'`. The dashboard normally opens at [localhost](http://127.0.0.1:4747). Check the console for the actual port. Use `--no-open` to suppress browser launch.

<details>
<summary>Build from source with Rust and Git</summary>

```powershell
git clone https://github.com/WELLdone1111/sqad.git
Set-Location sqad
cargo build --release --locked --offline
Copy-Item .\target\release\sqad.exe .\sqad.exe
.\sqad.exe --project 'D:\my-project' --open
```

</details>

Use `--port` to change the port. Stop the server with Ctrl+C before switching modes. One server can open a given project at a time.

| Mode | Task execution | Chat |
| --- | --- | --- |
| Default local | Approve one card at a time | First send offers to enable AI replies for this session |
| Local with `--live` | Starts paused, then runs one queued task at a time | Active after setup, even when the queue is paused |
| Phone with `--lan` | Board management only | Messages are saved without AI replies |

### Choose a project and read existing team documents

On Windows, **Choose project** opens a folder picker on the PC. Select a trusted folder or paste its path. The dashboard switches in place across connected tabs. Wait for active tasks and replies to finish. Pause any automatic queue first. The new workspace opens with individual approvals and fresh chat consent.

**Documents** lists existing team notes, including `HANDOFF.md`, `TEAM.md`, `AGENTS.md`, `team.json` and files under `handoff/`, `team/` and `docs/`. Discovery is bounded to 100 documents and four folder levels. File previews are limited to 256 KiB. Click a filename to read it. Check up to five and click **Apply** to include opening excerpts in subsequent AI chats and task prompts for this session. Selected excerpts share a budget of about 900 tokens and refresh as files change. Check the contents before sharing. **Clear** and **Apply** deselect all documents.

Opening a fresh project, viewing documents or applying this selection leaves the folder unchanged. The first saved action, such as sending a message, creating a task or importing handoff items, initializes local state in `.sqad/`. The default brief remains in memory until edited. **Import tasks and chat** copies supported entries from `handoff/tasks/*.md` and `handoff/CHAT.md` into local state without changing their source files. Folder switching and context selection are available only in local mode.

### Team chat

The list above the composer shows which configured tools sqad found. Detection only confirms an executable exists. The provider may still require authentication. On Windows, detection checks PATH and selected application and IDE folders.

- **All** is the initial setting. A plain question goes to each available agent. Toggle to **1 agent** for automatic selection. Automatic routing can hand a rate-limited request to another provider.
- Use a displayed mention such as `@codex` to select one agent. Prefix a message with a task number to keep it in that thread.
- `@all` asks every available agent. The server allows up to four concurrent replies, with one outstanding reply per agent. Each provider call can incur charges.

```text
#0001 @codex Where does the search box build the query string?
#0001 @all Which inputs would catch an encoding regression?
```

Chat uses the project brief, the selected task or a summary of up to eight open tasks, and up to eight recent messages for that thread and recipient, including broadcasts. The composer shows who is replying. If a request fails before dispatch, the draft remains editable.

### Screenshots, code and mockups

- Paste a screenshot, drag a file onto the page or click **＋** beside the message. PNG, JPEG and WebP files up to 20 MB are resized locally. Check the thumbnail and recipient before sending. Without an explicit mention, a screenshot goes to one automatically selected agent, even in **All** mode. Automatic routing can forward it on a rate limit. An explicit `@all` addresses every available agent. Codex receives an image attachment. Other clients receive the local file path in the prompt and may be unable to inspect it.
- Ask for a self-contained HTML or SVG mockup. Select **Preview** on a fenced code block. Switch between 390 px and full width. The sandboxed preview blocks scripts and external resources. Downloaded source is untrusted and may contain active code. Inspect before opening it outside sqad.
- **Copy** and **↓** copy and download code. Click an image link from an agent to view an existing project screenshot. **Make task** copies the message text into a draft for your review. Images are not copied into the task.
- Local images stay in `.sqad/screens/` until you delete them. The history stores references and omits image bytes from the event stream. Keep `.sqad/` private. Image uploads and the task worktree viewer are disabled over LAN.

## From a bug report to a reviewed patch

Use the default local mode for individual approvals. For an automatic queue, start with `--live`, check pending cards from earlier sessions, then press **Resume**.

1. **Create a task.** Select **Task**, choose `fix`, and enter “Preserve literal plus signs in search queries.” If your project has a tracked `search.js`, add that path. Ask for tests covering `C++`, `a b` and `R&D`. Choose a write-capable agent or **Auto**.
2. **Check the queue.** Check the target agent and click **Run task**. sqad checks dependencies, file paths, agent availability and the estimated prompt budget. A missing file or oversized prompt sends the task to **Needs Owner**.
3. **Run the work.** The first run creates a separate checkout from the current commit. Task `#0001` uses branch `sqad/t0001` in `.sqad/worktrees/t0001`. Uncommitted edits in the main checkout are absent. A retry uses the same worktree.
4. **Inspect the patch.** Successful runs move to **Review**. Use **Files** to inspect the worktree on a card. Check the full Git status and patch with the actual task number below. Check untracked files too, then run the project's tests in that directory.
5. **Record the decision.** Click **Accept** to mark it done, or **Return** with a note to put it back in the queue. You still control commits and merges. The separate reviewer workflow in the task details has its own round limit.

```powershell
$task = 'D:\my-project\.sqad\worktrees\t0001'
git -C $task status --short
git -C $task diff HEAD
git -C $task log -1 --oneline
```

**Pause** prevents new dispatches. A running task may continue until completion or the 15-minute timeout. A worktree separates edits but provides no process sandbox. Review the permissions of each installed tool. Task kinds `fix` and `design` expect changes. The other kinds expect a clean worktree.

## How project memory works

sqad builds a fresh task prompt from three layers. For the search bug, a useful fact might be “The query parser reads an unescaped plus as a space.” Link it to `search.js` so it can be selected again when another task touches that file.

| Layer | Contents |
| --- | --- |
| Tier 0 · Project brief | Stable instructions from `.sqad/brief.md`, capped at an estimated 450 tokens by default |
| Tier 1 · Project state | Branch, commit, a short repository index and up to five recently completed task summaries |
| Tier 2 · Current task | The plan, validated paths, matching or pinned facts and up to three relevant messages |

Token counts and savings are estimates. The dashboard receives snapshots and small telemetry updates over Server-Sent Events. The file tree and aggregate diff cover up to 400 visible files through four directory levels.

## Phone access

On a trusted network, stop the local server and run the launcher from the sqad folder.

```powershell
.\start-phone.bat 'D:\my-project'
```

Choose a 6–12 digit PIN. The console displays your input. Select the PC address your phone can reach, scan the QR code and enter the PIN on the phone. The QR contains only the URL.

The launcher listens on all IPv4 interfaces on port 4748. **HTTP is unencrypted.** Use a trusted private network or encrypted VPN, restrict firewall access and avoid public port forwarding. Anyone with access can view project data and modify tasks. Remote sessions last up to eight hours. Rotating the PIN revokes existing sessions and event streams. Local loopback access requires no PIN.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| No reply | Check the chat status and mode, rescan tools in Setup, and check whether the selected agent is busy or resting. A chat call times out after two minutes. |
| Task stays queued | Use **Run task** or, for an automatic queue, **Resume**. Check dependencies, assignment and write permissions. Agents handling a chat reply are busy. |
| A change is missing from the main checkout | Inspect the task worktree and branch. Approval alone never merges files. |
| Project fails to open | Check for another server using the same project. Back up `.sqad/` before inspecting or restoring `state.json`. |

Keep `.sqad/` out of version control in each target project. It can include chat history, task details, project notes and worktrees.

## Development

```powershell
cargo fmt -- --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked
cargo build --release --offline --locked
```

This Windows build was tested with `cargo +stable-x86_64-pc-windows-gnu`. Cargo writes the binary to `target/release/`. The phone launcher uses the copy next to the batch file.

## License

sqad is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE). The license permits noncommercial purposes and lists specific permitted organizations. For commercial use outside those permissions, obtain a separate written license first. [Contact the maintainer](https://github.com/WELLdone1111/sqad/issues/new?title=Commercial%20license%20request) without posting confidential details.

Required Notice: Copyright (c) 2026 sqad contributors
