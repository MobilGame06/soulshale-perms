//! Request handling: security checks, login, sessions and dispatch to the routes.
//!
//! Order of checks for every request: `Host`, then (for anything but `GET` and `HEAD`)
//! `X-Perms: 1` and `Origin`, then the session for everything under `/api/`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::PermsError;
use crate::service::{PermsService, VerboseEntry};

use super::auth::{self, Auth};
use super::http::{Method, Request, Response};
use super::routes;

/// The page, served without a session.
const INDEX_HTML: &str = include_str!("assets/index.html");

/// How long member counts of the state listing are reused.
const MEMBER_CACHE: Duration = Duration::from_secs(10);
/// How many verbose entries the editor keeps.
const VERBOSE_KEEP: usize = 1000;

/// Everything a request handler needs.
pub struct ApiCtx {
    pub service: Arc<PermsService>,
    pub auth: Auth,
    /// `<bind>:<port>` as the browser sends it in `Host`.
    pub host: String,
    pub server: String,
    pub default_group: String,
    pub backup_dir: Option<PathBuf>,
    pub backups_keep: usize,
    verbose: Mutex<VecDeque<VerboseEntry>>,
    members: Mutex<Option<(Instant, HashMap<String, usize>)>>,
}

impl ApiCtx {
    pub fn new(
        service: Arc<PermsService>,
        auth: Auth,
        host: String,
        backup_dir: Option<PathBuf>,
        backups_keep: usize,
    ) -> Self {
        let settings = service.settings();
        Self {
            service,
            auth,
            host,
            server: settings.server,
            default_group: settings.default_group,
            backup_dir,
            backups_keep,
            verbose: Mutex::new(VecDeque::new()),
            members: Mutex::new(None),
        }
    }

    /// The server's own origin, as a browser sends it in `Origin`.
    pub fn origin(&self) -> String {
        format!("http://{}", self.host)
    }

    /// The login URL for a fresh one-time token.
    pub fn login_url(&self) -> Result<String, String> {
        let token = self.auth.create_token()?;
        Ok(format!("http://{}/login?token={token}", self.host))
    }

    /// Member counts per group, reused for a few seconds (counting walks all users).
    pub fn member_counts(&self, groups: &[String]) -> HashMap<String, usize> {
        let mut cache = self.members.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, counts)) = &*cache
            && at.elapsed() < MEMBER_CACHE
            && groups.iter().all(|g| counts.contains_key(g))
        {
            return counts.clone();
        }
        let counts: HashMap<String, usize> = groups
            .iter()
            .map(|g| {
                let n = self.service.members_of(g).map_or(0, |m| m.len());
                (g.clone(), n)
            })
            .collect();
        *cache = Some((Instant::now(), counts.clone()));
        counts
    }

    fn forget_member_counts(&self) {
        *self.members.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Moves what the service recorded into the editor's own buffer and returns a copy of it.
    /// The service's buffer can only be drained, so the editor keeps what it took.
    pub fn verbose_entries(&self) -> Vec<VerboseEntry> {
        let mut buffer = self.verbose.lock().unwrap_or_else(|e| e.into_inner());
        for entry in self.service.take_verbose() {
            if buffer.len() >= VERBOSE_KEEP {
                buffer.pop_front();
            }
            buffer.push_back(entry);
        }
        buffer.iter().cloned().collect()
    }

    pub fn clear_verbose(&self) {
        self.verbose
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// A failed route: a status and a message.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }
}

impl From<PermsError> for ApiError {
    fn from(e: PermsError) -> Self {
        let status = match &e {
            PermsError::NotFound(_) => 404,
            PermsError::AlreadyExists(_) | PermsError::Cycle(_) => 409,
            PermsError::Invalid(_) => 400,
            PermsError::Storage(_) => 500,
        };
        Self::new(status, e.to_string())
    }
}

pub type ApiResult = Result<Response, ApiError>;

/// Handles one parsed request.
pub fn handle(ctx: &ApiCtx, req: &Request) -> Response {
    match req.header("host") {
        Some(host) if host.eq_ignore_ascii_case(&ctx.host) => {}
        _ => return Response::error(403, "wrong Host header"),
    }
    let safe = matches!(req.method, Method::Get | Method::Head);
    if !safe {
        if req.header("x-perms") != Some("1") {
            return Response::error(403, "missing X-Perms header");
        }
        if let Some(origin) = req.header("origin")
            && !origin.eq_ignore_ascii_case(&ctx.origin())
        {
            return Response::error(403, "wrong Origin header");
        }
    }
    let segments: Vec<&str> = req.segments.iter().map(String::as_str).collect();
    match segments.as_slice() {
        [] if safe => Response::html(INDEX_HTML),
        ["login"] if safe => login(ctx, req),
        ["api", rest @ ..] => {
            let Some(session) = req.header("cookie").and_then(auth::session_from_cookie) else {
                return Response::error(401, "not logged in");
            };
            if !ctx.auth.check_session(session) {
                return Response::error(401, "not logged in");
            }
            match routes::dispatch(ctx, req, session, rest) {
                Ok(response) => {
                    if !safe {
                        ctx.forget_member_counts();
                    }
                    response
                }
                Err(e) => Response::error(e.status, &e.message),
            }
        }
        _ => Response::error(404, "not found"),
    }
}

/// `GET /login?token=`: trades a token for a session cookie.
fn login(ctx: &ApiCtx, req: &Request) -> Response {
    let Some(token) = req.query_value("token") else {
        return login_failed();
    };
    match ctx.auth.redeem_token(token) {
        Some(session) => {
            let cookie = format!(
                "{}={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                auth::COOKIE,
                ctx.auth.session_seconds()
            );
            Response::redirect("/").with_header("Set-Cookie", cookie)
        }
        None => login_failed(),
    }
}

fn login_failed() -> Response {
    let page = "<!doctype html><meta charset=\"utf-8\"><title>Perms</title>\
<p>This login link is invalid, expired or already used. Run <code>/perms editor</code> again.</p>";
    let mut response = Response::html(page);
    response.status = 401;
    response
}
