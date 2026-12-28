use crate::codeview;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::humor::HumorArena;
use crate::json::{self, Json};
use crate::memory::{self, PromptCapsule};
use crate::model::{
    default_plans_for_kind, normalize_thinking, Agent, ChatMessage, Config, MemoryFact, PlanStep,
    SubAgent, SubPlan, Task, TaskKind, TaskStatus,
};
use crate::netinfo::{self, NetEndpoint};
use crate::prompts;

/// Measures live process working-set RAM in tenths of MB (0 external dependencies).
#[cfg(target_os = "windows")]
pub fn process_ram_mb_x10() -> u32 {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmemcounters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    unsafe {
        let mut pmc = std::mem::zeroed::<ProcessMemoryCounters>();
        pmc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
            return ((pmc.working_set_size as f64 / (1024.0 * 1024.0)) * 10.0).round() as u32;
        }
    }
    55
}

#[cfg(not(target_os = "windows"))]
pub fn process_ram_mb_x10() -> u32 {
    if let Ok(statm) = fs::read_to_string("/proc/self/statm") {
        if let Some(rss_pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
        {
            let bytes = rss_pages * 4096;
            return ((bytes as f64 / (1024.0 * 1024.0)) * 10.0).round() as u32;
        }
    }
    55
}

pub struct AppState {
    pub project_dir: PathBuf,
    pub sqad_dir: PathBuf,
    pub browser_installed: bool,
    pub env_tools: Json,
    pub lan_enabled: bool,
    pub listen_port: u16,
    pub phone: Option<crate::phone::Link>,
    pub phone_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub access_pin: String,
    pub net_endpoints: Vec<NetEndpoint>,
    pub config: Config,
    pub brief: String,
    pub humor: HumorArena,
    pub agents: Vec<Agent>,
    pub tasks: Vec<Task>,
    pub chat: Vec<ChatMessage>,
    pub facts: Vec<MemoryFact>,
    pub next_task_id: u32,
    pub next_msg_id: u64,
    pub next_fact_id: u32,
    pub subscribers: Vec<SyncSender<()>>,
    pub auth: crate::http::Auth,
    pub git: (String, String),
    pub repo_index: String,
    pub approval: Option<crate::coordination::Approval>,
    pub ops: crate::operations::Operations,
    pub active_job: Option<u32>,
    pub pending_job: Option<crate::runner::Job>,
    pub chat_live: bool,
    pub chat_pending: Vec<String>,
    _lock: Option<fs::File>,
    project_guard: Option<crate::workspace::ProjectGuard>,
    brief_on_disk: bool,
    pub generation: u32,
    pub notes: crate::workspace::Notes,
    pub overview: Json,
    pub roles: crate::team::Roles,
    pub usage: Vec<crate::team::Usage>,
}

pub type SharedState = Arc<Mutex<AppState>>;

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_hms() -> String {
    let secs = now_unix();
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    let (y, mo, d) = civil_from_days(days);
    format!("{:02}.{:02}.{:04} {:02}:{:02}:{:02}Z", d, mo, y, h, m, s)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

impl AppState {
    pub fn open(project_dir: PathBuf, live_cli: bool) -> Result<SharedState, String> {
        let project_dir = project_dir.canonicalize().map_err(|e| e.to_string())?;
        let sqad_dir = project_dir.join(".sqad");
        let guard = crate::workspace::guard(&project_dir)?;
        check_storage(&sqad_dir)?;
        let lock_path = sqad_dir.join("instance.lock");
        check_storage(&lock_path)?;
        let lock = if lock_path.exists() {
            Some(lock_file(&lock_path, false)?)
        } else {
            None
        };
        let env_tools = prompts::detect_environment();
        let browser_installed = env_tools.get_bool("agent_browser").unwrap_or(false);

        let project_name = project_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Workspace")
            .to_string();

        let state_path = sqad_dir.join("state.json");
        let brief_path = sqad_dir.join("brief.md");

        let default_brief = format!(
            "# Project Brief: {}\n\
             - Decompose every task into Plan -> Sub-plan before touching code.\n\
             - Separate [VERIFIED], [CODE], and [HYPOTHESIS]. Disprove own top finding first.\n\
             - Independent cross-review required (author != reviewer). Escalate at the task review limit.\n\
             - Use the configured browser tool when enabled for a UI task.\n\
             - Output 1-line memory_fact after every completed task.\n",
            project_name
        );

        let saved = read_storage(&state_path)?;
        let parsed = if let Some(raw) = &saved {
            let data = json::parse(raw)
                .map_err(|e| format!("Refusing to overwrite invalid state.json: {e}"))?;
            validate_state(&data)?;
            Some(data)
        } else {
            None
        };
        let saved_brief = read_storage(&brief_path)?;
        let brief = saved_brief.clone().unwrap_or(default_brief);
        let interrupted = parsed.as_ref().and_then(|v| v.get_u32("running_cli"));
        let mut st = if let Some(data) = &parsed {
            Self::from_json(
                project_dir,
                sqad_dir,
                browser_installed,
                env_tools,
                brief,
                data,
            )
        } else {
            Self::default_state(
                project_dir,
                sqad_dir,
                browser_installed,
                env_tools,
                project_name,
                brief,
            )
        };
        // Discard obsolete built-in guidance from earlier versions, never user-authored notes.
        for fact in &mut st.facts {
            if fact.id==1 && fact.text=="Circuit breaker: max 2 review rounds per task; 3rd return automatically escalates to Owner." {
                fact.text="Escalate unresolved work at the review limit of the current task.".into();
            }
            if fact.id==2 && fact.text=="Use 3-tier capsule + vercel-labs/agent-browser (@e1/@e2 snapshots) to cut token burn by ~85%." {
                fact.text="Use the scoped task capsule and report verifiable results.".into();
            }
        }
        let mut old: Vec<u32> = interrupted.into_iter().collect();
        if let Some(v) = parsed.as_ref() {
            if let Some(o) = v.get("operations") {
                st.ops.restore(o)
            }
            if let Some(list) = v.get("running_extra").and_then(Json::as_arr) {
                old.extend(list.iter().filter_map(Json::as_u32))
            }
        }
        for id in old {
            st.release_task(id, false);
            if let Some(t) = st.tasks.iter_mut().find(|t| t.id == id) {
                t.status = TaskStatus::NeedsOwner;
                t.blocked_reason = "Interrupted CLI run. Check worktree before requeue.".into();
            }
        }
        if let Some(rows) = parsed
            .as_ref()
            .and_then(|v| v.get("usage"))
            .and_then(Json::as_arr)
        {
            st.usage = rows.iter().filter_map(crate::team::Usage::parse).collect();
        }
        if let Some(roles) = parsed.as_ref().and_then(|data| data.get("roles")) {
            st.roles = crate::team::Roles::parse(roles)?
        }
        st.project_guard = Some(guard);
        st._lock = lock;
        st.brief_on_disk = saved_brief.is_some();
        st.notes.refresh(&st.project_dir);
        st.overview = crate::team::overview(&st.project_dir);
        st.git = memory::git_branch_and_head(&st.project_dir);
        st.repo_index = memory::build_repo_index(&st.project_dir, &st.git);
        st.config.live_cli = live_cli;
        for a in &mut st.agents {
            if a.status == "working"
                && a.current_task.is_none()
                && a.activity == "Відповідає в чат..."
            {
                a.status = "idle".into();
                a.activity.clear();
                a.started_at = None;
            }
        }
        st.add_antigravity();
        if live_cli {
            st.config.paused_all = true;
        }
        st.recompute_all_tasks();
        if interrupted.is_some() {
            st.save()?;
        }
        Ok(Arc::new(Mutex::new(st)))
    }

    pub fn prepare_local(&mut self) {
        if self.config.owner_name.trim().is_empty() {
            self.config.owner_name = "Director".into();
        }
        self.config.setup_completed = true;
    }

    pub fn disconnect_phone(&mut self) {
        if let Some(signal) = self.phone_stop.take() {
            signal.store(true, std::sync::atomic::Ordering::Release);
        }
        self.phone = None;
        self.auth = Default::default();
        self.access_pin.clear();
        self.broadcast();
    }

    pub fn can_switch(&self) -> Result<(), String> {
        if self.phone.is_some() {
            return Err("Disconnect the phone before switching projects".into());
        }
        if self.lan_enabled {
            return Err("Local mode required".into());
        }
        if self.active_job.is_some() || self.pending_job.is_some() || !self.chat_pending.is_empty()
        {
            return Err("Wait for the current task or replies to finish".into());
        }
        if self.config.live_cli && !self.config.paused_all {
            return Err("Pause the automatic queue before switching projects".into());
        }
        Ok(())
    }

    pub fn switch_project(&mut self, path: PathBuf) -> Result<(), String> {
        self.can_switch()?;
        if !path.is_dir() {
            return Err("Choose an existing folder".into());
        }
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        if path == self.project_dir {
            return Ok(());
        }
        let state = Self::open(path, false)?;
        let mut next = Arc::try_unwrap(state)
            .map_err(|_| "Busy workspace")?
            .into_inner()
            .map_err(|_| "Cannot load workspace")?;
        next.prepare_local();
        next.listen_port = self.listen_port;
        next.generation = self.generation.wrapping_add(1);
        next.subscribers = std::mem::take(&mut self.subscribers);
        *self = next;
        self.broadcast();
        Ok(())
    }

    pub fn select_notes(&mut self, paths: Vec<String>) -> Result<(), String> {
        self.notes.select(&self.project_dir, paths)?;
        self.recompute_all_tasks();
        self.broadcast();
        Ok(())
    }
    pub fn refresh_notes(&mut self) {
        if self.notes.refresh(&self.project_dir) {
            self.recompute_all_tasks();
            self.broadcast();
        }
    }

    fn default_state(
        project_dir: PathBuf,
        sqad_dir: PathBuf,
        browser_installed: bool,
        env_tools: Json,
        project_name: String,
        brief: String,
    ) -> Self {
        let ts = now_hms();
        let agents = vec![
            Agent {
                id: "claude".into(),
                name: "Claude".into(),
                gender: "male".into(),
                role: "Planner".into(),
                cli_cmd: "claude -p".into(),
                thinking_level: "inherit".into(),
                color: "#d6a85c".into(),
                status: "idle".into(),
                activity: String::new(),
                can_write: true,
                current_task: None,
                started_at: None,
                cooldown_until: None,
                cooldown_reason: String::new(),
                tasks_done: 0,
                tokens_used: 0,
                tokens_saved: 0,
                subagents: Vec::new(),
            },
            Agent {
                id: "codex".into(),
                name: "Codex".into(),
                gender: "female".into(),
                role: "Developer".into(),
                cli_cmd: "codex exec".into(),
                thinking_level: "inherit".into(),
                color: "#8fae7f".into(),
                status: "idle".into(),
                activity: String::new(),
                can_write: true,
                current_task: None,
                started_at: None,
                cooldown_until: None,
                cooldown_reason: String::new(),
                tasks_done: 0,
                tokens_used: 0,
                tokens_saved: 0,
                subagents: Vec::new(),
            },
            Agent {
                id: "gemini".into(),
                name: "Gemini".into(),
                gender: "female".into(),
                role: "UX Auditor".into(),
                cli_cmd: "gemini -p".into(),
                thinking_level: "inherit".into(),
                color: "#7d9bb5".into(),
                status: "idle".into(),
                activity: String::new(),
                can_write: false,
                current_task: None,
                started_at: None,
                cooldown_until: None,
                cooldown_reason: String::new(),
                tasks_done: 0,
                tokens_used: 0,
                tokens_saved: 0,
                subagents: Vec::new(),
            },
        ];

        let facts = vec![
            MemoryFact {
                id: 1,
                tags: vec!["review".into(), "guardrail".into()],
                files: vec![],
                text: "Use the review limit from the current task. Escalate unresolved work to the owner.".into(),
                source_task: None,
                created_at: ts.clone(),
                pinned: true,
            },
            MemoryFact {
                id: 2,
                tags: vec!["tokens".into(), "memory".into(), "browser".into()],
                files: vec![],
                text: "Use the scoped task capsule and report verifiable results.".into(),
                source_task: None,
                created_at: ts.clone(),
                pinned: true,
            },
        ];

        let chat = vec![ChatMessage {
            id: 1,
            ts: ts.clone(),
            from: "sqad".into(),
            to: "all".into(),
            task_id: None,
            text: format!("Workspace '{}' ready.", project_name),
            is_owner: false,
            image: false,
            kind: "system".into(),
        }];

        AppState {
            project_dir,
            sqad_dir,
            browser_installed,
            env_tools,
            lan_enabled: false,
            listen_port: 4747,
            phone: None,
            phone_stop: None,
            access_pin: String::new(),
            net_endpoints: Vec::new(),
            config: Config {
                project_name,
                owner_name: String::new(), // triggers first-run setup wizard!
                setup_completed: false,
                default_thinking: "auto".into(),
                banter_level: "spicy".into(),
                agent_browser_default: true,
                max_review_rounds: 2,
                max_prompt_tokens: 4500,
                brief_max_tokens: 450,
                paused_all: false,
                live_cli: false,
            },
            brief,
            humor: HumorArena::default_new(),
            agents,
            tasks: Vec::new(),
            chat,
            facts,
            next_task_id: 1,
            next_msg_id: 2,
            next_fact_id: 3,
            subscribers: Vec::new(),
            auth: Default::default(),
            git: Default::default(),
            repo_index: String::new(),
            approval: None,
            ops: Default::default(),
            active_job: None,
            pending_job: None,
            chat_live: false,
            chat_pending: Vec::new(),
            _lock: None,
            project_guard: None,
            brief_on_disk: false,
            generation: 1,
            notes: Default::default(),
            overview: Json::Null,
            roles: Default::default(),
            usage: vec![],
        }
    }

    fn from_json(
        project_dir: PathBuf,
        sqad_dir: PathBuf,
        browser_installed: bool,
        env_tools: Json,
        brief: String,
        v: &Json,
    ) -> Self {
        let config = v.get("config").map(Config::from_json).unwrap_or(Config {
            project_name: "Workspace".into(),
            owner_name: String::new(),
            setup_completed: false,
            default_thinking: "auto".into(),
            banter_level: "spicy".into(),
            agent_browser_default: true,
            max_review_rounds: 2,
            max_prompt_tokens: 4500,
            brief_max_tokens: 450,
            paused_all: false,
            live_cli: false,
        });
        let agents = v
            .get("agents")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(Agent::from_json).collect())
            .unwrap_or_default();
        let tasks = v
            .get("tasks")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(Task::from_json).collect())
            .unwrap_or_default();
        let chat = v
            .get("chat")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(ChatMessage::from_json).collect())
            .unwrap_or_default();
        let facts = v
            .get("facts")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(MemoryFact::from_json).collect())
            .unwrap_or_default();

        let next_task_id = v.get_u32("next_task_id").unwrap_or(1);
        let next_msg_id = v.get_u64("next_msg_id").unwrap_or(1);
        let next_fact_id = v.get_u32("next_fact_id").unwrap_or(1);

        let humor = v
            .get("humor")
            .map(HumorArena::from_json)
            .unwrap_or_else(HumorArena::default_new);

        AppState {
            project_dir,
            sqad_dir,
            browser_installed,
            env_tools,
            lan_enabled: false,
            listen_port: 4747,
            phone: None,
            phone_stop: None,
            access_pin: String::new(),
            net_endpoints: Vec::new(),
            config,
            brief,
            humor,
            agents,
            tasks,
            chat,
            facts,
            next_task_id,
            next_msg_id,
            next_fact_id,
            subscribers: Vec::new(),
            auth: Default::default(),
            git: Default::default(),
            repo_index: String::new(),
            approval: None,
            ops: Default::default(),
            active_job: None,
            pending_job: None,
            chat_live: false,
            chat_pending: Vec::new(),
            _lock: None,
            project_guard: None,
            brief_on_disk: false,
            generation: 1,
            notes: Default::default(),
            overview: Json::Null,
            roles: Default::default(),
            usage: vec![],
        }
    }

    fn agent_id(&self, value: &str) -> Result<String, String> {
        self.agents
            .iter()
            .find(|a| a.id == value)
            .or_else(|| self.agents.iter().find(|a| a.name == value))
            .map(|a| a.id.clone())
            .ok_or("Unknown agent".into())
    }

    fn validate_deps(&self, id: u32, deps: &[u32]) -> Result<(), String> {
        let mut stack = deps.to_vec();
        let mut seen = std::collections::HashSet::new();
        while let Some(d) = stack.pop() {
            if d == id {
                return Err("Dependency cycle".into());
            }
            if seen.insert(d) {
                let prev = self
                    .tasks
                    .iter()
                    .find(|t| t.id == d)
                    .ok_or_else(|| format!("Unknown dependency #{d}"))?;
                stack.extend_from_slice(&prev.depends_on);
            }
        }
        Ok(())
    }

    fn ensure_ready(&self, idx: usize) -> Result<(), String> {
        let t = &self.tasks[idx];
        if t.depends_on.iter().any(|id| {
            !self
                .tasks
                .iter()
                .any(|x| x.id == *id && x.status == TaskStatus::Done)
        }) {
            return Err("Unfinished dependencies".into());
        }
        if !memory::validate_files(&self.project_dir, &t.files)
            .1
            .is_empty()
        {
            return Err("Missing or excluded files".into());
        }
        Ok(())
    }

    fn mark_done(&mut self, idx: usize) {
        let seq = self
            .tasks
            .iter()
            .map(|t| t.completed_seq)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.tasks[idx].status = TaskStatus::Done;
        self.event(self.tasks[idx].id, "", "accepted", "");
        self.tasks[idx].completed_seq = seq;
    }

    pub fn release_task(&mut self, id: u32, done: bool) {
        for a in &mut self.agents {
            if done
                && self
                    .tasks
                    .iter()
                    .any(|t| t.id == id && t.worker_id.as_ref() == Some(&a.id))
            {
                a.tasks_done = a.tasks_done.saturating_add(1);
            }
            a.subagents.retain(|s| s.task_id != Some(id));
            if a.current_task != Some(id) {
                continue;
            }
            a.current_task = None;
            a.started_at = None;
            a.activity.clear();
            if a.cooldown_until.is_none() {
                a.status = "idle".into();
            }
        }
    }

    pub fn snapshot_json(&self) -> Json {
        let (branch, head) = &self.git;
        let total_est: u64 = self.tasks.iter().map(|t| t.est_tokens as u64).sum();
        let total_saved: u64 = self.tasks.iter().map(|t| t.saved_tokens as u64).sum();
        let brief_tokens = memory::estimate_tokens(&self.brief);
        let has_handoff = codeview::resolve(&self.project_dir, "handoff/tasks", true).is_ok()
            || codeview::resolve(&self.project_dir, "handoff/CHAT.md", false).is_ok();

        Json::obj(vec![
            ("project_dir", Json::str(self.project_dir.to_string_lossy())),
            (
                "phone",
                self.phone
                    .as_ref()
                    .map(|p| p.snapshot())
                    .unwrap_or(Json::Null),
            ),
            ("overview", self.overview.clone()),
            ("git_branch", Json::str(branch)),
            ("git_head", Json::str(head)),
            ("has_handoff", Json::Bool(has_handoff)),
            ("generation", Json::u32(self.generation)),
            (
                "project_picker",
                Json::Bool(cfg!(windows) && !self.lan_enabled),
            ),
            (
                "documents",
                Json::Arr(self.notes.files.iter().map(Json::str).collect()),
            ),
            (
                "selected_documents",
                Json::Arr(self.notes.selected.iter().map(Json::str).collect()),
            ),
            ("browser_installed", Json::Bool(self.browser_installed)),
            ("env", self.env_tools.clone()),
            (
                "approval",
                self.approval
                    .as_ref()
                    .map(|a| a.json())
                    .unwrap_or(Json::Null),
            ),
            ("active_job", Json::opt_u32(self.active_job)),
            (
                "running",
                Json::Arr(
                    self.active_job
                        .iter()
                        .chain(self.ops.extra.iter())
                        .copied()
                        .map(Json::u32)
                        .collect(),
                ),
            ),
            ("operations", self.ops.json(false)),
            (
                "image_agent",
                self.agents
                    .iter()
                    .find(|a| {
                        crate::runner::provider(a)
                            .is_some_and(|p| self.env_tools.get_bool(p) == Some(true))
                    })
                    .map(|a| Json::str(&a.id))
                    .unwrap_or(Json::Null),
            ),
            ("chat_live", Json::Bool(self.chat_live && !self.lan_enabled)),
            (
                "chat_pending",
                Json::Arr(self.chat_pending.iter().map(Json::str).collect()),
            ),
            (
                "chat_agents",
                Json::Arr(
                    self.agents
                        .iter()
                        .filter(|a| {
                            crate::runner::provider(a)
                                .is_some_and(|p| self.env_tools.get_bool(p) == Some(true))
                        })
                        .map(|a| Json::str(&a.id))
                        .collect(),
                ),
            ),
            (
                "network",
                Json::obj(vec![
                    ("lan_enabled", Json::Bool(self.lan_enabled)),
                    ("port", Json::u32(self.listen_port as u32)),
                    ("pin_required", Json::Bool(self.lan_enabled)),
                    (
                        "endpoints",
                        Json::Arr(self.net_endpoints.iter().map(|e| e.to_json()).collect()),
                    ),
                ]),
            ),
            ("ram_mb_x10", Json::u32(process_ram_mb_x10())),
            ("now_unix", Json::u64(now_unix())),
            ("roles", self.roles.json()),
            ("config", self.config.to_json()),
            ("brief", Json::str(&self.brief)),
            ("brief_tokens", Json::u32(brief_tokens)),
            ("humor", self.humor.to_json()),
            (
                "usage",
                Json::Arr(self.usage.iter().map(|r| r.json()).collect()),
            ),
            ("prompts", prompts::default_prompts()),
            (
                "stats",
                Json::obj(vec![
                    ("total_est_tokens", Json::u64(total_est)),
                    ("total_saved_tokens", Json::u64(total_saved)),
                    ("tasks_count", Json::u32(self.tasks.len() as u32)),
                    (
                        "needs_owner",
                        Json::u32(
                            self.tasks
                                .iter()
                                .filter(|t| t.status == TaskStatus::NeedsOwner)
                                .count() as u32,
                        ),
                    ),
                    ("facts_count", Json::u32(self.facts.len() as u32)),
                ]),
            ),
            (
                "agents",
                Json::Arr(self.agents.iter().map(|a| a.to_json()).collect()),
            ),
            (
                "tasks",
                Json::Arr(self.tasks.iter().map(|t| t.to_json()).collect()),
            ),
            (
                "chat",
                Json::Arr(
                    self.chat
                        .iter()
                        .rev()
                        .take(120)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(|m| m.to_json())
                        .collect(),
                ),
            ),
            (
                "facts",
                Json::Arr(self.facts.iter().map(|f| f.to_json()).collect()),
            ),
            ("next_task_id", Json::u32(self.next_task_id)),
            ("next_msg_id", Json::u64(self.next_msg_id)),
            ("next_fact_id", Json::u32(self.next_fact_id)),
        ])
    }

    pub fn ensure_storage(&mut self) -> Result<(), String> {
        check_storage(&self.sqad_dir)?;
        if self._lock.is_some() {
            return Ok(());
        }
        if !self.sqad_dir.exists() {
            fs::create_dir(&self.sqad_dir).map_err(|e| e.to_string())?;
        }
        check_storage(&self.sqad_dir)?;
        let path = self.sqad_dir.join("instance.lock");
        check_storage(&path)?;
        let lock = lock_file(&path, true)?;
        let ignore = self.sqad_dir.join(".gitignore");
        if !ignore.exists() {
            fs::File::create_new(&ignore)
                .and_then(|mut f| f.write_all(b"*\n"))
                .map_err(|e| e.to_string())?;
        }
        self._lock = Some(lock);
        Ok(())
    }
    pub fn save(&mut self) -> Result<(), String> {
        self.ensure_storage()?;
        let data = Json::obj(vec![
            ("running_cli", Json::opt_u32(self.active_job)),
            (
                "running_extra",
                Json::Arr(self.ops.extra.iter().copied().map(Json::u32).collect()),
            ),
            ("operations", self.ops.json(true)),
            ("roles", self.roles.json()),
            ("config", self.config.to_json()),
            ("humor", self.humor.to_json()),
            (
                "usage",
                Json::Arr(self.usage.iter().map(|r| r.json()).collect()),
            ),
            (
                "agents",
                Json::Arr(self.agents.iter().map(|a| a.to_json()).collect()),
            ),
            (
                "tasks",
                Json::Arr(self.tasks.iter().map(|t| t.to_json()).collect()),
            ),
            (
                "chat",
                Json::Arr(self.chat.iter().map(|m| m.to_json()).collect()),
            ),
            (
                "facts",
                Json::Arr(self.facts.iter().map(|f| f.to_json()).collect()),
            ),
            ("next_task_id", Json::u32(self.next_task_id)),
            ("next_msg_id", Json::u64(self.next_msg_id)),
            ("next_fact_id", Json::u32(self.next_fact_id)),
        ]);
        check_storage(&self.sqad_dir)?;
        write_atomic(&self.sqad_dir.join("state.json"), &data.to_string_compact())
            .map_err(|e| format!("Cannot save state: {e}"))
    }

    pub fn set_brief(&mut self, text: String) -> Result<(), String> {
        if text == self.brief {
            return Ok(());
        }
        let path = self.sqad_dir.join("brief.md");
        check_storage(&self.sqad_dir)?;
        if read_storage(&path)?.as_ref() != self.brief_on_disk.then_some(&self.brief) {
            return Err("brief.md changed on disk. Reload the project before saving.".into());
        }
        self.ensure_storage()?;
        write_atomic(&path, &text).map_err(|e| e.to_string())?;
        self.brief_on_disk = true;
        self.brief = text;
        Ok(())
    }

    pub fn broadcast(&mut self) {
        // One pending notification per client. The consumer reads the latest snapshot.
        self.subscribers
            .retain(|tx| !matches!(tx.try_send(()), Err(TrySendError::Disconnected(_))));
    }

    pub fn push_chat(
        &mut self,
        from: impl Into<String>,
        to: impl Into<String>,
        task_id: Option<u32>,
        text: impl Into<String>,
        is_owner: bool,
        kind: impl Into<String>,
    ) {
        let msg = ChatMessage {
            id: self.next_msg_id,
            ts: now_hms(),
            from: from.into(),
            to: to.into(),
            task_id,
            text: text.into(),
            is_owner,
            image: false,
            kind: kind.into(),
        };
        self.next_msg_id += 1;
        self.chat.push(msg);
        if self.chat.len() > 500 {
            let drain = self.chat.len() - 500;
            self.chat.drain(0..drain);
        }
    }

    pub fn recompute_task(&mut self, idx: usize) {
        let capsule = self.capsule_for_task(&self.tasks[idx]);
        let t = &mut self.tasks[idx];
        t.missing_files = capsule.missing_files;
        t.est_tokens = capsule.total_tokens;
        t.saved_tokens = capsule.saved_tokens;
    }

    pub fn recompute_all_tasks(&mut self) {
        for i in 0..self.tasks.len() {
            self.recompute_task(i);
        }
    }

    pub fn capsule_for_task(&self, task: &Task) -> PromptCapsule {
        memory::build_task_capsule(
            &self.project_dir,
            &self.brief,
            &format!("{}{}", self.repo_index, self.notes.context),
            &self.config,
            &self.humor,
            task,
            &self.agents,
            &self.tasks,
            &self.chat,
            &self.facts,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task(
        &mut self,
        title: String,
        description: String,
        kind: TaskKind,
        files: Vec<String>,
        depends_on: Vec<u32>,
        assignee: Option<String>,
        author: String,
        use_browser: bool,
        thinking_level: Option<String>,
    ) -> Result<Task, String> {
        self.validate_deps(self.next_task_id, &depends_on)?;
        let assignee = assignee.map(|id| self.agent_id(&id)).transpose()?;
        let ts = now_hms();
        let mode = if kind.requires_write() {
            "write".to_string()
        } else {
            "read".to_string()
        };
        let (valid_files, missing_files) = memory::validate_files(&self.project_dir, &files);
        let all_clean: Vec<String> = files
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let (status, blocked_reason) = if !missing_files.is_empty() {
            (
                TaskStatus::NeedsOwner,
                format!(
                    "Pre-flight blocked: missing file(s): {} (0 tokens burned)",
                    missing_files.join(", ")
                ),
            )
        } else {
            (TaskStatus::Queue, String::new())
        };

        let id = self.next_task_id;
        self.next_task_id += 1;
        let plans = default_plans_for_kind(&kind);

        let task = Task {
            crew: Vec::new(),
            flow: vec![],
            ask_each: false,
            applied: None,
            id,
            title: title.clone(),
            description,
            kind,
            mode,
            status,
            author: author.clone(),
            assignee,
            reviewer: None,
            files: if !missing_files.is_empty() {
                all_clean
            } else {
                valid_files
            },
            missing_files: missing_files.clone(),
            depends_on,
            plans,
            use_browser,
            thinking_level: normalize_thinking(thinking_level.as_deref().unwrap_or("auto"), false),
            branch: format!("sqad/t{:04}", id),
            review_round: 0,
            max_review_rounds: self.config.max_review_rounds,
            est_tokens: 0,
            saved_tokens: 0,
            summary: String::new(),
            blocked_reason,
            owner_note: String::new(),
            created_at: ts.clone(),
            updated_at: ts,
            completed_seq: 0,
            worker_id: None,
        };

        self.tasks.push(task);
        let idx = self.tasks.len() - 1;
        self.recompute_task(idx);
        let out = self.tasks[idx].clone();

        let owner_lbl = self.config.owner_label().to_string();

        if !missing_files.is_empty() {
            self.push_chat(
                "sqad",
                &owner_lbl,
                Some(id),
                format!(
                    "Pre-flight blocked #{:04}: missing file path(s) [{}]. 0 tokens spent.",
                    id,
                    missing_files.join(", ")
                ),
                false,
                "alert",
            );
        } else {
            self.push_chat(
                author,
                "all",
                Some(id),
                format!(
                    "Created #{:04} '{}' ({} plan steps · capsule ~{} tok · saved ~{} tok).",
                    id,
                    title,
                    out.plans.len(),
                    out.est_tokens,
                    out.saved_tokens
                ),
                false,
                "system",
            );
        }

        self.save()?;
        self.broadcast();
        Ok(out)
    }

    /// Mutates the 3-level hierarchy: add_plan, add_subplan, toggle_subplan, set_deps.
    pub fn update_task_plans(
        &mut self,
        task_id: u32,
        action: &str,
        plan_id: Option<u32>,
        sub_id: Option<u32>,
        title: String,
        depends_on: Option<Vec<u32>>,
    ) -> Result<Task, String> {
        let idx = self
            .tasks
            .iter()
            .position(|t| t.id == task_id)
            .ok_or_else(|| "task not found".to_string())?;

        if !self.tasks[idx].crew.is_empty() {
            return Err("Approved team steps are fixed".into());
        }
        if self.running(task_id) {
            return Err("CLI is running".into());
        }
        match action {
            "add_plan" => {
                if title.trim().is_empty() {
                    return Err("plan title required".into());
                }
                let next_pid = self.tasks[idx]
                    .plans
                    .iter()
                    .map(|p| p.id)
                    .max()
                    .unwrap_or(0)
                    + 1;
                self.tasks[idx].plans.push(PlanStep {
                    id: next_pid,
                    title: title.trim().to_string(),
                    status: "todo".into(),
                    subplans: Vec::new(),
                });
            }
            "add_subplan" => {
                let pid = plan_id.ok_or("plan_id required")?;
                if title.trim().is_empty() {
                    return Err("subplan title required".into());
                }
                let p = self.tasks[idx]
                    .plans
                    .iter_mut()
                    .find(|p| p.id == pid)
                    .ok_or("plan not found")?;
                let next_sid = p.subplans.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                p.subplans.push(SubPlan {
                    id: next_sid,
                    title: title.trim().to_string(),
                    done: false,
                });
                sync_plan_status(p);
            }
            "toggle_subplan" => {
                let pid = plan_id.ok_or("plan_id required")?;
                let sid = sub_id.ok_or("sub_id required")?;
                let p = self.tasks[idx]
                    .plans
                    .iter_mut()
                    .find(|p| p.id == pid)
                    .ok_or("plan not found")?;
                let sp = p
                    .subplans
                    .iter_mut()
                    .find(|s| s.id == sid)
                    .ok_or("subplan not found")?;
                sp.done = !sp.done;
                sync_plan_status(p);
            }
            "set_deps" => {
                if let Some(deps) = depends_on {
                    self.validate_deps(task_id, &deps)?;
                    self.tasks[idx].depends_on = deps;
                }
            }
            _ => return Err("unknown plan action".into()),
        }

        self.tasks[idx].updated_at = now_hms();
        self.recompute_task(idx);
        let out = self.tasks[idx].clone();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    pub fn submit_review(
        &mut self,
        task_id: u32,
        reviewer: String,
        verdict: &str,
        comment: String,
        memory_fact: Option<String>,
    ) -> Result<Task, String> {
        let idx = self
            .tasks
            .iter()
            .position(|t| t.id == task_id)
            .ok_or_else(|| "task not found".to_string())?;

        let owner_lbl = self.config.owner_label().to_string();
        let reviewer = self.agent_id(&reviewer)?;
        let task = &self.tasks[idx];
        if task.status != TaskStatus::Review || self.running(task_id) {
            return Err("Task is not awaiting review".into());
        }
        if !matches!(verdict, "approve" | "return") {
            return Err("Invalid verdict".into());
        }
        let same = |who: &str| self.agent_id(who).ok().as_ref() == Some(&reviewer);
        if same(&task.author)
            || task.worker_id.as_deref().is_some_and(same)
            || task.assignee.as_deref().is_some_and(same)
        {
            return Err("Independent reviewer required".into());
        }
        if verdict != "approve" && task.applied.is_some() {
            return Err("Undo applied changes first".into());
        }
        if verdict == "approve" {
            self.ensure_ready(idx)?;
        }
        self.release_task(task_id, verdict == "approve");

        let ts = now_hms();
        let max_rounds = self.tasks[idx].max_review_rounds;
        let task_files = self.tasks[idx].files.clone();
        let task_title = self.tasks[idx].title.clone();

        if verdict == "approve" {
            self.mark_done(idx);
            self.tasks[idx].reviewer = Some(reviewer.clone());
            self.tasks[idx].blocked_reason.clear();
            self.tasks[idx].updated_at = ts.clone();
            if !comment.is_empty() {
                self.tasks[idx].summary = comment.clone();
            }
            self.push_chat(
                reviewer,
                "all",
                Some(task_id),
                format!("Approved #{:04} '{}'. {}", task_id, task_title, comment),
                false,
                "decision",
            );
        } else {
            self.tasks[idx].review_round = self.tasks[idx].review_round.saturating_add(1);
            self.tasks[idx].reviewer = Some(reviewer.clone());
            self.tasks[idx].updated_at = ts.clone();
            let round = self.tasks[idx].review_round;

            if round >= max_rounds {
                self.tasks[idx].status = TaskStatus::NeedsOwner;
                self.tasks[idx].blocked_reason = format!(
                    "Circuit breaker ({}/{}): needs {}'s decision — {}",
                    round, max_rounds, owner_lbl, comment
                );
                self.push_chat(
                    "sqad",
                    &owner_lbl,
                    Some(task_id),
                    format!(
                        "Review circuit breaker on #{:04} (round {}/{}): escalated to {}. Last note from {}: {}",
                        task_id, round, max_rounds, owner_lbl, reviewer, comment
                    ),
                    false,
                    "alert",
                );
            } else {
                self.tasks[idx].status = TaskStatus::Queue;
                self.tasks[idx].blocked_reason = format!("Returned (round {}): {}", round, comment);
                let target = self.tasks[idx]
                    .assignee
                    .clone()
                    .unwrap_or_else(|| "all".into());
                self.push_chat(
                    reviewer,
                    target,
                    Some(task_id),
                    format!(
                        "Returned #{:04} (round {}/{}): {}",
                        task_id, round, max_rounds, comment
                    ),
                    false,
                    "decision",
                );
            }
        }

        if let Some(fact_text) = memory_fact.filter(|s| !s.trim().is_empty()) {
            let fid = self.next_fact_id;
            self.next_fact_id += 1;
            self.facts.push(MemoryFact {
                id: fid,
                tags: vec![format!("t{:04}", task_id)],
                files: task_files,
                text: fact_text.trim().to_string(),
                source_task: Some(task_id),
                created_at: ts,
                pinned: false,
            });
        }

        self.recompute_all_tasks();
        let out = self.tasks[idx].clone();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    pub fn owner_decision(
        &mut self,
        task_id: u32,
        action: &str,
        note: String,
    ) -> Result<Task, String> {
        let idx = self
            .tasks
            .iter()
            .position(|t| t.id == task_id)
            .ok_or_else(|| "task not found".to_string())?;
        let ts = now_hms();
        let title = self.tasks[idx].title.clone();
        let owner_lbl = self.config.owner_label().to_string();

        if self.running(task_id) {
            return Err("CLI is running".into());
        }
        if action == "requeue" && self.tasks[idx].applied.is_some() {
            return Err("Undo applied changes before requeueing".into());
        }
        match action {
            "approve" => {
                if self.tasks[idx].status == TaskStatus::Done {
                    return Err("Already completed".into());
                }
                self.ensure_ready(idx)?;
                self.release_task(task_id, true);
                self.mark_done(idx);
                self.tasks[idx].blocked_reason.clear();
                self.tasks[idx].owner_note = note.clone();
                if !note.is_empty() {
                    self.tasks[idx].summary = note.clone();
                }
                self.push_chat(
                    &owner_lbl,
                    "all",
                    Some(task_id),
                    format!(
                        "{} approved #{:04} '{}'. {}",
                        owner_lbl, task_id, title, note
                    ),
                    true,
                    "decision",
                );
            }
            "requeue" => {
                self.ensure_ready(idx)?;
                self.release_task(task_id, false);
                self.tasks[idx].status = TaskStatus::Queue;
                self.event(task_id, "", "returned", &note);
                self.tasks[idx].review_round = 0;
                self.tasks[idx].completed_seq = 0;
                self.tasks[idx].blocked_reason.clear();
                self.tasks[idx].owner_note = note.clone();
                self.push_chat(
                    &owner_lbl,
                    "all",
                    Some(task_id),
                    format!("{} sent #{:04} back to Queue: {}", owner_lbl, task_id, note),
                    true,
                    "decision",
                );
            }
            "note" => {
                self.tasks[idx].owner_note = note.clone();
                self.push_chat(
                    &owner_lbl,
                    "all",
                    Some(task_id),
                    format!("Note on #{:04}: {}", task_id, note),
                    true,
                    "chat",
                );
            }
            _ => return Err("Invalid owner action".into()),
        }
        self.tasks[idx].updated_at = ts;
        self.recompute_all_tasks();
        let out = self.tasks[idx].clone();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    pub fn move_task(
        &mut self,
        task_id: u32,
        status: Option<TaskStatus>,
        assignee: Option<String>,
        files: Option<Vec<String>>,
        thinking_level: Option<String>,
    ) -> Result<Task, String> {
        let idx = self
            .tasks
            .iter()
            .position(|t| t.id == task_id)
            .ok_or_else(|| "task not found".to_string())?;

        if self.running(task_id) {
            return Err("CLI is running".into());
        }
        if self.tasks[idx].applied.is_some()
            || (!self.tasks[idx].crew.is_empty() && assignee.is_some())
        {
            return Err("This plan has fixed assignments or applied changes".into());
        }
        let old = self.tasks[idx].status.clone();
        if let Some(next) = &status {
            if next != &old
                && (matches!(old, TaskStatus::Done | TaskStatus::NeedsOwner)
                    || *next == TaskStatus::Done
                    || (*next == TaskStatus::InProgress && self.config.live_cli))
            {
                return Err("Use review, owner decision or scheduler for this transition".into());
            }
            if matches!(next, TaskStatus::InProgress | TaskStatus::Review)
                && (self.tasks[idx].depends_on.iter().any(|d| {
                    !self
                        .tasks
                        .iter()
                        .any(|t| t.id == *d && t.status == TaskStatus::Done)
                }) || !memory::validate_files(
                    &self.project_dir,
                    files.as_ref().unwrap_or(&self.tasks[idx].files),
                )
                .1
                .is_empty())
            {
                return Err("Check dependencies and files".into());
            }
        }
        let assignee = assignee
            .map(|a| {
                if a.is_empty() {
                    Ok(a)
                } else {
                    self.agent_id(&a)
                }
            })
            .transpose()?;
        if (files.is_some() || assignee.is_some())
            && matches!(old, TaskStatus::Done | TaskStatus::Review)
        {
            return Err("Requeue before changing files or assignee".into());
        }
        if let Some(new_files) = files {
            let (valid, missing) = memory::validate_files(&self.project_dir, &new_files);
            self.tasks[idx].files = if missing.is_empty() { valid } else { new_files };
            self.tasks[idx].missing_files = missing;
            if self.tasks[idx].missing_files.is_empty() {
                if self.tasks[idx].blocked_reason.starts_with("Pre-flight")
                    || self.tasks[idx]
                        .blocked_reason
                        .starts_with("Missing or excluded:")
                {
                    self.tasks[idx].blocked_reason.clear();
                }
            } else {
                self.tasks[idx].blocked_reason = format!(
                    "Missing or excluded: {}",
                    self.tasks[idx].missing_files.join(", ")
                );
                self.tasks[idx].status = TaskStatus::NeedsOwner;
                self.release_task(task_id, false);
            }
        }
        if let Some(a) = assignee {
            if self.tasks[idx].assignee.as_ref() != Some(&a) {
                self.release_task(task_id, false);
            }
            self.tasks[idx].assignee = if a.is_empty() { None } else { Some(a) };
        }
        if let Some(tl) = thinking_level {
            self.tasks[idx].thinking_level = normalize_thinking(&tl, false);
        }
        if let Some(st) = status {
            if old != st {
                self.release_task(task_id, false);
            }
            if st == TaskStatus::Review && self.tasks[idx].worker_id.is_none() {
                self.tasks[idx].worker_id = self.tasks[idx].assignee.clone();
            }
            if self.tasks[idx].missing_files.is_empty() {
                self.tasks[idx].status = st;
            }
        }
        self.tasks[idx].updated_at = now_hms();
        self.recompute_task(idx);
        let out = self.tasks[idx].clone();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    /// Real-time 1s heartbeat: expires finished naps/breaks and notifies SSE clients when live work is running.
    pub fn realtime_heartbeat(&mut self) {
        if self.phone.as_ref().is_some_and(|p| p.until <= now_unix()) {
            self.disconnect_phone();
        }
        let now = now_unix();
        let mut changed = false;
        for a in &mut self.agents {
            if matches!(a.status.as_str(), "sleeping" | "break" | "cooldown") {
                if let Some(until) = a.cooldown_until {
                    if now >= until {
                        a.status = "idle".into();
                        a.cooldown_until = None;
                        a.cooldown_reason.clear();
                        a.activity.clear();
                        changed = true;
                    }
                }
            }
        }

        if changed {
            if let Err(e) = self.save() {
                eprintln!("{e}");
            }
            self.broadcast();
        }
    }

    pub fn update_agent_status(
        &mut self,
        agent_id: &str,
        status: Option<&str>,
        activity: Option<String>,
        minutes: Option<u64>,
        task_id: Option<u32>,
        thinking_level: Option<String>,
    ) -> Result<Agent, String> {
        let idx = self
            .agents
            .iter()
            .position(|a| a.id == agent_id)
            .ok_or_else(|| "agent not found".to_string())?;
        if status.is_some_and(|s| {
            !matches!(
                s,
                "idle" | "break" | "sleeping" | "working" | "reviewing" | "orchestrating"
            )
        }) || minutes.unwrap_or(0) > 525600
        {
            return Err("Invalid status or duration".into());
        }
        if self.agents[idx]
            .current_task
            .is_some_and(|id| self.running(id))
        {
            return Err("CLI is running".into());
        }
        let now = now_unix();
        let a = &mut self.agents[idx];
        if let Some(tl) = thinking_level {
            a.thinking_level = normalize_thinking(&tl, true);
        }
        if let Some(act) = activity {
            a.activity = act;
        }
        if let Some(tid) = task_id {
            a.current_task = if tid == 0 { None } else { Some(tid) };
        }
        if let Some(st) = status {
            a.status = st.to_string();
            match st {
                "working" | "reviewing" | "orchestrating" => {
                    if a.started_at.is_none() {
                        a.started_at = Some(now);
                    }
                    a.cooldown_until = None;
                    a.cooldown_reason.clear();
                }
                "break" | "sleeping" => {
                    let mins = minutes.unwrap_or(if st == "break" { 6 } else { 30 });
                    a.cooldown_until = Some(now + mins * 60);
                    a.cooldown_reason = if st == "break" {
                        "break".into()
                    } else {
                        "rate limit".into()
                    };
                    a.started_at = None;
                    a.current_task = None;
                }
                "idle" => {
                    a.started_at = None;
                    a.cooldown_until = None;
                    a.cooldown_reason.clear();
                    a.current_task = None;
                    a.activity.clear();
                    a.subagents.clear();
                }
                _ => {}
            }
        }
        let out = a.clone();
        self.recompute_all_tasks();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_subagent(
        &mut self,
        agent_id: &str,
        action: &str,
        sub_id: Option<String>,
        label: String,
        activity: String,
        task_id: Option<u32>,
        plan_id: Option<u32>,
        subplan_id: Option<u32>,
        tokens_used: u32,
    ) -> Result<Agent, String> {
        let idx = self
            .agents
            .iter()
            .position(|a| a.id == agent_id)
            .ok_or_else(|| "agent not found".to_string())?;
        let now = now_unix();
        let a = &mut self.agents[idx];

        match action {
            "spawn" => {
                let sid = sub_id
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("sub-{}", a.subagents.len() + 1));
                if !valid_id(&sid) || a.subagents.iter().any(|s| s.id == sid) {
                    return Err("Invalid or duplicate subagent ID".into());
                }
                a.subagents.push(SubAgent {
                    id: sid,
                    label: if label.is_empty() {
                        "Helper".into()
                    } else {
                        label
                    },
                    status: "working".into(),
                    activity,
                    task_id: task_id.or(a.current_task),
                    plan_id,
                    subplan_id,
                    started_at: now,
                    finished_at: None,
                    tokens_used,
                });
                a.status = "orchestrating".into();
                if a.started_at.is_none() {
                    a.started_at = Some(now);
                }
            }
            "finish" => {
                if let Some(sid) = sub_id {
                    if let Some(s) = a.subagents.iter_mut().find(|x| x.id == sid) {
                        s.status = "done".into();
                        s.finished_at = Some(now);
                        if tokens_used > 0 {
                            s.tokens_used = tokens_used;
                        }
                    }
                }
                if !a.subagents.iter().any(|s| s.status == "working") && a.status == "orchestrating"
                {
                    a.status = if a.current_task.is_some() {
                        "working".into()
                    } else {
                        "idle".into()
                    };
                }
            }
            "clear" => {
                a.subagents.clear();
                if a.status == "orchestrating" {
                    a.status = if a.current_task.is_some() {
                        "working".into()
                    } else {
                        "idle".into()
                    };
                }
            }
            _ => return Err("unknown subagent action".into()),
        }

        let out = a.clone();
        self.save()?;
        self.broadcast();
        Ok(out)
    }

    // Preserve existing IDs, assignments and user-defined presets.
    fn add_antigravity(&mut self) {
        if self.env_tools.get_bool("agy") != Some(true)
            || self.agents.iter().any(|a| {
                a.id == "antigravity" || a.id == "agy" || crate::runner::provider(a) == Some("agy")
            })
        {
            return;
        }
        self.agents.push(Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            gender: "neutral".into(),
            role: "Reviewer".into(),
            cli_cmd: "agy --print".into(),
            thinking_level: "inherit".into(),
            color: "#7d9bb5".into(),
            status: "idle".into(),
            activity: String::new(),
            can_write: false,
            current_task: None,
            started_at: None,
            cooldown_until: None,
            cooldown_reason: String::new(),
            tasks_done: 0,
            tokens_used: 0,
            tokens_saved: 0,
            subagents: vec![],
        });
    }

    /// Re-scans installed CLI tools (`git`, `claude`, `codex`, `gemini`, `agent-browser`).
    pub fn rescan_env(&mut self) -> Json {
        self.env_tools = prompts::detect_environment();
        self.add_antigravity();
        self.browser_installed = self.env_tools.get_bool("agent_browser").unwrap_or(false);
        self.broadcast();
        self.env_tools.clone()
    }

    /// Configures LAN/VPN networking metadata & discovers all Wi-Fi / Hamachi / Tailscale endpoints.
    pub fn configure_network(&mut self, lan_enabled: bool, port: u16, pin: String) {
        self.lan_enabled = lan_enabled;
        self.listen_port = port;
        self.access_pin = pin;
        self.auth = crate::http::Auth::default();
        self.subscribers.clear();
        self.rescan_network();
    }

    pub fn rescan_network(&mut self) {
        self.net_endpoints = if self.lan_enabled {
            netinfo::discover_endpoints(self.listen_port)
        } else {
            Vec::new()
        };
        self.broadcast();
    }

    /// Applies full First-Run Setup Wizard configuration (profile, squad roster, guardrails, brief, starter board).
    pub fn apply_setup(&mut self, parsed: &Json) -> Result<String, String> {
        if self.active_job.is_some() {
            return Err("Wait for the current CLI run".into());
        }
        if let Some(items) = parsed.get("agents").and_then(Json::as_arr) {
            if items
                .iter()
                .any(|a| !a.get_str("id").is_some_and(|id| valid_id(&id)))
            {
                return Err("Invalid agent ID".into());
            }
        }
        if let Some(brief) = parsed.get_str("brief").filter(|v| !v.trim().is_empty()) {
            self.set_brief(brief)?;
        }
        if let Some(name) = parsed.get_str("owner_name") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                self.config.owner_name = trimmed.to_string();
            }
        }
        if let Some(pn) = parsed.get_str("project_name") {
            let trimmed = pn.trim();
            if !trimmed.is_empty() {
                self.config.project_name = trimmed.to_string();
            }
        }
        if let Some(b) = parsed.get_str("banter_level") {
            if matches!(b.as_str(), "spicy" | "dry" | "clean") {
                self.config.banter_level = b;
            }
        }
        if let Some(dt) = parsed.get_str("default_thinking") {
            self.config.default_thinking = normalize_thinking(&dt, false);
        }
        if let Some(ab) = parsed.get_bool("agent_browser_default") {
            self.config.agent_browser_default = ab;
        }
        if let Some(r) = parsed.get_u32("max_review_rounds") {
            if (1..=5).contains(&r) {
                self.config.max_review_rounds = r;
            }
        }
        if let Some(mt) = parsed.get_u32("max_prompt_tokens") {
            if (1500..=16000).contains(&mt) {
                self.config.max_prompt_tokens = mt;
            }
        }

        // Update agent roster (names, genders, roles, CLI commands, write perms)
        if let Some(arr) = parsed.get("agents").and_then(|v| v.as_arr()) {
            let palette = ["#d6a85c", "#8fae7f", "#7d9bb5", "#c47a74"];
            for (i, item) in arr.iter().enumerate() {
                let id = item
                    .get_str("id")
                    .unwrap_or_else(|| format!("agent-{}", i + 1))
                    .trim()
                    .to_lowercase();
                if id.is_empty() {
                    continue;
                }
                let name = item.get_str("name").unwrap_or_else(|| id.clone());
                let gender = match item.get_str("gender").as_deref() {
                    Some("male") => "male".into(),
                    Some("female") => "female".into(),
                    _ => "neutral".into(),
                };
                let role = item.get_str("role").unwrap_or_else(|| "Agent".into());
                let cli_cmd = item.get_str("cli_cmd").unwrap_or_default();
                let thinking_level = normalize_thinking(
                    &item
                        .get_str("thinking_level")
                        .unwrap_or_else(|| "inherit".into()),
                    true,
                );
                let can_write = item.get_bool("can_write").unwrap_or(true);

                if let Some(existing) = self.agents.iter_mut().find(|a| a.id == id) {
                    if !name.trim().is_empty() {
                        existing.name = name.trim().to_string();
                    }
                    existing.gender = gender;
                    if !role.trim().is_empty() {
                        existing.role = role.trim().to_string();
                    }
                    existing.cli_cmd = cli_cmd.trim().to_string();
                    existing.thinking_level = thinking_level;
                    existing.can_write = can_write;
                } else {
                    self.agents.push(Agent {
                        id,
                        name: name.trim().to_string(),
                        gender,
                        role: role.trim().to_string(),
                        cli_cmd: cli_cmd.trim().to_string(),
                        thinking_level,
                        color: palette[i % palette.len()].into(),
                        status: "idle".into(),
                        activity: String::new(),
                        can_write,
                        current_task: None,
                        started_at: None,
                        cooldown_until: None,
                        cooldown_reason: String::new(),
                        tasks_done: 0,
                        tokens_used: 0,
                        tokens_saved: 0,
                        subagents: Vec::new(),
                    });
                }
            }
        }

        self.config.setup_completed = true;
        let starter_mode = parsed
            .get_str("starter_mode")
            .unwrap_or_else(|| "clean".into());
        let mut note = String::from("Setup saved.");

        if starter_mode == "demo" && self.tasks.is_empty() {
            self.seed_demo_scenario()?;
            note = "Setup saved + demo scenario loaded.".into();
        } else if starter_mode == "handoff" {
            let m = self.import_handoff_readonly()?;
            note = format!("Setup saved · {m}");
        }

        let who = self.config.owner_label().to_string();
        self.push_chat(
            "sqad",
            &who,
            None,
            format!(
                "Workspace '{}' configured for {} ({} agents, budget {} tok, circuit breaker {} rounds).",
                self.config.project_name,
                who,
                self.agents.len(),
                self.config.max_prompt_tokens,
                self.config.max_review_rounds
            ),
            false,
            "system",
        );

        self.recompute_all_tasks();
        self.save()?;
        self.broadcast();
        Ok(note)
    }

    fn seed_demo_scenario(&mut self) -> Result<(), String> {
        let now = now_unix();
        let owner = self.config.owner_label().to_string();
        let t1 = self.create_task(
            "SSE reconnect jitter & heartbeat guard".into(),
            "Cap SSE backoff at 4000ms with 250ms jitter and zero extra allocations.".into(),
            TaskKind::Fix,
            vec![],
            vec![],
            Some("claude".into()),
            owner.clone(),
            true,
            Some("high".into()),
        )?;
        let t2 = self.create_task(
            "Verify Detective Graph yarn & subagent satellites".into(),
            "Check visual separation between Solo, Lead+Subagents, and Resting agents.".into(),
            TaskKind::Review,
            vec![],
            vec![t1.id],
            Some("codex".into()),
            owner,
            true,
            Some("medium".into()),
        )?;

        // Progress demo steps so segmented bars & Detective Graph look alive immediately
        if let Some(tk1) = self.tasks.iter_mut().find(|t| t.id == t1.id) {
            tk1.status = TaskStatus::InProgress;
            if let Some(p1) = tk1.plans.get_mut(0) {
                p1.status = "done".into();
                for sp in &mut p1.subplans {
                    sp.done = true;
                }
            }
            if let Some(p2) = tk1.plans.get_mut(1) {
                p2.status = "working".into();
                if let Some(sp) = p2.subplans.get_mut(0) {
                    sp.done = true;
                }
            }
        }
        if let Some(tk2) = self.tasks.iter_mut().find(|t| t.id == t2.id) {
            tk2.status = TaskStatus::Review;
            if let Some(p1) = tk2.plans.get_mut(0) {
                p1.status = "working".into();
                if let Some(sp) = p1.subplans.get_mut(0) {
                    sp.done = true;
                }
            }
        }

        // Put agents into Solo / Lead+Subagents / Break live states
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == "claude") {
            a.status = "working".into();
            a.current_task = Some(t1.id);
            a.started_at = Some(now.saturating_sub(24));
            a.activity = format!("Coding #{:04}", t1.id);
        }
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == "codex") {
            a.status = "orchestrating".into();
            a.current_task = Some(t2.id);
            a.started_at = Some(now.saturating_sub(14));
            a.activity = format!("Coordinating #{:04}", t2.id);
            a.subagents = vec![
                SubAgent {
                    id: "sub-1".into(),
                    label: "Test scan".into(),
                    status: "working".into(),
                    activity: "Running unit tests".into(),
                    task_id: Some(t2.id),
                    plan_id: Some(1),
                    subplan_id: Some(2),
                    started_at: now.saturating_sub(11),
                    finished_at: None,
                    tokens_used: 280,
                },
                SubAgent {
                    id: "sub-2".into(),
                    label: "agent-browser".into(),
                    status: "done".into(),
                    activity: "Snapshot verified".into(),
                    task_id: Some(t2.id),
                    plan_id: Some(1),
                    subplan_id: Some(1),
                    started_at: now.saturating_sub(19),
                    finished_at: Some(now.saturating_sub(4)),
                    tokens_used: 190,
                },
            ];
        }
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == "gemini") {
            a.status = "break".into();
            a.cooldown_until = Some(now + 6 * 60);
            a.cooldown_reason = "break".into();
            a.activity = "Short break".into();
        }
        Ok(())
    }

    pub fn scheduler_tick(&mut self) -> Result<String, String> {
        self.dispatch(None)
    }

    pub fn run_card(&mut self, id: u32) -> Result<String, String> {
        if self.lan_enabled || !self.config.setup_completed {
            return Err("Local project setup required.".into());
        }
        if !self.slots() {
            return Err("Another task is running.".into());
        }
        if !self
            .tasks
            .iter()
            .any(|t| t.id == id && t.status == TaskStatus::Queue)
        {
            return Err("Only a queued task can be authorized.".into());
        }
        let t = self.tasks.iter().find(|t| t.id == id).unwrap();
        if !t.crew.is_empty() {
            if self.active_job.is_some() {
                return Err("Wait for other tasks before running a team".into());
            }
            self.check_flow(&t.crew, t.kind.requires_write(), &t.flow)?;
        }
        let result = self.dispatch(Some(id))?;
        match result.as_str() {
            "no_idle_agent" => {
                Err("No available CLI matches this assignment and its permissions.".into())
            }
            "no_eligible_tasks" => Err("Finish prerequisite tasks first.".into()),
            _ => Ok(result),
        }
    }

    fn dispatch(&mut self, selected: Option<u32>) -> Result<String, String> {
        let live = self.config.live_cli || selected.is_some();
        if !self.slots() {
            return Ok("busy".into());
        }
        if selected.is_none() && (self.config.paused_all || (live && !self.config.setup_completed))
        {
            return Ok("paused".into());
        }

        // Only dispatch tasks with 0 missing files AND all dependencies Done!
        let done_ids: std::collections::HashSet<u32> = self
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .map(|t| t.id)
            .collect();

        let mut waiting = false;
        let mut pair = None;
        for (i, t) in self.tasks.iter().enumerate() {
            if t.applied.is_some()
                || (selected.is_none() && !t.crew.is_empty())
                || selected.is_some_and(|id| id != t.id)
            {
                continue;
            }
            if t.status != TaskStatus::Queue || !t.depends_on.iter().all(|id| done_ids.contains(id))
            {
                continue;
            }
            if self.tasks.iter().any(|r| {
                self.running(r.id)
                    && r.files.iter().any(|f| {
                        t.files.iter().any(|name| {
                            name.replace('\\', "/")
                                .eq_ignore_ascii_case(&f.replace('\\', "/"))
                        })
                    })
            }) {
                if selected.is_some() {
                    return Err("Wait for the other task editing these files".into());
                }
                continue;
            }
            waiting = true;
            if let Some(a) = self
                .agents
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    a.status == "idle"
                        && !self.chat_pending.contains(&a.id)
                        && (!t.flow.is_empty() || self.roles.for_kind(&t.kind, &a.id))
                        && (selected.is_none()
                            || crate::runner::provider(a)
                                .is_some_and(|p| self.env_tools.get_bool(p) == Some(true)))
                        && !(live
                            && t.kind.requires_write()
                            && crate::runner::provider(a) == Some("agy"))
                        && (!t.kind.requires_write() || a.can_write)
                        && t.assignee
                            .as_ref()
                            .is_none_or(|id| id == &a.id || id == &a.name)
                        && (t.kind != TaskKind::Review || (t.author != a.id && t.author != a.name))
                })
                .min_by_key(|(_, a)| {
                    (
                        live && !crate::runner::available(a),
                        self.ops
                            .prices
                            .get(&a.id)
                            .copied()
                            .filter(|p| *p > 0)
                            .unwrap_or(u32::MAX),
                    )
                })
                .map(|(i, _)| i)
            {
                pair = Some((i, a));
                break;
            }
        }
        let Some((t_idx, a_idx)) = pair else {
            return Ok(if waiting {
                "no_idle_agent"
            } else {
                "no_eligible_tasks"
            }
            .into());
        };
        let mut candidate = self.tasks[t_idx].clone();
        candidate.assignee = Some(self.agents[a_idx].id.clone());
        let capsule = self.capsule_for_task(&candidate);
        if !capsule.missing_files.is_empty() {
            let t = &mut self.tasks[t_idx];
            t.status = TaskStatus::NeedsOwner;
            t.missing_files = capsule.missing_files;
            t.blocked_reason = format!("Missing or excluded: {}", t.missing_files.join(", "));
            self.save()?;
            self.broadcast();
            return Ok("missing_files".into());
        }
        if capsule.over_budget {
            let tid = self.tasks[t_idx].id;
            let owner_lbl = self.config.owner_label().to_string();
            self.tasks[t_idx].status = TaskStatus::NeedsOwner;
            self.tasks[t_idx].blocked_reason = format!(
                "Token budget exceeded: {} > {} max_prompt_tokens",
                capsule.total_tokens, self.config.max_prompt_tokens
            );
            self.push_chat(
                "sqad",
                &owner_lbl,
                Some(tid),
                format!(
                    "Paused #{:04}: prompt capsule ({} tok) exceeds budget ({} tok).",
                    tid, capsule.total_tokens, self.config.max_prompt_tokens
                ),
                false,
                "alert",
            );
            self.save()?;
            self.broadcast();
            return Ok("over_budget".into());
        }

        let tid = self.tasks[t_idx].id;
        let title = self.tasks[t_idx].title.clone();
        let agent_id = self.agents[a_idx].id.clone();
        let agent_name = self.agents[a_idx].name.clone();

        self.tasks[t_idx].status = TaskStatus::InProgress;
        self.tasks[t_idx].assignee = Some(agent_id.clone());
        self.tasks[t_idx].worker_id = Some(agent_id.clone());
        self.tasks[t_idx].est_tokens = capsule.total_tokens;
        self.tasks[t_idx].saved_tokens = capsule.saved_tokens;
        if !self.tasks[t_idx].crew.is_empty() && self.ops.checkpoint(tid).is_none() {
            for step in &mut self.tasks[t_idx].plans {
                step.status = "todo".into()
            }
        }
        if let Some(first_plan) = self.tasks[t_idx].plans.first_mut() {
            if first_plan.status == "todo" {
                first_plan.status = "working".into();
            }
        }
        self.tasks[t_idx].updated_at = now_hms();

        self.agents[a_idx].status = if self.tasks[t_idx].kind == TaskKind::Review {
            "reviewing".into()
        } else {
            "working".into()
        };
        self.agents[a_idx].current_task = Some(tid);
        self.agents[a_idx].started_at = Some(now_unix());
        self.agents[a_idx].activity =
            format!("#{:04} · {}", tid, memory::truncate_chars(&title, 34));
        let mode = if live { "Starting CLI" } else { "Simulation" };

        self.push_chat(
            agent_name,
            "all",
            Some(tid),
            format!(
                "{mode} #{:04} '{}' (think: {} · estimated {} tok · estimated saving {} tok).",
                tid, title, capsule.effective_thinking, capsule.total_tokens, capsule.saved_tokens
            ),
            false,
            "system",
        );

        if live {
            if self.active_job.is_none() {
                self.active_job = Some(tid)
            } else {
                self.ops.extra.push(tid)
            }
            self.event(tid, &agent_id, "picked", &title);
        }
        if let Err(err) = self.save() {
            self.end_job(tid);
            self.release_task(tid, false);
            self.tasks[t_idx].status = TaskStatus::NeedsOwner;
            self.tasks[t_idx].blocked_reason = err.clone();
            self.broadcast();
            return Err(err);
        }
        if live {
            self.pending_job = Some(crate::runner::Job {
                task: self.tasks[t_idx].clone(),
                agent: self.agents[a_idx].clone(),
                root: self.project_dir.clone(),
                capsule,
            });
        }
        self.broadcast();
        Ok(format!("dispatched:#{:04}->{}", tid, agent_id))
    }

    pub fn import_handoff_readonly(&mut self) -> Result<String, String> {
        let tasks_dir = codeview::resolve(&self.project_dir, "handoff/tasks", true);
        let chat_file = codeview::resolve(&self.project_dir, "handoff/CHAT.md", false);
        if tasks_dir.is_err() && chat_file.is_err() {
            return Err("No handoff tasks or chat found".into());
        }
        let mut files: Vec<PathBuf> = tasks_dir
            .ok()
            .and_then(|p| fs::read_dir(p).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                !codeview::is_link(p)
                    && p.is_file()
                    && p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    && p.file_name().and_then(|s| s.to_str()) != Some("СПИСОК.md")
            })
            .collect();
        files.sort();
        if files.len() > 16 {
            let start = files.len() - 16;
            files = files[start..].to_vec();
        }

        let mut imported_tasks = 0u32;
        for path in files {
            let Ok(raw) = read_limited(&path, 1024 * 1024) else {
                continue;
            };
            let mut title = String::new();
            let mut from = "team".to_string();
            let mut to = String::new();
            let mut state_str = String::new();
            let mut files_line = String::new();
            let mut kolo = 0u32;
            for line in raw.trim_start_matches('\u{feff}').lines() {
                if line == "---" {
                    break;
                }
                if let Some(v) = line
                    .strip_prefix("Що:")
                    .or_else(|| line.strip_prefix("Title:"))
                {
                    title = v.trim().to_string();
                } else if let Some(v) = line
                    .strip_prefix("Від:")
                    .or_else(|| line.strip_prefix("From:"))
                {
                    from = v.trim().to_string();
                } else if let Some(v) = line
                    .strip_prefix("Кому:")
                    .or_else(|| line.strip_prefix("To:"))
                {
                    to = v.trim().to_string();
                } else if let Some(v) = line
                    .strip_prefix("Стан:")
                    .or_else(|| line.strip_prefix("Status:"))
                {
                    state_str = v.trim().to_lowercase();
                } else if let Some(v) = line
                    .strip_prefix("Файли:")
                    .or_else(|| line.strip_prefix("Files:"))
                {
                    files_line = v.trim().to_string();
                } else if let Some(v) = line
                    .strip_prefix("Коло:")
                    .or_else(|| line.strip_prefix("Round:"))
                {
                    kolo = v.trim().parse().unwrap_or(0);
                }
            }
            if title.is_empty() || self.tasks.iter().any(|t| t.title == title) {
                continue;
            }
            let status = if matches!(state_str.as_str(), "готово" | "done" | "completed") {
                TaskStatus::Done
            } else if state_str.contains("помилка")
                || state_str.contains("не вийшло")
                || matches!(state_str.as_str(), "blocked" | "failed" | "needs_owner")
            {
                TaskStatus::NeedsOwner
            } else if state_str.contains("робот")
                || matches!(state_str.as_str(), "in progress" | "in_progress")
            {
                TaskStatus::InProgress
            } else {
                TaskStatus::Queue
            };
            let parsed_files: Vec<String> = files_line
                .split([';', ','])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let (_, missing) = memory::validate_files(&self.project_dir, &parsed_files);
            let id = self.next_task_id;
            self.next_task_id += 1;
            let ts = now_hms();
            let blocked_reason = if !missing.is_empty() && status != TaskStatus::Done {
                format!(
                    "Imported failure ({}): missing paths detected by sqad",
                    state_str
                )
            } else if status == TaskStatus::NeedsOwner {
                format!("Imported state: {}", state_str)
            } else {
                String::new()
            };
            let assignee = match to.to_lowercase().as_str() {
                "claude" => Some("claude".into()),
                "astra" | "codex" => Some("codex".into()),
                "neon" => Some("gemini".into()),
                _ => None,
            };
            let deps = Vec::new();
            let status = if !missing.is_empty() && status != TaskStatus::Done {
                TaskStatus::NeedsOwner
            } else {
                status
            };
            let kind = TaskKind::Review;
            let t = Task {
                crew: Vec::new(),
                flow: vec![],
                ask_each: false,
                applied: None,
                id,
                title,
                description: format!(
                    "Imported from {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
                kind: kind.clone(),
                mode: "read".into(),
                status,
                author: from,
                assignee,
                reviewer: None,
                files: parsed_files,
                missing_files: missing,
                depends_on: deps,
                plans: default_plans_for_kind(&kind),
                use_browser: true,
                thinking_level: "auto".into(),
                branch: String::new(),
                review_round: kolo,
                max_review_rounds: self.config.max_review_rounds,
                est_tokens: 0,
                saved_tokens: 0,
                summary: String::new(),
                blocked_reason,
                owner_note: String::new(),
                created_at: ts.clone(),
                updated_at: ts,
                completed_seq: 0,
                worker_id: None,
            };
            self.tasks.push(t);
            let idx = self.tasks.len() - 1;
            self.recompute_task(idx);
            imported_tasks += 1;
        }

        let mut imported_msgs = 0u32;
        if let Ok(raw_chat) = chat_file.and_then(|p| read_limited(&p, 1024 * 1024)) {
            let blocks: Vec<&str> = raw_chat.split("\n**").collect();
            let start = blocks.len().saturating_sub(15);
            for b in &blocks[start..] {
                let mut lines = b.lines();
                let Some(header) = lines.next() else {
                    continue;
                };
                let body: String = lines.collect::<Vec<_>>().join(" ").trim().to_string();
                if body.is_empty() {
                    continue;
                }
                let from = header
                    .split("**")
                    .next()
                    .unwrap_or("agent")
                    .trim_start_matches('*')
                    .trim()
                    .to_string();
                if !self.chat.iter().any(|m| m.text == body) {
                    self.push_chat(from, "all", None, body, false, "chat");
                    imported_msgs += 1;
                }
            }
        }

        if imported_tasks + imported_msgs > 0 {
            self.save()?;
            self.broadcast();
        }
        Ok(format!(
            "Imported {} tasks and {} recent chat messages (read-only)",
            imported_tasks, imported_msgs
        ))
    }
}

