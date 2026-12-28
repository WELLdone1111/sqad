use crate::json::Json;

pub fn normalize_thinking(raw: &str, allow_inherit: bool) -> String {
    match raw.trim().to_lowercase().as_str() {
        "low" => "low".into(),
        "medium" | "med" => "medium".into(),
        "high" => "high".into(),
        "xhigh" | "max" => "xhigh".into(),
        "inherit" if allow_inherit => "inherit".into(),
        "auto" if !allow_inherit => "auto".into(),
        _ => {
            if allow_inherit {
                "inherit".into()
            } else {
                "auto".into()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskStatus {
    Queue,
    InProgress,
    Review,
    NeedsOwner,
    Done,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Queue => "queue",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Review => "review",
            TaskStatus::NeedsOwner => "needs_owner",
            TaskStatus::Done => "done",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "in_progress" => TaskStatus::InProgress,
            "review" => TaskStatus::Review,
            "needs_owner" => TaskStatus::NeedsOwner,
            "done" => TaskStatus::Done,
            _ => TaskStatus::Queue,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskKind {
    Fix,
    Review,
    Audit,
    Plan,
    Design,
}

impl TaskKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskKind::Fix => "fix",
            TaskKind::Review => "review",
            TaskKind::Audit => "audit",
            TaskKind::Plan => "plan",
            TaskKind::Design => "design",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "review" => TaskKind::Review,
            "audit" => TaskKind::Audit,
            "plan" => TaskKind::Plan,
            "design" => TaskKind::Design,
            _ => TaskKind::Fix,
        }
    }

    pub fn requires_write(&self) -> bool {
        matches!(self, TaskKind::Fix | TaskKind::Design)
    }
}

#[derive(Debug, Clone)]
pub struct SubPlan {
    pub id: u32,
    pub title: String,
    pub done: bool,
}

impl SubPlan {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::u32(self.id)),
            ("title", Json::str(&self.title)),
            ("done", Json::Bool(self.done)),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(SubPlan {
            id: v.get_u32("id")?,
            title: v.get_str("title").unwrap_or_default(),
            done: v.get_bool("done").unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone)]
pub struct PlanStep {
    pub id: u32,
    pub title: String,
    pub status: String, // "todo" | "working" | "done" | "blocked"
    pub subplans: Vec<SubPlan>,
}

impl PlanStep {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::u32(self.id)),
            ("title", Json::str(&self.title)),
            ("status", Json::str(&self.status)),
            (
                "subplans",
                Json::Arr(self.subplans.iter().map(|s| s.to_json()).collect()),
            ),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        let subplans = v
            .get("subplans")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(SubPlan::from_json).collect())
            .unwrap_or_default();
        Some(PlanStep {
            id: v.get_u32("id")?,
            title: v.get_str("title").unwrap_or_default(),
            status: v.get_str("status").unwrap_or_else(|| "todo".into()),
            subplans,
        })
    }
}

