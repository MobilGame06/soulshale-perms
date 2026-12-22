//! The web editor: a small hand-written HTTP/1.1 server around the JSON API of
//! `docs/WEB-API.md`.
//!
//! One accept thread hands connections to four worker threads. Every connection serves one
//! request and closes. All threads check a stop flag in 200 ms slices, so [`WebServer::stop`]
//! returns quickly.
//!
//! Layout: `http` parses requests and writes responses, `auth` keeps login tokens and
//! sessions, `api` does the security checks and routing, `routes` holds the JSON routes.

mod api;
mod auth;
mod http;
mod routes;
#[cfg(test)]
mod tests;

use std::io::{self, Read};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use soulshale_plugin::prelude::*;

use crate::service::PermsService;
use crate::state::{Perms, lock};

use self::api::ApiCtx;
use self::auth::Auth;
use self::http::{HttpError, Method, Response};

/// How many worker threads serve requests.
const WORKERS: usize = 4;
/// How long a request may take to arrive.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the threads look at the stop flag.
const SLICE: Duration = Duration::from_millis(200);

/// What the server needs from the plugin's settings.
#[derive(Clone, Debug)]
pub struct WebConfig {
    pub bind: String,
    /// `0` picks a free port (tests).
    pub port: u16,
    pub session_minutes: u64,
    pub backup_dir: Option<PathBuf>,
    pub backups_keep: usize,
}

/// A running web editor.
pub struct WebServer {
    ctx: Arc<ApiCtx>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    #[cfg(test)]
    port: u16,
}

impl WebServer {
    /// A one-time login URL (`http://<bind>:<port>/login?token=<token>`).
    pub fn login_url(&self) -> Result<String> {
        self.ctx.login_url().map_err(Error::msg)
    }

    /// The port the server listens on (tests).
    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stops the server and waits for its threads.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        for handle in std::mem::take(&mut self.threads) {
            // A panicked thread has nothing left to clean up.
            let _ = handle.join();
        }
    }
}

impl Drop for WebServer {
    fn drop(&mut self) {
        // Threads of a server that was dropped without `stop` end by themselves.
        self.stop.store(true, Ordering::Release);
    }
}

/// Starts the web editor with the plugin's settings.
pub fn start(perms: &Perms) -> Result<WebServer> {
    let settings = &perms.settings;
    let config = WebConfig {
        bind: settings.web_bind(),
        port: settings.web_port(),
        session_minutes: settings.web_session_minutes(),
        backup_dir: soulshale_plugin::data_dir()
            .ok()
            .map(|root| root.join("backups")),
        backups_keep: settings.backups(),
    };
    start_with(Arc::clone(&perms.service), config).map_err(|e| {
        Error::msg(format!(
            "cannot listen on {}:{}: {e}",
            settings.web_bind(),
            settings.web_port()
        ))
    })
}

/// A one-time login URL for the running web editor, or an error when it is not running.
// Called by `/perms editor`; allowed while the command is not wired yet.
pub fn login_url(perms: &Perms) -> Result<String> {
    let guard = lock(&perms.web);
    match guard.as_ref() {
        Some(server) => server.login_url(),
        None => Err(Error::msg("the web editor is not running")),
    }
}

/// Binds the listener and starts the threads.
pub fn start_with(service: Arc<PermsService>, config: WebConfig) -> io::Result<WebServer> {
    let started = Instant::now();
    let clock: auth::Clock =
        Arc::new(move || i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX));
    start_with_clock(service, config, clock)
}

/// Like [`start_with`] with an injected clock for tokens and sessions.
pub fn start_with_clock(
    service: Arc<PermsService>,
    config: WebConfig,
    clock: auth::Clock,
) -> io::Result<WebServer> {
    let listener = TcpListener::bind((config.bind.as_str(), config.port))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let host = if config.bind.contains(':') && !config.bind.starts_with('[') {
        format!("[{}]:{port}", config.bind)
    } else {
        format!("{}:{port}", config.bind)
    };
    let ctx = Arc::new(ApiCtx::new(
        service,
        Auth::new(clock, config.session_minutes),
        host,
        config.backup_dir,
        config.backups_keep,
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<TcpStream>(32);
    let rx = Arc::new(Mutex::new(rx));
    let mut threads = Vec::with_capacity(WORKERS + 1);

    let accept_stop = Arc::clone(&stop);
    threads.push(
        thread::Builder::new()
            .name("perms-web-accept".to_owned())
            .spawn(move || accept_loop(&listener, &tx, &accept_stop))?,
    );
    for i in 0..WORKERS {
        let (rx, ctx, worker_stop) = (Arc::clone(&rx), Arc::clone(&ctx), Arc::clone(&stop));
        let spawned = thread::Builder::new()
            .name(format!("perms-web-{i}"))
            .spawn(move || worker_loop(&rx, &ctx, &worker_stop));
        match spawned {
            Ok(handle) => threads.push(handle),
            Err(e) => {
                stop.store(true, Ordering::Release);
                for handle in threads {
                    let _ = handle.join();
                }
                return Err(e);
            }
        }
    }
    Ok(WebServer {
        ctx,
        stop,
        threads,
        #[cfg(test)]
        port,
    })
}

fn accept_loop(listener: &TcpListener, tx: &mpsc::SyncSender<TcpStream>, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(TrySendError::Disconnected(_)) = tx.try_send(stream) {
                    break;
                }
                // A full queue drops the connection.
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn worker_loop(rx: &Mutex<mpsc::Receiver<TcpStream>>, ctx: &ApiCtx, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        let next = lock(rx).recv_timeout(SLICE);
        match next {
            Ok(stream) => {
                // A bug in one request must not take the worker down.
                let _ = catch_unwind(AssertUnwindSafe(|| serve(ctx, &stream, stop)));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// A reader with an overall deadline that also gives up when the server stops.
struct DeadlineReader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
    stop: &'a AtomicBool,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Err(io::Error::other("the server is stopping"));
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left.min(SLICE)))?;
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                other => return other,
            }
        }
    }
}

/// Reads one request from the connection, answers it and closes.
fn serve(ctx: &ApiCtx, stream: &TcpStream, stop: &AtomicBool) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let mut reader = DeadlineReader {
        stream,
        deadline: Instant::now() + REQUEST_TIMEOUT,
        stop,
    };
    let (response, head_only) = match http::read_request(&mut reader) {
        Ok(request) => (api::handle(ctx, &request), request.method == Method::Head),
        Err(HttpError::Closed) => return,
        Err(e) => {
            let (status, message) = e.status();
            (Response::error(status, message), false)
        }
    };
    let mut out = stream;
    let _ = response.write_to(&mut out, head_only);
    let _ = stream.shutdown(Shutdown::Write);
    // Let the peer finish sending what we did not read, so closing does not reset the
    // connection before it has read the answer.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let mut sink = [0u8; 4096];
    let mut drained = 0usize;
    let mut input = stream;
    while drained < 64 * 1024 {
        match input.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}
