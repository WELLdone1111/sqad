use crate::{
    codeview, json, memory,
    model::{TaskKind, TaskStatus},
    runner,
    store::{AppState, SharedState},
};
use std::{fs, path::PathBuf, sync::mpsc};

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        static ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(
            "sqad_regression_{}_{}_{}",
            std::process::id(),
            crate::store::now_unix(),
            n
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn open(&self) -> SharedState {
        AppState::open(self.0.clone(), false).unwrap()
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn add(s: &mut AppState, agent: &str, files: Vec<String>) -> u32 {
    s.create_task(
        format!("Test {}", s.next_task_id),
        "".into(),
        TaskKind::Audit,
        files,
        vec![],
        Some(agent.into()),
        "Owner".into(),
        false,
        None,
    )
    .unwrap()
    .id
}

#[test]
fn state_recovery_and_exclusive_open() {
    let p = Project::new();
    let db = p.0.join(".sqad/state.json");
    let brief = p.0.join(".sqad/brief.md");
    let st = p.open();
    assert!(AppState::open(p.0.clone(), false).is_err());
    assert!(!p.0.join(".sqad").exists());
    st.lock().unwrap().set_brief("first edit".into()).unwrap();
    fs::write(&brief, "manual edit").unwrap();
    add(&mut st.lock().unwrap(), "claude", vec![]);
    assert_eq!(fs::read_to_string(&brief).unwrap(), "manual edit");
    assert!(st.lock().unwrap().set_brief("stale edit".into()).is_err());
    drop(st);
    assert_eq!(p.open().lock().unwrap().tasks.len(), 1);
    for raw in ["{", "{}", "[]", r#"{"tasks":[{}]}"#] {
        fs::write(&db, raw).unwrap();
        assert!(AppState::open(p.0.clone(), false).is_err());
        assert_eq!(fs::read_to_string(&db).unwrap(), raw);
    }
}

#[test]
fn file_policy_and_dispatch_recheck() {
    let p = Project::new();
    let outside = Project::new();
    fs::write(outside.0.join("external"), "test").unwrap();
    fs::write(p.0.join(".env"), "dummy").unwrap();
    fs::write(p.0.join("one..two.txt"), "test").unwrap();
    let state = p.open();
    let mut s = state.lock().unwrap();
    for file in [
        ".env",
        ".sqad/state.json",
        "..",
        ".sqad",
        "D:foo",
        "x:stream",
        outside.0.join("external").to_str().unwrap(),
    ] {
        assert!(codeview::read_project_file(&p.0, file).is_err());
        assert!(memory::validate_files(&p.0, &[file.into()]).0.is_empty());
        assert!(codeview::read_git_diff(&p.0, Some(file)).is_err());
    }
    assert!(codeview::read_project_file(&p.0, "one..two.txt").is_ok());
    add(&mut s, "claude", vec!["one..two.txt".into()]);
    fs::rename(p.0.join("one..two.txt"), p.0.join("moved")).unwrap();
    assert_eq!(s.scheduler_tick().unwrap(), "missing_files");
    assert_eq!(s.tasks[0].status, TaskStatus::NeedsOwner);
    assert_eq!(s.agents[0].status, "idle");
}

#[test]
fn eligible_pair_and_independent_review() {
    let p = Project::new();
    let state = p.open();
    let mut s = state.lock().unwrap();
    let id = add(&mut s, "claude", vec![]);
    add(&mut s, "claude", vec![]);
    add(&mut s, "codex", vec![]);
    assert!(s.scheduler_tick().unwrap().ends_with("claude"));
    assert!(s.scheduler_tick().unwrap().ends_with("codex"));
    assert_eq!(s.agents[0].tokens_used, 0);
    assert!(s
        .move_task(id, Some(TaskStatus::Done), None, None, None)
        .is_err());
    s.move_task(id, Some(TaskStatus::Review), None, None, None)
        .unwrap();
    for reviewer in ["Claude", "claude", "unknown"] {
        assert!(s
            .submit_review(id, reviewer.into(), "approve", "".into(), None)
            .is_err());
    }
    s.submit_review(id, "codex".into(), "approve", "ok".into(), None)
        .unwrap();
    assert_eq!(s.agents[0].status, "idle");
    assert_eq!(s.agents[1].current_task, Some(3));
    assert!(s.scheduler_tick().unwrap().ends_with("claude"));
    assert!(s
        .submit_review(id, "codex".into(), "approve", "".into(), None)
        .is_err());
}

#[test]
fn graph_rejects_cycles_and_missing_dependencies() {
    let p = Project::new();
    let state = p.open();
    let mut s = state.lock().unwrap();
    add(&mut s, "claude", vec![]);
    add(&mut s, "codex", vec![]);
    let mut deps =
        |id, d| s.update_task_plans(id, "set_deps", None, None, String::new(), Some(vec![d]));
    assert!(deps(1, 2).is_ok());
    assert!(deps(2, 1).is_err());
    assert!(deps(1, 1).is_err());
    assert!(deps(2, 99).is_err());
}

#[test]
fn memory_budget_order_and_isolation() {
    let p = Project::new();
    let state = p.open();
    let mut s = state.lock().unwrap();
    s.brief = "ї".repeat(1800);
    for _ in 1..=7 {
        add(&mut s, "claude", vec![]);
    }
    for id in (1..=6).rev() {
        s.owner_decision(id, "approve", format!("summary-{id}"))
            .unwrap();
    }
    s.move_task(7, Some(TaskStatus::Review), None, None, None)
        .unwrap();
    s.submit_review(
        7,
        "codex".into(),
        "return",
        "redo".into(),
        Some("task-specific".into()),
    )
    .unwrap();
    s.push_chat("Owner", "all", Some(1), "unrelated text", true, "decision");
    s.push_chat("Owner", "all", None, "shared note", true, "decision");
    let cap = s.capsule_for_task(&s.tasks[6]);
    assert!(cap.tier0_tokens <= 450);
    assert_eq!(cap.total_tokens, memory::estimate_tokens(&cap.prompt_text));
    assert!(cap.prompt_text.contains("summary-1"));
    assert!(!cap.prompt_text.contains("summary-6"));
    assert!(cap.prompt_text.contains("task-specific"));
    assert!(cap.prompt_text.contains("shared note"));
    assert!(!cap.prompt_text.contains("unrelated text"));
}

#[test]
fn stream_coalesces_and_pin_rotation_revokes() {
    let p = Project::new();
    let state = p.open();
    let mut s = state.lock().unwrap();
    s.access_pin = "838184".into();
    let (tx, rx) = mpsc::sync_channel(1);
    s.subscribers.push(tx);
    for _ in 0..100 {
        s.broadcast();
    }
    assert!(!s.snapshot_json().to_string_compact().contains("838184"));
    assert!(rx.try_recv().is_ok());
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    s.configure_network(false, 0, String::new());
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(s.net_endpoints.is_empty());
}

#[test]
fn live_result_requires_review_and_errors_escalate() {
    let p = Project::new();
    let st = AppState::open(p.0.clone(), true).unwrap();
    let mut s = st.lock().unwrap();
    s.config.setup_completed = true;
    let id = add(&mut s, "claude", vec![]);
    assert_eq!(s.scheduler_tick().unwrap(), "paused");
    s.config.paused_all = false;
    s.scheduler_tick().unwrap();
    assert_eq!(s.pending_job.take().unwrap().task.id, id);
    assert!(s.owner_decision(id, "approve", String::new()).is_err());
    runner::finish(&mut s, id, Ok("ok\nmemory_fact: Result".into())).unwrap();
    assert_eq!(s.tasks[0].status, TaskStatus::Review);
    assert_eq!(s.facts.last().unwrap().source_task, Some(id));
    assert_eq!(s.agents[0].current_task, None);
    let second = add(&mut s, "codex", vec![]);
    s.scheduler_tick().unwrap();
    s.pending_job.take();
    runner::finish(&mut s, second, Err("timed out".into())).unwrap();
    assert_eq!(s.tasks[1].status, TaskStatus::NeedsOwner);
}

#[test]
fn json_limits_and_unicode() {
    assert!(json::parse(&format!("{}0{}", "[".repeat(52), "]".repeat(52))).is_err());
    assert!(json::parse(r#""\ud800""#).is_err());
    assert_eq!(
        json::parse(r#""\ud83d\ude03""#).unwrap().as_str(),
        Some("😃")
    );
    assert!(json::parse("4294967296").unwrap().as_u32().is_none());
    assert!(json::parse("2.5").unwrap().as_u32().is_none());
}

#[test]
fn interrupted_cli_is_not_relaunched() {
    let p = Project::new();
    let st = AppState::open(p.0.clone(), true).unwrap();
    {
        let mut s = st.lock().unwrap();
        s.config.setup_completed = true;
        s.config.paused_all = false;
        add(&mut s, "codex", vec![]);
        s.scheduler_tick().unwrap();
        assert_eq!(s.active_job, Some(1));
    }
    drop(st);
    let st = p.open();
    let s = st.lock().unwrap();
    assert_eq!(s.tasks[0].status, TaskStatus::NeedsOwner);
    assert!(s.tasks[0].blocked_reason.contains("Interrupted"));
    assert_eq!(s.agents[1].status, "idle");
}

#[test]
fn strict_json_never_silently_changes_values() {
    for raw in ["-", "1.", "01", "-.2", r#"{"x":1,"x":2}"#] {
        assert!(json::parse(raw).is_err(), "{raw}");
    }
}

#[test]
fn chat_addresses_and_provider_output() {
    use crate::chat::address;
    assert_eq!(
        address("#0012 @claude: review", "all"),
        ("claude".into(), false)
    );
    assert_eq!(address("@allison hi", "all"), ("allison".into(), false));
    assert_eq!(address("team structure", "all"), ("all".into(), false));
    assert_eq!(address("команда для тестів", "all"), ("all".into(), false));
    assert_eq!(address("@all hi", "all"), ("all".into(), true));
    assert_eq!(address("@agy hi", "all"), ("antigravity".into(), false));
    let result = r#"{"event":"assistant","text":"partial"}
{"event":"result","result":{"response":"готово"}}"#;
    assert_eq!(runner::agy_result(result).unwrap(), "готово");
    assert!(runner::agy_result(
        r#"{"event":"result","result":{"is_error":true,"response":"error"}}"#
    )
    .is_err());
}

#[test]
fn chat_is_local_bounded_and_independent_of_task_pause() {
    let p = Project::new();
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    st.config.setup_completed = true;
    st.config.paused_all = true;
    st.env_tools =
        json::parse(r#"{"codex":true,"claude":false,"agy":false,"gemini":false}"#).unwrap();
    let jobs = crate::chat::prepare(&st, "all", false, None, "hi").unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id(), "codex");
    assert!(crate::chat::prepare(&st, "claude", false, None, "hi").is_err());
    st.chat_pending.push("codex".into());
    assert!(crate::chat::prepare(&st, "codex", false, None, "hi").is_err());
    st.chat_pending.clear();
    st.lan_enabled = true;
    assert!(crate::chat::prepare(&st, "all", true, None, "hi").is_err());
}

#[test]
fn manual_run_only_dispatches_the_selected_card() {
    let p = Project::new();
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    st.config.setup_completed = true;
    st.env_tools = json::parse(r#"{"codex":true}"#).unwrap();
    let first = add(&mut st, "codex", vec![]);
    let selected = add(&mut st, "codex", vec![]);
    st.lan_enabled = true;
    assert!(st.run_card(selected).is_err());
    st.lan_enabled = false;
    st.chat_pending.push("codex".into());
    assert!(st.run_card(selected).is_err());
    st.chat_pending.clear();
    assert!(st.run_card(selected).unwrap().starts_with("dispatched"));
    assert_eq!(st.active_job, Some(selected));
    assert!(st.pending_job.is_some());
    assert!(st.run_card(first).is_err());
    assert!(!st.config.live_cli);
    assert_eq!(st.tasks[0].status, TaskStatus::Queue);
    assert!(st
        .owner_decision(selected, "approve", String::new())
        .is_err());
    st.pending_job.take();
    runner::finish(&mut st, selected, Ok("result".into())).unwrap();
    assert_eq!(st.tasks[1].status, TaskStatus::Review);
    st.owner_decision(selected, "requeue", "check spacing".into())
        .unwrap();
    assert!(st
        .capsule_for_task(&st.tasks[1])
        .prompt_text
        .contains("check spacing"));
}

#[test]
fn read_existing_notes_without_creating_files() {
    let p = Project::new();
    let dir = &p.0;
    for name in ["TEAM", "handoff/tasks", "docs", "src", ".sqad-hidden"] {
        fs::create_dir_all(dir.join(name)).unwrap()
    }
    for rel in [
        "HANDOFF.md",
        "TEAM/roles.md",
        "handoff/tasks/1.MD",
        "docs/Team-notes.txt",
        "AGENTS.md",
        "src/main.rs",
        "TEAM/.env.md",
        "TEAM/image.jpg",
        ".sqad-hidden/TEAM.md",
    ] {
        fs::write(dir.join(rel), format!("Original {rel}")).unwrap()
    }
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    assert_eq!(st.notes.files.len(), 5, "{:?}", st.notes.files);
    assert!(st.notes.context.is_empty());
    assert!(st.select_notes(vec!["../outside.md".into()]).is_err());
    st.select_notes(vec!["TEAM/roles.md".into()]).unwrap();
    assert!(st.notes.context.contains("Original TEAM/roles.md"));
    assert!(st.import_handoff_readonly().unwrap().contains("0 tasks"));
    assert!(!dir.join(".sqad").exists());
    assert_eq!(
        fs::read_to_string(dir.join("TEAM/roles.md")).unwrap(),
        "Original TEAM/roles.md"
    );
    fs::write(dir.join("TEAM/roles.md"), "Revised instructions").unwrap();
    st.refresh_notes();
    assert!(st.notes.context.contains("Revised instructions"));
    assert!(!dir.join(".sqad").exists());
    add(&mut st, "codex", vec![]);
    assert!(st
        .capsule_for_task(&st.tasks[0])
        .prompt_text
        .contains("Revised instructions"));
    assert!(!dir.join(".sqad/brief.md").exists());
    fs::remove_file(dir.join("TEAM/roles.md")).unwrap();
    st.refresh_notes();
    assert!(st.notes.context.is_empty());
}

#[test]
fn project_switch_is_isolated_and_cannot_interrupt_work() {
    let a = Project::new();
    let b = Project::new();
    fs::write(a.0.join("team.md"), "project a").unwrap();
    fs::write(b.0.join("HANDOFF.txt"), "project b").unwrap();
    let shared = a.open();
    let mut st = shared.lock().unwrap();
    st.prepare_local();
    st.listen_port = 12345;
    st.chat_live = true;
    st.select_notes(vec!["team.md".into()]).unwrap();
    add(&mut st, "codex", vec![]);
    st.chat_pending.push("codex".into());
    assert!(st.switch_project(b.0.clone()).is_err());
    st.chat_pending.clear();
    st.lan_enabled = true;
    assert!(st.switch_project(b.0.clone()).is_err());
    st.lan_enabled = false;
    st.active_job = Some(1);
    assert!(st.switch_project(b.0.clone()).is_err());
    st.active_job = None;
    assert!(st.switch_project(b.0.join("missing")).is_err());
    let (tx, rx) = mpsc::sync_channel(1);
    st.subscribers.push(tx);
    st.switch_project(b.0.clone()).unwrap();
    rx.try_recv().unwrap();
    assert_eq!(st.listen_port, 12345);
    assert_eq!(st.generation, 2);
    assert!(!st.chat_live && !st.config.live_cli);
    assert!(st.tasks.is_empty() && st.notes.context.is_empty());
    assert_eq!(st.notes.files, vec!["HANDOFF.txt"]);
    assert!(!b.0.join(".sqad").exists());
    st.switch_project(a.0.clone()).unwrap();
    assert_eq!(st.tasks.len(), 1);
    assert!(st.notes.selected.is_empty());
}

#[test]
fn handoff_import_respects_existing_files_and_is_repeatable() {
    let p = Project::new();
    let folder = p.0.join("handoff");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("CHAT.md"), "**Lead**\nOne update").unwrap();
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    st.import_handoff_readonly().unwrap();
    assert_eq!(st.chat.last().unwrap().text, "One update");
    let count = st.chat.len();
    assert!(!folder.join("tasks").exists());
    fs::create_dir(folder.join("tasks")).unwrap();
    let file = folder.join("tasks/001.MD");
    let body = "Title: Initial review\nTo: codex\nStatus: Done\n";
    fs::write(&file, body).unwrap();
    for _ in 0..2 {
        st.import_handoff_readonly().unwrap();
    }
    assert_eq!(st.tasks.len(), 1);
    assert_eq!(st.tasks[0].status, TaskStatus::Done);
    assert_eq!(st.chat.len(), count);
    assert_eq!(fs::read_to_string(file).unwrap(), body);
}

fn demo_repo() -> Project {
    let p = Project::new();
    let git = |args: &[&str]| runner::git(&p.0, args).unwrap();
    git(&["init", "-q"]);
    fs::write(p.0.join("note.txt"), "base\n").unwrap();
    fs::write(p.0.join("other.txt"), "keep\n").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-m",
        "initial",
    ]);
    p
}
#[test]
fn apply_and_reverse_only_reviewed_changes() {
    let p = demo_repo();
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    let id = st
        .create_task(
            "Change".into(),
            "".into(),
            TaskKind::Fix,
            vec![],
            vec![],
            None,
            "Owner".into(),
            false,
            None,
        )
        .unwrap()
        .id;
    let dir = runner::ensure_worktree(&st.project_dir, id).unwrap();
    st.tasks[0].status = TaskStatus::Review;
    fs::write(dir.join("note.txt"), "changed\n").unwrap();
    let added = "new file.txt";
    fs::write(dir.join(added), "new\n").unwrap();
    let request = |action: &str, preview: &json::Json| {
        json::Json::obj(vec![
            ("action", json::Json::str(action)),
            ("id", json::Json::u32(id)),
            (
                "base",
                json::Json::str(preview.get_str("base").unwrap_or_default()),
            ),
            (
                "tree",
                json::Json::str(preview.get_str("tree").unwrap_or_default()),
            ),
        ])
    };
    let preview = crate::changes::action(&mut st, &request("preview", &json::Json::Null)).unwrap();
    assert!(preview.get_str("diff").unwrap().contains("+changed"));
    let apply = request("apply", &preview);
    let undo = request("undo", &preview);
    fs::write(p.0.join("note.txt"), "local\n").unwrap();
    assert!(crate::changes::action(&mut st, &apply).is_err());
    assert!(!p.0.join(added).exists());
    fs::write(p.0.join("note.txt"), "base\n").unwrap();
    fs::write(p.0.join("other.txt"), "independent edits\n").unwrap();
    fs::write(dir.join(added), "later\n").unwrap();
    assert!(crate::changes::action(&mut st, &apply).is_err());
    fs::write(dir.join(added), "new\n").unwrap();
    crate::changes::action(&mut st, &apply).unwrap();
    let post = fs::read(p.0.join(added)).unwrap();
    assert_eq!(
        fs::read_to_string(p.0.join("note.txt")).unwrap().trim(),
        "changed"
    );
    assert!(runner::git(&p.0, &["diff", "--cached", "--name-only"])
        .unwrap()
        .is_empty());
    assert!(st.owner_decision(id, "requeue", "".into()).is_err());
    st.owner_decision(id, "approve", "".into()).unwrap();
    drop(st);
    drop(shared);
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    fs::write(p.0.join(added), "manual\n").unwrap();
    assert!(crate::changes::action(&mut st, &undo).is_err());
    fs::write(p.0.join(added), post).unwrap();
    crate::changes::action(&mut st, &undo).unwrap();
    assert!(!p.0.join(added).exists());
    assert_eq!(
        fs::read_to_string(p.0.join("note.txt")).unwrap().trim(),
        "base"
    );
    assert_eq!(
        fs::read_to_string(p.0.join("other.txt")).unwrap(),
        "independent edits\n"
    );
    fs::write(dir.join(".env"), "do not publish").unwrap();
    assert!(crate::changes::action(&mut st, &request("preview", &json::Json::Null)).is_err());
}
#[test]
fn team_scope_and_approval() {
    let p = demo_repo();
    let shared = p.open();
    let mut st = shared.lock().unwrap();
    st.prepare_local();
    st.env_tools = json::parse(r#"{"codex":true,"gemini":true}"#).unwrap();
    let r=json::parse(r#"{"goal":"Fix the footer","steps":["investigate","fix","verify"],"crew":["gemini","codex","gemini"],"write":true,"approve_calls":3}"#).unwrap();
    st.lan_enabled = true;
    assert!(st.start_team(&r).is_err());
    st.lan_enabled = false;
    st.chat_pending.push("gemini".into());
    assert!(st.start_team(&r).is_err());
    st.chat_pending.clear();
    assert!(st.tasks.is_empty());
    st.start_team(&r).unwrap();
    assert_eq!(st.active_job, Some(1));
    assert!(st.reserved("gemini"));
    assert!(crate::chat::prepare(&st, "gemini", false, None, "hi").is_err());
    assert!(st.start_team(&r).is_err());
    assert!(!st.config.live_cli);
}

#[test]
fn project_roles_and_short_runs() {
    let p = demo_repo();
    {
        let shared = p.open();
        let mut st = shared.lock().unwrap();
        st.prepare_local();
        st.env_tools = json::parse(r#"{"codex":true,"gemini":true}"#).unwrap();
        let request = json::parse(
            r#"{"plan":["gemini"],"build":["codex"],"review":["gemini"],"handoff":150}"#,
        )
        .unwrap();
        st.assign_roles(&request).unwrap();
        assert!(st.check_crew(&["codex".into()], true).is_ok());
        assert!(st
            .check_crew(&["codex".into(), "gemini".into()], true)
            .is_ok());
        assert!(st
            .check_crew(&["codex".into(), "codex".into()], true)
            .is_err());
        assert!(st.check_crew(&["codex".into()], false).is_err());
        assert!(st.check_crew(&["gemini".into()], true).is_err());
        assert!(st.check_crew(&[], false).is_err());
        let invalid =
            json::parse(r#"{"plan":[],"build":["gemini"],"review":[],"handoff":150}"#).unwrap();
        assert!(st.assign_roles(&invalid).is_err());
        let r=json::parse(r#"{"goal":"Explain the layout","steps":["inspect"],"crew":["gemini"],"write":false,"approve_calls":2}"#).unwrap();
        assert!(st.start_team(&r).is_err());
        assert!(st.tasks.is_empty());
    }
    let shared = p.open();
    let st = shared.lock().unwrap();
    assert_eq!(st.roles.json().get_u32("handoff"), Some(150));
    assert!(!st.roles.allows("plan", "codex"));
    assert!(st.roles.allows("build", "codex"));
}

#[test]
fn owner_can_stop_a_pending_step_and_cannot_reuse_an_approval() {
    let p = demo_repo();
    let state = p.open();
    let task = {
        let mut st = state.lock().unwrap();
        st.prepare_local();
        st.env_tools = json::parse(r#"{"codex":true,"gemini":true}"#).unwrap();
        let req=json::parse(r#"{"goal":"Check UI","steps":["coordinate","check"],"crew":["codex","gemini"],"flow":["lead","review"],"ask_each":true,"write":false,"approve_calls":2}"#).unwrap();
        st.start_team(&req).unwrap();
        st.tasks[0].clone()
    };
    let worker = state.clone();
    let handle = std::thread::spawn(move || crate::coordination::wait(&worker, &task, 1));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let key = loop {
        if let Some(key) = state
            .lock()
            .unwrap()
            .approval
            .as_ref()
            .and_then(|a| a.json().get_str("key"))
        {
            break key;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let mut st = state.lock().unwrap();
    assert!(!st.reserved("gemini"));
    let reply = |k: &str, ok| {
        json::Json::obj(vec![
            ("key", json::Json::str(k)),
            ("approve", json::Json::Bool(ok)),
        ])
    };
    assert!(st.decision(&reply("stale", true)).is_err());
    st.chat_pending.push("gemini".into());
    assert!(st.decision(&reply(&key, true)).is_err());
    st.decision(&reply(&key, false)).unwrap();
    assert!(st.decision(&reply(&key, true)).is_err());
    drop(st);
    assert!(handle.join().unwrap().unwrap_err().contains("Stopped"));
}

#[test]
fn check_output_captures_stdout_failures_and_controls_enforce_limits() {
    let p = demo_repo();
    fs::write(p.0.join("note.txt"), "trailing   \n").unwrap();
    let git = runner::executable("git").unwrap();
    let mut cmd = runner::build_command(&git);
    cmd.current_dir(&p.0).args(["diff", "--check", "HEAD"]);
    let err = runner::check_output(cmd).unwrap_err();
    assert!(err.contains("trailing whitespace"), "unexpected check err: {err}");

    let shared = p.open();
    let mut st = shared.lock().unwrap();
    let bad = json::parse(r#"{"action":"save","mode":"repair","check":""}"#).unwrap();
    assert!(st.controls(&bad).is_err());
    let cfg = json::parse(r#"{"action":"save","mode":"repair","check":"git","parallel":2,"retries":2,"day_cap":1,"task_cap":1,"daily_cents":100,"task_cents":100,"prices":[{"id":"codex","rate":500}]}"#).unwrap();
    st.controls(&cfg).unwrap();
    assert!(st.reserve_call(1, "codex", "short prompt", "build").is_ok());
    assert!(st.reserve_call(1, "codex", "second prompt", "build").is_err());
}
