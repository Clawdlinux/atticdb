//! `atticdb serve`: startup order, accept loops, one thread per connection,
//! `--exit-on-poison`, and the `LOCK` watch.
//!
//! Memory: at most [`MAX_CONNECTIONS`] connections. A request body grows only as its
//! bytes arrive, up to the 8 MiB cap, and the raw body is dropped once parsed into
//! turns, which are no larger. At most 8 JSON trees exist at once. 2 are for request parses
//! and window builds together. Up to 2 `/mcp` calls run at once. Each holds at most its
//! request tree, 1 handler-reply tree and its reply value. A tree can be about 16x its body.
//! A reply carries at most 8 MiB of budgeted bytes, so each tree is about 16 x 8 MiB at most.
//! A window reads at most 8 MiB of turns; its body is at most 6x that, since JSON escapes
//! a byte to at most 6.
//! Bodies being written from windows, exports and `/mcp` replies total at most 256 MiB.
//! That budget is first come, first served. At most 2 windows wait for it, up to 5 s before
//! 503 `busy`. At most 2 `/mcp` replies wait too, with no time limit of their own, since
//! their tool call may have committed. Takes ahead of a reply get room or give up within
//! 5 s, and every share is freed within the 30 s write timeout. The other reply may be
//! ahead too, so a reply waits at most about 65 s. A reply holds its content twice, as text
//! and as `structuredContent`, so it's about 2 x 49 MiB at most. So request and window
//! memory stays under about 256 x 8 MiB = 2 GiB of raw bodies or turns, plus 8 trees of
//! about 16 x 8 MiB = 1 GiB, plus 256 MiB of bodies being written, plus 2 x 49 MiB of
//! waiting windows and 2 x 98 MiB of waiting replies, in the worst case.
//!
//! Windows has no Unix socket here. A server there always listens on loopback TCP. Its
//! `LOCK` names that address and no socket.

use crate::api::{self, Route};
use crate::auth::Auth;
use crate::config::{Config, Listen};
use crate::hosted::{self, Sessions};
use crate::http::{self, Limits, Response, ServerConn, Stream};
#[cfg(not(unix))]
use crate::listen;
#[cfg(unix)]
use crate::listen::{self, Installed};
use crate::scope::Access;
use atticdb_core::{Engine, EngineError, EngineOptions, ErrorKind, Health};
use atticdb_tape::{Error, Tape};
use rustix::event::{PollFd, PollFlags, Timespec};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use std::os::windows::io::AsSocket as AsFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default cap on open connections. Past it a new connection gets 503 `busy`.
pub const MAX_CONNECTIONS: usize = 256;
/// Exit code when the data directory lock is held by another process. Also when a running
/// server finds its `LOCK` or data folder removed or replaced, on Unix.
pub const EXIT_LOCKED: u8 = 75;
/// Exit code after `--exit-on-poison` stops a poisoned server.
pub const EXIT_POISONED: u8 = 70;
/// How often a server checks that `<data_dir>/LOCK` is still the file it locked.
#[cfg(unix)]
const LOCK_CHECK: Duration = Duration::from_secs(2);

/// Why a server stopped on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// `--exit-on-poison` stopped a poisoned server.
    Poisoned,
    /// `LOCK` was removed or replaced, or its data folder was.
    LockLost,
}

/// Bound listeners. Either may be absent.
#[derive(Debug, Default)]
pub struct Listeners {
    /// Loopback TCP.
    pub tcp: Option<TcpListener>,
    /// The Unix socket and the path it is installed at. The path is removed on a
    /// poison exit if it is still ours.
    #[cfg(unix)]
    pub unix: Option<(UnixListener, Installed)>,
}

/// What [`run`] needs besides the engine and the listeners.
#[derive(Debug)]
pub struct ServeConfig {
    /// Tenant tokens.
    pub auth: Auth,
    /// This start's instance id, also in `LOCK` and `/healthz`.
    pub instance: String,
    /// Stop and remove the socket path when the engine is poisoned.
    pub exit_on_poison: bool,
    /// Most open connections, [`MAX_CONNECTIONS`] for `atticdb serve`.
    pub max_connections: usize,
    /// One stderr line per request. Off by default: every connection thread shares the
    /// lock. 5xx answers are always logged.
    pub log_requests: bool,
    /// The data folder's `LOCK`. On Unix the server stops once this path is gone or names
    /// another file than the engine's held lock. `None` means no watch. So does an engine
    /// with no lock identity, such as one on `SimDisk`.
    pub lock_path: Option<PathBuf>,
}

