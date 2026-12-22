//! The hosted LuckPerms web editor, in its one-shot form.
//!
//! `/perms editor` uploads our groups, tracks and the online users to the public
//! bytebin service of LuckPerms and gives the admin the link of the hosted editor. After the
//! admin saved in the editor, `/perms applyedits <code>` downloads the saved document and
//! applies it through the service. See `docs/research/06-luckperms-editor-protocol.md`.
//!
//! * [`payload`]: upload document and response document;
//! * [`http`]: the HTTPS client behind the [`http::Bytebin`] trait;
//! * [`apply`]: applying a saved document;
//! * [`known`]: the permission nodes of the whole server for the editor's autocomplete;
//! * this file: sessions and the steps that tie the parts together.
//!
//! Nothing here runs a socket, signs anything or hosts anything.

pub mod apply;
#[cfg(test)]
mod edge_tests;
pub mod http;
pub mod known;
#[cfg(test)]
mod limit_tests;
pub mod payload;

use std::fmt;
use std::sync::Mutex;

use serde_json::Value;

use self::apply::Report;
use self::http::{Bytebin, MAX_DOWNLOAD, check_url, valid_code, with_slash};
use self::payload::{UploadData, Uploader};
use crate::error::Violation;
use crate::service::{Actor, PermsService};

/// How long an upload may be applied afterwards.
pub const SESSION_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// How many uploads are remembered.
pub const MAX_SESSIONS: usize = 20;

/// The most bytes a downloaded document may have after decompression (zip bomb guard).
pub const MAX_DECOMPRESSED: usize = 8 * 1024 * 1024;
/// The most bytes (gzipped) an upload may have.
pub const MAX_UPLOAD: usize = 8 * 1024 * 1024;

/// What can go wrong talking to the hosted editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LpError {
    /// The network call failed.
    Http(String),
    /// The saved document is not what the editor writes.
    BadResponse(String),
    /// The code is not a bytebin key.
    BadCode(String),
    /// This process made no such upload (or it is older than 24 hours).
    UnknownSession,
    /// The upload was applied already.
    SessionDone,
    /// A document is bigger than allowed.
    TooLarge,
    /// Compressing or decompressing failed.
    Encoding(String),
    /// `security.limit_grants` refused the whole batch: the first violation.
    Limit(Violation),
    /// The batch could not be checked (the data could not be copied).
    Check(String),
}

impl fmt::Display for LpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(why) => write!(f, "request failed: {why}"),
            Self::BadResponse(why) => write!(f, "unusable document: {why}"),
            Self::BadCode(code) => write!(f, "{code:?} is not a valid code"),
            Self::UnknownSession => write!(f, "this session was not created by this server run"),
            Self::SessionDone => write!(f, "this session was applied already"),
            Self::TooLarge => write!(f, "the document is too large"),
            Self::Encoding(why) => write!(f, "compression failed: {why}"),
            Self::Limit(violation) => write!(f, "refused, nothing applied: {violation}"),
            Self::Check(why) => write!(f, "the changes could not be checked: {why}"),
        }
    }
}

impl std::error::Error for LpError {}

#[derive(Debug)]
struct Entry {
    code: String,
    created_ms: i64,
    done: bool,
    /// Who opened the editor session.
    creator: Actor,
}

/// The uploads of this process: code, creation time and whether it was applied. Held in memory
/// only, so after a restart every code needs `--force`.
#[derive(Debug, Default)]
pub struct Sessions {
    entries: Mutex<Vec<Entry>>,
}

impl Sessions {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remembers an upload; the oldest one goes when there are too many.
    #[allow(dead_code)] // the unlimited form, used by tests and other callers
    pub fn register(&self, code: &str, now_ms: i64) {
        self.register_by(code, now_ms, Actor::System);
    }

    /// [`Self::register`] with the actor that opened the session.
    pub fn register_by(&self, code: &str, now_ms: i64, creator: Actor) {
        let mut entries = self.lock();
        entries.retain(|e| e.code != code && now_ms.saturating_sub(e.created_ms) < SESSION_TTL_MS);
        while entries.len() >= MAX_SESSIONS {
            entries.remove(0);
        }
        entries.push(Entry {
            code: code.to_owned(),
            created_ms: now_ms,
            done: false,
            creator,
        });
    }

    /// Checks that a saved document belongs to a pending upload and marks the upload done, in
    /// one step, so two applications cannot both pass. `force` skips the checks.
    #[allow(dead_code)] // the unlimited form, used by tests and other callers
    pub fn claim(&self, code: &str, now_ms: i64, force: bool) -> Result<(), LpError> {
        self.claim_by(code, now_ms, force).map(|_| ())
    }

