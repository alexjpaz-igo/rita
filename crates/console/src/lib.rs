//! The rita console: the web surface for activity, grants, rules, usage, dials, evals and plugins.
//!
//! - **Bind**: `127.0.0.1`/`::1`, or this node's tailnet address confirmed by `tailscale ip`.
//!   Anything else is a startup error (`bind::classify_bind`); nothing overrides it.
//! - **Every request**: peer address, `Host`, and for non-GET requests `Origin` are checked
//!   (`guard`). Tailnet callers are resolved with `tailscale whois` against an allowlist.
//! - **Writes** (approve, deny, revoke a grant; move a dial) need the operator token (`token`),
//!   as a header or as the session cookie `/login` hands out for it. Reads are open on loopback.
//!   An agent on the same machine can reach loopback, so loopback alone never authorises a write.
//! - **Data** comes through `data::ConsoleData`; `data::MemoryData` is the in-memory backend.
//!
//! Pages are server-rendered HTML with no script at all; `/api/v1/...` serves the same data as JSON.

pub mod apps;
pub mod bind;
pub mod data;
pub mod dials;
pub mod grants;
pub mod guard;
pub mod http;
pub mod link;
pub mod pages;
pub mod router;
pub mod tailnet;
pub mod token;
pub mod view;

pub use bind::{classify_bind, BindClass, BindError};
pub use data::{ConsoleData, MemoryData};
pub use http::{Request, Response};
pub use router::handle;

/// One file per route in `src/routes/`, registered by `build.rs`.
mod routes {
    include!(concat!(env!("OUT_DIR"), "/routes.rs"));
}

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_BIND: &str = "127.0.0.1:7482";
const MAX_CONNECTIONS: usize = 32;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// Tailnet logins that may use the console from another node.
    pub allow_users: Vec<String>,
    /// Tailnet tags that may use the console from a tagged node.
    pub allow_tags: Vec<String>,
    /// Extra `Host` values to answer to, for example the MagicDNS name `tailscale serve` uses.
    /// This widens which names the server answers to, never which addresses it listens on.
    pub extra_hosts: Vec<String>,
    /// Where the operator token lives. See `token::default_path`.
    pub token_path: PathBuf,
    /// Workspaces agents work in. The token is refused inside any of them.
    pub workspaces: Vec<PathBuf>,
    /// Where one-time sign-in links are kept (`link`). `None`: links are not taken.
    pub links_dir: Option<PathBuf>,
    /// How long an operator session lasts, in milliseconds (24 hours at most).
    pub session_ms: i64,
}

impl Config {
    pub fn new(bind: SocketAddr) -> Config {
        Config {
            bind,
            allow_users: Vec::new(),
            allow_tags: Vec::new(),
            extra_hosts: Vec::new(),
            token_path: token::default_path(),
            workspaces: Vec::new(),
            links_dir: None,
            session_ms: guard::SESSION_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The bind address is refused. Exit code 2.
    Bind(String),
    /// Anything else that stops the console from starting. Exit code 1.
    Other(String),
}

impl StartError {
    pub fn exit_code(&self) -> i32 {
        match self {
            StartError::Bind(_) => 2,
            StartError::Other(_) => 1,
        }
    }
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Bind(m) | StartError::Other(m) => f.write_str(m),
        }
    }
}