#[derive(Default)]
struct Conns {
    next: u64,
    open: HashMap<u64, Box<dyn Stream + Send>>,
    in_flight: usize,
    exited: Option<Exit>,
}

#[derive(Default)]
struct Tracker {
    conns: Mutex<Conns>,
    changed: Condvar,
}

impl Tracker {
    fn lock(&self) -> MutexGuard<'_, Conns> {
        self.conns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_until(&self, done: impl Fn(&Conns) -> bool) {
        let conns = self.lock();
        let _conns = self
            .changed
            .wait_while(conns, |conns| !done(conns))
            .unwrap_or_else(PoisonError::into_inner);
    }

    fn update(&self, change: impl FnOnce(&mut Conns)) {
        change(&mut self.lock());
        self.changed.notify_all();
    }
}

struct Shared {
    engine: Arc<Engine>,
    config: ServeConfig,
    tcp: Option<SocketAddr>,
    #[cfg(unix)]
    unix: Option<Installed>,
    stopping: AtomicBool,
    tracker: Arc<Tracker>,
    /// `/mcp` sessions, in memory only.
    sessions: Sessions<crate::mcp::Hosted>,
}

impl Shared {
    /// Stops the accept loops, which check the flag at least every 50 ms. Returns false
    /// when they were already stopping.
    fn stop(&self) -> bool {
        !self.stopping.swap(true, Ordering::AcqRel)
    }

    /// With `--exit-on-poison`, once the engine is poisoned: [`Shared::exit`].
    fn exit_on_poison(&self) {
        if self.config.exit_on_poison && self.engine.health() == Health::Poisoned {
            self.exit(Exit::Poisoned);
        }
    }

    /// Stops accepting, waits for responses in flight, and removes the socket path if it is
    /// still ours. Then [`Server::wait`] returns `why`. Does nothing once already stopping.
    /// It sets `stopping` before it takes the tracker lock. So every request admitted under
    /// that lock is waited for, and every later one is refused.
    fn exit(&self, why: Exit) {
        if !self.stop() {
            return;
        }
        // Idle keep-alive connections read EOF at once. A response being written still goes out.
        self.tracker.update(|conns| {
            for stream in conns.open.values() {
                let _ = stream.shutdown(Shutdown::Read);
            }
        });
        self.tracker.wait_until(|conns| conns.in_flight == 0);
        #[cfg(unix)]
        if let Some(unix) = &self.unix {
            let _ = unix.remove();
        }
        self.tracker.update(|conns| conns.exited = Some(why));
    }