    /// [`Self::claim`], returning who opened the session (`Actor::System` for a forced code
    /// this process does not know).
    pub fn claim_by(&self, code: &str, now_ms: i64, force: bool) -> Result<Actor, LpError> {
        let mut entries = self.lock();
        entries.retain(|e| now_ms.saturating_sub(e.created_ms) < SESSION_TTL_MS);
        match entries.iter_mut().find(|e| e.code == code) {
            None if force => Ok(Actor::System),
            None => Err(LpError::UnknownSession),
            Some(e) if e.done && !force => Err(LpError::SessionDone),
            Some(e) => {
                e.done = true;
                Ok(e.creator)
            }
        }
    }

    /// Opens a claimed session again, after its changes were refused as a whole.
    pub fn release(&self, code: &str) {
        if let Some(e) = self.lock().iter_mut().find(|e| e.code == code) {
            e.done = false;
        }
    }

    /// How many uploads are remembered.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no upload is remembered.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An upload that worked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    pub code: String,
    /// The link to open in the browser.
    pub url: String,
}

/// Collects what goes into an upload: all groups and tracks, the online users only.
/// `extra_permissions` (for example the registered command nodes) join the known permissions.
pub fn collect(service: &PermsService, extra_permissions: Vec<String>) -> UploadData {
    let groups: Vec<_> = service
        .group_names()
        .iter()
        .filter_map(|n| service.group(n))
        .collect();
    let tracks = service
        .track_names()
        .iter()
        .filter_map(|n| service.track(n))
        .collect();
    let users = service
        .online_uuids()
        .into_iter()
        .filter_map(|u| service.user(u).ok().flatten())
        .collect();
    let mut known = extra_permissions;
    known.extend(
        groups
            .iter()
            .flat_map(|g| g.nodes.iter())
            .filter(|n| matches!(n.kind(), crate::model::NodeKind::Permission(_)))
            .map(|n| n.key.clone()),
    );
    UploadData {
        groups,
        tracks,
        users,
        known_permissions: known,
        server: service.settings().server,
    }
}

/// The link of the hosted editor for an upload key. Fails unless the editor URL passes
/// [`check_url`] and the key is a bytebin key, so the result is always safe to show as a
/// clickable link.
pub fn editor_link(editor_url: &str, code: &str) -> Result<String, LpError> {
    check_url(editor_url)?;
    if !valid_code(code) {
        return Err(LpError::BadCode(code.to_owned()));
    }
    Ok(format!("{}{code}", with_slash(editor_url)))
}

/// Uploads the data, remembers the session and returns the editor link.
pub fn upload(
    bytebin: &dyn Bytebin,
    sessions: &Sessions,
    editor_url: &str,
    data: &UploadData,
    uploader: &Uploader,
    now_ms: i64,
) -> Result<Uploaded, LpError> {
    upload_limited(
        bytebin, sessions, editor_url, data, uploader, now_ms, MAX_UPLOAD,
    )
}

/// [`upload`] with the size limit of the gzipped body as a parameter.
fn upload_limited(
    bytebin: &dyn Bytebin,
    sessions: &Sessions,
    editor_url: &str,
    data: &UploadData,
    uploader: &Uploader,
    now_ms: i64,
    limit: usize,
) -> Result<Uploaded, LpError> {
    // Checked first, so a bad setting does not leave an upload nobody can open.
    editor_link(editor_url, "x")?;
    let doc = payload::build_upload(data, uploader, now_ms, env!("CARGO_PKG_VERSION"));
    let bytes = serde_json::to_vec(&doc).map_err(|e| LpError::Encoding(e.to_string()))?;
    let packed = payload::gzip(&bytes)?;
    if packed.len() > limit {
        return Err(LpError::Http(format!(
            "the data is too large to upload ({} bytes, at most {limit})",
            packed.len()
        )));
    }
    let code = bytebin.upload(&packed)?;
    let url = editor_link(editor_url, &code)?;
    let creator = if uploader.uuid == 0 {
        Actor::Console
    } else {
        Actor::Player(uploader.uuid)
    };
    sessions.register_by(&code, now_ms, creator);
    Ok(Uploaded { url, code })
}