/// Everything a request handler needs. Built once, before the socket is opened.
pub struct State {
    pub cfg: Config,
    /// The address actually listened on (the configured one, with the real port once bound).
    pub bind: SocketAddr,
    pub class: BindClass,
    /// This node's tailnet addresses; a peer with one of them is this machine.
    pub own_ips: Vec<IpAddr>,
    pub data: Arc<dyn ConsoleData>,
    pub tailscale: Arc<dyn tailnet::Tailscale>,
    pub whois: tailnet::WhoisCache,
    pub(crate) token: String,
    pub(crate) sessions: Mutex<HashMap<String, guard::Session>>,
    /// Milliseconds since the epoch. Replaceable so tests can move time.
    pub clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl State {
    /// Check the bind address and the allowlist, and load the operator token. Opens no socket.
    pub fn new(
        cfg: Config,
        data: Arc<dyn ConsoleData>,
        tailscale: Arc<dyn tailnet::Tailscale>,
    ) -> Result<State, StartError> {
        let own = tailscale.own_ips();
        let class =
            classify_bind(cfg.bind.ip(), own.as_deref()).map_err(|e| StartError::Bind(bind::refusal(cfg.bind, e)))?;
        if class == BindClass::Tailnet && cfg.allow_users.is_empty() && cfg.allow_tags.is_empty() {
            return Err(StartError::Other(format!(
                "refusing to serve on the tailnet address {} with an empty allowlist: nobody could use it and an empty \
                 list must never mean everybody. Fix: pass --allow-user <login> for each operator.",
                cfg.bind.ip()
            )));
        }
        if cfg.session_ms <= 0 || cfg.session_ms > guard::MAX_SESSION_MS {
            return Err(StartError::Other(format!(
                "an operator session of {} hours is refused: it is at most 24. Fix: set [console] session_hours to 24 or less.",
                cfg.session_ms as f64 / 3_600_000.0
            )));
        }
        let token = token::load_or_create(&cfg.token_path, &cfg.workspaces).map_err(StartError::Other)?;
        Ok(State {
            bind: cfg.bind,
            cfg,
            class,
            own_ips: own.unwrap_or_default(),
            data,
            tailscale,
            whois: tailnet::WhoisCache::default(),
            token,
            sessions: Mutex::new(HashMap::new()),
            clock: Box::new(now_ms),
        })
    }
}

/// A console that is listening.
pub struct Running {
    pub addr: SocketAddr,
    pub state: Arc<State>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    /// Block until the server stops.
    pub fn wait(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}

fn serve_one(st: &State, mut stream: TcpStream, peer: IpAddr) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let response = match http::read_request(&mut stream, peer) {
        Ok(req) => handle(st, &req),
        Err(status) => Response::text(status, &format!("{}\n", http::reason(status))),
    };
    let _ = http::write_response(&mut stream, &response);
    // Close our side, then let the client finish sending for a moment. Closing with unread input
    // would reset the connection and could lose the answer to a request that was cut short.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = std::io::copy(&mut std::io::Read::take(&mut stream, 1 << 20), &mut std::io::sink());
}

/// Check everything, then bind and serve on a background thread. The bind rule runs before the
/// socket exists: a refused address is never listened on, not even briefly.
pub fn start(
    cfg: Config,
    data: Arc<dyn ConsoleData>,
    tailscale: Arc<dyn tailnet::Tailscale>,
) -> Result<Running, StartError> {
    let mut state = State::new(cfg, data, tailscale)?;
    let listener = TcpListener::bind(state.bind)
        .map_err(|e| StartError::Other(format!("cannot listen on {}: {e}", state.bind)))?;
    state.bind = listener.local_addr().map_err(|e| StartError::Other(e.to_string()))?;
    let state = Arc::new(state);
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    let (st, stopping) = (state.clone(), stop.clone());
    let thread = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = stream else { continue };
            let Ok(peer) = stream.peer_addr().map(|p| p.ip()) else { continue };
            if !bind::allowed_peer(peer) {
                continue;
            }
            if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                active.fetch_sub(1, Ordering::SeqCst);
                let _ = http::write_response(&mut stream, &Response::text(503, "busy\n"));
                continue;
            }
            let (st, active) = (st.clone(), active.clone());
            std::thread::spawn(move || {
                serve_one(&st, stream, peer);
                active.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(Running { addr: state.bind, state, stop, thread: Some(thread) })
}

/// The tailscale client to use: `RITA_TAILSCALE_CMD`, else `tailscale` on `PATH`, else none.
pub fn discover_tailscale() -> Arc<dyn tailnet::Tailscale> {
    match tailnet::CliTailscale::discover() {
        Some(cli) => Arc::new(cli),
        None => Arc::new(tailnet::NoTailscale),
    }
}

/// The bind rule for callers that hold only an address (`rita doctor`, the CLI's argument check).
pub fn check_bind(addr: &SocketAddr) -> Result<(), String> {
    let own = discover_tailscale().own_ips();
    classify_bind(addr.ip(), own.as_deref()).map(|_| ()).map_err(|e| bind::refusal(*addr, e))
}

/// Serve an empty console on `addr` until the process ends. This keeps the phase-1 entry point
/// working for `rita console`; the integrator should call `start` with the core's `ConsoleData`.
pub fn serve(addr: SocketAddr) -> Result<(), String> {
    let running =
        start(Config::new(addr), Arc::new(MemoryData::default()), discover_tailscale()).map_err(|e| e.to_string())?;
    eprintln!("rita console: http://{}", running.addr);
    running.wait();
    Ok(())
}