    fn connection<S: Stream>(&self, stream: S, tcp: bool) {
        #[cfg(windows)]
        let local = stream.local_addr().ok().map(|addr| addr.to_string());
        let mut conn = ServerConn::new(stream, Limits::default());
        let check = |head: &crate::http::Head| {
            let started = Instant::now();
            api::check(&self.config.auth, head, tcp)
                .map(|(route, access)| (route, access, started))
                .inspect_err(|response| {
                    self.log(&head.method, head.path(), response, "-", started);
                })
        };
        while let Some((request, (route, access, started))) = conn.next_request(check) {
            // Admitted once the body is in, under the tracker lock and only before a stop.
            // After a stop a body still arriving reads EOF, and a read one gets 503 `busy`.
            // Either way nothing was written, and the client retries with the same key.
            let admitted = {
                let mut conns = self.tracker.lock();
                let open = !self.stopping.load(Ordering::Acquire);
                conns.in_flight += usize::from(open);
                open
            };
            let (method, path) = (request.head.method.clone(), request.head.path().to_owned());
            // Health, stats and metrics have no token. Their access is never used.
            let access = access.unwrap_or_else(|| Access::owner(""));
            let tenant = match access.token_name() {
                "" => access.tenant.clone(),
                token => format!("{} token={token}", access.tenant),
            };
            if !admitted {
                let response = api::busy();
                let _ = conn.respond_and_close(&response);
                self.log(&method, &path, &response, &tenant, started);
                break;
            }
            let response = match route {
                #[cfg(unix)]
                Route::Health => api::health(&self.engine, &self.config.instance),
                // The proof is bound to this connection's local address. See `auth::proof`.
                #[cfg(windows)]
                Route::Health => {
                    let (auth, instance) = (&self.config.auth, &self.config.instance);
                    let proofs = local
                        .as_deref()
                        .and_then(|local| auth.proofs(&request.head, instance, local));
                    api::health_proved(&self.engine, instance, proofs)
                }
                Route::Stats => api::stats(&self.engine, &self.config.instance),
                Route::Metrics => api::metrics(&self.engine),
                Route::Mcp => {
                    let (engine, body) = (&self.engine, &request.body);
                    hosted::mcp(&self.sessions, engine, &access, &request.head, body)
                }
                _ => {
                    api::dispatch(&self.engine, &access, route, &request.head.target, request.body)
                }
            };
            let _ = conn.respond(&response);
            self.log(&method, &path, &response, &tenant, started);
            self.tracker.update(|conns| conns.in_flight -= 1);
            self.exit_on_poison();
            if self.stopping.load(Ordering::Acquire) {
                break;
            }
        }
    }
}

impl Shared {
    /// One line per logged request. Never a header value, a body or a query string.
    fn log(&self, method: &str, path: &str, response: &Response, tenant: &str, started: Instant) {
        if self.config.log_requests || response.status >= 500 {
            log(method, path, response, tenant, started);
        }
    }
}

fn log(method: &str, path: &str, response: &Response, tenant: &str, started: Instant) {
    let tenant = if tenant.is_empty() { "-" } else { tenant };
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    // Not `eprintln!`: it panics when stderr fails, such as on a full disk under serve.log.
    let status = response.status;
    let _ = writeln!(io::stderr(), "atticdb: {method} {path} {status} tenant={tenant} {ms:.3}ms");
}

/// A running server.
pub struct Server {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server").field("tcp", &self.shared.tcp).finish_non_exhaustive()
    }
}

