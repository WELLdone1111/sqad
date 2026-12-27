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

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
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

fn ensure_worktree(project: &Path, id: u32) -> Result<PathBuf, String> {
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
    if codeview::is_link(&path)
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

fn executable(name: &str) -> Option<PathBuf> {
    let filename = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&filename))
        .find(|p| p.is_file())
}

fn preset(agent: &Agent) -> Result<(&str, PathBuf), String> {
    let name = match agent.cli_cmd.trim() {
        "codex exec" | "codex exec --full-auto" => "codex",
        "claude -p" | "claude --print" | "claude --print --output-format text" => "claude",
        "gemini -p" => "gemini",
        _ => return Err("Select a supported CLI preset in local setup".into()),
    };
    Ok((
        name,
        executable(name).ok_or_else(|| format!("{name} executable not found in PATH"))?,
    ))
}

pub fn available(agent: &Agent) -> bool {
    preset(agent).is_ok()
}

fn drain(mut pipe: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = (&mut pipe).take(65536).read_to_end(&mut bytes);
    let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    bytes
}

fn invoke(mut command: Command, prompt: String, timeout: Duration) -> Result<String, String> {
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
    let output = thread::spawn(move || drain(stdout));
    let errors = thread::spawn(move || drain(stderr));
    let start = Instant::now();
    loop {
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("CLI timeout. Check the worktree before retrying.".into());
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !writer.is_finished() || !output.is_finished() || !errors.is_finished() {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let ok = writer.join().is_ok_and(|r| r.is_ok());
            let bytes = if status.success() && ok {
                output.join()
            } else {
                errors.join()
            }
            .unwrap_or_default();
            let message = String::from_utf8_lossy(&bytes).trim().to_owned();
            if !status.success() || !ok {
                return Err(format!(
                    "CLI {status}: {}",
                    memory::truncate_chars(&message, 400)
                ));
            }
            if message.is_empty() {
                return Err("CLI returned no output".into());
            }
            return Ok(message);
        }
        thread::sleep(Duration::from_millis(150));
    }
}

impl Job {
    fn run(&self) -> Result<String, String> {
        let (name, path) = preset(&self.agent)?;
        let write = self.task.kind.requires_write();
        if write && !self.agent.can_write {
            return Err("Agent has no write permission".into());
        }
        let dir = ensure_worktree(&self.root, self.task.id)?;
        if !memory::validate_files(&dir, &self.task.files).1.is_empty() {
            return Err("Files missing in isolated Git worktree. Check committed HEAD.".into());
        }
        let head = git(&dir, &["rev-parse", "HEAD"])?;
        let mut cmd = Command::new(path);
        cmd.current_dir(&dir)
            .env("SQAD_THINKING_LEVEL", &self.capsule.effective_thinking);
        match name {
            "codex" => {
                cmd.args([
                    "exec",
                    "--sandbox",
                    if write {
                        "workspace-write"
                    } else {
                        "read-only"
                    },
                    "--effort",
                    &self.capsule.effective_thinking,
                    "-",
                ]);
            }
            "claude" => {
                cmd.args(["--print", "--output-format", "text"]);
                if !write {
                    cmd.args(["--tools", "Read,Grep,Glob"]);
                }
            }
            "gemini" => {
                cmd.args(["-p", "Follow the task on stdin."]);
                if !write {
                    cmd.args(["--approval-mode", "plan"]);
                }
            }
            _ => return Err("Unsupported CLI".into()),
        }
        let text = invoke(
            cmd,
            self.capsule.prompt_text.clone(),
            Duration::from_secs(900),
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
        Ok(text)
    }
}

pub fn finish(st: &mut AppState, id: u32, outcome: Result<String, String>) -> Result<(), String> {
    if st.active_job != Some(id) {
        return Err("Stale CLI result".into());
    }
    st.active_job = None;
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
                format!("Ready for review · .sqad/worktrees/t{id:04}\n{}", t.summary),
                "decision",
            )
        }
        Err(e) => {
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
            if !st.config.setup_completed || st.config.paused_all {
                continue;
            }
            if st.pending_job.is_none() {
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
            let result = job.run();
            let mut st = state.lock().unwrap();
            if let Err(e) = finish(&mut st, job.task.id, result) {
                st.config.paused_all = true;
                st.broadcast();
                eprintln!("{e}");
            }
        }
    });
}
