use std::fs;
use std::path::Path;
use std::process::Command;

use crate::humor::HumorArena;
use crate::json::Json;
use crate::model::{Agent, ChatMessage, Config, MemoryFact, Task, TaskKind, TaskStatus};
use crate::prompts;

/// Accurate lightweight token estimator for mixed code + Cyrillic/Latin prose.
/// Avoids loading heavy tokenizer weights (0 MB RAM!).
pub fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let est = (ascii_chars as f64 / 3.8) + (non_ascii_chars as f64 / 2.3);
    est.ceil().max(1.0) as u32
}

/// Validates task file paths against the project directory before any agent runs.
pub fn validate_files(project_dir: &Path, files: &[String]) -> (Vec<String>, Vec<String>) {
    let mut valid = Vec::new();
    let mut missing = Vec::new();
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if crate::codeview::resolve(project_dir, trimmed, false).is_ok() {
            valid.push(trimmed.replace('\\', "/"));
        } else {
            missing.push(trimmed.to_string());
        }
    }
    (valid, missing)
}

/// Collects a compact Tier-1 repo index (branch, HEAD, top-level files) in milliseconds.
pub fn build_repo_index(project_dir: &Path, git: &(String, String)) -> String {
    let mut out = String::new();
    let (branch, head) = git;
    out.push_str("# Tier-1 State Index (auto-generated)\n");
    out.push_str(&format!("Branch: {} | HEAD: {}\n", branch, head));

    let mut entries = Vec::new();
    if let Ok(rd) = fs::read_dir(project_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if matches!(
                name.as_str(),
                ".git"
                    | ".sqad"
                    | "node_modules"
                    | "target"
                    | "__pycache__"
                    | ".venv"
                    | "dist"
                    | "build"
            ) {
                continue;
            }
            let suffix = if e.path().is_dir() { "/" } else { "" };
            entries.push(format!("{}{}", name, suffix));
        }
    }
    entries.sort();
    entries.truncate(24);
    if !entries.is_empty() {
        out.push_str("Root: ");
        out.push_str(&entries.join(", "));
        out.push('\n');
    }

    out
}

fn append_recent(out: &mut String, recent_done: &[&Task]) {
    if !recent_done.is_empty() {
        out.push_str("Recent completed (distilled):\n");
        for t in recent_done.iter().take(5) {
            let sum = if t.summary.is_empty() {
                t.title.as_str()
            } else {
                t.summary.as_str()
            };
            out.push_str(&format!(
                "- #{:04} [{}] {}\n",
                t.id,
                t.kind.as_str(),
                truncate_chars(sum, 110)
            ));
        }
    }
}

pub fn git_branch_and_head(project_dir: &Path) -> (String, String) {
    let branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(project_dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "no-git".to_string());

    let head = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(project_dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());

    (branch, head)
}

#[allow(dead_code)]
pub fn has_non_empty_diff(project_dir: &Path, base: &str, head: &str) -> Option<String> {
    let out = Command::new("git")
        .args(["diff", "--stat", &format!("{}..{}", base, head)])
        .current_dir(project_dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[derive(Debug, Clone)]
pub struct PromptCapsule {
    pub tier0_tokens: u32,
    pub tier1_tokens: u32,
    pub tier2_memory_tokens: u32,
    pub tier2_task_tokens: u32,
    pub total_tokens: u32,
    pub naive_tokens: u32,
    pub saved_tokens: u32,
    pub over_budget: bool,
    pub effective_thinking: String,
    pub matched_facts: Vec<u32>,
    pub missing_files: Vec<String>,
    pub prompt_text: String,
}

impl PromptCapsule {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("tier0_tokens", Json::u32(self.tier0_tokens)),
            ("tier1_tokens", Json::u32(self.tier1_tokens)),
            ("tier2_memory_tokens", Json::u32(self.tier2_memory_tokens)),
            ("tier2_task_tokens", Json::u32(self.tier2_task_tokens)),
            ("total_tokens", Json::u32(self.total_tokens)),
            ("naive_tokens", Json::u32(self.naive_tokens)),
            ("saved_tokens", Json::u32(self.saved_tokens)),
            ("over_budget", Json::Bool(self.over_budget)),
            ("effective_thinking", Json::str(&self.effective_thinking)),
            (
                "matched_facts",
                Json::Arr(self.matched_facts.iter().map(|id| Json::u32(*id)).collect()),
            ),
            (
                "missing_files",
                Json::Arr(self.missing_files.iter().map(Json::str).collect()),
            ),
            ("prompt_text", Json::str(&self.prompt_text)),
        ])
    }
}

