//! Adversarial tests of the editor bridge: odd data in, odd documents back, hostile servers.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::apply::{self, Report};
use super::http::{Bytebin, MAX_DOWNLOAD, UreqBytebin, check_url, code_from_location, host_of};
use super::payload::{self, UploadData, Uploader, parse_response};
use super::*;
use crate::error::{PermsError, PermsResult};
use crate::model::{ContextSet, Group, Node, Track, User};
use crate::service::{Clock, HolderRef, PermsService, ServiceSettings, TempMode};
use crate::storage::memory::MemoryStorage;
use crate::storage::{Bundle, Storage, UserSummary};

const NOW: i64 = 1_000_000;

// --- helpers -----------------------------------------------------------------------------

fn service_with(storage: Arc<dyn Storage>) -> PermsService {
    let now = Arc::new(AtomicI64::new(NOW));
    let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    PermsService::new(
        storage,
        ServiceSettings {
            server: "main".to_owned(),
            default_group: "default".to_owned(),
            limit_grants: false,
        },
        clock,
    )
    .expect("service")
}

fn service() -> PermsService {
    service_with(Arc::new(MemoryStorage::new()))
}

fn run(svc: &PermsService, doc: Value) -> Report {
    apply::apply(svc, &parse_response(&doc).expect("parse"))
}

fn keys(svc: &PermsService, group: &str) -> Vec<String> {
    svc.own_nodes(&HolderRef::Group(group.to_owned()))
        .expect("group")
        .into_iter()
        .map(|n| n.key)
        .collect()
}

fn group_change(id: &str, nodes: Value) -> Value {
    json!({ "type": "group", "id": id, "nodes": nodes })
}

fn upload_doc(data: &UploadData) -> Value {
    payload::build_upload(data, &Uploader::console(), 1, "t")
}

const MANY: i64 = i64::MAX / 2;

/// Wraps the memory store and fails the group save after `budget` successful ones: only that
/// one, or every later one as well when `stay_broken` is set.
struct Flaky {
    inner: MemoryStorage,
    budget: AtomicI64,
    stay_broken: AtomicBool,
}

impl Flaky {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryStorage::new(),
            budget: AtomicI64::new(MANY),
            stay_broken: AtomicBool::new(false),
        })
    }

    fn tick(&self) -> PermsResult<()> {
        let left = self.budget.fetch_sub(1, Ordering::SeqCst);
        if left == 0 || (left < 0 && self.stay_broken.load(Ordering::SeqCst)) {
            Err(PermsError::Storage("disk full".to_owned()))
        } else {
            Ok(())
        }
    }
}

impl Storage for Flaky {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        self.inner.load_groups()
    }
    fn save_group(&self, group: &Group) -> PermsResult<()> {
        self.tick()?;
        self.inner.save_group(group)
    }
    fn delete_group(&self, name: &str) -> PermsResult<()> {
        self.inner.delete_group(name)
    }
    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        self.inner.load_tracks()
    }
    fn save_track(&self, track: &Track) -> PermsResult<()> {
        self.inner.save_track(track)
    }
    fn delete_track(&self, name: &str) -> PermsResult<()> {
        self.inner.delete_track(name)
    }
    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        self.inner.load_user(uuid)
    }
    fn save_user(&self, user: &User) -> PermsResult<()> {
        self.inner.save_user(user)
    }
    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.inner.delete_user(uuid)
    }
    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        self.inner.list_users()
    }
    fn export(&self) -> PermsResult<Bundle> {
        self.inner.export()
    }
    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.inner.import(bundle)
    }
}

#[derive(Default)]
struct Fake {
    uploads: Mutex<Vec<Vec<u8>>>,
    reply: Option<Result<String, LpError>>,
    documents: HashMap<String, Vec<u8>>,
}

impl Bytebin for Fake {
    fn upload(&self, body: &[u8]) -> Result<String, LpError> {
        self.uploads.lock().expect("lock").push(body.to_vec());
        self.reply.clone().unwrap_or_else(|| Ok("key1".to_owned()))
    }
    fn download(&self, code: &str) -> Result<Vec<u8>, LpError> {
        self.documents
            .get(code)
            .cloned()
            .ok_or_else(|| LpError::Http("404".to_owned()))
    }
}

// --- upload payload -----------------------------------------------------------------------

#[test]
fn a_group_with_five_thousand_nodes_uploads_and_fits() {
    let mut g = Group::new("big");
    for i in 0..5000 {
        g.nodes.push(Node::permission(
            &format!("plugin.feature{i}.use"),
            i % 2 == 0,
        ));
    }
    let doc = upload_doc(&UploadData {
        groups: vec![g],
        server: "main".to_owned(),
        ..UploadData::default()
    });
    let bytes = serde_json::to_vec(&doc).expect("json");
    let packed = payload::gzip(&bytes).expect("gzip");
    assert!(packed.len() < MAX_UPLOAD);
    let back: Value =
        serde_json::from_slice(&payload::gunzip(&packed, MAX_DECOMPRESSED).expect("gunzip"))
            .expect("json");
    assert_eq!(back, doc);
    let count = back["permissionHolders"][0]["nodes"]
        .as_array()
        .expect("a")
        .len();
    assert_eq!(count, 5000);
}