/// Auto-scaffolds a clean 3-level hierarchy (Task -> Plans -> Sub-plans) so every task
/// starts structured and token-focused.
pub fn default_plans_for_kind(kind: &TaskKind) -> Vec<PlanStep> {
    match kind {
        TaskKind::Fix => vec![
            PlanStep {
                id: 1,
                title: "Reproduce & Isolate".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Write minimal failing repro / test".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Pinpoint root cause (file:line)".into(),
                        done: false,
                    },
                ],
            },
            PlanStep {
                id: 2,
                title: "Implement & Guard".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Apply minimal diff in isolated git worktree".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Run targeted + regression tests".into(),
                        done: false,
                    },
                ],
            },
            PlanStep {
                id: 3,
                title: "Cross-Review & Distill".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Verify non-empty diff & hand off to reviewer".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Save 1-line memory_fact for future context".into(),
                        done: false,
                    },
                ],
            },
        ],
        TaskKind::Review | TaskKind::Audit => vec![
            PlanStep {
                id: 1,
                title: "Adversarial Check".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Inspect diff & try to break edge cases".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Disprove own top hypothesis before reporting".into(),
                        done: false,
                    },
                ],
            },
            PlanStep {
                id: 2,
                title: "Verdict & Distill".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Separate blockers from minor follow-ups".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Record verdict + 1-line memory_fact".into(),
                        done: false,
                    },
                ],
            },
        ],
        TaskKind::Design | TaskKind::Plan => vec![
            PlanStep {
                id: 1,
                title: "Value vs Friction (R-060)".into(),
                status: "todo".into(),
                subplans: vec![
                    SubPlan {
                        id: 1,
                        title: "Map what user work disappears vs added clicks".into(),
                        done: false,
                    },
                    SubPlan {
                        id: 2,
                        title: "Check live UI via agent-browser snapshot".into(),
                        done: false,
                    },
                ],
            },
            PlanStep {
                id: 2,
                title: "Approval Package".into(),
                status: "todo".into(),
                subplans: vec![SubPlan {
                    id: 1,
                    title: "Prepare clean preview / spec for Owner".into(),
                    done: false,
                }],
            },
        ],
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub crew: Vec<String>,
    pub flow: Vec<String>,
    pub ask_each: bool,
    pub applied: Option<crate::changes::Receipt>,
    pub id: u32,
    pub title: String,
    pub description: String,
    pub kind: TaskKind,
    pub mode: String, // "read" | "write"
    pub status: TaskStatus,
    pub author: String,
    pub assignee: Option<String>,
    pub reviewer: Option<String>,
    pub files: Vec<String>,
    pub missing_files: Vec<String>,
    pub depends_on: Vec<u32>,
    pub plans: Vec<PlanStep>,
    pub use_browser: bool,
    pub thinking_level: String, // "auto" | "low" | "medium" | "high" | "xhigh"
    pub branch: String,
    pub review_round: u32,
    pub max_review_rounds: u32,
    pub est_tokens: u32,
    pub saved_tokens: u32,
    pub summary: String,
    pub blocked_reason: String,
    pub owner_note: String,
    pub created_at: String,
    pub updated_at: String,
    pub completed_seq: u64,
    pub worker_id: Option<String>,
}

