use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::codeview;
use crate::json::{self, Json};
use crate::model::{MemoryFact, TaskKind, TaskStatus};
use crate::netinfo;
use crate::store::{now_hms, now_unix, SharedState};

const UI_HTML: &str = include_str!("../ui/index.html");

const PIN_GATE_HTML: &str = r#"<!DOCTYPE html><html lang="uk"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1">
<title>sqad — PIN Access</title>
<style>
  body{margin:0;min-height:100dvh;display:flex;align-items:center;justify-content:center;background:#11100f;color:#e6dfd5;font-family:system-ui,sans-serif;padding:18px}
  .card{width:100%;max-width:340px;background:#191816;border:1px solid #6e562e;border-radius:14px;padding:22px;display:flex;flex-direction:column;gap:14px;box-shadow:0 16px 40px rgba(0,0,0,.6)}
  .sq{width:38px;height:38px;border-radius:9px;background:#c85a53;color:#11100f;display:inline-flex;align-items:center;justify-content:center;font-family:monospace;font-weight:700}
  input{width:100%;box-sizing:border-box;padding:12px;border-radius:8px;border:1px solid #2f2c27;background:#11100f;color:#e6dfd5;font-size:20px;letter-spacing:6px;text-align:center;font-family:monospace;outline:none}
  input:focus{border-color:#d6a85c}
  button{padding:11px;border-radius:9px;border:1px solid #6e562e;background:#d6a85c;color:#11100f;font-weight:700;font-size:14px;cursor:pointer}
</style></head><body>
<form class="card" method="POST" action="/api/login">
  <b>sqad · Доступ з телефона</b>
  <label for="pin">Введіть PIN, заданий на ПК</label>
  <input id="pin" type="password" inputmode="numeric" pattern="[0-9]{6,12}" autocomplete="one-time-code" placeholder="••••••" autofocus required />
  <button type="submit">Увійти →</button><div role="alert"></div>
</form><script>
// External bookmark apps can omit a SameSite=Strict cookie on initial navigation.
fetch('/api/state',{cache:'no-store'}).then(r=>{if(r.ok)location.replace('/')}).catch(()=>{});
document.querySelector('form').onsubmit=async e=>{
 e.preventDefault();
 const msg=document.querySelector('[role=alert]');
 try {
 const res=await fetch('/api/login',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({pin:document.getElementById('pin').value})});
 if(res.ok) location.replace('/');
 else msg.textContent=res.status===403?'PIN недоступний. Створи нове підключення на ПК.':res.status===429?'Забагато спроб. Зачекайте хвилину.':'Неправильний PIN';
 } catch {msg.textContent='Перевірте з’єднання';}
};
</script></body></html>"#;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Default)]
pub struct Auth {
    sessions: HashMap<String, u64>,
    failures: HashMap<IpAddr, (u64, u8)>,
}

pub fn valid_pin(pin: &str) -> bool {
    (6..=12).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn random_session() -> Result<String, u16> {
    let mut bytes = [0u8; 32];
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                alg: *mut std::ffi::c_void,
                buffer: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        // BCRYPT_USE_SYSTEM_PREFERRED_RNG, writing into a 32-byte array.
        if unsafe { BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), 32, 2) } != 0 {
            return Err(500);
        }
    }
    #[cfg(not(windows))]
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| 500u16)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl Auth {
    fn login(&mut self, ip: IpAddr, pin: &str, expected: &str) -> Result<String, u16> {
        let now = now_unix();
        self.failures.retain(|_, (end, _)| *end > now);
        if self.failures.len() >= 1024 {
            return Err(429);
        }
        let count = self.failures.entry(ip).or_insert((now + 60, 0));
        if count.1 >= 5 {
            return Err(429);
        }
        if !valid_pin(expected) || pin != expected {
            count.1 += 1;
            return Err(401);
        }
        self.failures.remove(&ip);
        self.sessions.retain(|_, end| *end > now);
        if self.sessions.len() >= 64 {
            return Err(429);
        }
        let token = random_session()?;
        self.sessions.insert(token.clone(), now + 28800);
        Ok(token)
    }
    fn valid(&self, token: &str) -> bool {
        self.sessions
            .get(token)
            .is_some_and(|end| *end > now_unix())
    }
}

// A project can only change between mutations. A late request from a previous
// tab must not modify a different workspace with the same task IDs.
static PROJECT_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());
static PICKER: std::sync::Mutex<()> = std::sync::Mutex::new(());
static CLIENTS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        CLIENTS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn header_line(
    reader: &mut BufReader<TcpStream>,
    left: &mut usize,
    deadline: Instant,
) -> std::io::Result<String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    reader.get_ref().set_read_timeout(Some(remaining))?;
    let mut line = String::new();
    let n = reader.take((*left).min(8192) as u64).read_line(&mut line)?;
    if !line.ends_with("\r\n") {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    *left -= n;
    line.truncate(n - 2);
    Ok(line)
}

fn host_allowed(host: &str, local: std::net::SocketAddr) -> bool {
    let port = if local.port() == 80 {
        String::new()
    } else {
        format!(":{}", local.port())
    };
    host == format!("{}{port}", local.ip())
        || (local.ip().is_loopback() && host == format!("localhost{port}"))
}

pub fn serve(listener: TcpListener, state: SharedState) -> std::io::Result<()> {
    for stream in listener.incoming().flatten() {
        accept(stream, &state, false);
    }
    Ok(())
}
pub(crate) fn accept(stream: TcpStream, state: &SharedState, private: bool) {
    if CLIENTS
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < 64).then_some(n + 1)
        })
        .is_err()
    {
        return;
    }
    let permit = Permit;
    let st = state.clone();
    let _ = thread::Builder::new().spawn(move || {
        let _permit = permit;
        let _ = handle_connection(stream, st, private);
    });
}