#[test]
fn nasty_strings_survive_the_json_round_trip() {
    let nasty = [
        "q\"uote",
        "back\\slash",
        "ctrl\u{0}\u{1}\u{1f}\u{7f}",
        "uni\u{e9}\u{1f600}\u{10ffff}",
        "rtl\u{202e}evil\u{200f}",
        "json {\"a\":[1,2]} ]}",
        "line\nbreak\r\ttab",
        "lone \u{2028}\u{2029}",
    ];
    let mut g = Group::new(nasty[0]);
    for n in nasty {
        g.nodes.push(Node::permission(n, true));
        g.nodes.push(Node::prefix(5, n));
    }
    g.nodes
        .push(Node::permission(&"x".repeat(2 * 1024 * 1024), true));
    let mut user = User::new(7, "na:me", "default");
    user.nodes.push(Node::meta("k:ey", "v:al"));
    let doc = upload_doc(&UploadData {
        groups: vec![g],
        users: vec![user],
        known_permissions: nasty.iter().map(|s| (*s).to_owned()).collect(),
        server: "ma\"in".to_owned(),
        ..UploadData::default()
    });
    let bytes = serde_json::to_vec(&doc).expect("json");
    let back: Value = serde_json::from_slice(&bytes).expect("valid json");
    assert_eq!(back, doc);
    assert_eq!(back["permissionHolders"][0]["id"], nasty[0]);
    assert_eq!(back["permissionHolders"][1]["displayName"], "na:me");
    assert!(payload::gzip(&bytes).expect("gzip").len() < MAX_UPLOAD);
}

#[test]
fn expiry_at_the_i64_bounds_does_not_panic() {
    let mut g = Group::new("t");
    g.nodes
        .push(Node::permission("a", true).expiring_at(i64::MAX));
    g.nodes
        .push(Node::permission("b", true).expiring_at(i64::MIN));
    g.nodes.push(Node::permission("c", true).expiring_at(-1));
    let doc = upload_doc(&UploadData {
        groups: vec![g],
        ..UploadData::default()
    });
    let nodes = &doc["permissionHolders"][0]["nodes"];
    assert_eq!(nodes[0]["expiry"], i64::MAX / 1000);
    assert_eq!(nodes[1]["expiry"], i64::MIN.div_euclid(1000));
    assert_eq!(nodes[2]["expiry"], -1);
}

#[test]
fn empty_contexts_and_odd_data_build_a_document() {
    let mut g = Group::new("default");
    g.nodes
        .push(Node::permission("a", true).in_context(ContextSet {
            server: Some(String::new()),
            world: Some(String::new()),
            gamemode: None,
        }));
    let user = User::new(u128::MAX, "", "default");
    let doc = upload_doc(&UploadData {
        groups: vec![g],
        tracks: vec![Track {
            name: "t".to_owned(),
            groups: vec!["ghost".to_owned()],
        }],
        users: vec![user],
        ..UploadData::default()
    });
    assert_eq!(doc["tracks"][0]["groups"], json!(["ghost"]));
    assert_eq!(
        doc["permissionHolders"][1]["id"],
        "ffffffff-ffff-ffff-ffff-ffffffffffff"
    );
    let empty = upload_doc(&UploadData::default());
    assert_eq!(empty["permissionHolders"], json!([]));
    assert_eq!(empty["tracks"], json!([]));
}

#[test]
fn the_default_group_alone_and_two_hundred_users_upload() {
    let svc = service();
    for i in 0..200u128 {
        svc.player_joined(i + 1, &format!("P{i}"), ContextSet::global())
            .expect("join");
    }
    let data = collect(&svc, Vec::new());
    assert_eq!(data.users.len(), 200);
    assert_eq!(data.groups.len(), 1);
    let fake = Fake::default();
    let done = upload(
        &fake,
        &Sessions::default(),
        "https://luckperms.net/editor/",
        &data,
        &Uploader::console(),
        5,
    )
    .expect("upload");
    assert_eq!(done.url, "https://luckperms.net/editor/key1");
}

#[test]
fn an_oversized_upload_is_refused_before_sending() {
    let mut g = Group::new("big");
    for i in 0..2000 {
        g.nodes
            .push(Node::permission(&format!("p.{i}.{:x}", i * 7919), true));
    }
    let data = UploadData {
        groups: vec![g],
        ..UploadData::default()
    };
    let fake = Fake::default();
    let result = upload_limited(
        &fake,
        &Sessions::default(),
        "https://luckperms.net/editor/",
        &data,
        &Uploader::console(),
        0,
        1000,
    );
    assert!(
        matches!(result, Err(LpError::Http(ref m)) if m.contains("too large")),
        "{result:?}"
    );
    assert!(fake.uploads.lock().expect("lock").is_empty());
}

// --- keys and URLs ------------------------------------------------------------------------

#[test]
fn a_bad_key_from_the_host_is_never_linked() {
    let long = "k".repeat(65);
    for bad in [
        "a b",
        "a'b",
        "a<b>",
        "a/b",
        "x?y=1",
        "",
        "a\u{0}b",
        "\u{e9}",
        long.as_str(),
    ] {
        let fake = Fake {
            reply: Some(Ok(bad.to_owned())),
            ..Fake::default()
        };
        let sessions = Sessions::default();
        let r = upload(
            &fake,
            &sessions,
            "https://luckperms.net/editor/",
            &UploadData::default(),
            &Uploader::console(),
            0,
        );
        assert!(matches!(r, Err(LpError::BadCode(_))), "{bad:?}: {r:?}");
        assert!(sessions.is_empty());
    }
}

#[test]
fn location_headers_are_reduced_to_a_key() {
    assert_eq!(code_from_location("/abc").as_deref(), Some("abc"));
    assert_eq!(
        code_from_location("https://h/p/abc").as_deref(),
        Some("abc")
    );
    assert_eq!(code_from_location("abc?x=1"), None);
    assert_eq!(code_from_location("abc'><click"), None);
    assert_eq!(code_from_location("abc\r\nSet-Cookie: x"), None);
    assert_eq!(code_from_location("///"), None);
    assert_eq!(code_from_location("   "), None);
}

