use crate::{
    memory,
    model::Agent,
    runner,
    store::{AppState, SharedState},
};
use std::{path::PathBuf, thread, time::Duration};

pub struct Reply {
    agent: Agent,
    project: PathBuf,
    prompt: String,
    owner: String,
    task: Option<u32>,
    effort: String,
}

pub fn address(text: &str, to: &str) -> (String, bool) {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    let token = if first
        .strip_prefix('#')
        .is_some_and(|s| s.parse::<u32>().is_ok())
    {
        words.next().unwrap_or_default()
    } else {
        first
    };
    if let Some(name) = token.strip_prefix('@') {
        let name = name.trim_end_matches([',', ':', '?', '!']).to_lowercase();
        return match name.as_str() {
            "all" | "усім" | "всім" => ("all".into(), true),
            "astra" | "астра" | "астро" => ("codex".into(), false),
            "claude" | "клод" | "клоде" => ("claude".into(), false),
            "neon" | "неон" => ("gemini".into(), false),
            "agy" | "antigravity" | "антігравіті" => ("antigravity".into(), false),
            _ => (name, false),
        };
    }
    let clean = token.trim_end_matches([',', ':', '?', '!']).to_lowercase();
    match clean.as_str() {
        "клод" | "клоде" | "claude" => ("claude".into(), false),
        "астра" | "астро" | "astra" => ("codex".into(), false),
        "неон" | "neon" => ("gemini".into(), false),
        "антігравіті" | "antigravity" | "agy" => ("antigravity".into(), false),
        _ => (to.into(), false),
    }
}

fn eligible(st: &AppState, a: &Agent) -> bool {
    !matches!(
        a.status.as_str(),
        "sleeping" | "break" | "cooldown" | "paused"
    ) && !st.chat_pending.contains(&a.id)
        && !(st.active_job.is_some() && st.active_job == a.current_task)
}

fn context(st: &AppState, agent: &Agent, task: Option<u32>, msg: &str) -> String {
    let mut recent = st
        .chat
        .iter()
        .rev()
        .filter(|m| {
            m.task_id == task
                && ((m.is_owner && (m.to == agent.id || m.to == "all"))
                    || (!m.is_owner && m.from == agent.name && m.kind == "chat"))
        })
        .take(6)
        .map(|m| format!("{}: {}", m.from, memory::truncate_chars(&m.text, 240)))
        .collect::<Vec<_>>();
    recent.reverse();
    let tasks = st
        .tasks
        .iter()
        .filter(|t| task == Some(t.id))
        .map(|t| {
            format!(
                "#{:04} [{}] {}",
                t.id,
                t.status.as_str(),
                memory::truncate_chars(&t.title, 160)
            )
        })
        .collect::<String>();
    format!("{}\n\nYou are {} ({}) replying in sqad Team Chat to {}. Tone: {}. Reply directly in the language of the latest message. Keep the answer concise. Read only, do not change any files.\nTask: {}\nRecent chat:\n{}\nLatest message from {}: {}\nWrite only your direct chat reply.",
        memory::cap_by_tokens(&st.brief,st.config.brief_max_tokens),agent.name,agent.role,st.config.owner_label(), st.config.banter_level, tasks,recent.join("\n"),st.config.owner_label(),msg)
}