/// Downloads a saved document and reads it as JSON. A gzipped body is inflated to at most
/// [`MAX_DECOMPRESSED`] bytes; a leading byte order mark is ignored.
pub fn fetch_saved(bytebin: &dyn Bytebin, code: &str) -> Result<Value, LpError> {
    if !valid_code(code) {
        return Err(LpError::BadCode(code.to_owned()));
    }
    let mut bytes = bytebin.download(code)?;
    if bytes.len() > MAX_DOWNLOAD {
        return Err(LpError::TooLarge);
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        bytes = payload::gunzip(&bytes, MAX_DECOMPRESSED)?;
    }
    let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice(json).map_err(|e| LpError::BadResponse(e.to_string()))
}

/// Checks the session of a saved document and applies it.
#[allow(dead_code)] // the unlimited form, used by tests and other callers
pub fn apply_saved(
    sessions: &Sessions,
    service: &PermsService,
    doc: &Value,
    force: bool,
    now_ms: i64,
) -> Result<Report, LpError> {
    apply_saved_as(sessions, service, doc, force, now_ms, &Actor::System)
}

/// [`apply_saved`] for a sender. With `security.limit_grants` on, the changes are checked
/// first, on a copy of the data, for the sender and for the player that opened the session
/// (each when it is a player). One change that breaks a rule refuses the whole batch: nothing
/// is applied and the session stays open.
pub fn apply_saved_as(
    sessions: &Sessions,
    service: &PermsService,
    doc: &Value,
    force: bool,
    now_ms: i64,
    sender: &Actor,
) -> Result<Report, LpError> {
    let response = payload::parse_response(doc)?;
    let creator = sessions.claim_by(&response.session_id, now_ms, force)?;
    if service.limit_grants() {
        let mut limited: Vec<Actor> = Vec::new();
        for actor in [*sender, creator] {
            if matches!(actor, Actor::Player(_)) && !limited.contains(&actor) {
                limited.push(actor);
            }
        }
        for actor in &limited {
            if let Err(e) = apply::check_batch(service, &response, actor) {
                sessions.release(&response.session_id);
                return Err(e);
            }
        }
    }
    Ok(apply::apply(service, &response))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::model::{ContextSet, Node};
    use crate::service::{Clock, HolderRef, ServiceSettings};
    use crate::storage::memory::MemoryStorage;

    #[derive(Default)]
    struct Fake {
        uploads: Mutex<Vec<Vec<u8>>>,
        documents: HashMap<String, Vec<u8>>,
    }

    impl Bytebin for Fake {
        fn upload(&self, body: &[u8]) -> Result<String, LpError> {
            let mut uploads = self.uploads.lock().expect("lock");
            uploads.push(body.to_vec());
            Ok(format!("key{}", uploads.len()))
        }
        fn download(&self, code: &str) -> Result<Vec<u8>, LpError> {
            self.documents
                .get(code)
                .cloned()
                .ok_or_else(|| LpError::Http("404".to_owned()))
        }
    }

    fn service() -> PermsService {
        let clock: Clock = Arc::new(|| 1_000);
        PermsService::new(
            Arc::new(MemoryStorage::new()),
            ServiceSettings {
                server: "main".to_owned(),
                default_group: "default".to_owned(),
                limit_grants: false,
            },
            clock,
        )
        .expect("service")
    }

    #[test]
    fn upload_registers_the_session_and_builds_the_link() {
        let svc = service();
        svc.set_node(
            &HolderRef::Group("default".to_owned()),
            Node::permission("a.b", true),
            crate::service::TempMode::Replace,
        )
        .expect("node");
        svc.player_joined(5, "Online", ContextSet::global())
            .expect("join");
        let fake = Fake::default();
        let sessions = Sessions::default();
        let data = collect(&svc, vec!["cmd.node".to_owned()]);
        let done = upload(
            &fake,
            &sessions,
            "https://luckperms.net/editor",
            &data,
            &Uploader::console(),
            42,
        )
        .expect("upload");
        assert_eq!(done.code, "key1");
        assert_eq!(done.url, "https://luckperms.net/editor/key1");
        assert_eq!(sessions.len(), 1);
        let body = fake.uploads.lock().expect("lock")[0].clone();
        let doc: Value = serde_json::from_slice(&payload::gunzip(&body, 1 << 20).expect("gunzip"))
            .expect("json");
        assert_eq!(doc["knownPermissions"], json!(["a.b", "cmd.node"]));
        assert_eq!(doc["permissionHolders"].as_array().expect("array").len(), 2);
        assert_eq!(doc["permissionHolders"][1]["type"], "user");
        assert_eq!(doc["metadata"]["time"], 42);
    }

    #[test]
    fn known_permissions_hold_the_nodes_of_the_whole_server() {
        let svc = service();
        let mut data = collect(&svc, vec!["soulshale-perms.command".to_owned()]);
        data.known_permissions.extend(known::merge([
            known::vanilla_nodes(),
            known::soulshale_nodes(),
            vec!["minecraft.command.gamemode".to_owned()],
        ]));
        let doc = payload::build_upload(&data, &Uploader::console(), 0, "test");
        let known: Vec<&str> = doc["knownPermissions"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(known.contains(&"minecraft.command.gamemode"));
        assert!(known.contains(&"soulshale.command.tps"));
        assert!(known.contains(&"soulshale-perms.command"));
        assert_eq!(
            known
                .iter()
                .filter(|n| **n == "minecraft.command.gamemode")
                .count(),
            1
        );
        assert!(known.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn only_online_users_are_uploaded() {
        let svc = service();
        svc.player_joined(1, "A", ContextSet::global())
            .expect("join");
        svc.player_joined(2, "B", ContextSet::global())
            .expect("join");
        svc.player_left(2);
        let data = collect(&svc, Vec::new());
        assert_eq!(data.users.len(), 1);
        assert_eq!(data.users[0].uuid, 1);
    }

    #[test]
    fn fetch_reads_plain_and_gzipped_documents() {
        let mut fake = Fake::default();
        let text = br#"{"sessionId":"s"}"#;
        fake.documents.insert("plain".to_owned(), text.to_vec());
        fake.documents
            .insert("packed".to_owned(), payload::gzip(text).expect("gzip"));
        fake.documents.insert("junk".to_owned(), b"nope".to_vec());
        assert_eq!(
            fetch_saved(&fake, "plain").expect("plain")["sessionId"],
            "s"
        );
        assert_eq!(
            fetch_saved(&fake, "packed").expect("packed")["sessionId"],
            "s"
        );
        assert!(matches!(
            fetch_saved(&fake, "junk"),
            Err(LpError::BadResponse(_))
        ));
        assert!(matches!(
            fetch_saved(&fake, "../x"),
            Err(LpError::BadCode(_))
        ));
        assert!(matches!(
            fetch_saved(&fake, "absent"),
            Err(LpError::Http(_))
        ));
    }

    #[test]
    fn a_session_applies_once() {
        let svc = service();
        let sessions = Sessions::default();
        sessions.register("up1", 0);
        let doc = json!({ "sessionId": "up1", "changes": [
            { "type": "group", "id": "g1", "nodes": [{ "key": "x", "value": true }] }] });
        let report = apply_saved(&sessions, &svc, &doc, false, 10).expect("first");
        assert_eq!(report.groups_created, 1);
        assert_eq!(
            apply_saved(&sessions, &svc, &doc, false, 20),
            Err(LpError::SessionDone)
        );
        assert!(apply_saved(&sessions, &svc, &doc, true, 30).is_ok());
    }

    #[test]
    fn unknown_sessions_need_force() {
        let svc = service();
        let sessions = Sessions::default();
        let doc = json!({ "sessionId": "other" });
        assert_eq!(
            apply_saved(&sessions, &svc, &doc, false, 0),
            Err(LpError::UnknownSession)
        );
        assert!(apply_saved(&sessions, &svc, &doc, true, 0).is_ok());
    }

    #[test]
    fn a_missing_session_id_fails_even_with_force() {
        let svc = service();
        let sessions = Sessions::default();
        assert!(matches!(
            apply_saved(&sessions, &svc, &json!({ "changes": [] }), true, 0),
            Err(LpError::BadResponse(_))
        ));
    }

    #[test]
    fn sessions_expire_after_a_day() {
        let sessions = Sessions::default();
        sessions.register("a", 0);
        assert!(sessions.claim("b", 0, false).is_err());
        sessions.register("c", 0);
        assert!(sessions.claim("c", SESSION_TTL_MS - 1, false).is_ok());
        assert_eq!(
            sessions.claim("a", SESSION_TTL_MS, false),
            Err(LpError::UnknownSession)
        );
        assert!(sessions.is_empty());
    }

    #[test]
    fn at_most_twenty_sessions_are_kept() {
        let sessions = Sessions::default();
        for i in 0..25 {
            sessions.register(&format!("k{i}"), i);
        }
        assert_eq!(sessions.len(), MAX_SESSIONS);
        assert_eq!(
            sessions.claim("k0", 30, false),
            Err(LpError::UnknownSession)
        );
        assert!(sessions.claim("k24", 30, false).is_ok());
    }
}