#[test]
fn urls_are_checked_before_use() {
    for ok in [
        "https://luckperms.net/editor/",
        "https://luckperms.net/editor",
        "https://usercontent.luckperms.net",
        "https://host:8443/a/b",
        "https://10.0.0.1/x",
    ] {
        assert!(check_url(ok).is_ok(), "{ok}");
    }
    for bad in [
        "http://luckperms.net/",
        "HTTPS://luckperms.net/",
        "ftp://x",
        "https://",
        "https:///x",
        "https://user:pw@luckperms.net/",
        "https://luckperms.net/?q=1",
        "https://luckperms.net/#x",
        "https://luckperms.net/a b",
        "https://luckperms.net/'><click:run_command:'/op x'>",
        "https://luckperms.net/\\x",
        "https://luckperms.net/\u{e9}",
        "https://luckperms.net/\n",
        "https://[::1]/",
        "",
        "luckperms.net",
    ] {
        assert!(check_url(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_bad_editor_url_stops_before_uploading() {
    let fake = Fake::default();
    let r = upload(
        &fake,
        &Sessions::default(),
        "https://evil.example/'><click>",
        &UploadData::default(),
        &Uploader::console(),
        0,
    );
    assert!(r.is_err());
    assert!(fake.uploads.lock().expect("lock").is_empty());
    let link = editor_link("https://luckperms.net/editor", "a-b_1").expect("ok");
    assert!(link.ends_with("/editor/a-b_1"));
    assert!(editor_link("https://luckperms.net/editor/", "a b").is_err());
}

#[test]
fn host_names_in_messages_hide_credentials_and_paths() {
    assert_eq!(
        host_of("https://user:secret@example.com/a?b=c"),
        "example.com"
    );
    assert_eq!(host_of("https://example.com:8443/x"), "example.com:8443");
    assert_eq!(host_of("example.com/x"), "example.com");
    assert_eq!(host_of(""), "");
}

#[test]
fn clients_for_bad_urls_are_not_built() {
    for bad in [
        "http://127.0.0.1/",
        "https://user:pw@example.com/",
        "https://example.com/?x=1",
        "https://",
        "",
    ] {
        assert!(UreqBytebin::new(bad).is_err(), "{bad}");
    }
    assert!(UreqBytebin::new("https://example.com").is_ok());
}

// --- saved documents ----------------------------------------------------------------------

fn fetch_bytes(bytes: Vec<u8>) -> Result<Value, LpError> {
    let mut fake = Fake::default();
    fake.documents.insert("doc".to_owned(), bytes);
    fetch_saved(&fake, "doc")
}

#[test]
fn bom_invalid_utf8_and_empty_bodies() {
    let mut with_bom = b"\xEF\xBB\xBF".to_vec();
    with_bom.extend_from_slice(br#"{"sessionId":"s"}"#);
    assert_eq!(fetch_bytes(with_bom).expect("bom")["sessionId"], "s");
    assert!(matches!(
        fetch_bytes(b"{\"a\":\"\xff\xfe\"}".to_vec()),
        Err(LpError::BadResponse(_))
    ));
    assert!(matches!(
        fetch_bytes(Vec::new()),
        Err(LpError::BadResponse(_))
    ));
    assert!(matches!(
        fetch_bytes(b"\x1f\x8bnot gzip".to_vec()),
        Err(LpError::Encoding(_))
    ));
    assert!(matches!(
        fetch_bytes(vec![0x1f, 0x8b]),
        Err(LpError::Encoding(_))
    ));
}

#[test]
fn a_deeply_nested_document_is_an_error_not_a_crash() {
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(matches!(
        fetch_bytes(deep.into_bytes()),
        Err(LpError::BadResponse(_))
    ));
    let deep_obj = format!("{}1{}", "{\"a\":".repeat(50_000), "}".repeat(50_000));
    assert!(matches!(
        fetch_bytes(deep_obj.into_bytes()),
        Err(LpError::BadResponse(_))
    ));
    let packed = payload::gzip("[".repeat(500_000).as_bytes()).expect("gzip");
    assert!(matches!(fetch_bytes(packed), Err(LpError::BadResponse(_))));
}

#[test]
fn a_zip_bomb_is_stopped_at_the_cap() {
    // 64 MiB of spaces compress to about 64 KiB: under the download limit, over the cap.
    let bomb = payload::gzip(&vec![b' '; 64 * 1024 * 1024]).expect("gzip");
    assert!(bomb.len() < MAX_DOWNLOAD);
    let started = Instant::now();
    assert!(matches!(fetch_bytes(bomb), Err(LpError::TooLarge)));
    assert!(started.elapsed() < Duration::from_secs(10));
    let mut text = br#"{"sessionId":"ok"}"#.to_vec();
    text.extend(vec![b' '; 4 * 1024 * 1024]);
    let ok = fetch_bytes(payload::gzip(&text).expect("gzip")).expect("ok");
    assert_eq!(ok["sessionId"], "ok");
    assert!(matches!(
        fetch_bytes(vec![b' '; MAX_DOWNLOAD + 1]),
        Err(LpError::TooLarge)
    ));
}

// --- parsing the response -----------------------------------------------------------------

#[test]
fn session_ids_of_the_wrong_kind_are_refused() {
    for doc in [
        json!({ "sessionId": 5 }),
        json!({ "sessionId": null }),
        json!({ "sessionId": ["a"] }),
        json!({ "sessionId": { "a": 1 } }),
        json!("text"),
        json!(null),
    ] {
        assert!(
            matches!(parse_response(&doc), Err(LpError::BadResponse(_))),
            "{doc}"
        );
    }
}

#[test]
fn malformed_collections_warn_and_never_apply() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": { "type": "group" },
                "userDeletions": "x", "groupDeletions": [1, null, "ghost"],
                "trackDeletions": { "t": 1 } }),
    );
    assert_eq!(r.deleted, 0);
    assert!(r.warnings.iter().any(|w| w.contains("changes: not a list")));
    assert!(r.warnings.iter().any(|w| w.contains("userDeletions")));
    assert!(r.warnings.iter().any(|w| w.contains("trackDeletions")));
    assert!(svc.group("default").is_some());
}

#[test]
fn bad_nodes_are_skipped_one_by_one() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "value": true },
            { "key": 5, "value": true },
            { "key": "s", "value": "true" },
            { "key": "n", "value": 1 },
            { "key": "e", "value": true, "expiry": 1.5 },
            { "key": "e2", "value": true, "expiry": 1e300 },
            { "key": "e3", "value": true, "expiry": i64::MAX },
            { "key": "e4", "value": true, "expiry": "5" },
            { "key": "ok", "value": true },
            "garbage",
            null
        ]))]}),
    );
    assert_eq!(keys(&svc, "default"), ["ok"]);
    assert_eq!(r.nodes_set, 1);
    assert!(r.warnings.len() >= 8, "{:?}", r.warnings);
}

