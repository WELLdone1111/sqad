//! Private phone sessions. No Tailscale settings, ACLs, Serve or firewall rules are modified.
use crate::{
    http,
    json::{self, Json},
    runner,
    store::{now_unix, SharedState},
};
use std::{
    net::{IpAddr, Ipv4Addr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};

// This request belongs to the listener thread. It never changes the power plan.
#[cfg(windows)]
fn prevent_idle_sleep(hold: bool) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }
    const ES_CONTINUOUS: u32 = 0x80000000;
    const ES_SYSTEM_REQUIRED: u32 = 1;
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | if hold { ES_SYSTEM_REQUIRED } else { 0 }) != 0
    }
}
#[cfg(not(windows))]
fn prevent_idle_sleep(_: bool) -> bool {
    false
}
#[derive(Clone)]
struct Node {
    ip: Ipv4Addr,
    id: String,
    name: String,
    online: bool,
}
#[derive(Clone, Debug)]
pub struct Link {
    pub ip: Ipv4Addr,
    pub peer: Ipv4Addr,
    id: String,
    name: String,
    pub port: u16,
    pub control: bool,
    pub until: u64,
    pub connected: bool,
    pub awake: bool,
}
impl Link {
    pub fn snapshot(&self) -> Json {
        Json::obj(vec![
            (
                "url",
                Json::str(format!("http://{}:{}", self.ip, self.port)),
            ),
            ("name", Json::str(&self.name)),
            ("control", Json::Bool(self.control)),
            ("until", Json::u64(self.until)),
            ("connected", Json::Bool(self.connected)),
            ("awake", Json::Bool(self.awake)),
        ])
    }
    pub fn allows(&self, peer: IpAddr, local: std::net::SocketAddr) -> bool {
        now_unix() < self.until
            && peer == IpAddr::V4(self.peer)
            && local.ip() == IpAddr::V4(self.ip)
            && local.port() == self.port
    }
    pub fn verify(&self) -> bool {
        query(&["whois", "--json", &self.peer.to_string()])
            .ok()
            .and_then(|v| v.get("Node")?.get_str("StableID"))
            .is_some_and(|id| id == self.id)
    }
}
fn query(args: &[&str]) -> Result<Json, String> {
    #[cfg(windows)]
    let path = std::path::PathBuf::from(
        std::env::var_os("ProgramFiles").ok_or("Windows program folder unavailable")?,
    )
    .join(r"Tailscale\tailscale.exe");
    #[cfg(not(windows))]
    let path = runner::executable("tailscale").ok_or("Tailscale CLI not found")?;
    if !path.is_file() {
        return Err("Tailscale CLI not found on this PC".into());
    }
    let mut cmd = runner::build_command(&path);
    cmd.args(args);
    let body = runner::invoke(cmd, String::new(), Duration::from_secs(6))
        .map_err(|_| "Check the Tailscale service and connection")?;
    json::parse(&body).map_err(|_| "Could not read Tailscale status".into())
}
fn addr(row: &Json) -> Option<Ipv4Addr> {
    row.get_str_vec("TailscaleIPs")
        .into_iter()
        .filter_map(|s| s.parse::<Ipv4Addr>().ok())
        .find(|a| a.octets()[0] == 100 && (64..=127).contains(&a.octets()[1]))
}
fn devices(s: &Json) -> Result<(Ipv4Addr, Vec<Node>), String> {
    if s.get_str("BackendState").as_deref() != Some("Running") {
        return Err("Connect this PC to Tailscale first".into());
    }
    let me = s.get("Self").ok_or("Missing Tailscale identity")?;
    let uid = me
        .get_u64("UserID")
        .filter(|id| *id > 0)
        .ok_or("Personal Tailscale account required")?;
    let local = addr(me)
        .or_else(|| addr(s))
        .ok_or("No Tailscale IPv4 address")?;
    let mut peers = vec![];
    if let Some(Json::Obj(entries)) = s.get("Peer") {
        for (_, p) in entries {
            if p.get_u64("UserID") != Some(uid)
                || !matches!(
                    p.get_str("OS").unwrap_or_default().to_lowercase().as_str(),
                    "android" | "ios"
                )
            {
                continue;
            }
            if let (Some(id), Some(ip)) = (p.get_str("ID"), addr(p)) {
                if ip != local && !id.is_empty() {
                    peers.push(Node {
                        ip,
                        id,
                        name: p.get_str("HostName").unwrap_or_else(|| "Phone".into()),
                        online: p.get_bool("Online") == Some(true),
                    });
                }
            }
        }
    }
    Ok((local, peers))
}
pub fn manage(state: &SharedState, data: &Json) -> Result<Json, String> {
    let action = data.get_str("action").unwrap_or_default();
    {
        let mut st = state.lock().unwrap();
        if st.lan_enabled {
            return Err("Stop LAN mode and launch locally first".into());
        }
        if action == "stop" {
            st.disconnect_phone();
            return Ok(Json::Bool(true));
        }
        if let Some(phone) = &st.phone {
            return Ok(phone.snapshot());
        }
    }
    let (ip, devices) = devices(&query(&["status", "--json"])?)?;
    if action == "list" {
        return Ok(Json::obj(vec![(
            "devices",
            Json::Arr(
                devices
                    .iter()
                    .map(|p| {
                        Json::obj(vec![
                            ("id", Json::str(&p.id)),
                            ("name", Json::str(&p.name)),
                            ("online", Json::Bool(p.online)),
                        ])
                    })
                    .collect(),
            ),
        )]));
    }
    if action != "start" {
        return Err("Unknown phone action".into());
    }
    let node = devices
        .into_iter()
        .find(|p| Some(&p.id) == data.get_str("device").as_ref() && p.online)
        .ok_or("Select an online phone from your Tailscale account")?;
    let listener = (4749..4760)
        .find_map(|port| TcpListener::bind((ip, port)).ok())
        .ok_or("Cannot bind the private Tailscale address")?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let link = Link {
        ip,
        peer: node.ip,
        id: node.id,
        name: node.name,
        port: listener.local_addr().map_err(|e| e.to_string())?.port(),
        control: data.get_bool("control") == Some(true),
        until: now_unix() + 300,
        connected: false,
        awake: data.get_bool("awake") == Some(true),
    };
    if !link.verify() {
        return Err("Tailscale could not verify the selected phone".into());
    }
    let seed = http::random_session().map_err(|_| "Cannot generate a PIN")?;
    let pin = format!(
        "{:08}",
        u64::from_str_radix(&seed[..14], 16).unwrap() % 100000000
    );
    let mut st = state.lock().unwrap();
    if link.control && st.config.live_cli && !st.config.paused_all {
        return Err("Pause automatic execution before enabling phone control".into());
    }
    if st.phone.is_some() {
        return Err("A phone is already connected".into());
    }
    let response = Json::obj(vec![("pin", Json::str(&pin)), ("link", link.snapshot())]);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hold = link.awake;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = state.clone();
    let stopped = stop.clone();
    thread::Builder::new()
        .spawn(move || {
            if hold && !prevent_idle_sleep(true) {
                return;
            }
            if tx.send(()).is_err() {
                return;
            }
            while !stopped.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, remote)) => {
                        if worker
                            .lock()
                            .unwrap()
                            .phone
                            .as_ref()
                            .is_some_and(|link| remote.ip() == IpAddr::V4(link.peer))
                        {
                            http::accept(stream, &worker, true);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50))
                    }
                    Err(_) => {
                        let mut current = worker.lock().unwrap();
                        if current
                            .phone_stop
                            .as_ref()
                            .is_some_and(|v| Arc::ptr_eq(v, &stopped))
                        {
                            current.disconnect_phone()
                        }
                        break;
                    }
                }
            }
            if hold {
                prevent_idle_sleep(false);
            }
        })
        .map_err(|e| e.to_string())?;
    rx.recv()
        .map_err(|_| "Could not prevent idle sleep. Check power settings or uncheck the option.")?;
    st.phone_stop = Some(stop);
    st.phone = Some(link);
    st.auth = Default::default();
    st.access_pin = pin;
    st.broadcast();
    Ok(response)
}
pub fn allowed_post(path: &str, control: bool) -> bool {
    if path == "/api/login" {
        return true;
    }
    control
        && (matches!(
            path,
            "/api/chat" | "/api/tasks" | "/api/team" | "/api/decision"
        ) || path
            .strip_prefix("/api/tasks/")
            .and_then(|p| p.split_once('/'))
            .is_some_and(|(id, action)| {
                id.parse::<u32>().is_ok() && matches!(action, "run" | "owner")
            }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_matches_both_endpoints_and_expires() {
        let mut link = Link {
            ip: "100.88.1.1".parse().unwrap(),
            peer: "100.88.1.2".parse().unwrap(),
            port: 4749,
            control: false,
            connected: false,
            awake: false,
            id: "stable".into(),
            name: "Mobile".into(),
            until: now_unix() + 300,
        };
        let local = "100.88.1.1:4749".parse().unwrap();
        assert!(link.allows(link.peer.into(), local));
        assert!(!link.allows("100.88.1.3".parse().unwrap(), local));
        assert!(!link.allows(link.peer.into(), "127.0.0.1:4749".parse().unwrap()));
        assert!(!link.allows(link.peer.into(), "100.88.1.1:4750".parse().unwrap()));
        link.until = now_unix();
        assert!(!link.allows(link.peer.into(), local));
    }
    #[test]
    fn only_own_mobile_nodes_and_explicit_actions() {
        let data=json::parse(r#"{"BackendState":"Running","Self":{"UserID":1,"TailscaleIPs":["100.88.1.1"]},"Peer":{"a":{"UserID":1,"OS":"android","TailscaleIPs":["100.88.1.2"],"ID":"a","Online":true},"b":{"UserID":2,"OS":"iOS","ID":"b","TailscaleIPs":["100.88.1.3"]},"c":{"UserID":1,"OS":"windows","ID":"c","TailscaleIPs":["100.88.1.4"]}}}"#).unwrap();
        let (_, nodes) = devices(&data).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "a");
        for path in [
            "/api/decision",
            "/api/tasks/8/run",
            "/api/tasks/8/owner",
            "/api/chat",
            "/api/team",
            "/api/tasks",
        ] {
            assert!(!allowed_post(path, false));
            assert!(allowed_post(path, true));
        }
        for path in [
            "/api/pause",
            "/api/step",
            "/api/setup",
            "/api/changes",
            "/api/project/choose",
            "/api/phone",
            "/api/tasks/8/move",
        ] {
            assert!(!allowed_post(path, true));
        }
    }
}