impl Server {
    /// The bound TCP address, if any.
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.shared.tcp
    }

    /// Blocks until the server stops on its own, and returns why. By then accepting stopped,
    /// responses in flight were written, and the socket path is gone. Without
    /// `--exit-on-poison` and without a `LOCK` watch it never returns.
    pub fn wait(&self) -> Exit {
        let tracker = &self.shared.tracker;
        let mut conns = tracker.lock();
        loop {
            if let Some(why) = conns.exited {
                return why;
            }
            conns = tracker.changed.wait(conns).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Stops accepting, closes every connection and joins every thread. Afterwards
    /// the server holds no reference to the engine.
    pub fn shutdown(self) {
        self.shared.stop();
        for thread in self.threads {
            let _ = thread.join();
        }
        self.shared.tracker.update(|conns| {
            for stream in conns.open.values() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
        self.shared.tracker.wait_until(|conns| conns.open.is_empty());
    }
}

/// Serves an opened engine on bound listeners. Tests pass an engine on `SimDisk`.
pub fn run(engine: Arc<Engine>, listeners: Listeners, config: ServeConfig) -> io::Result<Server> {
    // The held lock's identity comes from its handle, so a path swapped before now is caught.
    #[cfg(unix)]
    let watch = config.lock_path.clone().zip(engine.lock_identity());
    let tcp = listeners.tcp.as_ref().map(TcpListener::local_addr).transpose()?;
    #[cfg(unix)]
    let (unix, unix_path) = listeners.unix.unzip();
    let shared = Arc::new(Shared {
        engine,
        tcp,
        #[cfg(unix)]
        unix: unix_path,
        stopping: AtomicBool::new(false),
        tracker: Arc::default(),
        sessions: Sessions::new(
            hosted::MAX_SESSIONS_PER_TENANT,
            hosted::MAX_SESSIONS,
            hosted::SESSION_IDLE,
        ),
        config,
    });
    // Checked before any accept loop starts. A server whose `LOCK` is already lost never serves.
    #[cfg(unix)]
    if watch.as_ref().is_some_and(|(path, held)| lock_lost(path, *held)) {
        shared.exit(Exit::LockLost);
        return Ok(Server { shared, threads: Vec::new() });
    }
    let mut threads = Vec::new();
    // Accepted streams can inherit nonblocking mode from the listener, as on macOS.
    if let Some(listener) = listeners.tcp {
        listener.set_nonblocking(true)?;
        let accept = move || {
            let (stream, _) = ready(&listener)?.accept()?;
            // A response is written as a head and a body, so do not hold the body back.
            stream.set_nodelay(true)?;
            stream.set_nonblocking(false).map(|()| stream)
        };
        threads.push(spawn_accept(&shared, accept, TcpStream::try_clone, true)?);
    }
    #[cfg(unix)]
    if let Some(listener) = unix {
        listener.set_nonblocking(true)?;
        let accept = move || {
            let (stream, _) = ready(&listener)?.accept()?;
            stream.set_nonblocking(false).map(|()| stream)
        };
        threads.push(spawn_accept(&shared, accept, UnixStream::try_clone, false)?);
    }
    if shared.config.exit_on_poison {
        let shared = shared.clone();
        let tick = move || {
            while !shared.stopping.load(Ordering::Acquire) {
                thread::sleep(Duration::from_secs(1));
                shared.exit_on_poison();
            }
        };
        threads.push(thread::Builder::new().name("atticdb-poison".into()).spawn(tick)?);
    }
    #[cfg(unix)]
    if let Some((path, held)) = watch {
        threads.push(spawn_lock_watch(&shared, path, held)?);
    }
    Ok(Server { shared, threads })
}

/// Whether `path` is gone or names another file than the held lock's device and inode `held`.
/// If so, a new server could lock the data folder beside this one. The path is not followed
/// as a symlink. Other errors count as not lost.
#[cfg(unix)]
fn lock_lost(path: &Path, held: (u64, u64)) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => (meta.dev(), meta.ino()) != held,
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// Every [`LOCK_CHECK`], stops the server once [`lock_lost`]. Checks `stopping` every 50 ms,
/// so `shutdown` joins it soon.
#[cfg(unix)]
fn spawn_lock_watch(
    shared: &Arc<Shared>,
    path: PathBuf,
    held: (u64, u64),
) -> io::Result<JoinHandle<()>> {
    let shared = shared.clone();
    let watch = move || {
        let mut next = Instant::now() + LOCK_CHECK;
        while !shared.stopping.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(50));
            if Instant::now() < next {
                continue;
            }
            next = Instant::now() + LOCK_CHECK;
            if lock_lost(&path, held) {
                shared.exit(Exit::LockLost);
            }
        }
    };
    thread::Builder::new().name("atticdb-lockwatch".into()).spawn(watch)
}

/// Waits up to 50 ms for a connection. So the accept loop sees `stopping` without a
/// wake-up connection, which cannot reach a socket whose path was unlinked or replaced.
fn ready<L: AsFd>(listener: &L) -> io::Result<&L> {
    let mut fds = [PollFd::new(listener, PollFlags::IN)];
    match rustix::event::poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 50_000_000 }))? {
        0 => Err(io::ErrorKind::WouldBlock.into()),
        _ => Ok(listener),
    }
}