#[test]
fn expiry_negative_zero_and_past_nodes_are_not_added() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "neg", "value": true, "expiry": -5 },
            { "key": "zero", "value": true, "expiry": 0 },
            { "key": "past", "value": true, "expiry": NOW / 1000 - 1 },
            { "key": "now", "value": true, "expiry": NOW / 1000 },
            { "key": "future", "value": true, "expiry": NOW / 1000 + 5 },
            { "key": "far", "value": true, "expiry": 9_000_000_000_000i64 }
        ]))]}),
    );
    let mut got = keys(&svc, "default");
    got.sort();
    assert_eq!(got, ["far", "future"]);
    assert_eq!(r.warnings.len(), 4, "{:?}", r.warnings);
}

#[test]
fn an_existing_node_saved_as_expired_is_removed() {
    let svc = service();
    let default = HolderRef::Group("default".to_owned());
    svc.set_node(
        &default,
        Node::permission("t", true).expiring_at(NOW + 9_000_000),
        TempMode::Replace,
    )
    .expect("set");
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "t", "value": true, "expiry": NOW / 1000 - 10 }]))]}),
    );
    assert!(keys(&svc, "default").is_empty());
    assert_eq!(r.nodes_removed, 1);
    assert_eq!(r.warnings.len(), 1);
}

#[test]
fn contexts_are_never_applied_unscoped() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "empty.key", "value": true, "context": { "": "x" } },
            { "key": "empty.value", "value": true, "context": { "server": "" } },
            { "key": "multi", "value": true, "context": { "server": ["a", "b"] } },
            { "key": "none", "value": true, "context": { "server": [] } },
            { "key": "number", "value": true, "context": { "server": 5 } },
            { "key": "nested", "value": true, "context": { "server": [["b"]] } },
            { "key": "notobj", "value": true, "context": "server" },
            { "key": "twice", "value": true, "context": { "world": "a", "WORLD": "b" } },
            { "key": "unknown", "value": true, "context": { "server": "main", "dimension": "x" } },
            { "key": "single", "value": true, "context": { "server": ["main"] } },
            { "key": "nullctx", "value": true, "context": null }
        ]))]}),
    );
    let nodes = svc
        .own_nodes(&HolderRef::Group("default".to_owned()))
        .expect("nodes");
    let names: Vec<&str> = nodes.iter().map(|n| n.key.as_str()).collect();
    // `context: null` is not an object either, so that node is refused as well.
    assert_eq!(names, ["single"], "{:?}", r.warnings);
    assert_eq!(nodes[0].context.server.as_deref(), Some("main"));
    assert_eq!(r.warnings.len(), 10, "{:?}", r.warnings);
}

// --- applying -----------------------------------------------------------------------------

#[test]
fn group_ids_that_are_not_names_are_not_created() {
    let svc = service();
    let before = svc.group_names();
    let long = "a".repeat(65);
    let bad = [
        "VIP",
        "my group",
        "a.b",
        "",
        "a/b",
        "\u{fc}",
        long.as_str(),
        "a\u{0}",
    ];
    let changes: Vec<Value> = bad
        .iter()
        .map(|id| group_change(id, json!([{ "key": "x", "value": true }])))
        .collect();
    let r = run(&svc, json!({ "sessionId": "s", "changes": changes }));
    assert_eq!(svc.group_names(), before);
    assert_eq!(r.groups_created, 0);
    assert_eq!(r.warnings.len(), bad.len(), "{:?}", r.warnings);
    assert!(keys(&svc, "default").is_empty());
}

#[test]
fn user_ids_must_be_real_uuids() {
    let svc = service();
    svc.player_joined(0xabc, "Steve", ContextSet::global())
        .expect("join");
    let bad = [
        "",
        "abc",
        "+0000000-0000-0000-0000-000000000abc",
        "0000000000000000000000000000000+",
        "00000000-0000-0000-0000-000000000abg",
        "00000000-0000-0000-0000-000000000abcd",
        "\u{ff10}0000000-0000-0000-0000-000000000abc",
    ];
    let changes: Vec<Value> = bad
        .iter()
        .map(|id| json!({ "type": "user", "id": id, "nodes": [{ "key": "x", "value": true }] }))
        .collect();
    let r = run(&svc, json!({ "sessionId": "s", "changes": changes }));
    assert!(r.is_empty());
    assert_eq!(r.warnings.len(), bad.len(), "{:?}", r.warnings);
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [{ "type": "user",
            "id": "00000000000000000000000000000ABC", "nodes": [{ "key": "x", "value": true }] }]}),
    );
    assert_eq!(r.nodes_set, 1);
}

