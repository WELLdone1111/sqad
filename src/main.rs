mod changes;
mod chat;
mod codeview;
mod coordination;
mod http;
mod humor;
mod json;
mod media;
mod memory;
mod model;
mod netinfo;
mod operations;
mod phone;
mod prompts;
#[cfg(test)]
mod regression;
mod runner;
mod store;
mod team;
mod workspace;

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let mut project_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut port: u16 = 4747;
    let mut explicit_port = false;
    let mut live_cli = false;
    let mut open_browser = true;
    let mut lan = false;
    let mut phone_setup = false;
    let mut custom_pin: Option<String> = None;

    let args: Vec<String> = env::args().collect();
    // Double-clicking a portable Windows executable opens the folder it lives in.
    // Explicit paths and terminal flags still take precedence.
    #[cfg(windows)]
    if args.len() == 1 {
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                project_dir = dir.to_owned();
            }
        }
    }
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--project" | "-p" | "--port" | "--pin" => {
                let Some(value) = args
                    .get(i + 1)
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                else {
                    eprintln!("Missing option value");
                    std::process::exit(2)
                };
                match args[i].as_str() {
                    "--port" => {
                        explicit_port = true;
                        port = value
                            .parse::<u16>()
                            .ok()
                            .filter(|p| *p != 0)
                            .unwrap_or_else(|| {
                                eprintln!("Invalid port");
                                std::process::exit(2)
                            })
                    }
                    "--pin" => custom_pin = Some(value.trim().to_owned()),
                    _ => project_dir = PathBuf::from(value),
                }
                i += 1;
            }
            path if i == 1 && !path.starts_with('-') && std::path::Path::new(path).is_dir() => {
                project_dir = PathBuf::from(path)
            }
            "--no-pin" => {
                eprintln!("Use --local for access without PIN");
                std::process::exit(2);
            }
            "--local" => lan = false,
            "--lan" => lan = true,
            "--phone" => phone_setup = true,
            "--live" => live_cli = true,
            "--open" => open_browser = true,
            "--no-open" => open_browser = false,
            "--help" | "-h" => {
                println!(
                    "sqad v1.0.0-beta.1 — Manage coding agents for a local project\n\
                     Usage: sqad [--project <PATH>] [--port <PORT>] [--local | --phone | --lan --pin <CODE>] [--live] [--open | --no-open]\n\
                     \n\
                     Options:\n\
                       -p, --project <PATH>  Target project directory (double-click uses the exe folder)\n\
                           --port <PORT>     HTTP port (default: 4747, auto-fallback if busy)\n\
                           --local           Bind 127.0.0.1 only (default)\n\
                           --phone           Open Tailscale pairing on the local dashboard\n\
                           --lan             Trusted LAN dashboard with PIN (no agent execution)\n\
                           --pin <CODE>      6 to 12 digits, or use SQAD_PIN\n\
                           --live            Enable automatic dispatch after Resume\n\
                           --open            Open browser automatically (default)\n\
                           --no-open         Do not open browser on startup"
                );
                return;
            }
            _ => {
                eprintln!("Unknown option. See --help");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if !project_dir.is_dir() {
        eprintln!(
            "sqad: project directory does not exist: {}",
            project_dir.display()
        );
        std::process::exit(1);
    }

    if phone_setup && lan {
        eprintln!("Choose either --phone or --lan");
        std::process::exit(2);
    }
    if live_cli && lan {
        eprintln!("Live CLI requires --local");
        std::process::exit(2);
    }
    let access_pin = if lan {
        let pin = custom_pin
            .or_else(|| env::var("SQAD_PIN").ok())
            .unwrap_or_default();
        if !http::valid_pin(&pin) {
            eprintln!("--lan requires a 6–12 digit PIN (--pin or SQAD_PIN)");
            std::process::exit(2);
        }
        pin
    } else {
        String::new()
    };
    std::env::remove_var("SQAD_PIN");
    let host = if lan { "0.0.0.0" } else { "127.0.0.1" };
    let listener = if explicit_port {
        std::net::TcpListener::bind((host, port)).unwrap_or_else(|e| {
            eprintln!("Bind failed on {host}:{port}: {e}");
            std::process::exit(1)
        })
    } else {
        let mut bound = None;
        let first = port;
        for cand in first..=first.saturating_add(20) {
            if let Ok(l) = std::net::TcpListener::bind((host, cand)) {
                port = cand;
                bound = Some(l);
                break;
            }
        }
        bound.unwrap_or_else(|| {
            eprintln!("Bind failed on {host}:{port}..{}", port.saturating_add(20));
            std::process::exit(1)
        })
    };
    let state = store::AppState::open(project_dir.clone(), live_cli).unwrap_or_else(|e| {
        eprintln!("sqad: {e}");
        std::process::exit(1)
    });
    let endpoints = {
        let mut st = state.lock().unwrap();
        if !lan {
            st.prepare_local();
        }
        st.chat_live = live_cli && !lan;
        st.configure_network(lan, port, access_pin.clone());
        st.net_endpoints.clone()
    };
    // Real-time 1s telemetry heartbeat thread (live elapsed timers, break/sleep wakeups, live RAM)
    {
        let hb_state = state.clone();
        std::thread::spawn(move || {
            let mut tick: u64 = 0;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                tick += 1;
                if let Ok(mut st) = hb_state.lock() {
                    st.realtime_heartbeat();
                }
                if tick.is_multiple_of(10) {
                    let root = hb_state.lock().unwrap().project_dir.clone();
                    let git = memory::git_branch_and_head(&root);
                    let index = memory::build_repo_index(&root, &git);
                    let overview = team::overview(&root);
                    let mut st = hb_state.lock().unwrap();
                    if root != st.project_dir {
                        continue;
                    }
                    st.refresh_notes();
                    if index != st.repo_index || overview != st.overview {
                        st.overview = overview;
                        st.git = git;
                        st.repo_index = index;
                        st.recompute_all_tasks();
                        st.broadcast();
                    }
                }
            }
        });
    }
    if !lan {
        runner::start(state.clone());
    }
    let url = format!("http://127.0.0.1:{}", port);

    println!("sqad v1.0.0-beta.1 | zero-dep Rust orchestrator (Desktop + Mobile)");
    println!("  project : {}", project_dir.display());
    println!("  local   : {}", url);
    if lan {
        for ep in &endpoints {
            println!("  phone   : {}  ({})", ep.url, ep.label);
        }
        println!("  PIN     : required · HTTP on trusted networks only");
    }
    println!("  Keep this window open. Press Ctrl+C to stop sqad.");
    for tool in ["claude", "codex", "agy", "gemini"] {
        match runner::executable(tool) {
            Some(p) => println!("  cli {:<6}: FOUND ({})", tool, p.display()),
            None => println!("  cli {:<6}: not found", tool),
        }
    }
    println!(
        "  mode    : {}",
        if live_cli {
            "LIVE CLI (chat active immediately · tasks paused until Resume)"
        } else if lan {
            "LAN · board and chat history only"
        } else {
            "Local · enable AI chat on first send"
        }
    );

    if open_browser {
        let open_url = if phone_setup {
            format!("{url}/#phone")
        } else {
            url.clone()
        };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(180));
            #[cfg(target_os = "windows")]
            let _ = Command::new("cmd")
                .args(["/C", "start", "", &open_url])
                .spawn();
            #[cfg(target_os = "macos")]
            let _ = Command::new("open").arg(&open_url).spawn();
            #[cfg(target_os = "linux")]
            let _ = Command::new("xdg-open").arg(&open_url).spawn();
        });
    }

    if let Err(e) = http::serve(listener, state) {
        eprintln!("sqad server error: {}", e);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn json_roundtrip_cyrillic_and_escapes() {
        let obj = json::Json::obj(vec![
            ("title", json::Json::str("Перевірка \"лапок\"\nрядок 2")),
            ("tokens", json::Json::u32(420)),
            ("ok", json::Json::Bool(true)),
        ]);
        let s = obj.to_string_compact();
        let parsed = json::parse(&s).expect("valid json");
        assert_eq!(
            parsed.get_str("title").unwrap(),
            "Перевірка \"лапок\"\nрядок 2"
        );
        assert_eq!(parsed.get_u32("tokens"), Some(420));
        assert_eq!(parsed.get_bool("ok"), Some(true));
    }

    #[test]
    fn preflight_plans_subplans_and_circuit_breaker() {
        let tmp = env::temp_dir().join(format!("sqad_test_v2_{}", store::now_unix()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("real.txt"), "hello world").unwrap();

        let state = store::AppState::open(tmp.clone(), false).unwrap();
        {
            let mut st = state.lock().unwrap();
            st.config.owner_name = "Оля".into();

            // 1. Missing file -> blocked at 0 tokens
            let bad = st
                .create_task(
                    "Bad path task".into(),
                    "desc".into(),
                    model::TaskKind::Review,
                    vec!["does_not_exist.rs".into()],
                    vec![],
                    None,
                    "Neon".into(),
                    true,
                    None,
                )
                .unwrap();
            assert_eq!(bad.status, model::TaskStatus::NeedsOwner);
            assert_eq!(st.chat.last().unwrap().to, "Оля");

            // 1b. Humor Arena pairwise Elo + message voting
            st.humor
                .record_pairwise("deadpan_inversion", "blunt_roast", "a_wins");
            st.humor.rate_message("Sharp deadpan line", "hit");
            assert_eq!(st.humor.total_votes, 2);
            assert!(st.humor.capsule_hint("spicy").contains("deadpan_inversion"));

            // 2. Valid task auto-scaffolds 3-level Plans -> Sub-plans + agent-browser capsule
            let good = st
                .create_task(
                    "Good task".into(),
                    "fix real.txt".into(),
                    model::TaskKind::Fix,
                    vec!["real.txt".into()],
                    vec![],
                    Some("claude".into()),
                    "Оля".into(),
                    true,
                    Some("high".into()),
                )
                .unwrap();
            assert_eq!(good.status, model::TaskStatus::Queue);
            assert_eq!(good.plans.len(), 3);
            assert!(!good.plans[0].subplans.is_empty());

            // Toggle subplan -> updates plan status
            let updated = st
                .update_task_plans(
                    good.id,
                    "toggle_subplan",
                    Some(1),
                    Some(1),
                    String::new(),
                    None,
                )
                .unwrap();
            assert!(updated.plans[0].subplans[0].done);
            assert_eq!(updated.plans[0].status, "working");

            // Prompt capsule includes Plan->Sub-plan and agent-browser session
            let cap = st.capsule_for_task(&updated);
            assert!(cap.prompt_text.contains("Plan -> Sub-plan:"));
            assert!(cap.prompt_text.contains("agent-browser"));
            assert_eq!(cap.effective_thinking, "high");
            assert!(cap.prompt_text.contains("Thinking Effort: HIGH"));

            st.move_task(good.id, Some(model::TaskStatus::Review), None, None, None)
                .unwrap();
            // Author cannot self-approve
            assert!(st
                .submit_review(good.id, "claude".into(), "approve", "ok".into(), None)
                .is_err());

            // Escalate on the configured return, with a fresh review each round.
            st.submit_review(good.id, "codex".into(), "return", "issue 1".into(), None)
                .unwrap();
            st.move_task(good.id, Some(model::TaskStatus::Review), None, None, None)
                .unwrap();
            let r3 = st
                .submit_review(
                    good.id,
                    "codex".into(),
                    "return",
                    "edge case 3".into(),
                    Some("Keep real.txt UTF-8".into()),
                )
                .unwrap();
            assert_eq!(r3.status, model::TaskStatus::NeedsOwner);
            assert_eq!(r3.review_round, 2);
            assert!(st
                .facts
                .iter()
                .any(|f| f.text.contains("Keep real.txt UTF-8")));

            // 5. Real-time Lead/Subagent status + break/sleep + RAM telemetry
            let spawned = st
                .update_subagent(
                    "codex",
                    "spawn",
                    None,
                    "Test scan".into(),
                    "Scanning unit tests".into(),
                    Some(good.id),
                    Some(1),
                    Some(1),
                    0,
                )
                .unwrap();
            assert_eq!(spawned.status, "orchestrating");
            assert_eq!(spawned.subagents.len(), 1);
            assert_eq!(spawned.subagents[0].status, "working");

            let finished = st
                .update_subagent(
                    "codex",
                    "finish",
                    Some(spawned.subagents[0].id.clone()),
                    String::new(),
                    String::new(),
                    None,
                    None,
                    None,
                    210,
                )
                .unwrap();
            assert_eq!(finished.subagents[0].status, "done");
            assert_eq!(finished.subagents[0].tokens_used, 210);

            let brk = st
                .update_agent_status(
                    "gemini",
                    Some("break"),
                    Some("Quick coffee".into()),
                    Some(6),
                    None,
                    Some("low".into()),
                )
                .unwrap();
            assert_eq!(brk.status, "break");
            assert_eq!(brk.thinking_level, "low");
            assert!(brk.cooldown_until.is_some());

            assert!(store::process_ram_mb_x10() > 0);
        }

        drop(state);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn first_run_setup_wizard_applies_profile_agents_and_demo() {
        let tmp = env::temp_dir().join(format!("sqad_test_setup_{}", store::now_unix()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let state = store::AppState::open(tmp.clone(), false).unwrap();
        {
            let mut st = state.lock().unwrap();
            assert!(!st.config.setup_completed);
            let payload = json::parse(
                r#"{
                  "owner_name": "Оля",
                  "project_name": "Atlas",
                  "banter_level": "spicy",
                  "agent_browser_default": true,
                  "max_prompt_tokens": 3000,
                  "max_review_rounds": 2,
                  "starter_mode": "demo",
                  "agents": [
                    {"id":"claude","name":"Claude","gender":"male","role":"Architect","cli_cmd":"claude -p","can_write":true},
                    {"id":"codex","name":"Астра","gender":"female","role":"Critic QA","cli_cmd":"codex exec","can_write":true}
                  ]
                }"#,
            )
            .unwrap();
            let msg = st.apply_setup(&payload).unwrap();
            assert!(msg.contains("demo"));
            assert!(st.config.setup_completed);
            assert_eq!(st.config.owner_name, "Оля");
            assert_eq!(st.config.max_prompt_tokens, 3000);
            assert_eq!(st.tasks.len(), 2);
            let codex = st.agents.iter().find(|a| a.id == "codex").unwrap();
            assert_eq!(codex.name, "Астра");
            assert_eq!(codex.status, "orchestrating");
            assert_eq!(codex.subagents.len(), 2);
        }

        drop(state);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn qr_encoder_matches_iso_format_and_renders_svg() {
        // ISO/IEC 18004 Table C.1: EC Level L (01) + Mask 0 (000) == 0x77C4
        assert_eq!(netinfo::qr_format_bits_l(0), 0x77C4);
        let mat = netinfo::encode_qr_matrix("http://192.0.2.10:4748/demo/atlas").unwrap();
        assert_eq!(mat.len(), 29); // Version 3 (33 bytes -> 35 cw > V2-L 34 cw)
        assert!(mat[0][0] && mat[0][6] && mat[6][0] && mat[6][6]); // Top-left finder
        let svg = netinfo::render_qr_svg("http://192.0.2.10:4748/").unwrap();
        assert!(svg.starts_with("<svg ") && svg.contains("<path d="));
    }
}