fn spawn_accept<S: Stream + Send + 'static>(
    shared: &Arc<Shared>,
    accept: impl Fn() -> io::Result<S> + Send + 'static,
    clone: fn(&S) -> io::Result<S>,
    tcp: bool,
) -> io::Result<JoinHandle<()>> {
    let shared = shared.clone();
    thread::Builder::new().name("atticdb-accept".into()).spawn(move || loop {
        let accepted = accept();
        if shared.stopping.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = accepted.inspect_err(|error| {
            // Such as running out of file descriptors. Back off instead of spinning.
            if error.kind() != io::ErrorKind::WouldBlock {
                thread::sleep(Duration::from_millis(10));
            }
        }) else {
            continue;
        };
        let Ok(closer) = clone(&stream) else { continue };
        let mut conns = shared.tracker.lock();
        if conns.open.len() >= shared.config.max_connections {
            drop(conns);
            busy(stream);
            continue;
        }
        let id = conns.next;
        conns.next += 1;
        conns.open.insert(id, Box::new(closer));
        drop(conns);
        let worker = shared.clone();
        let tracker = shared.tracker.clone();
        let spawned = thread::Builder::new().name("atticdb-conn".into()).spawn(move || {
            worker.connection(stream, tcp);
            // Drop the engine reference before the connection counts as closed.
            drop(worker);
            tracker.update(|conns| drop(conns.open.remove(&id)));
        });
        if spawned.is_err() {
            shared.tracker.update(|conns| drop(conns.open.remove(&id)));
        }
    })
}

/// Answers 503 on accept without reading, and closes without lingering.
fn busy<S: Stream>(mut stream: S) {
    let deadline = Instant::now() + Duration::from_secs(1);
    let _ = http::write_response(&mut stream, &api::busy(), true, deadline);
    let _ = stream.shutdown(Shutdown::Both);
}

/// `atticdb serve`, after flags have overridden the loaded config. Returns the exit code.
///
/// Order: TCP, then the engine and its lock, then the Unix socket. So two racing
/// starts can only collide on the lock, and only the lock holder touches the socket.
pub fn start(config: Config, exit_on_poison: bool, log_requests: bool) -> u8 {
    match try_start(config, exit_on_poison, log_requests) {
        Ok(code) => code,
        Err((code, message)) => {
            let _ = writeln!(io::stderr(), "atticdb: {message}");
            code
        }
    }
}