#[test]
fn parents_that_do_not_exist_or_are_deleted_are_reported() {
    let svc = service();
    svc.create_group("doomed").expect("doomed");
    let r = run(
        &svc,
        json!({ "sessionId": "s",
            "changes": [
                group_change("vip", json!([
                    { "key": "group.ghost", "value": true },
                    { "key": "group.doomed", "value": true },
                    { "key": "group.default", "value": true },
                    { "key": "group.new", "value": true }])),
                group_change("new", json!([]))],
            "groupDeletions": ["doomed"] }),
    );
    assert_eq!(keys(&svc, "vip"), ["group.default", "group.new"]);
    assert!(svc.group("doomed").is_none());
    assert_eq!(r.groups_created, 2);
    assert_eq!(r.deleted, 1);
    assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
}

#[test]
fn a_group_saved_and_deleted_at_once_is_deleted() {
    let svc = service();
    svc.create_group("both").expect("both");
    let r = run(
        &svc,
        json!({ "sessionId": "s",
            "changes": [group_change("both", json!([{ "key": "x", "value": true }])),
                        group_change("fresh", json!([{ "key": "x", "value": true }]))],
            "groupDeletions": ["both", "fresh"] }),
    );
    assert!(svc.group("both").is_none());
    assert!(svc.group("fresh").is_none());
    assert_eq!(r.groups_created, 0);
    assert_eq!(r.nodes_set, 0);
    assert_eq!(r.deleted, 1);
    // Two "saved and deleted" notes and one "fresh does not exist" for the deletion.
    assert_eq!(r.warnings.len(), 3, "{:?}", r.warnings);
}

#[test]
fn the_default_group_survives_in_any_spelling() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s",
            "changes": [group_change("default", json!([{ "key": "kept", "value": true }]))],
            "groupDeletions": ["default", "DEFAULT", "Default"] }),
    );
    assert!(svc.group("default").is_some());
    assert_eq!(keys(&svc, "default"), ["kept"]);
    assert_eq!(r.deleted, 0);
    assert_eq!(r.warnings.len(), 3);
}

#[test]
fn a_user_saved_and_deleted_at_once_is_deleted() {
    let svc = service();
    svc.player_joined(9, "Nine", ContextSet::global())
        .expect("join");
    let id = "00000000-0000-0000-0000-000000000009";
    let r = run(
        &svc,
        json!({ "sessionId": "s",
            "changes": [{ "type": "user", "id": id, "nodes": [{ "key": "x", "value": true }] }],
            "userDeletions": [id] }),
    );
    assert_eq!(r.deleted, 1);
    assert_eq!(r.nodes_set, 0);
    let nodes = svc.own_nodes(&HolderRef::User(9)).expect("user");
    assert!(nodes.iter().all(|n| n.key != "x"));
}

#[test]
fn a_cycle_is_reported_and_the_rest_applies() {
    let svc = service();
    for name in ["a", "b", "c"] {
        svc.create_group(name).expect("group");
    }
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [
            group_change("a", json!([{ "key": "group.b", "value": true }, { "key": "x", "value": true }])),
            group_change("b", json!([{ "key": "group.c", "value": true }])),
            group_change("c", json!([{ "key": "group.a", "value": true }, { "key": "y", "value": true }]))
        ]}),
    );
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert!(keys(&svc, "a").contains(&"x".to_owned()));
    assert!(keys(&svc, "c").contains(&"y".to_owned()));
    assert!(!keys(&svc, "c").contains(&"group.a".to_owned()));
}

#[test]
fn swapping_parents_in_one_response_works() {
    let svc = service();
    svc.create_group("a").expect("a");
    svc.create_group("b").expect("b");
    svc.set_node(
        &HolderRef::Group("a".to_owned()),
        Node::parent("b"),
        TempMode::Replace,
    )
    .expect("a->b");
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [
            group_change("a", json!([])),
            group_change("b", json!([{ "key": "group.a", "value": true }]))
        ]}),
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(keys(&svc, "b"), ["group.a"]);
    assert!(keys(&svc, "a").is_empty());
}

#[test]
fn the_last_entry_of_a_holder_wins() {
    let svc = service();
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [
            group_change("default", json!([{ "key": "first", "value": true }])),
            group_change("default", json!([{ "key": "last", "value": true }]))
        ]}),
    );
    assert_eq!(keys(&svc, "default"), ["last"]);
    assert_eq!(r.warnings.len(), 1);
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "last", "value": true }, { "key": "dup", "value": true },
            { "key": "DUP", "value": false }]))]}),
    );
    let nodes = svc
        .own_nodes(&HolderRef::Group("default".to_owned()))
        .expect("n");
    assert_eq!(nodes.len(), 2, "{:?}", r.warnings);
    assert!(nodes.iter().any(|n| n.key == "dup" && !n.value));
}