// Called under the state mutex before adding the new message to history.
pub fn prepare(
    st: &AppState,
    to: &str,
    all: bool,
    task: Option<u32>,
    msg: &str,
) -> Result<Vec<Reply>, String> {
    if st.lan_enabled || !st.config.setup_completed {
        return Err("Finish local setup to enable AI chat.".into());
    }
    let configured =
        |a: &&Agent| runner::provider(a).is_some_and(|p| st.env_tools.get_bool(p) == Some(true));
    let mut targets: Vec<&Agent> = Vec::new();
    if to != "all" {
        let a = st
            .agents
            .iter()
            .find(|a| a.id == to || a.name.eq_ignore_ascii_case(to))
            .or_else(|| {
                st.agents.iter().find(|a| {
                    runner::provider(a) == Some(if to == "antigravity" { "agy" } else { to })
                })
            })
            .ok_or_else(|| format!("Unknown agent @{to}. Check Setup."))?;
        if !configured(&a) {
            return Err(if runner::provider(a) == Some("claude") {
                "Claude Code CLI not found. Claude Desktop alone cannot answer here. Try @codex or @antigravity.".into()
            } else {
                format!("{} CLI unavailable. Rescan in Setup.", a.name)
            });
        }
        if !eligible(st, a) {
            return Err(format!("{} is busy or resting. Try again later.", a.name));
        }
        targets.push(a);
    } else if all {
        targets.extend(
            st.agents
                .iter()
                .filter(configured)
                .filter(|a| eligible(st, a)),
        );
    } else {
        let assignee = st
            .tasks
            .iter()
            .find(|t| Some(t.id) == task)
            .and_then(|t| t.assignee.as_deref());
        if let Some(a) = st
            .agents
            .iter()
            .filter(configured)
            .filter(|a| eligible(st, a))
            .min_by_key(|a| {
                if assignee == Some(a.id.as_str()) || assignee == Some(a.name.as_str()) {
                    0
                } else if runner::provider(a) == Some("codex") {
                    1
                } else {
                    2
                }
            })
        {
            targets.push(a);
        }
    }
    if targets.is_empty() {
        return Err(
            "No available agent. Check CLI detection in Setup, or wait for the current reply."
                .into(),
        );
    }
    if targets.len() + st.chat_pending.len() > 4 {
        return Err("Up to four simultaneous replies. Mention one agent.".into());
    }
    targets
        .into_iter()
        .map(|a| {
            let prompt = context(st, a, task, msg);
            if memory::estimate_tokens(&prompt) > st.config.max_prompt_tokens {
                return Err("Chat prompt exceeds the token budget. Shorten your message.".into());
            }
            let effort = match a.thinking_level.as_str() {
                "low" | "medium" | "high" | "xhigh" => a.thinking_level.as_str(),
                _ => match st.config.default_thinking.as_str() {
                    "low" | "medium" | "high" | "xhigh" => st.config.default_thinking.as_str(),
                    _ => "low",
                },
            };
            Ok(Reply {
                agent: a.clone(),
                project: st.project_dir.clone(),
                task,
                prompt,
                owner: st.config.owner_label().into(),
                effort: effort.into(),
            })
        })
        .collect()
}

impl Reply {
    pub fn id(&self) -> &str {
        &self.agent.id
    }
    fn run(&self) -> Result<String, String> {
        let (name, path) = runner::preset(&self.agent)?;
        let mut cmd = runner::build_command(&path);
        cmd.current_dir(&self.project)
            .env("SQAD_THINKING_LEVEL", &self.effort);
        let timeout = Duration::from_secs(120);
        match name {
            "codex" => {
                cmd.args([
                    "exec",
                    "--config",
                    "approval_policy=\"never\"",
                    "--sandbox",
                    "read-only",
                    "--ephemeral",
                    "--effort",
                    &self.effort,
                    "-",
                ]);
            }
            "claude" => {
                cmd.args([
                    "--print",
                    "--output-format",
                    "text",
                    "--tools",
                    "Read,Grep,Glob",
                ]);
            }
            "gemini" => {
                cmd.args([
                    "-p",
                    "Reply concisely to the chat prompt on stdin.",
                    "--approval-mode",
                    "plan",
                ]);
            }
            "agy" => return runner::run_agy(cmd, &self.prompt, timeout),
            _ => return Err("Unsupported CLI".into()),
        }
        runner::invoke(cmd, self.prompt.clone(), timeout)
    }

    pub fn start(self, state: SharedState) {
        let id = self.agent.id.clone();
        let task = self.task;
        let shared = state.clone();
        let spawn = thread::Builder::new().spawn(move || {
            let result = self.run();
            let mut st = shared.lock().unwrap();
            st.chat_pending.retain(|p| p != &self.agent.id);
            let (from, text, kind) = match result {
                Ok(text) => (self.agent.name, memory::truncate_chars(&text, 1800), "chat"),
                Err(error) => (
                    "sqad".into(),
                    format!("{}: {}", self.agent.name, error),
                    "alert",
                ),
            };
            st.push_chat(from, self.owner, self.task, text, false, kind);
            if let Err(error) = st.save() {
                eprintln!("{error}");
            }
            st.broadcast();
        });
        if let Err(e) = spawn {
            let mut st = state.lock().unwrap();
            st.chat_pending.retain(|p| p != &id);
            st.push_chat(
                "sqad",
                "all",
                task,
                format!("Cannot start {id}: {e}"),
                false,
                "alert",
            );
            st.broadcast();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_history_to_task_and_agent() {
        let dir = std::env::temp_dir().join(format!(
            "sqad_chat_{}_{}",
            std::process::id(),
            crate::store::now_unix()
        ));
        std::fs::create_dir(&dir).unwrap();
        let shared = AppState::open(dir.clone(), false).unwrap();
        {
            let mut st = shared.lock().unwrap();
            st.push_chat("O", "codex", Some(1), "unrelated-thread", true, "decision");
            st.push_chat("O", "claude", Some(2), "other-recipient", true, "decision");
            st.push_chat("O", "codex", Some(2), "same-task", true, "decision");
            let prompt = context(&st, &st.agents[1], Some(2), "last-msg");
            assert!(prompt.contains("same-task"));
            assert!(!prompt.contains("unrelated-thread") && !prompt.contains("other-recipient"));
            assert_eq!(prompt.matches("last-msg").count(), 1);
        }
        drop(shared);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