fn try_start(config: Config, exit_on_poison: bool, log_requests: bool) -> Result<u8, (u8, String)> {
    let fail = |message: String| (1, message);
    let data_dir =
        config.data_dir.clone().ok_or_else(|| fail("set data_dir or --data-dir".into()))?;
    let data_dir = std::path::absolute(&data_dir).map_err(|error| fail(error.to_string()))?;
    // Someone who can write there could rewrite `LOCK` and name a server of theirs.
    #[cfg(windows)]
    crate::platform::check_in_profile(&data_dir, "data dir").map_err(fail)?;
    #[cfg(unix)]
    let socket = config.unix_socket.clone().unwrap_or_else(|| data_dir.join(listen::SOCKET_NAME));
    #[cfg(unix)]
    let socket = std::path::absolute(&socket).map_err(|error| fail(error.to_string()))?;
    #[cfg(unix)]
    let group = config.unix_socket_group.as_deref().map(listen::resolve_group).transpose();
    #[cfg(unix)]
    let group = group.map_err(fail)?;
    #[cfg(not(unix))]
    if config.unix_socket.is_some() || config.unix_socket_group.is_some() {
        return Err(fail("unix_socket needs a Unix socket, which Windows lacks".into()));
    }
    let locked = |holder: String| {
        let dir = data_dir.display();
        (EXIT_LOCKED, format!("data directory {dir} is locked by {}", holder.trim()))
    };
    let default = Listen::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, listen::DEFAULT_PORT)));
    let tcp = match config.listen.unwrap_or(default) {
        #[cfg(unix)]
        Listen::None => None,
        #[cfg(not(unix))]
        Listen::None => return Err(fail("listen none leaves no way in on Windows".into())),
        // A second server on a fixed port fails here, before the lock. Say who holds it.
        Listen::Tcp(addr) => Some(listen::bind_tcp(addr).map_err(|error| {
            match lock_holder(&data_dir).filter(|_| error.kind() == io::ErrorKind::AddrInUse) {
                Some(holder) => locked(holder),
                None => fail(error.to_string()),
            }
        })?),
    };
    let tcp_text = match &tcp {
        Some(listener) => listener.local_addr().map_err(|e| fail(e.to_string()))?.to_string(),
        None => "none".into(),
    };
    let instance = crate::random_hex(16).map_err(|error| fail(error.to_string()))?;
    listen::owned_dir(&data_dir, 0o077).map_err(fail)?;
    let mut options = engine_options(&config).map_err(fail)?;
    #[cfg(unix)]
    let address = format!("instance={instance} unix={} tcp={tcp_text}", socket.display());
    #[cfg(not(unix))]
    let address = format!("instance={instance} tcp={tcp_text}");
    options.tape.server_address = Some(address);
    let engine = open_engine(&data_dir, options).map_err(|error| match error.kind {
        ErrorKind::Storage(Error::DataDirLocked { holder }) => locked(holder),
        _ => fail(format!("cannot open {}: {error}", data_dir.display())),
    })?;
    #[cfg(unix)]
    let unix = listen::install_unix(&socket, group, &instance).map_err(fail)?;
    #[cfg(unix)]
    let installed = unix.1.clone();
    #[cfg(unix)]
    let listeners = Listeners { tcp, unix: Some(unix) };
    #[cfg(not(unix))]
    let listeners = Listeners { tcp };
    let auth = Auth::new(&config.tenants).with_scoped(&config.scoped_tokens);
    let max_connections = MAX_CONNECTIONS;
    let lock_path = Some(data_dir.join("LOCK"));
    let config =
        ServeConfig { auth, instance, exit_on_poison, max_connections, log_requests, lock_path };
    let server = run(Arc::new(engine), listeners, config).map_err(|error| {
        // It never served, so it leaves no socket behind.
        #[cfg(unix)]
        let _ = installed.remove();
        fail(error.to_string())
    })?;
    // One write, so a reader never sees half of the line.
    #[cfg(unix)]
    let (instance, socket) = (&server.shared.config.instance, socket.display());
    #[cfg(unix)]
    let line = format!("atticdb: serving instance={instance} tcp={tcp_text} unix={socket}\n");
    #[cfg(not(unix))]
    let line =
        format!("atticdb: serving instance={} tcp={tcp_text}\n", server.shared.config.instance);
    // `run` stops at once when `LOCK` was already lost. Then it never served.
    if server.shared.tracker.lock().exited.is_none() {
        let _ = io::stderr().write_all(line.as_bytes());
        crate::update::serve_watch(&data_dir);
    }
    match server.wait() {
        Exit::Poisoned => {
            let line = "atticdb: engine poisoned, exiting so a fresh start can recover";
            let _ = writeln!(io::stderr(), "{line}");
            Ok(EXIT_POISONED)
        }
        Exit::LockLost => {
            let lock = data_dir.join("LOCK");
            let line = format!(
                "atticdb: {} was removed or replaced, exiting so 2 servers can't share the data \
                 folder",
                lock.display()
            );
            let _ = writeln!(io::stderr(), "{line}");
            Ok(EXIT_LOCKED)
        }
    }
}

/// The engine options `config` gives a server, its model loaded. `atticdb purge` opens with
/// them too.
pub(crate) fn engine_options(config: &Config) -> Result<EngineOptions, String> {
    let mut options = EngineOptions::default();
    if let Some(mode) = config.compression {
        options.compression.mode = mode;
    }
    if let Some(mib) = config.search_index_mib {
        options.search_index_bytes = (mib as usize).saturating_mul(1 << 20);
    }
    if let Some(dir) = &config.semantic_model {
        options = semantic(options, dir)?;
    }
    // Only a new store takes it. An existing one keeps the size in its MANIFEST.
    if let Some(mib) = config.segment_mib {
        options.tape.segment_size = mib << 20;
    }
    Ok(options)
}

/// The `LOCK` contents when another process holds the data directory lock.
pub(crate) fn lock_holder(dir: &Path) -> Option<String> {
    let mut options = std::fs::OpenOptions::new();
    let mut file = crate::config::open_regular(options.read(true), &dir.join("LOCK")).ok()?;
    let held = match file.try_lock() {
        // Unlock before closing: Windows may release a closed handle's lock late.
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(e) => matches!(e, std::fs::TryLockError::WouldBlock),
    };
    let mut holder = String::new();
    (held && file.read_to_string(&mut holder).is_ok()).then_some(holder)
}