#[test]
fn ten_thousand_changes_apply_in_reasonable_time() {
    let svc = service();
    let changes: Vec<Value> = (0..10_000)
        .map(|i| {
            group_change(
                &format!("g{i}"),
                json!([{ "key": format!("p.{i}"), "value": true }]),
            )
        })
        .collect();
    let started = Instant::now();
    let r = run(&svc, json!({ "sessionId": "s", "changes": changes }));
    assert_eq!(r.groups_created, 10_000);
    assert_eq!(r.nodes_set, 10_000);
    assert!(r.warnings.is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn one_group_with_five_thousand_nodes_applies() {
    let svc = service();
    let nodes: Vec<Value> = (0..5000)
        .map(|i| json!({ "key": format!("p.{i}"), "value": true }))
        .collect();
    let doc = json!({ "sessionId": "s", "changes": [group_change("default", json!(nodes))] });
    let started = Instant::now();
    let r = run(&svc, doc.clone());
    assert_eq!(r.nodes_set, 5000);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    let again = run(&svc, doc);
    assert!(again.is_empty(), "{again:?}");
}

#[test]
fn a_storage_error_rolls_the_holder_back() {
    let flaky = Flaky::new();
    let svc = service_with(flaky.clone());
    let default = HolderRef::Group("default".to_owned());
    svc.set_node(&default, Node::permission("old.a", true), TempMode::Replace)
        .expect("a");
    svc.set_node(&default, Node::permission("old.b", true), TempMode::Replace)
        .expect("b");
    // The removal of old.a and the first set work, the second set fails, the roll back works.
    flaky.budget.store(2, Ordering::SeqCst);
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "old.b", "value": true },
            { "key": "new.1", "value": true }, { "key": "new.2", "value": true }]))]}),
    );
    flaky.budget.store(MANY, Ordering::SeqCst);
    let mut got = keys(&svc, "default");
    got.sort();
    assert_eq!(got, ["old.a", "old.b"], "{:?}", r.warnings);
    assert_eq!((r.nodes_set, r.nodes_removed, r.holders_changed), (0, 0, 0));
    assert!(
        r.warnings.iter().any(|w| w.contains("rolled back")),
        "{:?}",
        r.warnings
    );
}

#[test]
fn a_failed_roll_back_is_reported_as_partly_applied() {
    let flaky = Flaky::new();
    let svc = service_with(flaky.clone());
    let default = HolderRef::Group("default".to_owned());
    svc.set_node(&default, Node::permission("old", true), TempMode::Replace)
        .expect("a");
    flaky.budget.store(1, Ordering::SeqCst);
    flaky.stay_broken.store(true, Ordering::SeqCst);
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [group_change("default", json!([
            { "key": "n1", "value": true }, { "key": "n2", "value": true }]))]}),
    );
    assert!(
        r.warnings.iter().any(|w| w.contains("partly applied")),
        "{:?}",
        r.warnings
    );
}

#[test]
fn a_failure_in_one_holder_leaves_the_others_alone() {
    let flaky = Flaky::new();
    let svc = service_with(flaky.clone());
    svc.create_group("a").expect("a");
    svc.create_group("b").expect("b");
    // Holder a gets its only save; everything after it fails, including b.
    flaky.budget.store(1, Ordering::SeqCst);
    flaky.stay_broken.store(true, Ordering::SeqCst);
    let r = run(
        &svc,
        json!({ "sessionId": "s", "changes": [
            group_change("a", json!([{ "key": "a1", "value": true }])),
            group_change("b", json!([{ "key": "b1", "value": true }]))]}),
    );
    flaky.budget.store(MANY, Ordering::SeqCst);
    assert_eq!(keys(&svc, "a"), ["a1"]);
    assert!(keys(&svc, "b").is_empty());
    assert_eq!(r.nodes_set, 1);
    assert!(!r.warnings.is_empty());
}

// --- sessions -----------------------------------------------------------------------------

#[test]
fn session_expiry_is_exact_at_the_boundary() {
    let s = Sessions::default();
    s.register("a", 1000);
    assert!(s.claim("a", 1000 + SESSION_TTL_MS - 1, false).is_ok());
    let s = Sessions::default();
    s.register("a", 1000);
    assert_eq!(
        s.claim("a", 1000 + SESSION_TTL_MS, false),
        Err(LpError::UnknownSession)
    );
}

#[test]
fn the_oldest_session_is_evicted_first_and_clocks_may_jump() {
    let s = Sessions::default();
    for i in 0..MAX_SESSIONS {
        s.register(&format!("k{i}"), i as i64);
    }
    s.register("new", 100);
    assert_eq!(s.claim("k0", 100, false), Err(LpError::UnknownSession));
    assert!(s.claim("k1", 100, false).is_ok());
    assert!(s.claim("new", 100, false).is_ok());
    s.register("back", i64::MIN);
    assert!(s.claim("back", i64::MAX, false).is_err());
    s.register("later", i64::MAX);
    assert!(s.claim("later", i64::MIN, false).is_ok());
}

#[test]
fn force_works_on_done_and_unknown_sessions_and_registering_again_resets() {
    let s = Sessions::default();
    s.register("a", 0);
    assert!(s.claim("a", 1, false).is_ok());
    assert_eq!(s.claim("a", 2, false), Err(LpError::SessionDone));
    assert!(s.claim("a", 3, true).is_ok());
    assert!(s.claim("zzz", 3, true).is_ok());
    s.register("a", 4);
    assert!(s.claim("a", 5, false).is_ok());
    assert_eq!(s.len(), 1);
}

