use crate::{
    codeview,
    memory::{self, PromptCapsule},
    model::{Agent, MemoryFact, Task, TaskStatus},
    store::{now_hms, AppState, SharedState},
};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct Job {
    pub root: PathBuf,
    pub task: Task,
    pub agent: Agent,
    pub capsule: PromptCapsule,
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(memory::truncate_chars(
            &String::from_utf8_lossy(&out.stderr),
            500,
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub fn check_project(project: &Path) -> Result<(), String> {
    if !git(project, &["rev-parse", "--show-prefix"]).is_ok_and(|s| s.is_empty())
        || git(project, &["rev-parse", "--verify", "HEAD"]).is_err()
    {
        return Err("Open the Git repository root with at least one commit.".into());
    }
    Ok(())
}

pub(crate) fn ensure_worktree(project: &Path, id: u32) -> Result<PathBuf, String> {
    if !git(project, &["rev-parse", "--show-prefix"])?.is_empty() {
        return Err("Live mode requires the Git repository root".into());
    }
    let storage = project.join(".sqad");
    if codeview::is_link(&storage) {
        return Err("Invalid .sqad directory".into());
    }
    let parent = storage.join("worktrees");
    std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
    if codeview::is_link(&parent) {
        return Err("Unsafe worktree directory".into());
    }
    let path = parent.join(format!("t{id:04}"));
    let branch = format!("sqad/t{id:04}");
    if !path.exists() {
        // Relative path keeps Git for Windows independent of the verbatim path prefix.
        git(
            project,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                &format!(".sqad/worktrees/t{id:04}"),
                "HEAD",
            ],
        )?;
    }
    existing_worktree(project, id)
}

pub fn existing_worktree(project: &Path, id: u32) -> Result<PathBuf, String> {
    let storage = project.join(".sqad");
    let parent = storage.join("worktrees");
    let path = parent.join(format!("t{id:04}"));
    let branch = format!("sqad/t{id:04}");
    if codeview::is_link(&storage)
        || codeview::is_link(&parent)
        || codeview::is_link(&path)
        || codeview::is_link(&path.join(".git"))
        || git(&path, &["branch", "--show-current"])? != branch
        || !git(&path, &["rev-parse", "--show-prefix"])?.is_empty()
        || git(
            project,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )? != git(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?
    {
        return Err("Unexpected worktree or branch".into());
    }
    Ok(path)
}

#[cfg(windows)]
fn store_codex() -> Option<PathBuf> {
    // Explorer doesn't inherit the PATH injected into a Codex terminal.
    static CODEX: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CODEX.get_or_init(|| {
        let system = PathBuf::from(std::env::var_os("SystemRoot")?).join("System32");
        let ps=system.join(r"WindowsPowerShell\v1.0\powershell.exe");
        let output=build_command(&ps).current_dir(system)
            .args(["-NoProfile","-NonInteractive","-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; (Get-AppxPackage -Name OpenAI.Codex).InstallLocation"]).output().ok()?;
        if !output.status.success(){return None;}
        String::from_utf8_lossy(&output.stdout).lines()
            .map(|s|PathBuf::from(s.trim().trim_start_matches('\u{feff}')).join(r"app\resources\codex.exe"))
            .find(|p|p.is_absolute() && p.is_file())
    }).clone().filter(|p|p.is_file())
}

#[cfg(windows)]
fn search_ext_subpath(ext_root: &Path, prefix: &str, rel_candidates: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(ext_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.to_lowercase().starts_with(prefix))
        })
        .collect();
    dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for d in dirs {
        for rel in rel_candidates {
            let p = d.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(windows)]
fn find_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let exts = [".exe", ".cmd", ".bat"];
    for ext in exts {
        let p = dir.join(format!("{name}{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Discovers native or IDE-bundled CLI executables (`claude`, `codex`, `gemini`) even when IDEs are closed
/// and the CLI is not in system PATH.
pub fn executable(name: &str) -> Option<PathBuf> {
    // 1. Standard PATH (.exe first, then .cmd on Windows)
    if let Some(path_var) = std::env::var_os("PATH") {
        let exe_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        for dir in std::env::split_paths(&path_var).filter(|p| p.is_absolute()) {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
        #[cfg(target_os = "windows")]
        {
            for dir in std::env::split_paths(&path_var).filter(|p| p.is_absolute()) {
                for ext in [".cmd", ".bat"] {
                    let p = dir.join(format!("{name}{ext}"));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }

    // 2. Standard user & IDE-bundled locations on Windows
    #[cfg(target_os = "windows")]
    {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);

        if let Some(ref h) = home {
            if let Some(p) = find_in_dir(&h.join(".local").join("bin"), name) {
                return Some(p);
            }
        }
        if let Some(ref a) = appdata {
            if let Some(p) = find_in_dir(&a.join("npm"), name) {
                return Some(p);
            }
        }
        if let Some(ref l) = local {
            if name == "agy" {
                let p = l.join(r"agy\bin\agy.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
            if let Some(p) = find_in_dir(&l.join("Programs").join("nodejs"), name) {
                return Some(p);
            }
        }

        // Bundled binaries inside Codex / Claude / VS Code / Antigravity / Cursor installations
        let ext_roots: Vec<PathBuf> = home
            .iter()
            .flat_map(|h| {
                [
                    h.join(".vscode").join("extensions"),
                    h.join(".antigravity").join("extensions"),
                    h.join(".cursor").join("extensions"),
                ]
            })
            .collect();

        if name == "codex" {
            if let Some(p) = store_codex() {
                return Some(p);
            }
            for er in &ext_roots {
                if let Some(p) = search_ext_subpath(
                    er,
                    "openai.chatgpt-",
                    &[
                        "bin\\windows-x86_64\\codex.exe",
                        "bin\\windows-aarch64\\codex.exe",
                        "bin\\codex.exe",
                    ],
                ) {
                    return Some(p);
                }
            }
            if let Some(ref l) = local {
                for cand in [
                    l.join("Programs")
                        .join("Codex")
                        .join("resources")
                        .join("codex.exe"),
                    l.join("Programs").join("Codex").join("codex.exe"),
                    l.join("OpenAI").join("Codex").join("codex.exe"),
                ] {
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
                if let Some(p) = search_ext_subpath(
                    &l.join("Programs"),
                    "codex",
                    &["resources\\codex.exe", "codex.exe"],
                ) {
                    return Some(p);
                }
            }
        }

        if name == "claude" {
            for er in &ext_roots {
                if let Some(p) = search_ext_subpath(
                    er,
                    "anthropic.claude-code-",
                    &[
                        "resources\\native-binary\\claude.exe",
                        "resources\\claude.exe",
                        "bin\\claude.exe",
                    ],
                ) {
                    return Some(p);
                }
            }
            if let Some(ref a) = appdata {
                if let Some(p) =
                    search_ext_subpath(&a.join("Claude").join("claude-code"), "", &["claude.exe"])
                {
                    return Some(p);
                }
            }
        }
    }

    None
}

pub(crate) fn build_command(path: &Path) -> Command {
    // Let std handle the special quoting required by Windows batch files.
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub fn provider(agent: &Agent) -> Option<&'static str> {
    match agent.cli_cmd.trim() {
        "codex exec" | "codex exec --full-auto" => Some("codex"),
        "claude -p" | "claude --print" | "claude --print --output-format text" => Some("claude"),
        "gemini -p" => Some("gemini"),
        "agy -p" | "agy --print" => Some("agy"),
        _ => None,
    }
}

pub(crate) fn preset(agent: &Agent) -> Result<(&'static str, PathBuf), String> {
    let name = provider(agent).ok_or("Select a supported CLI preset in local setup")?;
    let path = executable(name).ok_or_else(|| match name {
        "claude" => {
            "Claude Code CLI not found. The desktop app alone cannot answer terminal prompts."
                .into()
        }
        _ => format!("{name} CLI not found. Check Setup and rescan."),
    })?;
    Ok((name, path))
}

pub fn available(agent: &Agent) -> bool {
    preset(agent).is_ok()
}

fn drain(mut pipe: impl Read, keep_tail: bool) -> Vec<u8> {
    if keep_tail {
        // In a stream the final event carries the answer after any tool logs.
        let mut tail = Vec::new();
        let mut chunk = [0u8; 16384];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > 512 * 1024 {
                tail.drain(..256 * 1024);
            }
        }
        return tail;
    }
    let mut bytes = Vec::new();
    let _ = (&mut pipe).take(65536).read_to_end(&mut bytes);
    let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    bytes
}

#[allow(dead_code)]
pub(crate) fn agy_result(events: &str) -> Result<String, String> {
    for line in events.lines().rev() {
        let Ok(event) = crate::json::parse(line) else {
            continue;
        };
        if event.get_str("event").as_deref() != Some("result") {
            continue;
        }
        if let Some(result) = event.get("result") {
            if result.get_bool("is_error") != Some(true) {
                if let Some(text) = result.get_str("response").filter(|s| !s.trim().is_empty()) {
                    return Ok(text);
                }
            }
            let detail = result
                .get_str("response")
                .or_else(|| result.get_str("error"))
                .or_else(|| result.get_str("message"))
                .or_else(|| result.get_str("reason"))
                .filter(|s| !s.trim().is_empty());
            return Err(match detail {
                Some(msg) => format!("Antigravity: {}", memory::truncate_chars(msg.trim(), 400)),
                None => format!(
                    "Antigravity error (run `agy` once in terminal to sign in): {}",
                    memory::truncate_chars(line.trim(), 300)
                ),
            });
        }
    }
    Err("No Antigravity result. Check agy login and CLI version.".into())
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let slice: String = chars[chars.len() - max_chars..].iter().collect();
    format!("...{}", slice.trim_start())
}

pub(crate) fn run_agy(mut cmd: Command, prompt: &str, timeout: Duration) -> Result<String, String> {
    cmd.args([
        "--mode",
        "plan",
        "--disable-slash-commands",
        "--output-format",
        "text",
        "-p",
        prompt,
    ]);
    invoke(cmd, String::new(), timeout)
}

/// Launches the official interactive CLI login flow in a separate terminal window (localhost only).
pub fn launch_login(provider: &str) -> Result<String, String> {
    if !matches!(provider, "claude" | "codex" | "agy" | "gemini") {
        return Err("Unsupported provider".into());
    }
    let path = executable(provider)
        .ok_or_else(|| format!("{provider} CLI not found. Install it first."))?;
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", "start", "sqad login"]).arg(&path);
        if provider == "codex" {
            cmd.arg("login");
        }
        cmd.spawn().map_err(|e| e.to_string())?;
        Ok(format!("Opened {provider} sign-in window"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(format!(
            "Run `{}` in your terminal to sign in",
            path.display()
        ))
    }
}

pub(crate) fn invoke(
    command: Command,
    prompt: String,
    timeout: Duration,
) -> Result<String, String> {
    invoke_inner(command, prompt, timeout, false)
}
pub(crate) fn check_output(command: Command) -> Result<String, String> {
    invoke_inner(command, String::new(), Duration::from_secs(180), true)
}
fn invoke_inner(
    mut command: Command,
    prompt: String,
    timeout: Duration,
    testing: bool,
) -> Result<String, String> {
    let stream_json = command.get_args().any(|arg| arg == "stream-json");
    let mut child = command
        .env_remove("SQAD_PIN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let writer = thread::spawn(move || input.write_all(prompt.as_bytes()));
    let output = thread::spawn(move || drain(stdout, stream_json));
    let errors = thread::spawn(move || drain(stderr, true));
    let start = Instant::now();
    loop {
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "CLI timeout. Check provider sign-in and the project before retrying.".into(),
            );
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !writer.is_finished() || !output.is_finished() || !errors.is_finished() {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let ok = writer.join().is_ok_and(|r| r.is_ok());
            let stdout_bytes = output.join().unwrap_or_default();
            let stderr_bytes = errors.join().unwrap_or_default();
            let message = if status.success() && ok {
                String::from_utf8_lossy(&stdout_bytes).trim().to_owned()
            } else {
                let err_txt = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
                let out_txt = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
                if testing && !out_txt.is_empty() && !err_txt.is_empty() {
                    format!("{out_txt}\n{err_txt}")
                } else if !err_txt.is_empty() && (!testing || out_txt.is_empty()) {
                    err_txt
                } else {
                    out_txt
                }
            };
            if !status.success() || !ok {
                return Err(format!("CLI {status}: {}", tail_chars(&message, 450)));
            }
            if testing {
                return Ok(tail_chars(&message, 350));
            }
            if message.is_empty() {
                return Err("CLI returned no output".into());
            }
            return Ok(message);
        }
        thread::sleep(Duration::from_millis(150));
    }
}

pub fn run_cli(
    agent: &Agent,
    dir: &Path,
    write: bool,
    prompt: &str,
    effort: &str,
) -> Result<String, String> {
    let (name, path) = preset(agent)?;
    if write && !agent.can_write {
        return Err("Agent has no write permission".into());
    }
    let mut cmd = build_command(&path);
    cmd.current_dir(dir).env("SQAD_THINKING_LEVEL", effort);
    match name {
        "codex" => {
            cmd.args([
                "exec",
                "--config",
                "approval_policy=\"never\"",
                "--sandbox",
                if write {
                    "workspace-write"
                } else {
                    "read-only"
                },
                "--effort",
                effort,
                "-",
            ]);
        }
        "claude" => {
            cmd.args(["--print", "--output-format", "text"]);
            if !write {
                cmd.args(["--tools", "Read,Grep,Glob"]);
            }
        }
        "agy" if !write => {}
        "agy" => return Err("Antigravity is configured for read-only review".into()),
        "gemini" => {
            cmd.args(["-p", "Follow the task on stdin."]);
            if !write {
                cmd.args(["--approval-mode", "plan"]);
            }
        }
        _ => return Err("Unsupported CLI".into()),
    }
    let timeout = Duration::from_secs(900);
    if name == "agy" {
        run_agy(cmd, prompt, timeout)
    } else {
        invoke(cmd, prompt.to_owned(), timeout)
    }
}
impl Job {
    fn run(&self, shared: &SharedState) -> Result<String, String> {
        let dir = ensure_worktree(&self.root, self.task.id)?;
        if !memory::validate_files(&dir, &self.task.files).1.is_empty() {
            return Err("Files missing in isolated Git worktree. Check committed HEAD.".into());
        }
        if !self.task.crew.is_empty() {
            return crate::team::run(self, shared, &dir);
        }
        let write = self.task.kind.requires_write();
        let head = git(&dir, &["rev-parse", "HEAD"])?;
        let text = crate::operations::call(
            shared,
            &self.task,
            &self.agent,
            &dir,
            &self.capsule.prompt_text,
            if write { "build" } else { "analysis" },
            write,
        )?;
        let changed = !git(&dir, &["status", "--porcelain", "--untracked-files=normal"])?
            .is_empty()
            || git(&dir, &["rev-parse", "HEAD"])? != head;
        if changed != write {
            return Err(if write {
                "No changes in worktree"
            } else {
                "Read-only job changed worktree"
            }
            .into());
        }
        if write {
            crate::operations::verify(shared, &self.task, &self.agent, &dir)?;
        }
        Ok(text)
    }
}

pub fn finish(st: &mut AppState, id: u32, outcome: Result<String, String>) -> Result<(), String> {
    if !st.running(id) {
        return Err("Stale CLI result".into());
    }
    st.end_job(id);
    st.approval = None;
    if outcome.is_ok() {
        st.ops.forget(id);
    }
    st.event(
        id,
        "",
        if outcome.is_ok() {
            "review_ready"
        } else {
            "blocked"
        },
        outcome.as_deref().unwrap_or_else(|e| e.as_str()),
    );
    st.release_task(id, false);
    let t = st
        .tasks
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or("Unknown job")?;
    t.updated_at = now_hms();
    let (text, kind) = match outcome {
        Ok(text) => {
            t.status = TaskStatus::Review;
            t.blocked_reason.clear();
            t.summary = memory::truncate_chars(&text, 2000);
            if let Some(fact) = text
                .lines()
                .rev()
                .find_map(|l| l.trim().strip_prefix("memory_fact:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                st.facts.push(MemoryFact {
                    id: st.next_fact_id,
                    files: t.files.clone(),
                    source_task: Some(id),
                    text: memory::truncate_chars(fact, 300),
                    tags: vec![],
                    pinned: false,
                    created_at: now_hms(),
                });
                st.next_fact_id += 1;
            }
            (
                format!("Ready for review · .sqad/worktrees/t{id:04}\n{}", text),
                "decision",
            )
        }
        Err(e) => {
            for p in &mut t.plans {
                if matches!(p.status.as_str(), "working" | "waiting") {
                    p.status = "blocked".into()
                }
            }
            t.status = TaskStatus::NeedsOwner;
            t.blocked_reason = e.clone();
            (e, "alert")
        }
    };
    st.push_chat("sqad", "all", Some(id), text, false, kind);
    st.recompute_all_tasks();
    st.save()?;
    st.broadcast();
    Ok(())
}

pub fn start(state: SharedState) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(500));
        let job = {
            let mut st = state.lock().unwrap();
            if st.lan_enabled || !st.config.setup_completed {
                continue;
            }
            if st.pending_job.is_none() {
                if !st.config.live_cli || st.config.paused_all {
                    continue;
                }
                if let Err(e) = st.scheduler_tick() {
                    st.config.paused_all = true;
                    eprintln!("{e}");
                    st.broadcast();
                    continue;
                }
            }
            st.pending_job.take()
        };
        if let Some(job) = job {
            let id = job.task.id;
            let worker = state.clone();
            if let Err(e) = thread::Builder::new().spawn(move || {
                let result = job.run(&worker);
                let mut st = worker.lock().unwrap();
                if let Err(e) = finish(&mut st, id, result) {
                    st.config.paused_all = true;
                    st.broadcast();
                    eprintln!("{e}")
                }
                drop(st);
                crate::operations::notify(&worker);
            }) {
                let _ = finish(&mut state.lock().unwrap(), id, Err(e.to_string()));
            }
        }
    });
}