/// Loads the model for hybrid search. It runs before the engine opens, so a bad model folder
/// stops the start and never reaches the store.
#[cfg(feature = "semantic")]
fn semantic(mut options: EngineOptions, dir: &Path) -> Result<EngineOptions, String> {
    let model = crate::semantic::StaticModel::load(dir)?;
    options.embedder = Some(Arc::new(model));
    Ok(options)
}

#[cfg(not(feature = "semantic"))]
fn semantic(_: EngineOptions, _: &Path) -> Result<EngineOptions, String> {
    Err("semantic_model needs an atticdb built with --features semantic".into())
}

#[cfg(feature = "fault-inject")]
fn open_engine(dir: &Path, options: EngineOptions) -> Result<Engine, EngineError> {
    let io = Arc::new(crate::fault::FaultIo::new(dir));
    let clock = Arc::new(atticdb_tape::SystemClock);
    let engine = Engine::open_with(io.clone(), clock, dir, options)?;
    io.arm();
    Ok(engine)
}

#[cfg(not(feature = "fault-inject"))]
fn open_engine(dir: &Path, options: EngineOptions) -> Result<Engine, EngineError> {
    Engine::open(dir, options)
}

/// `atticdb recover --truncate-at <lsn> --data-dir <dir>`. Returns the exit code.
pub fn recover(dir: &Path, lsn: u64) -> u8 {
    match Tape::recover_truncate_at(dir, lsn) {
        Ok(report) => {
            println!("{report:?}");
            0
        }
        Err(error) => {
            let text = error.to_string();
            let _ =
                writeln!(io::stderr(), "atticdb: recover {}: {}", dir.display(), text.trim_end());
            if matches!(error, Error::DataDirLocked { .. }) {
                EXIT_LOCKED
            } else {
                1
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::config::{Tenant, Token};
    use atticdb_tape::{SimDisk, SystemClock};

    const TOKEN: &str = "token-a-0123456789abcdefghijklmnopqrstuv";

    /// Writes 1 full keep-alive append into a socket pair, serves the other end, and returns
    /// everything the server wrote before it closed.
    fn append(shared: &Shared, key: &str) -> String {
        let (mut client, server) = UnixStream::pair().unwrap();
        let body = serde_json::json!({"agent": "a", "session": "s", "idem_key": key,
            "turns": [{"role": "user", "content": key}]})
        .to_string();
        let head = format!(
            "POST /v1/append HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Connection: keep-alive\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        client.write_all(format!("{head}{body}").as_bytes()).unwrap();
        // The server reads EOF after the request, so a kept-alive connection ends too.
        client.shutdown(Shutdown::Write).unwrap();
        shared.connection(server, false);
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        reply
    }

    /// A full request read after the stop decision gets 503 `busy` and `Connection: close`,
    /// and never reaches the engine. Only the admission check covers this: no stream was
    /// shut, since `stop` alone shuts none.
    #[test]
    fn a_full_request_after_stop_is_refused() {
        let disk = Arc::new(SimDisk::new(9));
        let opened = Engine::open_with(disk, Arc::new(SystemClock), "db", Default::default());
        let engine = Arc::new(opened.unwrap());
        let tenant = Tenant { name: "a".into(), token: Token::new(TOKEN.into()).unwrap() };
        let config = ServeConfig {
            auth: Auth::new(&[tenant]),
            instance: "0123456789abcdef".into(),
            exit_on_poison: false,
            max_connections: MAX_CONNECTIONS,
            log_requests: false,
            lock_path: None,
        };
        let server = run(engine.clone(), Listeners::default(), config).unwrap();
        let durable = || engine.metrics().unwrap().durable_lsn;
        let served = append(&server.shared, "before");
        assert!(served.starts_with("HTTP/1.1 200 "), "the request is valid: {served}");
        let before = durable();
        assert!(server.shared.stop());
        let refused = append(&server.shared, "after");
        assert!(refused.starts_with("HTTP/1.1 503 "), "{refused}");
        assert!(refused.contains("\r\nConnection: close\r\n"), "{refused}");
        let body = refused.split_once("\r\n\r\n").unwrap().1;
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body, serde_json::json!({"outcome": "not_committed", "error": "busy"}));
        assert_eq!(durable(), before, "nothing was committed");
        server.shutdown();
    }
}