#[test]
fn concurrent_claims_let_only_one_through() {
    for _ in 0..20 {
        let s = Arc::new(Sessions::default());
        s.register("race", 0);
        let wins = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (s, wins) = (s.clone(), wins.clone());
                std::thread::spawn(move || {
                    if s.claim("race", 1, false).is_ok() {
                        wins.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().expect("join");
        }
        assert_eq!(wins.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn a_restart_forgets_sessions_but_force_still_applies() {
    let svc = service();
    let fresh = Sessions::default();
    let doc = json!({ "sessionId": "old", "changes": [
        group_change("default", json!([{ "key": "x", "value": true }]))] });
    assert_eq!(
        apply_saved(&fresh, &svc, &doc, false, 0),
        Err(LpError::UnknownSession)
    );
    assert!(keys(&svc, "default").is_empty());
    let forced = apply_saved(&fresh, &svc, &doc, true, 0).expect("forced");
    assert_eq!(forced.nodes_set, 1);
}

#[test]
fn a_session_id_that_is_not_a_code_is_just_unknown() {
    let svc = service();
    let s = Sessions::default();
    s.register("real", 0);
    let doc = json!({ "sessionId": "../real", "changes": [] });
    assert_eq!(
        apply_saved(&s, &svc, &doc, false, 0),
        Err(LpError::UnknownSession)
    );
    assert!(s.claim("real", 0, false).is_ok());
}

// --- known.rs -----------------------------------------------------------------------------

#[test]
fn known_nodes_are_filtered_lowered_and_bounded() {
    use super::known::merge;
    let merged = merge([vec![
        "  Mixed.Case ".to_owned(),
        "mixed.case".to_owned(),
        "tab\there".to_owned(),
        "nul\u{0}x".to_owned(),
        "ns:thing".to_owned(),
        "   ".to_owned(),
        "x".repeat(257),
        "x".repeat(256),
    ]]);
    assert_eq!(merged, ["mixed.case".to_owned(), "x".repeat(256)]);
}

#[test]
fn a_hundred_thousand_known_nodes_merge_quickly() {
    let big: Vec<String> = (0..100_000).map(|i| format!("p.n{}", i % 60_000)).collect();
    let started = Instant::now();
    let merged = super::known::merge([big, super::known::vanilla_nodes()]);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(merged.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        merged.iter().filter(|n| n.starts_with("p.n")).count(),
        60_000
    );
}

// --- a real local server ------------------------------------------------------------------

/// Reads one request (headers and a `Content-Length` body) from a stream.
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = stream.read(&mut buf) else {
            return data;
        };
        if n == 0 {
            return data;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let wanted = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + wanted {
                return data;
            }
        }
    }
}

/// Serves each of `connections` connections with `handler(request, stream)`; returns the base
/// URL. Only ever listens on the loopback interface.
fn serve(connections: usize, handler: impl Fn(Vec<u8>, &mut TcpStream) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for _ in 0..connections {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let request = read_request(&mut stream);
            handler(request, &mut stream);
        }
    });
    url
}

fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn client(url: &str) -> UreqBytebin {
    UreqBytebin::for_tests(url, Duration::from_secs(3))
}

#[test]
fn upload_returns_the_key_of_the_location_header() {
    let url = serve(1, |req, s| {
        let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
        assert!(text.starts_with("post /post "), "{text}");
        assert!(text.contains("content-encoding: gzip"));
        assert!(text.contains("user-agent: luckperms/editor"));
        s.write_all(&reply("201 Created", "Location: abc123\r\n", b"{}"))
            .ok();
    });
    assert_eq!(client(&url).upload(b"x").expect("key"), "abc123");
}

#[test]
fn locations_with_a_full_url_or_leading_slash_are_reduced_to_the_key() {
    for loc in ["/abc123", "http://elsewhere.example/p/abc123", "abc123/"] {
        let header = format!("Location: {loc}\r\n");
        let url = serve(1, move |_, s| {
            s.write_all(&reply("201 Created", &header, b"")).ok();
        });
        assert_eq!(client(&url).upload(b"x").expect("key"), "abc123", "{loc}");
    }
}

#[test]
fn error_statuses_are_reported_with_a_hint() {
    for (status, needle) in [
        ("413 Payload Too Large", "413"),
        ("429 Too Many Requests", "429"),
        ("500 Internal Server Error", "500"),
        ("502 Bad Gateway", "502"),
        ("503 Service Unavailable", "503"),
    ] {
        let status_owned = status.to_owned();
        let url = serve(2, move |_, s| {
            s.write_all(&reply(&status_owned, "Location: nope\r\n", b"oops"))
                .ok();
        });
        let c = client(&url);
        for result in [c.upload(b"x"), c.download("abc").map(|_| String::new())] {
            match result {
                Err(LpError::Http(m)) => assert!(m.contains(needle), "{m}"),
                other => panic!("{status}: {other:?}"),
            }
        }
    }
}

#[test]
fn a_missing_location_header_is_an_error() {
    let url = serve(1, |_, s| {
        s.write_all(&reply("201 Created", "", b"{}")).ok();
    });
    assert!(matches!(client(&url).upload(b"x"), Err(LpError::Http(_))));
}

#[test]
fn a_good_status_without_a_usable_key_is_an_error() {
    let url = serve(1, |_, s| {
        s.write_all(&reply("201 Created", "Location: a b\r\n", b""))
            .ok();
    });
    assert!(matches!(client(&url).upload(b"x"), Err(LpError::Http(_))));
}

#[test]
fn redirects_are_not_followed_and_their_location_is_not_a_key() {
    let other = TcpListener::bind("127.0.0.1:0").expect("bind");
    other.set_nonblocking(true).expect("nb");
    let target = format!("http://{}/stolen", other.local_addr().expect("addr"));
    for status in [
        "301 Moved Permanently",
        "302 Found",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        let (header, status) = (format!("Location: {target}\r\n"), status.to_owned());
        let url = serve(2, move |_, s| {
            s.write_all(&reply(&status, &header, b"{\"sessionId\":\"s\"}"))
                .ok();
        });
        let c = client(&url);
        assert!(
            c.upload(b"x").is_err(),
            "an upload redirect must not yield a key"
        );
        assert!(
            c.download("abc").is_err(),
            "a download redirect must not be read"
        );
    }
    assert!(
        other.accept().is_err(),
        "the redirect target must never be contacted"
    );
}

#[test]
fn gzip_bodies_are_handed_over_as_sent_and_inflated_by_fetch_saved() {
    struct Hand(Vec<u8>);
    impl Bytebin for Hand {
        fn upload(&self, _: &[u8]) -> Result<String, LpError> {
            Err(LpError::Http("no".to_owned()))
        }
        fn download(&self, _: &str) -> Result<Vec<u8>, LpError> {
            Ok(self.0.clone())
        }
    }
    let doc = br#"{"sessionId":"s","changes":[]}"#;
    let packed = payload::gzip(doc).expect("gzip");
    let url = serve(1, move |_, s| {
        s.write_all(&reply("200 OK", "Content-Encoding: gzip\r\n", &packed))
            .ok();
    });
    let bytes = client(&url).download("abc").expect("bytes");
    assert_eq!(&bytes[..2], &[0x1f, 0x8b]);
    assert_eq!(
        fetch_saved(&Hand(bytes), "abc").expect("doc")["sessionId"],
        "s"
    );
}

#[test]
fn a_body_that_never_ends_is_cut_at_the_limit() {
    let url = serve(1, |_, s| {
        let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
        if s.write_all(head.as_bytes()).is_err() {
            return;
        }
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..200 {
            if s.write_all(&chunk).is_err() {
                return;
            }
        }
    });
    let started = Instant::now();
    assert!(matches!(
        client(&url).download("abc"),
        Err(LpError::Http(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_declared_huge_content_length_is_refused() {
    let url = serve(1, |_, s| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\nabc",
            50 * 1024 * 1024
        );
        s.write_all(head.as_bytes()).ok();
    });
    assert!(client(&url).download("abc").is_err());
}

#[test]
fn a_silent_server_hits_the_timeout() {
    let url = serve(1, |_, s| {
        std::thread::sleep(Duration::from_secs(4));
        let _ = s.write_all(&reply("200 OK", "", b"{}"));
    });
    let started = Instant::now();
    let c = UreqBytebin::for_tests(&url, Duration::from_secs(1));
    assert!(matches!(c.download("abc"), Err(LpError::Http(_))));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_dripping_body_hits_the_total_timeout() {
    let url = serve(1, |_, s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
        for _ in 0..40 {
            if s.write_all(b"a").is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let started = Instant::now();
    let c = UreqBytebin::for_tests(&url, Duration::from_secs(1));
    assert!(c.download("abc").is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_refused_connection_is_an_error() {
    let url = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}/", l.local_addr().expect("addr"))
    };
    assert!(matches!(client(&url).upload(b"x"), Err(LpError::Http(_))));
}

#[test]
fn dns_and_tls_failures_are_errors_not_panics() {
    // `.invalid` never resolves (RFC 6761), so no external host is contacted.
    let c = UreqBytebin::new("https://no-such-host.invalid/").expect("https is accepted");
    assert!(matches!(c.download("abc"), Err(LpError::Http(_))));
    // A plain-text server behind an https URL cannot complete a TLS handshake.
    let url = serve(1, |_, s| {
        let _ = s.write_all(b"not tls at all\r\n\r\n");
    });
    let https = url.replacen("http://", "https://", 1);
    let c = UreqBytebin::for_tests(&https, Duration::from_secs(3));
    assert!(matches!(c.download("abc"), Err(LpError::Http(_))));
}

#[test]
fn a_malicious_code_is_never_put_in_a_request() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let url = serve(1, move |_, s| {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = s.write_all(&reply("200 OK", "", b"{}"));
    });
    let c = client(&url);
    for bad in ["../x", "a b", "a?b", "a\r\nHost: evil", "", "a#b"] {
        assert!(
            matches!(c.download(bad), Err(LpError::BadCode(_))),
            "{bad:?}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn the_whole_flow_runs_against_a_local_server() {
    let stored: Arc<Mutex<Vec<u8>>> = Arc::default();
    let sink = stored.clone();
    let url = serve(2, move |req, s| {
        let end = req
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(0, |e| e + 4);
        if req.starts_with(b"POST") {
            *sink.lock().expect("lock") = req[end..].to_vec();
            s.write_all(&reply("201 Created", "Location: flowkey\r\n", b""))
                .ok();
        } else {
            let body = sink.lock().expect("lock").clone();
            let doc = payload::gunzip(&body, 1 << 24).expect("gunzip");
            let up: Value = serde_json::from_slice(&doc).expect("json");
            let response = json!({ "sessionId": "flowkey", "changes": [
                { "type": "group", "id": "vip", "nodes": [{ "key": "a.b", "value": true }] }],
                "platform": up["metadata"]["platform"] });
            s.write_all(&reply("200 OK", "", response.to_string().as_bytes()))
                .ok();
        }
    });
    let svc = service();
    let sessions = Sessions::default();
    let c = client(&url);
    let data = collect(&svc, Vec::new());
    let done = upload(
        &c,
        &sessions,
        "https://luckperms.net/editor",
        &data,
        &Uploader::console(),
        1,
    )
    .expect("upload");
    assert_eq!(done.code, "flowkey");
    let doc = fetch_saved(&c, &done.code).expect("download");
    let report = apply_saved(&sessions, &svc, &doc, false, 2).expect("apply");
    assert_eq!((report.groups_created, report.nodes_set), (1, 1));
    assert_eq!(
        apply_saved(&sessions, &svc, &doc, false, 3),
        Err(LpError::SessionDone)
    );
}