fn sync_plan_status(p: &mut PlanStep) {
    if p.subplans.is_empty() {
        return;
    }
    let done_cnt = p.subplans.iter().filter(|s| s.done).count();
    if done_cnt == p.subplans.len() {
        p.status = "done".into();
    } else if done_cnt > 0 {
        p.status = "working".into();
    } else {
        p.status = "todo".into();
    }
}

fn lock_file(path: &Path, create: bool) -> Result<fs::File, String> {
    let lock = fs::OpenOptions::new()
        .create(create)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    lock.try_lock()
        .map_err(|_| "Project is already open or cannot be locked")?;
    Ok(lock)
}

fn check_storage(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Ok(_) if !codeview::is_link(path) => Ok(()),
        _ => Err(format!(
            "Unsafe or inaccessible storage: {}",
            path.display()
        )),
    }
}

fn read_storage(path: &Path) -> Result<Option<String>, String> {
    check_storage(path)?;
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot read {}: {e}", path.display())),
    }
}

fn read_limited(path: &Path, max: u64) -> Result<String, String> {
    let mut s = String::new();
    fs::File::open(path)
        .and_then(|f| f.take(max + 1).read_to_string(&mut s))
        .map_err(|e| e.to_string())?;
    if s.len() as u64 > max {
        return Err("Too large".into());
    }
    Ok(s)
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_state(data: &Json) -> Result<(), String> {
    let fail = "Invalid state.json schema. Original preserved.";
    if !matches!(data.get("config"), Some(Json::Obj(_))) {
        return Err(fail.into());
    }
    let rows = |k| data.get(k).and_then(Json::as_arr).ok_or(fail);
    let mut ids = std::collections::HashSet::new();
    for item in rows("agents")? {
        let a = Agent::from_json(item).ok_or(fail)?;
        if !valid_id(&a.id)
            || !ids.insert(a.id)
            || a.subagents.iter().any(|s| !valid_id(&s.id))
            || item
                .get("subagents")
                .is_some_and(|v| v.as_arr().map(|v| v.len()) != Some(a.subagents.len()))
        {
            return Err(fail.into());
        }
    }
    for (key, next) in [
        ("tasks", "next_task_id"),
        ("facts", "next_fact_id"),
        ("chat", "next_msg_id"),
    ] {
        let mut seen = std::collections::HashSet::new();
        let next = data
            .get_u64(next)
            .filter(|n| *n > 0 && *n < u32::MAX as u64)
            .ok_or(fail)?;
        for v in rows(key)? {
            let id = v.get_u64("id").ok_or(fail)?;
            if id == 0 || id >= next || !seen.insert(id) {
                return Err(fail.into());
            }
            if key == "tasks" {
                let task = Task::from_json(v).ok_or(fail)?;
                if let Some(plans) = v.get("plans").and_then(Json::as_arr) {
                    for (row, plan) in plans.iter().zip(&task.plans) {
                        if row.get("subplans").is_some_and(|s| {
                            s.as_arr().map(|a| a.len()) != Some(plan.subplans.len())
                        }) {
                            return Err(fail.into());
                        }
                    }
                }
                if v.get("depends_on")
                    .is_some_and(|d| d.as_arr().map(|a| a.len()) != Some(task.depends_on.len()))
                    || v.get("files")
                        .is_some_and(|d| d.as_arr().map(|a| a.len()) != Some(task.files.len()))
                    || task.title.trim().is_empty()
                    || v.get_str("status").as_deref() != Some(task.status.as_str())
                    || v.get_str("kind").as_deref() != Some(task.kind.as_str())
                    || v.get("plans")
                        .is_some_and(|p| p.as_arr().map(|a| a.len()) != Some(task.plans.len()))
                {
                    return Err(fail.into());
                }
            } else if v.get_str("text").is_none() {
                return Err(fail.into());
            }
        }
    }
    Ok(())
}

pub fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    check_storage(path).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let result = (|| {
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