/// Resolves effective thinking effort: Task override -> Agent override -> Global default -> Smart Auto.
pub fn resolve_thinking(task: &Task, agent: Option<&Agent>, config: &Config) -> &'static str {
    let pick = |s: &str| match s {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        _ => None,
    };
    if let Some(lv) = pick(&task.thinking_level) {
        return lv;
    }
    if let Some(a) = agent {
        if let Some(lv) = pick(&a.thinking_level) {
            return lv;
        }
    }
    if let Some(lv) = pick(&config.default_thinking) {
        return lv;
    }
    // Smart adaptive auto-mode: save tokens on routine work, boost depth on hard/blocked work
    if task.kind == TaskKind::Plan || task.review_round >= 2 || task.depends_on.len() >= 2 {
        "high"
    } else if matches!(
        task.kind,
        TaskKind::Fix | TaskKind::Review | TaskKind::Audit
    ) {
        "medium"
    } else {
        "low"
    }
}

/// Builds a token-lean 3-tier prompt capsule for a specific task.
/// Injects Tier-0 brief + role/banter rules + Tier-1 index + matched facts + 3-level Plan->Sub-plan + agent-browser refs.
#[allow(clippy::too_many_arguments)]
pub fn build_task_capsule(
    project_dir: &Path,
    brief: &str,
    repo_index: &str,
    config: &Config,
    humor: &HumorArena,
    task: &Task,
    agents: &[Agent],
    all_tasks: &[Task],
    chat: &[ChatMessage],
    facts: &[MemoryFact],
) -> PromptCapsule {
    let owner = config.owner_label();
    let assigned_agent = task
        .assignee
        .as_deref()
        .and_then(|aid| agents.iter().find(|a| a.id == aid || a.name == aid));
    let effective_thinking = resolve_thinking(task, assigned_agent, config);
    let thinking_note = match effective_thinking {
        "low" => "fast & concise — minimal reasoning chain, direct minimal patch",
        "medium" => "balanced — verify edge cases cleanly without over-explaining",
        "high" => {
            "deep analysis — check invariants, failure modes, and disprove top hypothesis first"
        }
        "xhigh" => {
            "maximum rigor — exhaustive root-cause, race/state audit, adversarial verification"
        }
        _ => "balanced",
    };
    let tier0 = cap_by_tokens(brief, config.brief_max_tokens);
    let tier0_tokens = estimate_tokens(&tier0);

    let mut recent_done: Vec<&Task> = all_tasks
        .iter()
        .rev()
        .filter(|t| t.status == TaskStatus::Done)
        .collect();
    recent_done.sort_by_key(|t| std::cmp::Reverse(t.completed_seq));
    let mut tier1 = repo_index.to_owned();
    append_recent(&mut tier1, &recent_done);
    let tier1_tokens = estimate_tokens(&tier1);

    // Tier 2A: Relevant distilled memory facts
    let task_haystack = format!(
        "{} {} {}",
        task.title.to_lowercase(),
        task.description.to_lowercase(),
        task.files.join(" ").to_lowercase()
    );
    let mut matched = Vec::new();
    let mut mem_buf = String::new();
    let mut relevant: Vec<_> = facts
        .iter()
        .filter(|f| {
            f.pinned
                || f.source_task == Some(task.id)
                || (f.source_task.is_none() && f.files.is_empty() && f.tags.is_empty())
                || f.files.iter().any(|ff| {
                    task.files.iter().any(|p| {
                        p.replace('\\', "/")
                            .eq_ignore_ascii_case(&ff.replace('\\', "/"))
                    })
                })
                || f.tags.iter().any(|tg| {
                    let low = tg.to_lowercase();
                    !low.is_empty()
                        && task_haystack
                            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                            .any(|word| word == low)
                })
        })
        .collect();
    relevant.sort_by_key(|f| {
        (
            !f.pinned,
            f.source_task != Some(task.id),
            std::cmp::Reverse(f.id),
        )
    });
    for f in relevant {
        let pin = if f.pinned { "[PIN] " } else { "" };
        let entry = format!("- {}#{}: {}\n", pin, f.id, truncate_chars(&f.text, 400));
        if estimate_tokens(&mem_buf) + estimate_tokens(&entry) <= config.max_prompt_tokens / 5 {
            matched.push(f.id);
            mem_buf.push_str(&entry);
        }
    }
    if !mem_buf.is_empty() {
        mem_buf.insert_str(0, "# Tier-2 Relevant Memory Facts\n");
    }
    let tier2_memory_tokens = estimate_tokens(&mem_buf);

    // Tier 2B: Task capsule with 3-level Plans -> Sub-plans, agent-browser & thread slice
    let (valid_files, missing_files) = validate_files(project_dir, &task.files);
    let task_buf = if !task.crew.is_empty() {
        // A team stage receives a separate role and a single instruction at run time.
        format!(
            "Task #{}: {}\nOwner instructions: {}\nFiles: {}\n",
            task.id,
            task.description,
            task.owner_note,
            valid_files.join(", ")
        )
    } else {
        let mut task_buf = prompts::CORE_PROMPT.replace("{owner}", owner);
        let role = match task.kind {
            TaskKind::Review => prompts::CRITIC_PROMPT,
            TaskKind::Audit => prompts::AUDITOR_PROMPT,
            _ => prompts::BUILDER_PROMPT,
        }
        .replace("{owner}", owner)
        .replace("2-round", &format!("{}-round", task.max_review_rounds))
        .replace(
            "After 2 rounds",
            &format!("After {} rounds", task.max_review_rounds),
        );
        task_buf.push_str(&format!("\n{}\n", role));
        if let Some(a) = assigned_agent {
            task_buf.push_str(&format!("Assigned role: {}\n", a.role));
        }
        task_buf.push_str(&format!(
        "# Task #{:04} [{} | mode: {} | think: {} | round {}/{} | owner: {}]\nTitle: {}\nThinking Effort: {} ({})\n",
        task.id,
        task.kind.as_str(),
        task.mode,
        effective_thinking,
        task.review_round,
        task.max_review_rounds,
        owner,
        task.title,
        effective_thinking.to_uppercase(),
        thinking_note
    ));
        if !task.description.is_empty() {
            task_buf.push_str(&format!("Goal: {}\n", task.description));
        }
        if !task.depends_on.is_empty() {
            let deps: Vec<String> = task
                .depends_on
                .iter()
                .map(|d| format!("#{:04}", d))
                .collect();
            task_buf.push_str(&format!("Depends on: {}\n", deps.join(", ")));
        }
        if !task.owner_note.is_empty() {
            task_buf.push_str(&format!(
                "DIRECTIVE FROM {} (highest priority): {}\n",
                owner, task.owner_note
            ));
        }

        // 3-Level Plan -> Sub-plan hierarchy
        if !task.plans.is_empty() {
            task_buf.push_str("Plan -> Sub-plan:\n");
            for p in &task.plans {
                task_buf.push_str(&format!("  {}. [{}] {}\n", p.id, p.status, p.title));
                for sp in &p.subplans {
                    let mark = if sp.done { "x" } else { " " };
                    task_buf.push_str(&format!(
                        "     - [{}] {}.{}: {}\n",
                        mark, p.id, sp.id, sp.title
                    ));
                }
            }
        }

        if !valid_files.is_empty() {
            task_buf.push_str("Validated files:\n");
            for f in &valid_files {
                let size_hint = fs::metadata(project_dir.join(f))
                    .map(|m| format!(" ({} B)", m.len()))
                    .unwrap_or_default();
                task_buf.push_str(&format!("- {}{}\n", f, size_hint));
            }
        }
        if !missing_files.is_empty() {
            task_buf.push_str("BLOCKED - missing paths (do not guess):\n");
            for m in &missing_files {
                task_buf.push_str(&format!("- {}\n", m));
            }
        }

        if task.use_browser && config.agent_browser_default {
            let ab = prompts::AGENT_BROWSER_PROMPT.replace("{task_id}", &format!("{:04}", task.id));
            task_buf.push_str(&ab);
            task_buf.push('\n');
        }

        // Compact protocol + learned Humor Arena taste directive (0 AI-slop)
        task_buf.push_str(&format!(
        "Protocol: separate [VERIFIED]/[CODE]/[HYPOTHESIS]; address user as '{}'; output 1-line `memory_fact`.\n{}\n",
        owner,
        humor.capsule_hint(&config.banter_level)
    ));

        let thread_msgs: Vec<&ChatMessage> = chat
            .iter()
            .rev()
            .filter(|m| {
                m.task_id == Some(task.id) || (m.task_id.is_none() && m.is_owner && m.to == "all")
            })
            .take(3)
            .collect();
        if !thread_msgs.is_empty() {
            task_buf.push_str("Thread context (last 3):\n");
            for m in thread_msgs.into_iter().rev() {
                task_buf.push_str(&format!(
                    "- [{}] {}: {}\n",
                    m.ts,
                    m.from,
                    truncate_chars(&m.text, 220)
                ));
            }
        }

        task_buf
    };
    let tier2_task_tokens = estimate_tokens(&task_buf);

    let mut prompt_text = String::new();
    if !tier0.is_empty() {
        prompt_text.push_str(&tier0);
        prompt_text.push_str("\n\n");
    }
    prompt_text.push_str(&tier1);
    prompt_text.push('\n');
    if !mem_buf.is_empty() {
        prompt_text.push_str(&mem_buf);
        prompt_text.push('\n');
    }
    prompt_text.push_str(&task_buf);

    let total_tokens = estimate_tokens(&prompt_text);

    let all_chat_tokens: u32 = chat.iter().map(|m| estimate_tokens(&m.text) + 8).sum();
    let all_tasks_tokens: u32 = all_tasks
        .iter()
        .map(|t| estimate_tokens(&t.title) + estimate_tokens(&t.description) + 18)
        .sum();
    let all_facts_tokens: u32 = facts.iter().map(|f| estimate_tokens(&f.text) + 6).sum();
    let naive_tokens = (tier0_tokens + all_chat_tokens + all_tasks_tokens + all_facts_tokens + 750)
        .max(total_tokens);
    let saved_tokens = naive_tokens.saturating_sub(total_tokens);

    PromptCapsule {
        tier0_tokens,
        tier1_tokens,
        tier2_memory_tokens,
        tier2_task_tokens,
        total_tokens,
        naive_tokens,
        saved_tokens,
        over_budget: total_tokens > config.max_prompt_tokens,
        effective_thinking: effective_thinking.into(),
        matched_facts: matched,
        missing_files,
        prompt_text,
    }
}

pub fn cap_by_tokens(text: &str, max_tokens: u32) -> String {
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let marker = "\n...[trimmed]";
    if estimate_tokens(marker) > max_tokens {
        return String::new();
    }
    let mut low = 0;
    let mut high = text.len();
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let prefix = &text[..text.floor_char_boundary(mid)];
        if estimate_tokens(prefix) + estimate_tokens(marker) <= max_tokens {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    format!("{}{}", &text[..text.floor_char_boundary(low)], marker)
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        format!("{}…", out)
    } else {
        out
    }
}