fn handle_connection(
    mut stream: TcpStream,
    state: SharedState,
    private: bool,
) -> std::io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut left = 32768;
    let req_line = header_line(&mut reader, &mut left, deadline)?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    if !matches!(method, "GET" | "POST")
        || !raw_path.starts_with('/')
        || !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0"))
        || parts.next().is_some()
    {
        return send_err(&mut stream, 400, "Invalid request");
    }
    let path = raw_path.split('?').next().unwrap_or("");
    let peer = stream.peer_addr()?.ip();
    let local_addr = stream.local_addr()?;
    let is_local = !private && peer.is_loopback() && local_addr.ip().is_loopback();
    let mut headers = HashMap::new();
    loop {
        let line = header_line(&mut reader, &mut left, deadline)?;
        if line.is_empty() {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            return send_err(&mut stream, 400, "Invalid header");
        };
        let key = k.to_ascii_lowercase();
        if k.trim() != k
            || key == "transfer-encoding"
            || headers.len() >= 80
            || headers.insert(key, v.trim().to_owned()).is_some()
        {
            return send_err(&mut stream, 400, "Invalid or duplicate header");
        }
    }
    let header = |name: &str| headers.get(name).map(String::as_str).unwrap_or("");
    let host = header("host");
    let origin = header("origin");
    if !host_allowed(host, stream.local_addr()?)
        || (!origin.is_empty() && origin != format!("http://{host}"))
        || header("sec-fetch-site") == "cross-site"
    {
        return send_err(&mut stream, 403, "Untrusted host or origin");
    }
    if method == "POST"
        && !header("content-type")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    {
        return send_err(&mut stream, 415, "JSON required");
    }
    let token = header("cookie")
        .split(';')
        .find_map(|s| {
            s.trim().strip_prefix(if private {
                "sqad_phone="
            } else {
                "sqad_session="
            })
        })
        .unwrap_or("");
    let login = method == "POST" && path == "/api/login";
    let mut can_run = is_local;
    if private {
        let link = state.lock().unwrap().phone.clone();
        let Some(link) = link.filter(|p| p.allows(peer, local_addr)) else {
            return send_err(&mut stream, 403, "Phone disconnected");
        };
        if method == "POST"
            && (origin.is_empty() || !crate::phone::allowed_post(path, link.control))
        {
            return send_err(&mut stream, 403, "Not allowed from this phone");
        }
        if login && link.connected {
            return send_err(&mut stream, 403, "PIN already used");
        }
        can_run = link.control;
    }
    if !is_local && !login && path != "/api/health" && !state.lock().unwrap().auth.valid(token) {
        if method == "GET" && matches!(path, "/" | "/index.html") {
            return send_html(&mut stream, 200, PIN_GATE_HTML);
        }
        return send_err(&mut stream, 401, "Sign in required");
    }
    if !is_local
        && matches!(
            path,
            "/api/setup"
                | "/api/config"
                | "/api/network/pin"
                | "/api/network/rescan"
                | "/api/env/rescan"
                | "/api/import-handoff"
        )
    {
        return send_err(&mut stream, 403, "Local administration only");
    }
    let content_len = match headers
        .get("content-length")
        .map(|v| v.parse::<usize>())
        .transpose()
    {
        Ok(n) => n.unwrap_or(0),
        Err(_) => return send_err(&mut stream, 400, "Invalid body size"),
    };
    if content_len > 2 * 1024 * 1024 {
        return send_err(&mut stream, 413, "Body too large");
    }
    let mut bytes = vec![0; content_len];
    let mut buf = &mut bytes[..];
    while !buf.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return send_err(&mut stream, 408, "Timeout");
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = reader.read(buf)?;
        if n == 0 {
            return send_err(&mut stream, 400, "Incomplete body");
        }
        buf = &mut buf[n..];
    }
    let parsed = if method == "POST" {
        match std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| json::parse(s).ok())
        {
            Some(v @ Json::Obj(_)) => v,
            _ => return send_err(&mut stream, 400, "Invalid JSON object"),
        }
    } else {
        Json::Null
    };
    if private && method == "POST" {
        let link = state.lock().unwrap().phone.clone();
        if !link.is_some_and(|p| p.allows(peer, local_addr) && p.verify()) {
            return send_err(&mut stream, 403, "Phone verification failed");
        }
    }
    if login {
        let _gate = PROJECT_GATE.read().unwrap();
        let mut st = state.lock().unwrap();
        if (private
            && !st
                .phone
                .as_ref()
                .is_some_and(|p| p.allows(peer, local_addr) && !p.connected))
            || (!private && !st.lan_enabled)
        {
            return send_err(&mut stream, 403, "Pairing unavailable");
        }
        let pin = st.access_pin.clone();
        let result = st
            .auth
            .login(peer, &parsed.get_str("pin").unwrap_or_default(), &pin);
        let (cookie, lifetime) = if private {
            ("sqad_phone", 16 * 3600)
        } else {
            ("sqad_session", 28800)
        };
        if private {
            if let Ok(token) = &result {
                let until = now_unix() + lifetime;
                st.auth.sessions.insert(token.clone(), until);
                let link = st.phone.as_mut().unwrap();
                link.connected = true;
                link.until = until;
                st.access_pin.clear();
                st.broadcast();
            }
        }
        drop(st);
        return match result{
            Ok(value)=>write!(stream,"HTTP/1.1 204 No Content\r\nSet-Cookie: {cookie}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={lifetime}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"),
            Err(code)=>send_err(&mut stream,code,"Login failed")
        };
    }
    if parsed.get("depends_on").is_some_and(|d| {
        d.as_arr()
            .is_none_or(|a| a.iter().any(|v| v.as_u32().is_none()))
    }) || parsed.get("files").is_some_and(|d| {
        d.as_arr()
            .is_none_or(|a| a.iter().any(|v| v.as_str().is_none()))
    }) {
        return send_err(&mut stream, 400, "Invalid files or dependencies");
    }
    if !is_local && path != "/api/health" && !state.lock().unwrap().auth.valid(token) {
        return send_err(&mut stream, 401, "Session expired");
    }
    if method == "GET" && path == "/api/events" {
        return handle_sse(stream, state, (!is_local).then_some(token));
    }

    let generation = header("x-sqad-project").parse::<u32>().ok();
    if method == "POST" && path == "/api/project/choose" {
        if !is_local || state.lock().unwrap().lan_enabled || origin.is_empty() {
            return send_err(&mut stream, 403, "Local browser only");
        }
        let Ok(_picker) = PICKER.try_lock() else {
            return send_err(&mut stream, 409, "The folder picker is already open");
        };
        {
            let st = state.lock().unwrap();
            if generation != Some(st.generation) {
                return send_err(&mut stream, 409, "Project changed. Reload this tab.");
            }
            if let Err(e) = st.can_switch() {
                return send_err(&mut stream, 409, &e);
            }
        }
        let dir = match crate::workspace::choose() {
            Ok(Some(p)) => p,
            Ok(None) => return send_json(&mut stream, 200, &Json::Bool(false)),
            Err(e) => return send_err(&mut stream, 400, &e),
        };
        let _gate = PROJECT_GATE.write().unwrap();
        let mut st = state.lock().unwrap();
        if let Err(e) = st.switch_project(dir) {
            return send_err(&mut stream, 409, &e);
        }
        return send_json(
            &mut stream,
            200,
            &Json::Bool(generation != Some(st.generation)),
        );
    }
    if method == "POST" && path == "/api/phone" {
        if !is_local || origin.is_empty() {
            return send_err(&mut stream, 403, "Local administration only");
        }
        let _exclusive = PROJECT_GATE.write().unwrap();
        if generation != Some(state.lock().unwrap().generation) {
            return send_err(&mut stream, 409, "Reload this tab");
        }
        return match crate::phone::manage(&state, &parsed) {
            Ok(data) => send_json(&mut stream, 200, &data),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }
    let _gate = (private || method == "POST").then(|| PROJECT_GATE.read().unwrap());
    if private {
        let st = state.lock().unwrap();
        if !st.auth.valid(token)
            || !st
                .phone
                .as_ref()
                .is_some_and(|p| p.connected && p.allows(peer, local_addr) && p.control == can_run)
        {
            return send_err(&mut stream, 401, "Phone disconnected");
        }
        if method == "POST"
            && (generation != Some(st.generation) || (st.config.live_cli && !st.config.paused_all))
        {
            return send_err(
                &mut stream,
                409,
                "Check project and pause automatic execution on PC",
            );
        }
    }
    if method == "POST" {
        let current = state.lock().unwrap().generation;
        if generation.unwrap_or(1) != current {
            return send_err(&mut stream, 409, "Project changed. Reload this tab.");
        }
    }
    if method == "POST" && matches!(path, "/api/project/documents" | "/api/project/refresh") {
        let mut st = state.lock().unwrap();
        if !is_local || st.lan_enabled {
            return send_err(&mut stream, 403, "Local mode required");
        }
        st.refresh_notes();
        if path == "/api/project/documents" {
            let Some(files) = parsed.get("files").and_then(Json::as_arr) else {
                return send_err(&mut stream, 400, "Choose documents");
            };
            let files = files
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect();
            if let Err(e) = st.select_notes(files) {
                return send_err(&mut stream, 400, &e);
            }
        }
        return send_json(
            &mut stream,
            200,
            &Json::obj(vec![
                (
                    "documents",
                    Json::Arr(st.notes.files.iter().map(Json::str).collect()),
                ),
                (
                    "selected_documents",
                    Json::Arr(st.notes.selected.iter().map(Json::str).collect()),
                ),
            ]),
        );
    }
    if method == "GET" && path == "/api/qr" {
        let text = codeview::query_param(raw_path, "text").unwrap_or_default();
        if text.is_empty() {
            return send_err(&mut stream, 400, "missing text param");
        }
        return match netinfo::render_qr_svg(&text) {
            Ok(svg) => {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/svg+xml; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: SAMEORIGIN\r\nConnection: close\r\n\r\n",
                    svg.len()
                );
                stream.write_all(header.as_bytes())?;
                stream.write_all(svg.as_bytes())?;
                stream.flush()
            }
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path == "/api/network/rescan" {
        state.lock().unwrap().rescan_network();
        return send_json(&mut stream, 200, &Json::Bool(true));
    }

    if method == "POST" && path == "/api/network/pin" {
        if !is_local {
            return send_err(&mut stream, 403, "PIN can only be changed from localhost");
        }
        let new_pin = parsed.get_str("pin").unwrap_or_default().trim().to_string();
        if !valid_pin(&new_pin) {
            return send_err(&mut stream, 400, "PIN must be 6–12 digits");
        }
        {
            let mut st = state.lock().unwrap();
            if !st.lan_enabled {
                return send_err(&mut stream, 400, "LAN is disabled");
            }
            let port = st.listen_port;
            st.configure_network(true, port, new_pin);
        }
        return send_json(&mut stream, 200, &Json::Bool(true));
    }

    if method == "GET" && (path == "/" || path == "/index.html") {
        return send_html(&mut stream, 200, UI_HTML);
    }

    if method == "GET" && path == "/api/state" {
        let snap = {
            let st = state.lock().unwrap();
            st.snapshot_json()
        };
        return send_json(&mut stream, 200, &snap);
    }

    if method == "GET" && path == "/api/health" {
        return send_json(
            &mut stream,
            200,
            &Json::obj(vec![("ok", Json::Bool(true)), ("app", Json::str("sqad"))]),
        );
    }

    if method == "GET" && path == "/api/files" {
        let dir = { state.lock().unwrap().project_dir.clone() };
        return send_json(&mut stream, 200, &codeview::list_project_files(&dir));
    }

    if method == "GET" && path == "/api/file" {
        let Some(rel) = codeview::query_param(raw_path, "path") else {
            return send_err(&mut stream, 400, "missing path param");
        };
        let dir = { state.lock().unwrap().project_dir.clone() };
        return match codeview::read_project_file(&dir, &rel) {
            Ok(v) => send_json(&mut stream, 200, &v),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "GET" && path == "/api/diff" {
        let rel = codeview::query_param(raw_path, "path");
        let dir = { state.lock().unwrap().project_dir.clone() };
        return match codeview::read_git_diff(&dir, rel.as_deref()) {
            Ok(diff) => send_json(&mut stream, 200, &diff),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path == "/api/humor/vote" {
        let text = parsed.get_str("text").unwrap_or_default();
        let vote = parsed.get_str("vote").unwrap_or_default();
        let mut st = state.lock().unwrap();
        st.humor.rate_message(&text, &vote);
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        let response = st.humor.to_json();
        drop(st);
        return send_json(&mut stream, 200, &response);
    }

    if method == "POST" && path == "/api/humor/pairwise" {
        let style_a = parsed.get_str("style_a").unwrap_or_default();
        let style_b = parsed.get_str("style_b").unwrap_or_default();
        let outcome = parsed.get_str("outcome").unwrap_or_default();
        let mut st = state.lock().unwrap();
        st.humor.record_pairwise(&style_a, &style_b, &outcome);
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        let response = st.humor.to_json();
        drop(st);
        return send_json(&mut stream, 200, &response);
    }

    if method == "POST" && path == "/api/config" {
        let mut st = state.lock().unwrap();
        let was_empty = st.config.owner_name.trim().is_empty();
        if let Some(name) = parsed.get_str("owner_name") {
            st.config.owner_name = name.trim().to_string();
        }
        if let Some(b) = parsed.get_str("banter_level") {
            if matches!(b.as_str(), "spicy" | "dry" | "clean") {
                st.config.banter_level = b;
            }
        }
        if let Some(dt) = parsed.get_str("default_thinking") {
            st.config.default_thinking = crate::model::normalize_thinking(&dt, false);
        }
        if let Some(ab) = parsed.get_bool("agent_browser_default") {
            st.config.agent_browser_default = ab;
        }
        if let Some(r) = parsed.get_u32("max_review_rounds") {
            if (1..=5).contains(&r) {
                st.config.max_review_rounds = r;
            }
        }
        if was_empty && !st.config.owner_name.is_empty() {
            st.config.setup_completed = true;
            let who = st.config.owner_label().to_string();
            st.push_chat(
                "sqad",
                &who,
                None,
                format!("Profile saved for {}. Ready for tasks.", who),
                false,
                "system",
            );
        }
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        let response = st.config.to_json();
        drop(st);
        return send_json(&mut stream, 200, &response);
    }

    if method == "POST" && path.starts_with("/api/tasks/") && path.ends_with("/run") {
        if !can_run || state.lock().unwrap().lan_enabled {
            return send_err(&mut stream, 403, "Local mode required");
        }
        let Ok(id) = path[11..]
            .strip_suffix("/run")
            .unwrap_or_default()
            .parse::<u32>()
        else {
            return send_err(&mut stream, 400, "Invalid task");
        };
        if parsed.get_u32("approved_task") != Some(id) {
            return send_err(&mut stream, 400, "Confirm the selected task");
        }
        let root = state.lock().unwrap().project_dir.clone();
        if let Err(e) = crate::runner::check_project(&root) {
            return send_err(&mut stream, 409, &e);
        }
        let result = state.lock().unwrap().run_card(id);
        return match result {
            Ok(note) => send_json(
                &mut stream,
                200,
                &Json::obj(vec![("result", Json::str(note))]),
            ),
            Err(e) => send_err(&mut stream, 409, &e),
        };
    }

    if method == "POST"
        && matches!(
            path,
            "/api/team" | "/api/changes" | "/api/roles" | "/api/decision"
        )
    {
        let mut st = state.lock().unwrap();
        if !can_run
            || (private && !matches!(path, "/api/team" | "/api/decision"))
            || st.lan_enabled
            || origin.is_empty()
            || generation != Some(st.generation)
        {
            return send_err(&mut stream, 403, "Use the local dashboard");
        }
        let result = if path == "/api/decision" {
            st.decision(&parsed)
        } else if path == "/api/roles" {
            st.assign_roles(&parsed)
        } else if path == "/api/team" {
            st.start_team(&parsed)
        } else {
            crate::changes::action(&mut st, &parsed)
        };
        drop(st);
        return match result {
            Ok(v) => send_json(&mut stream, 200, &v),
            Err(e) => send_err(&mut stream, 409, &e),
        };
    }
    if method == "POST" && path == "/api/controls" {
        let mut st = state.lock().unwrap();
        if !is_local || st.lan_enabled || origin.is_empty() || generation != Some(st.generation) {
            return send_err(&mut stream, 403, "PC only");
        }
        let result = st.controls(&parsed);
        drop(st);
        return match result {
            Ok(v) => send_json(&mut stream, 200, &v),
            Err(e) => send_err(&mut stream, 409, &e),
        };
    }
    if method == "POST" && path == "/api/setup" {
        let res = {
            let mut st = state.lock().unwrap();
            st.apply_setup(&parsed)
        };
        return match res {
            Ok(msg) => send_json(
                &mut stream,
                200,
                &Json::obj(vec![("ok", Json::Bool(true)), ("message", Json::str(msg))]),
            ),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path == "/api/env/rescan" {
        let env = {
            let mut st = state.lock().unwrap();
            st.rescan_env()
        };
        return send_json(&mut stream, 200, &env);
    }

    if method == "POST" && path == "/api/env/login" {
        if !is_local {
            return send_err(&mut stream, 403, "Login launcher is local-only");
        }
        let provider = parsed.get_str("provider").unwrap_or_default();
        return match crate::runner::launch_login(&provider) {
            Ok(msg) => send_json(
                &mut stream,
                200,
                &Json::obj(vec![("ok", Json::Bool(true)), ("message", Json::str(msg))]),
            ),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path == "/api/tasks" {
        let title = parsed
            .get_str("title")
            .unwrap_or_default()
            .trim()
            .to_string();
        if title.is_empty() {
            return send_err(&mut stream, 400, "title is required");
        }
        let description = parsed.get_str("description").unwrap_or_default();
        let kind_name = parsed.get_str("kind").unwrap_or_else(|| "fix".into());
        let kind = TaskKind::from_str(&kind_name);
        if kind.as_str() != kind_name {
            return send_err(&mut stream, 400, "Unknown task kind");
        }
        let files = parsed.get_str_vec("files");
        let depends_on: Vec<u32> = parsed
            .get("depends_on")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(|x| x.as_u32()).collect())
            .unwrap_or_default();
        let assignee = parsed.get_str("assignee").filter(|s| !s.is_empty());
        let use_browser = parsed.get_bool("use_browser").unwrap_or(true);
        let thinking_level = parsed.get_str("thinking_level");

        let task = {
            let mut st = state.lock().unwrap();
            let default_author = st.config.owner_label().to_string();
            let author = parsed.get_str("author").unwrap_or(default_author);
            st.create_task(
                title,
                description,
                kind,
                files,
                depends_on,
                assignee,
                author,
                use_browser,
                thinking_level,
            )
        };
        return match task {
            Ok(t) => send_json(&mut stream, 201, &t.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "GET" && path.starts_with("/api/tasks/") && path.ends_with("/capsule") {
        let id_str = path
            .trim_start_matches("/api/tasks/")
            .trim_end_matches("/capsule");
        let Ok(id) = id_str.parse::<u32>() else {
            return send_err(&mut stream, 400, "invalid task id");
        };
        let res = {
            let st = state.lock().unwrap();
            st.tasks
                .iter()
                .find(|t| t.id == id)
                .map(|t| st.capsule_for_task(t))
        };
        return match res {
            Some(c) => send_json(&mut stream, 200, &c.to_json()),
            None => send_err(&mut stream, 404, "task not found"),
        };
    }

    if method == "POST" && path.starts_with("/api/tasks/") && path.ends_with("/plans") {
        let id_str = path
            .trim_start_matches("/api/tasks/")
            .trim_end_matches("/plans");
        let Ok(id) = id_str.parse::<u32>() else {
            return send_err(&mut stream, 400, "invalid task id");
        };
        let action = parsed.get_str("action").unwrap_or_default();
        let plan_id = parsed.get_u32("plan_id");
        let sub_id = parsed.get_u32("sub_id");
        let title = parsed.get_str("title").unwrap_or_default();
        let depends_on = parsed
            .get("depends_on")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(|x| x.as_u32()).collect());

        let res = {
            let mut st = state.lock().unwrap();
            st.update_task_plans(id, &action, plan_id, sub_id, title, depends_on)
        };
        return match res {
            Ok(t) => send_json(&mut stream, 200, &t.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path.starts_with("/api/tasks/") && path.ends_with("/move") {
        let id_str = path
            .trim_start_matches("/api/tasks/")
            .trim_end_matches("/move");
        let Ok(id) = id_str.parse::<u32>() else {
            return send_err(&mut stream, 400, "invalid task id");
        };
        let status = parsed.get_str("status").map(|s| TaskStatus::from_str(&s));
        if parsed.get_str("status").as_deref() != status.as_ref().map(TaskStatus::as_str) {
            return send_err(&mut stream, 400, "Invalid status");
        }
        let assignee = parsed.get_str("assignee");
        let files = parsed.get("files").map(|_| parsed.get_str_vec("files"));
        let thinking_level = parsed.get_str("thinking_level");

        let res = {
            let mut st = state.lock().unwrap();
            st.move_task(id, status, assignee, files, thinking_level)
        };
        return match res {
            Ok(t) => send_json(&mut stream, 200, &t.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path.starts_with("/api/tasks/") && path.ends_with("/review") {
        let id_str = path
            .trim_start_matches("/api/tasks/")
            .trim_end_matches("/review");
        let Ok(id) = id_str.parse::<u32>() else {
            return send_err(&mut stream, 400, "invalid task id");
        };
        let reviewer = parsed.get_str("reviewer").unwrap_or_default();
        let verdict = parsed.get_str("verdict").unwrap_or_default();
        let comment = parsed.get_str("comment").unwrap_or_default();
        let memory_fact = parsed.get_str("memory_fact");

        let res = {
            let mut st = state.lock().unwrap();
            st.submit_review(id, reviewer, &verdict, comment, memory_fact)
        };
        return match res {
            Ok(t) => send_json(&mut stream, 200, &t.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path.starts_with("/api/tasks/") && path.ends_with("/owner") {
        let id_str = path
            .trim_start_matches("/api/tasks/")
            .trim_end_matches("/owner");
        let Ok(id) = id_str.parse::<u32>() else {
            return send_err(&mut stream, 400, "invalid task id");
        };
        let action = parsed.get_str("action").unwrap_or_else(|| "note".into());
        let note = parsed.get_str("note").unwrap_or_default();
        let res = {
            let mut st = state.lock().unwrap();
            st.owner_decision(id, &action, note)
        };
        return match res {
            Ok(t) => send_json(&mut stream, 200, &t.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "GET" && path == "/api/result" {
        let st = state.lock().unwrap();
        if (!is_local && !private) || st.lan_enabled {
            return send_err(&mut stream, 403, "Local mode required");
        }
        let Some(id) = codeview::query_param(raw_path, "task").and_then(|s| s.parse::<u32>().ok())
        else {
            return send_err(&mut stream, 400, "Task required");
        };
        if !st.tasks.iter().any(|t| t.id == id) || st.running(id) {
            return send_err(&mut stream, 409, "No finished task");
        }
        let project = st.project_dir.clone();
        drop(st);
        let Ok(root) = crate::runner::existing_worktree(&project, id) else {
            return send_err(&mut stream, 404, "No worktree for this task");
        };
        let Some(rel) = codeview::query_param(raw_path, "path") else {
            return send_json(&mut stream, 200, &codeview::list_project_files(&root));
        };
        if codeview::query_param(raw_path, "image").is_some() {
            return send_image(&mut stream, &root, &rel, None);
        }
        return match codeview::read_project_file(&root, &rel) {
            Ok(json) => send_json(&mut stream, 200, &json),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }
    if method == "GET" && path == "/api/image" {
        let st = state.lock().unwrap();
        if (!is_local && !private) || st.lan_enabled {
            return send_err(&mut stream, 403, "Images are local only");
        }
        let id = codeview::query_param(raw_path, "id").and_then(|v| v.parse::<u64>().ok());
        let rel = codeview::query_param(raw_path, "path").unwrap_or_default();
        let root = if let Some(i) = id {
            if !st.chat.iter().any(|m| m.id == i && m.image) {
                return send_err(&mut stream, 404, "No attachment");
            }
            st.sqad_dir.clone()
        } else {
            st.project_dir.clone()
        };
        drop(st);
        return send_image(&mut stream, &root, &rel, id);
    }
    if method == "POST" && path == "/api/chat" {
        let text = parsed
            .get_str("text")
            .unwrap_or_default()
            .trim()
            .to_string();
        if text.is_empty() {
            return send_err(&mut stream, 400, "empty message");
        }
        let is_owner = parsed.get_bool("is_owner").unwrap_or(true);
        let requested = parsed.get_str("to").unwrap_or_else(|| "all".into());
        let task_id = parsed.get_u32("task_id");
        if task_id.is_none() && !matches!(parsed.get("task_id"), Some(Json::Null) | None) {
            return send_err(&mut stream, 400, "Invalid task ID");
        }
        if task_id.is_some_and(|id| !state.lock().unwrap().tasks.iter().any(|t| t.id == id)) {
            return send_err(&mut stream, 400, "Unknown task");
        }

        let low = text.to_lowercase();
        let (mut to, mut all) = crate::chat::address(&text, &requested);
        if to == "all" && parsed.get_bool("broadcast_all") == Some(true) {
            all = true;
        }

        let mut st = state.lock().unwrap();
        let from = if is_owner {
            st.config.owner_label().to_string()
        } else {
            parsed.get_str("from").unwrap_or_else(|| "agent".into())
        };

        let is_control_cmd = is_owner
            && (low == "/pause"
                || low == "@all pause"
                || low == "@усім пауза"
                || low == "/resume"
                || low == "@all resume"
                || low == "@усім старт");
        let enable = parsed.get_bool("enable_chat") == Some(true) && !st.lan_enabled && can_run;
        if private && (!is_owner || is_control_cmd || !enable) {
            return send_err(&mut stream, 403, "Confirm phone chat first");
        }
        let meeting = parsed.get_str("chair");
        if meeting.is_some() {
            if !can_run
                || !is_owner
                || is_control_cmd
                || parsed.get("image").is_some()
                || st.lan_enabled
            {
                return send_err(&mut stream, 403, "Meeting unavailable");
            }
            all = true;
            to = "all".into()
        }
        let image = parsed.get_str("image");
        if image.is_some()
            && (!is_owner
                || !can_run
                || st.lan_enabled
                || !(st.chat_live || enable)
                || is_control_cmd)
        {
            return send_err(&mut stream, 403, "Screenshots require local AI chat");
        }
        let mut replies = if is_owner
            && !is_control_cmd
            && can_run
            && !st.lan_enabled
            && (st.chat_live || enable)
        {
            match crate::chat::prepare(&st, &to, all, task_id, &text) {
                Ok(replies) => {
                    if !all {
                        to = replies[0].id().to_owned();
                    }
                    replies
                }
                Err(error) => {
                    drop(st);
                    return send_err(&mut stream, 409, &error);
                }
            }
        } else {
            Vec::new()
        };
        if let Some(chair) = &meeting {
            if replies.len() < 2
                || Some(replies.len() as u32) != parsed.get_u32("approve_calls")
                || !replies.iter().any(|r| r.id() == chair)
            {
                return send_err(
                    &mut stream,
                    409,
                    "Check the available agents and confirm the meeting again",
                );
            }
            replies.sort_by_key(|r| r.id() == chair);
        }
        let mut saved_image: Option<std::path::PathBuf> = None;
        if let Some(input) = &image {
            if replies.is_empty() {
                return send_err(
                    &mut stream,
                    409,
                    "No available agent to inspect the screenshot.",
                );
            }
            if let Err(e) = st.ensure_storage() {
                return send_err(&mut stream, 500, &e);
            }
            match crate::media::save(&st.sqad_dir, st.next_msg_id, input) {
                Ok(path) => {
                    for reply in &mut replies {
                        reply.image = Some(path.clone());
                    }
                    saved_image = Some(path);
                }
                Err(e) => return send_err(&mut stream, 400, &e),
            }
        }
        if is_owner && (low == "/pause" || low == "@all pause" || low == "@усім пауза") {
            st.config.paused_all = true;
            st.push_chat(&from, "all", task_id, text, true, "decision");
            st.push_chat(
                "sqad",
                "all",
                None,
                format!("All agents paused by {}.", from),
                false,
                "system",
            );
        } else if is_owner && (low == "/resume" || low == "@all resume" || low == "@усім старт")
        {
            st.config.paused_all = false;
            st.push_chat(&from, "all", task_id, text, true, "decision");
            st.push_chat(
                "sqad",
                "all",
                None,
                format!("Orchestrator resumed by {}.", from),
                false,
                "system",
            );
        } else {
            st.push_chat(
                from,
                to,
                task_id,
                text,
                is_owner,
                if is_owner { "decision" } else { "chat" },
            );
            if image.is_some() {
                st.chat.last_mut().unwrap().image = true;
            }
        }
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            if let Some(p) = saved_image {
                let _ = std::fs::remove_file(p);
            }
            return send_err(&mut stream, 500, &e);
        }
        if !private && !replies.is_empty() {
            st.chat_live = true;
        }
        st.chat_pending
            .extend(replies.iter().map(|r| r.id().to_owned()));
        st.broadcast();
        drop(st);
        if meeting.is_some() {
            crate::chat::meeting(state.clone(), replies)
        } else {
            for reply in replies {
                reply.start(state.clone());
            }
        }
        return send_json(&mut stream, 200, &Json::obj(vec![("ok", Json::Bool(true))]));
    }

    if method == "POST" && path == "/api/pause" {
        if parsed.get("paused").is_some() && parsed.get_bool("paused").is_none() {
            return send_err(&mut stream, 400, "Invalid paused flag");
        }
        let mut st = state.lock().unwrap();
        let next = parsed.get_bool("paused").unwrap_or(!st.config.paused_all);
        let owner_lbl = st.config.owner_label().to_string();
        st.config.paused_all = next;
        st.push_chat(
            &owner_lbl,
            "all",
            None,
            if next {
                "Paused all autonomous agents."
            } else {
                "Resumed autonomous team."
            },
            true,
            "system",
        );
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        drop(st);
        return send_json(
            &mut stream,
            200,
            &Json::obj(vec![("paused_all", Json::Bool(next))]),
        );
    }

    if method == "POST" && path == "/api/brief" {
        let Some(text) = parsed.get_str("brief") else {
            return send_err(&mut stream, 400, "Missing brief");
        };
        let mut st = state.lock().unwrap();
        if let Err(e) = st.set_brief(text) {
            return send_err(&mut stream, 409, &e);
        }
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        drop(st);
        return send_json(&mut stream, 200, &Json::obj(vec![("ok", Json::Bool(true))]));
    }

    if method == "POST" && path == "/api/memory" {
        let action = parsed.get_str("action").unwrap_or_else(|| "add".into());
        let mut st = state.lock().unwrap();
        match action.as_str() {
            "delete" => {
                if let Some(id) = parsed.get_u32("id") {
                    st.facts.retain(|f| f.id != id);
                }
            }
            "toggle_pin" => {
                if let Some(id) = parsed.get_u32("id") {
                    if let Some(f) = st.facts.iter_mut().find(|f| f.id == id) {
                        f.pinned = !f.pinned;
                    }
                }
            }
            _ => {
                let text = parsed
                    .get_str("text")
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if text.is_empty() {
                    return send_err(&mut stream, 400, "fact text is required");
                }
                let id = st.next_fact_id;
                st.next_fact_id += 1;
                st.facts.push(MemoryFact {
                    id,
                    tags: parsed.get_str_vec("tags"),
                    files: parsed.get_str_vec("files"),
                    text,
                    source_task: parsed.get_u32("source_task"),
                    created_at: now_hms(),
                    pinned: parsed.get_bool("pinned").unwrap_or(false),
                });
            }
        }
        st.recompute_all_tasks();
        if let Err(e) = st.save() {
            return send_err(&mut stream, 500, &e);
        }
        st.broadcast();
        drop(st);
        return send_json(&mut stream, 200, &Json::obj(vec![("ok", Json::Bool(true))]));
    }

    if method == "POST" && path.starts_with("/api/agents/") && path.ends_with("/status") {
        let agent_id = path
            .trim_start_matches("/api/agents/")
            .trim_end_matches("/status")
            .to_string();
        let status = parsed.get_str("status");
        let activity = parsed.get_str("activity");
        let minutes = parsed.get_u64("minutes");
        let task_id = parsed.get_u32("task_id");
        let thinking_level = parsed.get_str("thinking_level");
        let res = {
            let mut st = state.lock().unwrap();
            st.update_agent_status(
                &agent_id,
                status.as_deref(),
                activity,
                minutes,
                task_id,
                thinking_level,
            )
        };
        return match res {
            Ok(a) => send_json(&mut stream, 200, &a.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path.starts_with("/api/agents/") && path.ends_with("/subagents") {
        let agent_id = path
            .trim_start_matches("/api/agents/")
            .trim_end_matches("/subagents")
            .to_string();
        let action = parsed.get_str("action").unwrap_or_else(|| "spawn".into());
        let sub_id = parsed.get_str("sub_id").or_else(|| parsed.get_str("id"));
        let label = parsed.get_str("label").unwrap_or_default();
        let activity = parsed.get_str("activity").unwrap_or_default();
        let task_id = parsed.get_u32("task_id");
        let plan_id = parsed.get_u32("plan_id");
        let subplan_id = parsed.get_u32("subplan_id");
        let tokens_used = parsed.get_u32("tokens_used").unwrap_or(0);
        let res = {
            let mut st = state.lock().unwrap();
            st.update_subagent(
                &agent_id,
                &action,
                sub_id,
                label,
                activity,
                task_id,
                plan_id,
                subplan_id,
                tokens_used,
            )
        };
        return match res {
            Ok(a) => send_json(&mut stream, 200, &a.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path.starts_with("/api/agents/") && path.ends_with("/cooldown") {
        let agent_id = path
            .trim_start_matches("/api/agents/")
            .trim_end_matches("/cooldown");
        let minutes = parsed.get_u64("minutes").unwrap_or(0);
        let status = if minutes == 0 {
            "idle"
        } else if parsed.get_str("mode").as_deref() == Some("break") {
            "break"
        } else {
            "sleeping"
        };
        let res = state.lock().unwrap().update_agent_status(
            agent_id,
            Some(status),
            parsed.get_str("reason"),
            Some(minutes),
            None,
            None,
        );
        return match res {
            Ok(a) => send_json(&mut stream, 200, &a.to_json()),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    if method == "POST" && path == "/api/step" {
        let result = {
            let mut st = state.lock().unwrap();
            st.scheduler_tick()
        };
        return match result {
            Ok(s) => send_json(&mut stream, 200, &Json::obj(vec![("result", Json::str(s))])),
            Err(e) => send_err(&mut stream, 500, &e),
        };
    }

    if method == "POST" && path == "/api/import-handoff" {
        let res = {
            let mut st = state.lock().unwrap();
            st.import_handoff_readonly()
        };
        return match res {
            Ok(msg) => send_json(
                &mut stream,
                200,
                &Json::obj(vec![("message", Json::str(msg))]),
            ),
            Err(e) => send_err(&mut stream, 400, &e),
        };
    }

    send_err(&mut stream, 404, "not found")
}

fn handle_sse(
    mut stream: TcpStream,
    state: SharedState,
    token: Option<&str>,
) -> std::io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    {
        let mut st = state.lock().unwrap();
        if token.is_some_and(|s| !st.auth.valid(s)) {
            return send_err(&mut stream, 401, "Sign in required");
        }
        if st.subscribers.len() >= 32 {
            st.broadcast();
        }
        if st.subscribers.len() >= 32 {
            return send_err(&mut stream, 503, "Too many streams");
        }
        st.subscribers.push(tx);
    }
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
    let mut full = true;
    loop {
        let snap = {
            let st = state.lock().unwrap();
            if token.is_some_and(|s| !st.auth.valid(s)) {
                break;
            }
            if full {
                st.snapshot_json()
            } else {
                Json::obj(vec![
                    ("now_unix", Json::u64(now_unix())),
                    ("ram_mb_x10", Json::u32(crate::store::process_ram_mb_x10())),
                ])
            }
        };
        if !full {
            stream.write_all(b"event: tick\n")?;
        }
        write!(stream, "data: {}\n\n", snap.to_string_compact())?;
        stream.flush()?;
        full = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => false,
            Err(_) => break,
        };
    }
    Ok(())
}

fn send_image(
    stream: &mut TcpStream,
    root: &std::path::Path,
    rel: &str,
    id: Option<u64>,
) -> std::io::Result<()> {
    let Some((mime, bytes)) = crate::media::read(root, rel, id) else {
        return send_err(stream, 404, "Image unavailable");
    };
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n",bytes.len())?;
    stream.write_all(&bytes)
}

fn send_html(stream: &mut TcpStream, code: u16, body: &str) -> std::io::Result<()> {
    let status = status_text(code);
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: SAMEORIGIN\r\nConnection: close\r\n\r\n",
        code,
        status,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn send_json(stream: &mut TcpStream, code: u16, val: &Json) -> std::io::Result<()> {
    let body = val.to_string_compact();
    let status = status_text(code);
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: SAMEORIGIN\r\nConnection: close\r\n\r\n",
        code,
        status,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn send_err(stream: &mut TcpStream, code: u16, msg: &str) -> std::io::Result<()> {
    send_json(stream, code, &Json::obj(vec![("error", Json::str(msg))]))
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        408 => "Request Timeout",
        409 => "Conflict",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sessions_and_throttling() {
        let mut auth = Auth::default();
        let ip = "127.0.0.1".parse().unwrap();
        let token = auth.login(ip, "876543", "876543").unwrap();
        assert!(auth.valid(&token));
        assert!(!auth.valid("876543"));
        assert!(!Auth::default().valid(&token));
        auth.sessions.insert(token.clone(), 0);
        assert!(!auth.valid(&token));
        for _ in 0..5 {
            assert_eq!(auth.login(ip, "", "876543"), Err(401));
        }
        assert_eq!(auth.login(ip, "876543", "876543"), Err(429));
        assert!(!valid_pin("1234"));
        assert!(!valid_pin("1234xx"));
    }

    #[test]
    fn local_hosts_are_explicit() {
        let addr = "127.0.0.1:4747".parse().unwrap();
        assert!(host_allowed("localhost:4747", addr));
        assert!(host_allowed("127.0.0.1:4747", addr));
        assert!(!host_allowed("localhost:8080", addr));
        assert!(!host_allowed("example.org:4747", addr));
    }
}