impl Task {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::u32(self.id)),
            ("title", Json::str(&self.title)),
            ("description", Json::str(&self.description)),
            ("kind", Json::str(self.kind.as_str())),
            ("mode", Json::str(&self.mode)),
            ("status", Json::str(self.status.as_str())),
            ("author", Json::str(&self.author)),
            ("assignee", Json::opt_str(&self.assignee)),
            ("reviewer", Json::opt_str(&self.reviewer)),
            (
                "files",
                Json::Arr(self.files.iter().map(Json::str).collect()),
            ),
            (
                "missing_files",
                Json::Arr(self.missing_files.iter().map(Json::str).collect()),
            ),
            (
                "depends_on",
                Json::Arr(self.depends_on.iter().map(|d| Json::u32(*d)).collect()),
            ),
            (
                "plans",
                Json::Arr(self.plans.iter().map(|p| p.to_json()).collect()),
            ),
            ("use_browser", Json::Bool(self.use_browser)),
            ("thinking_level", Json::str(&self.thinking_level)),
            ("branch", Json::str(&self.branch)),
            ("review_round", Json::u32(self.review_round)),
            ("max_review_rounds", Json::u32(self.max_review_rounds)),
            ("est_tokens", Json::u32(self.est_tokens)),
            ("saved_tokens", Json::u32(self.saved_tokens)),
            ("summary", Json::str(&self.summary)),
            ("blocked_reason", Json::str(&self.blocked_reason)),
            ("owner_note", Json::str(&self.owner_note)),
            ("created_at", Json::str(&self.created_at)),
            ("updated_at", Json::str(&self.updated_at)),
            ("completed_seq", Json::u64(self.completed_seq)),
            ("worker_id", Json::opt_str(&self.worker_id)),
            ("flow", Json::Arr(self.flow.iter().map(Json::str).collect())),
            ("ask_each", Json::Bool(self.ask_each)),
            ("crew", Json::Arr(self.crew.iter().map(Json::str).collect())),
            (
                "applied",
                self.applied
                    .as_ref()
                    .map(|r| r.json())
                    .unwrap_or(Json::Null),
            ),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        let kind = TaskKind::from_str(&v.get_str("kind").unwrap_or_else(|| "fix".into()));
        let depends_on = v
            .get("depends_on")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(|x| x.as_u32()).collect())
            .unwrap_or_default();
        let plans = v
            .get("plans")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(PlanStep::from_json).collect())
            .unwrap_or_else(|| default_plans_for_kind(&kind));

        Some(Task {
            crew: v.get_str_vec("crew"),
            flow: v.get_str_vec("flow"),
            ask_each: v.get_bool("ask_each").unwrap_or(false),
            applied: match v.get("applied") {
                Some(Json::Null) | None => None,
                Some(val) => Some(crate::changes::Receipt::parse(val)?),
            },
            id: v.get_u32("id")?,
            title: v.get_str("title").unwrap_or_default(),
            description: v.get_str("description").unwrap_or_default(),
            kind,
            mode: v.get_str("mode").unwrap_or_else(|| "write".into()),
            status: TaskStatus::from_str(&v.get_str("status").unwrap_or_else(|| "queue".into())),
            author: v.get_str("author").unwrap_or_else(|| "Owner".into()),
            assignee: v.get_str("assignee"),
            reviewer: v.get_str("reviewer"),
            files: v.get_str_vec("files"),
            missing_files: v.get_str_vec("missing_files"),
            depends_on,
            plans,
            use_browser: v.get_bool("use_browser").unwrap_or(true),
            thinking_level: normalize_thinking(
                &v.get_str("thinking_level").unwrap_or_else(|| "auto".into()),
                false,
            ),
            branch: v.get_str("branch").unwrap_or_default(),
            review_round: v.get_u32("review_round").unwrap_or(0),
            max_review_rounds: v.get_u32("max_review_rounds").unwrap_or(2),
            est_tokens: v.get_u32("est_tokens").unwrap_or(0),
            saved_tokens: v.get_u32("saved_tokens").unwrap_or(0),
            summary: v.get_str("summary").unwrap_or_default(),
            blocked_reason: v.get_str("blocked_reason").unwrap_or_default(),
            owner_note: v.get_str("owner_note").unwrap_or_default(),
            created_at: v.get_str("created_at").unwrap_or_default(),
            completed_seq: v.get_u64("completed_seq").unwrap_or(0),
            worker_id: v.get_str("worker_id"),
            updated_at: v.get_str("updated_at").unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct SubAgent {
    pub id: String,
    pub label: String,
    pub status: String, // "working" | "done" | "error"
    pub activity: String,
    pub task_id: Option<u32>,
    pub plan_id: Option<u32>,
    pub subplan_id: Option<u32>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub tokens_used: u32,
}

impl SubAgent {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(&self.id)),
            ("label", Json::str(&self.label)),
            ("status", Json::str(&self.status)),
            ("activity", Json::str(&self.activity)),
            ("task_id", Json::opt_u32(self.task_id)),
            ("plan_id", Json::opt_u32(self.plan_id)),
            ("subplan_id", Json::opt_u32(self.subplan_id)),
            ("started_at", Json::u64(self.started_at)),
            ("finished_at", Json::opt_u64(self.finished_at)),
            ("tokens_used", Json::u32(self.tokens_used)),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(SubAgent {
            id: v.get_str("id")?,
            label: v.get_str("label").unwrap_or_default(),
            status: v.get_str("status").unwrap_or_else(|| "working".into()),
            activity: v.get_str("activity").unwrap_or_default(),
            task_id: v.get_u32("task_id"),
            plan_id: v.get_u32("plan_id"),
            subplan_id: v.get_u32("subplan_id"),
            started_at: v.get_u64("started_at").unwrap_or(0),
            finished_at: v.get_u64("finished_at"),
            tokens_used: v.get_u32("tokens_used").unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub gender: String, // "male" | "female" | "neutral"
    pub role: String,
    pub cli_cmd: String,
    pub thinking_level: String, // "inherit" | "low" | "medium" | "high" | "xhigh"
    pub color: String,
    pub status: String, // "idle" | "working" | "reviewing" | "orchestrating" | "break" | "sleeping" | "paused"
    pub activity: String,
    pub can_write: bool,
    pub current_task: Option<u32>,
    pub started_at: Option<u64>,
    pub cooldown_until: Option<u64>,
    pub cooldown_reason: String,
    pub tasks_done: u32,
    pub tokens_used: u64,
    pub tokens_saved: u64,
    pub subagents: Vec<SubAgent>,
}

impl Agent {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(&self.id)),
            ("name", Json::str(&self.name)),
            ("gender", Json::str(&self.gender)),
            ("role", Json::str(&self.role)),
            ("cli_cmd", Json::str(&self.cli_cmd)),
            ("thinking_level", Json::str(&self.thinking_level)),
            ("color", Json::str(&self.color)),
            ("status", Json::str(&self.status)),
            ("activity", Json::str(&self.activity)),
            ("can_write", Json::Bool(self.can_write)),
            ("current_task", Json::opt_u32(self.current_task)),
            ("started_at", Json::opt_u64(self.started_at)),
            ("cooldown_until", Json::opt_u64(self.cooldown_until)),
            ("cooldown_reason", Json::str(&self.cooldown_reason)),
            ("tasks_done", Json::u32(self.tasks_done)),
            ("tokens_used", Json::u64(self.tokens_used)),
            ("tokens_saved", Json::u64(self.tokens_saved)),
            (
                "subagents",
                Json::Arr(self.subagents.iter().map(|s| s.to_json()).collect()),
            ),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        let subagents = v
            .get("subagents")
            .and_then(|a| a.as_arr())
            .map(|arr| arr.iter().filter_map(SubAgent::from_json).collect())
            .unwrap_or_default();
        let raw_st = v.get_str("status").unwrap_or_else(|| "idle".into());
        let norm_st = if raw_st == "cooldown" {
            "sleeping".into()
        } else {
            raw_st
        };
        let id = v.get_str("id")?;
        let gender = v.get_str("gender").unwrap_or_else(|| match id.as_str() {
            "claude" => "male".into(),
            "codex" | "gemini" => "female".into(),
            _ => "neutral".into(),
        });
        Some(Agent {
            id,
            name: v.get_str("name").unwrap_or_default(),
            gender,
            role: v.get_str("role").unwrap_or_default(),
            cli_cmd: v.get_str("cli_cmd").unwrap_or_default(),
            thinking_level: normalize_thinking(
                &v.get_str("thinking_level")
                    .unwrap_or_else(|| "inherit".into()),
                true,
            ),
            color: v.get_str("color").unwrap_or_else(|| "#d6a85c".into()),
            status: norm_st,
            activity: v.get_str("activity").unwrap_or_default(),
            can_write: v.get_bool("can_write").unwrap_or(true),
            current_task: v.get_u32("current_task"),
            started_at: v.get_u64("started_at"),
            cooldown_until: v.get_u64("cooldown_until"),
            cooldown_reason: v.get_str("cooldown_reason").unwrap_or_default(),
            tasks_done: v.get_u32("tasks_done").unwrap_or(0),
            tokens_used: v.get_u64("tokens_used").unwrap_or(0),
            tokens_saved: v.get_u64("tokens_saved").unwrap_or(0),
            subagents,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub id: u64,
    pub ts: String,
    pub from: String,
    pub to: String,
    pub task_id: Option<u32>,
    pub text: String,
    pub is_owner: bool,
    pub image: bool,
    pub kind: String, // "chat" | "system" | "decision" | "alert"
}

impl ChatMessage {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::u64(self.id)),
            ("ts", Json::str(&self.ts)),
            ("from", Json::str(&self.from)),
            ("to", Json::str(&self.to)),
            ("task_id", Json::opt_u32(self.task_id)),
            ("text", Json::str(&self.text)),
            ("is_owner", Json::Bool(self.is_owner)),
            ("image", Json::Bool(self.image)),
            ("kind", Json::str(&self.kind)),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(ChatMessage {
            id: v.get_u64("id")?,
            ts: v.get_str("ts").unwrap_or_default(),
            from: v.get_str("from").unwrap_or_default(),
            to: v.get_str("to").unwrap_or_else(|| "all".into()),
            task_id: v.get_u32("task_id"),
            text: v.get_str("text").unwrap_or_default(),
            image: v.get_bool("image").unwrap_or(false),
            is_owner: v.get_bool("is_owner").unwrap_or(false),
            kind: v.get_str("kind").unwrap_or_else(|| "chat".into()),
        })
    }
}

#[derive(Debug, Clone)]
pub struct MemoryFact {
    pub id: u32,
    pub tags: Vec<String>,
    pub files: Vec<String>,
    pub text: String,
    pub source_task: Option<u32>,
    pub created_at: String,
    pub pinned: bool,
}

impl MemoryFact {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::u32(self.id)),
            ("tags", Json::Arr(self.tags.iter().map(Json::str).collect())),
            (
                "files",
                Json::Arr(self.files.iter().map(Json::str).collect()),
            ),
            ("text", Json::str(&self.text)),
            ("source_task", Json::opt_u32(self.source_task)),
            ("created_at", Json::str(&self.created_at)),
            ("pinned", Json::Bool(self.pinned)),
        ])
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(MemoryFact {
            id: v.get_u32("id")?,
            tags: v.get_str_vec("tags"),
            files: v.get_str_vec("files"),
            text: v.get_str("text").unwrap_or_default(),
            source_task: v.get_u32("source_task"),
            created_at: v.get_str("created_at").unwrap_or_default(),
            pinned: v.get_bool("pinned").unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub project_name: String,
    pub owner_name: String, // empty on first launch -> triggers onboarding wizard!
    pub setup_completed: bool,
    pub default_thinking: String, // "auto" | "low" | "medium" | "high" | "xhigh"
    pub banter_level: String,     // "spicy" | "dry" | "clean"
    pub agent_browser_default: bool,
    pub max_review_rounds: u32,
    pub max_prompt_tokens: u32,
    pub brief_max_tokens: u32,
    pub paused_all: bool,
    pub live_cli: bool,
}

impl Config {
    pub fn owner_label(&self) -> &str {
        if self.owner_name.trim().is_empty() {
            "Owner"
        } else {
            self.owner_name.trim()
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("project_name", Json::str(&self.project_name)),
            ("owner_name", Json::str(&self.owner_name)),
            ("setup_completed", Json::Bool(self.setup_completed)),
            ("default_thinking", Json::str(&self.default_thinking)),
            ("banter_level", Json::str(&self.banter_level)),
            (
                "agent_browser_default",
                Json::Bool(self.agent_browser_default),
            ),
            ("max_review_rounds", Json::u32(self.max_review_rounds)),
            ("max_prompt_tokens", Json::u32(self.max_prompt_tokens)),
            ("brief_max_tokens", Json::u32(self.brief_max_tokens)),
            ("paused_all", Json::Bool(self.paused_all)),
            ("live_cli", Json::Bool(self.live_cli)),
        ])
    }

    pub fn from_json(v: &Json) -> Self {
        let owner_name = v.get_str("owner_name").unwrap_or_default();
        let setup_completed = v
            .get_bool("setup_completed")
            .unwrap_or(!owner_name.trim().is_empty());
        Config {
            project_name: v
                .get_str("project_name")
                .unwrap_or_else(|| "Project".into()),
            owner_name,
            setup_completed,
            default_thinking: normalize_thinking(
                &v.get_str("default_thinking")
                    .unwrap_or_else(|| "auto".into()),
                false,
            ),
            banter_level: v.get_str("banter_level").unwrap_or_else(|| "spicy".into()),
            agent_browser_default: v.get_bool("agent_browser_default").unwrap_or(true),
            max_review_rounds: v.get_u32("max_review_rounds").unwrap_or(2),
            max_prompt_tokens: v.get_u32("max_prompt_tokens").unwrap_or(4500),
            brief_max_tokens: v.get_u32("brief_max_tokens").unwrap_or(450),
            paused_all: v.get_bool("paused_all").unwrap_or(false),
            live_cli: v.get_bool("live_cli").unwrap_or(false),
        }
    }
}
