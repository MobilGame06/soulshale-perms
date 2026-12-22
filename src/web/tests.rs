//! In-process tests: a real server on `127.0.0.1:0` over a `PermsService` with `MemoryStorage`
//! and a plain `TcpStream` client.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use super::{WebConfig, WebServer, start_with_clock};
use crate::service::{PermsService, ServiceSettings};
use crate::storage::memory::MemoryStorage;

const A: u128 = 0xa;

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|l| {
            let (n, v) = l.split_once(':')?;
            n.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

/// Sends raw bytes and reads the answer until the server closes.
fn raw(port: u16, bytes: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .expect("timeout");
    stream.write_all(bytes).expect("write");
    let mut data = Vec::new();
    let _ = stream.read_to_end(&mut data);
    let text = String::from_utf8_lossy(&data).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

struct Fx {
    server: WebServer,
    svc: Arc<PermsService>,
    now: Arc<AtomicI64>,
    port: u16,
    cookie: String,
}

fn fixture_with(session_minutes: u64, backup_dir: Option<std::path::PathBuf>) -> Fx {
    let store = Arc::new(MemoryStorage::new());
    let settings = ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
    };
    let svc =
        Arc::new(PermsService::new(store, settings, Arc::new(|| 1_000_000)).expect("service"));
    let now = Arc::new(AtomicI64::new(1_000));
    let clock_now = Arc::clone(&now);
    let config = WebConfig {
        bind: "127.0.0.1".to_owned(),
        port: 0,
        session_minutes,
        backup_dir,
        backups_keep: 3,
    };
    let server = start_with_clock(
        Arc::clone(&svc),
        config,
        Arc::new(move || clock_now.load(Ordering::SeqCst)),
    )
    .expect("start");
    let port = server.port();
    let mut fx = Fx {
        server,
        svc,
        now,
        port,
        cookie: String::new(),
    };
    fx.cookie = fx.login();
    fx
}

fn fixture() -> Fx {
    fixture_with(60, None)
}

impl Fx {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// Logs in with a fresh token and returns the cookie pair.
    fn login(&self) -> String {
        let reply = self.get_login(&self.token());
        assert_eq!(reply.status, 302, "{}", reply.head);
        let set = reply.header("set-cookie").expect("cookie").to_owned();
        set.split(';').next().expect("pair").to_owned()
    }

    fn token(&self) -> String {
        let url = self.server.login_url().expect("url");
        url.rsplit("token=").next().expect("token").to_owned()
    }

    fn get_login(&self, token: &str) -> Reply {
        let req = format!(
            "GET /login?token={token} HTTP/1.1\r\nHost: {}\r\n\r\n",
            self.host()
        );
        raw(self.port, req.as_bytes())
    }

    /// A request with a session, `X-Perms` and the correct `Host`.
    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        self.call_with(
            method,
            path,
            body,
            &[("Cookie", &self.cookie), ("X-Perms", "1")],
        )
    }

    fn call_with(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Reply {
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\n", self.host());
        for (n, v) in headers {
            req.push_str(&format!("{n}: {v}\r\n"));
        }
        req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        raw(self.port, req.as_bytes())
    }

    fn get(&self, path: &str) -> Reply {
        self.call("GET", path, None)
    }

    fn post(&self, path: &str, body: Value) -> Reply {
        self.call("POST", path, Some(body))
    }

    fn stop(self) {
        self.server.stop();
    }
}

#[test]
fn login_url_has_the_documented_shape() {
    let fx = fixture();
    let url = fx.server.login_url().expect("url");
    let prefix = format!("http://127.0.0.1:{}/login?token=", fx.port);
    assert!(url.starts_with(&prefix), "{url}");
    assert_eq!(url.len(), prefix.len() + 64);
    fx.stop();
}

#[test]
fn the_page_needs_no_session_and_carries_security_headers() {
    let fx = fixture();
    let reply = raw(
        fx.port,
        format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", fx.host()).as_bytes(),
    );
    assert_eq!(reply.status, 200);
    assert!(
        reply
            .header("content-type")
            .expect("type")
            .starts_with("text/html")
    );
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    assert!(reply.header("content-security-policy").is_some());
    assert!(reply.header("access-control-allow-origin").is_none());
    fx.stop();
}

#[test]
fn no_session_is_401() {
    let fx = fixture();
    let host = fx.host();
    for path in ["/api/state", "/api/nothing", "/api/export"] {
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(raw(fx.port, req.as_bytes()).status, 401, "{path}");
    }
    let wrong = fx.call_with(
        "GET",
        "/api/state",
        None,
        &[("Cookie", "perms_session=abc")],
    );
    assert_eq!(wrong.status, 401);
    fx.stop();
}

#[test]
fn login_sets_a_hardened_cookie_and_tokens_work_once() {
    let fx = fixture();
    let token = fx.token();
    let reply = fx.get_login(&token);
    assert_eq!(reply.status, 302);
    assert_eq!(reply.header("location"), Some("/"));
    let cookie = reply.header("set-cookie").expect("cookie");
    assert!(cookie.starts_with("perms_session="));
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(cookie.contains(attr), "{cookie}");
    }
    assert_eq!(fx.get_login(&token).status, 401, "second use");
    assert_eq!(fx.get_login(&"0".repeat(64)).status, 401);
    fx.stop();
}

#[test]
fn an_expired_token_is_refused() {
    let fx = fixture();
    let token = fx.token();
    fx.now.fetch_add(5 * 60 * 1000 + 1, Ordering::SeqCst);
    assert_eq!(fx.get_login(&token).status, 401);
    fx.stop();
}

#[test]
fn sessions_expire_when_idle_and_logout_ends_them() {
    let fx = fixture_with(10, None);
    assert_eq!(fx.get("/api/state").status, 200);
    fx.now.fetch_add(9 * 60_000, Ordering::SeqCst);
    assert_eq!(fx.get("/api/state").status, 200, "kept alive by use");
    fx.now.fetch_add(11 * 60_000, Ordering::SeqCst);
    assert_eq!(fx.get("/api/state").status, 401, "idle too long");

    let cookie = fx.login();
    let reply = fx.call_with(
        "POST",
        "/api/logout",
        None,
        &[("Cookie", &cookie), ("X-Perms", "1")],
    );
    assert_eq!(reply.status, 200);
    let after = fx.call_with("GET", "/api/state", None, &[("Cookie", &cookie)]);
    assert_eq!(after.status, 401);
    fx.stop();
}

#[test]
fn missing_x_perms_is_403() {
    let fx = fixture();
    let reply = fx.call_with(
        "POST",
        "/api/groups",
        Some(json!({ "name": "a" })),
        &[("Cookie", &fx.cookie)],
    );
    assert_eq!(reply.status, 403);
    assert!(fx.svc.group("a").is_none());
    let wrong = fx.call_with(
        "POST",
        "/api/groups",
        Some(json!({ "name": "a" })),
        &[("Cookie", &fx.cookie), ("X-Perms", "0")],
    );
    assert_eq!(wrong.status, 403);
    let delete = fx.call_with(
        "DELETE",
        "/api/groups/default",
        None,
        &[("Cookie", &fx.cookie)],
    );
    assert_eq!(delete.status, 403);
    fx.stop();
}

#[test]
fn origin_must_match_when_present() {
    let fx = fixture();
    let evil = fx.call_with(
        "POST",
        "/api/groups",
        Some(json!({ "name": "a" })),
        &[
            ("Cookie", &fx.cookie),
            ("X-Perms", "1"),
            ("Origin", "http://evil.example"),
        ],
    );
    assert_eq!(evil.status, 403);
    let own = format!("http://{}", fx.host());
    let good = fx.call_with(
        "POST",
        "/api/groups",
        Some(json!({ "name": "a" })),
        &[("Cookie", &fx.cookie), ("X-Perms", "1"), ("Origin", &own)],
    );
    assert_eq!(good.status, 200);
    fx.stop();
}

#[test]
fn wrong_or_missing_host_is_403() {
    let fx = fixture();
    for host in ["evil.example", "localhost:1", "127.0.0.1"] {
        let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(raw(fx.port, req.as_bytes()).status, 403, "{host}");
    }
    assert_eq!(raw(fx.port, b"GET / HTTP/1.0\r\n\r\n").status, 403);
    let api = format!(
        "GET /api/state HTTP/1.1\r\nHost: rebind.example\r\nCookie: {}\r\n\r\n",
        fx.cookie
    );
    assert_eq!(raw(fx.port, api.as_bytes()).status, 403);
    fx.stop();
}

#[test]
fn create_list_and_delete_a_group() {
    let fx = fixture();
    assert_eq!(
        fx.post("/api/groups", json!({ "name": "Staff" })).status,
        200
    );
    let state = fx.get("/api/state").json();
    assert_eq!(state["server"], "main");
    assert_eq!(state["default_group"], "default");
    let names: Vec<&str> = state["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert_eq!(names, vec!["default", "staff"]);
    let detail = fx.get("/api/groups/staff").json();
    assert_eq!(detail["name"], "staff");
    assert_eq!(detail["weight"], 0);
    assert_eq!(fx.call("DELETE", "/api/groups/staff", None).status, 200);
    assert_eq!(fx.get("/api/groups/staff").status, 404);
    fx.stop();
}

#[test]
fn group_errors_map_to_statuses() {
    let fx = fixture();
    assert_eq!(fx.post("/api/groups", json!({ "name": "a" })).status, 200);
    assert_eq!(fx.post("/api/groups", json!({ "name": "a" })).status, 409);
    assert_eq!(
        fx.post("/api/groups", json!({ "name": "bad name" })).status,
        400
    );
    assert_eq!(fx.call("DELETE", "/api/groups/ghost", None).status, 404);
    assert_eq!(fx.call("DELETE", "/api/groups/default", None).status, 400);
    assert_eq!(fx.post("/api/groups", json!({ "nope": 1 })).status, 400);
    let bad = fx.call_with(
        "POST",
        "/api/groups",
        None,
        &[("Cookie", &fx.cookie), ("X-Perms", "1")],
    );
    assert_eq!(bad.status, 400);
    assert!(bad.json()["error"].is_string());
    fx.stop();
}

#[test]
fn rename_clone_weight_and_display_name() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "a" }));
    assert_eq!(
        fx.post("/api/groups/a/weight", json!({ "weight": 7 }))
            .status,
        200
    );
    assert_eq!(
        fx.post("/api/groups/a/displayname", json!({ "name": "The A" }))
            .status,
        200
    );
    assert_eq!(
        fx.post("/api/groups/a/clone", json!({ "to": "b" })).status,
        200
    );
    assert_eq!(
        fx.post("/api/groups/a/rename", json!({ "to": "c" })).status,
        200
    );
    assert_eq!(
        fx.post("/api/groups/c/rename", json!({ "to": "b" })).status,
        409
    );
    let c = fx.get("/api/groups/c").json();
    assert_eq!(c["weight"], 7);
    assert_eq!(c["display_name"], "The A");
    assert_eq!(
        fx.post("/api/groups/c/displayname", json!({ "name": null }))
            .status,
        200
    );
    assert_eq!(fx.get("/api/groups/c").json()["display_name"], "c");
    assert_eq!(fx.get("/api/groups/b").json()["weight"], 7);
    fx.stop();
}

#[test]
fn set_and_unset_a_node_and_read_it_back() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "mod" }));
    let set = fx.post(
        "/api/holders/group/mod/nodes",
        json!({ "node": { "key": "Kick.Use", "value": true, "context": { "world": "nether" } } }),
    );
    assert_eq!(set.status, 200, "{}", set.body);
    assert_eq!(set.json()["outcome"], "added");
    let again = fx.post(
        "/api/holders/group/mod/nodes",
        json!({ "node": { "key": "kick.use", "value": true, "context": { "world": "nether" } } }),
    );
    assert_eq!(again.json()["outcome"], "unchanged");
    let nodes = fx.get("/api/groups/mod").json()["nodes"].clone();
    assert_eq!(nodes[0]["key"], "kick.use");
    assert_eq!(nodes[0]["context"]["world"], "nether");

    let wrong_context = fx.post("/api/holders/group/mod/unset", json!({ "key": "kick.use" }));
    assert_eq!(wrong_context.json()["removed"], false);
    let unset = fx.post(
        "/api/holders/group/mod/unset",
        json!({ "key": "kick.use", "context": { "world": "nether" } }),
    );
    assert_eq!(unset.json()["removed"], true);
    assert_eq!(fx.get("/api/groups/mod").json()["nodes"], json!([]));
    fx.stop();
}

#[test]
fn temporary_nodes_modes_and_past_expiry() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "g" }));
    let node = |at: i64| json!({ "node": { "key": "x", "expiry_ms": at }, "mode": "accumulate" });
    let first = fx.post("/api/holders/group/g/nodes", node(1_000_000 + 5_000));
    assert_eq!(first.json()["outcome"], "added");
    let second = fx.post("/api/holders/group/g/nodes", node(1_000_000 + 5_000));
    assert_eq!(second.json()["outcome"], "extended");
    assert_eq!(second.json()["expiry_ms"], 1_000_000 + 10_000);
    let past = fx.post("/api/holders/group/g/nodes", node(5));
    assert_eq!(past.status, 400);
    let bad_mode = fx.post(
        "/api/holders/group/g/nodes",
        json!({ "node": { "key": "y" }, "mode": "sideways" }),
    );
    assert_eq!(bad_mode.status, 400);
    fx.stop();
}

#[test]
fn parents_cycle_is_409_and_unknown_parent_404() {
    let fx = fixture();
    for name in ["a", "b"] {
        fx.post("/api/groups", json!({ "name": name }));
    }
    assert_eq!(
        fx.post("/api/holders/group/a/parents", json!({ "group": "b" }))
            .status,
        200
    );
    let cycle = fx.post("/api/holders/group/b/parents", json!({ "group": "a" }));
    assert_eq!(cycle.status, 409, "{}", cycle.body);
    let own = fx.post("/api/holders/group/a/parents", json!({ "group": "a" }));
    assert_eq!(own.status, 409);
    let via_node = fx.post(
        "/api/holders/group/b/nodes",
        json!({ "node": { "key": "group.a" } }),
    );
    assert_eq!(via_node.status, 409);
    let ghost = fx.post("/api/holders/group/a/parents", json!({ "group": "ghost" }));
    assert_eq!(ghost.status, 404);
    assert_eq!(fx.get("/api/groups/a").json()["parents"], json!(["b"]));
    let un = fx.post("/api/holders/group/a/unparent", json!({ "group": "b" }));
    assert_eq!(un.json()["removed"], true);
    fx.stop();
}

#[test]
fn effective_flattens_inheritance_and_check_explains() {
    let fx = fixture();
    for name in ["base", "top"] {
        fx.post("/api/groups", json!({ "name": name }));
    }
    fx.post(
        "/api/holders/group/base/nodes",
        json!({ "node": { "key": "worldedit.*" } }),
    );
    fx.post(
        "/api/holders/group/base/nodes",
        json!({ "node": { "key": "worldedit.nuke", "value": false } }),
    );
    fx.post("/api/holders/group/top/parents", json!({ "group": "base" }));
    let eff = fx.get("/api/holders/group/top/effective").json();
    let keys: Vec<&str> = eff
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"worldedit.nuke") && keys.contains(&"worldedit.*"));
    let nuke = eff
        .as_array()
        .expect("array")
        .iter()
        .find(|e| e["key"] == "worldedit.nuke")
        .expect("nuke");
    assert_eq!(nuke["source"], "group:base");
    assert_eq!(nuke["depth"], 1);
    assert_eq!(nuke["value"], false);

    let allowed = fx
        .get("/api/check?kind=group&id=top&node=worldedit.copy")
        .json();
    assert_eq!(allowed["result"], true);
    assert_eq!(allowed["matched_key"], "worldedit.*");
    assert_eq!(allowed["source"], "group:base");
    let denied = fx
        .get("/api/check?kind=group&id=top&node=worldedit.nuke")
        .json();
    assert_eq!(denied["result"], false);
    let none = fx
        .get("/api/check?kind=group&id=top&node=other.thing")
        .json();
    assert!(none["result"].is_null() && none["matched_key"].is_null());
    assert_eq!(fx.get("/api/check?kind=group&id=top").status, 400);
    assert_eq!(fx.get("/api/check?kind=cat&id=top&node=x").status, 400);
    assert_eq!(fx.get("/api/check?kind=group&id=ghost&node=x").status, 404);
    let encoded = fx
        .get("/api/check?kind=group&id=top&node=worldedit%2Ecopy")
        .json();
    assert_eq!(encoded["result"], true);
    fx.stop();
}

#[test]
fn users_list_detail_and_edits() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "vip" }));
    fx.svc
        .player_joined(A, "Alice", crate::model::ContextSet::global())
        .expect("join");
    let id = format!("{A:032x}");

    let online = fx.get("/api/users").json();
    assert_eq!(online[0]["name"], "Alice");
    assert_eq!(online[0]["uuid"], id);
    let prefix = fx.get("/api/users?query=ali&limit=5").json();
    assert_eq!(prefix.as_array().expect("array").len(), 1);
    assert_eq!(fx.get("/api/users?query=zed").json(), json!([]));
    let by_id = fx.get(&format!("/api/users?query={id}")).json();
    assert_eq!(by_id[0]["name"], "Alice");
    assert_eq!(fx.get("/api/users?limit=x").status, 400);

    fx.post(
        &format!("/api/holders/user/{id}/parents"),
        json!({ "group": "vip" }),
    );
    fx.post(
        &format!("/api/holders/user/{id}/nodes"),
        json!({ "node": { "key": "prefix.5.[V] " } }),
    );
    let detail = fx.get(&format!("/api/users/{id}")).json();
    assert_eq!(detail["online"], true);
    assert_eq!(detail["primary_group"], "default");
    assert_eq!(detail["prefix"], "[V] ");
    assert!(
        detail["groups"]
            .as_array()
            .expect("groups")
            .contains(&json!("vip"))
    );

    assert_eq!(
        fx.post(
            &format!("/api/users/{id}/primary"),
            json!({ "group": "vip" })
        )
        .status,
        200
    );
    assert_eq!(
        fx.get(&format!("/api/users/{id}")).json()["primary_group"],
        "vip"
    );
    assert_eq!(
        fx.post(&format!("/api/users/{id}/clear"), json!({})).status,
        200
    );
    assert_eq!(
        fx.get(&format!("/api/users/{id}")).json()["nodes"],
        json!([])
    );
    assert_eq!(fx.get("/api/users/nonsense").status, 400);
    assert_eq!(fx.get(&format!("/api/users/{:032x}", 99u128)).status, 404);
    assert_eq!(
        fx.call("DELETE", &format!("/api/users/{id}"), None).status,
        200
    );
    fx.stop();
}

#[test]
fn tracks_and_promote() {
    let fx = fixture();
    for g in ["member", "mod"] {
        fx.post("/api/groups", json!({ "name": g }));
    }
    assert_eq!(
        fx.post("/api/tracks", json!({ "name": "staff" })).status,
        200
    );
    assert_eq!(
        fx.post("/api/tracks", json!({ "name": "staff" })).status,
        409
    );
    assert_eq!(
        fx.post("/api/tracks/staff/add", json!({ "group": "member" }))
            .status,
        200
    );
    assert_eq!(
        fx.post(
            "/api/tracks/staff/add",
            json!({ "group": "mod", "index": 1 })
        )
        .status,
        200
    );
    assert_eq!(
        fx.post("/api/tracks/staff/add", json!({ "group": "mod" }))
            .status,
        409
    );
    assert_eq!(
        fx.get("/api/tracks").json(),
        json!([{ "name": "staff", "groups": ["member", "mod"] }])
    );

    fx.svc
        .player_joined(A, "Alice", crate::model::ContextSet::global())
        .expect("join");
    let id = format!("{A:032x}");
    let p1 = fx
        .post(
            &format!("/api/users/{id}/promote"),
            json!({ "track": "staff" }),
        )
        .json();
    assert_eq!(p1["moved"], "to");
    assert_eq!(p1["to"], "member");
    let p2 = fx
        .post(
            &format!("/api/users/{id}/promote"),
            json!({ "track": "staff" }),
        )
        .json();
    assert_eq!(
        (p2["from"].as_str(), p2["to"].as_str()),
        (Some("member"), Some("mod"))
    );
    let p3 = fx
        .post(
            &format!("/api/users/{id}/promote"),
            json!({ "track": "staff" }),
        )
        .json();
    assert_eq!(p3["moved"], "end");
    let d = fx
        .post(
            &format!("/api/users/{id}/demote"),
            json!({ "track": "staff" }),
        )
        .json();
    assert_eq!(d["to"], "member");
    assert_eq!(
        fx.post(
            &format!("/api/users/{id}/promote"),
            json!({ "track": "ghost" })
        )
        .status,
        404
    );

    assert_eq!(
        fx.post("/api/tracks/staff/remove", json!({ "group": "mod" }))
            .status,
        200
    );
    assert_eq!(fx.call("DELETE", "/api/tracks/staff", None).status, 200);
    assert_eq!(fx.call("DELETE", "/api/tracks/staff", None).status, 404);
    fx.stop();
}

#[test]
fn export_and_import_round_trip() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "keep" }));
    let export = fx.get("/api/export");
    assert_eq!(export.status, 200);
    assert_eq!(
        export.header("content-disposition"),
        Some("attachment; filename=\"perms-export.json\"")
    );
    let bundle = export.json();
    assert_eq!(bundle["format"], 1);
    fx.call("DELETE", "/api/groups/keep", None);
    assert!(fx.svc.group("keep").is_none());
    assert_eq!(fx.post("/api/import", bundle).status, 200);
    assert!(fx.svc.group("keep").is_some());
    assert_eq!(
        fx.post("/api/import", json!({ "format": 1, "groups": 5 }))
            .status,
        400
    );
    assert_eq!(fx.post("/api/reload", json!({})).status, 200);
    fx.stop();
}

#[test]
fn oversize_body_is_413() {
    let fx = fixture();
    let req = format!(
        "POST /api/import HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Perms: 1\r\nContent-Length: 2000000\r\n\r\n{{",
        fx.host(),
        fx.cookie
    );
    assert_eq!(raw(fx.port, req.as_bytes()).status, 413);
    fx.stop();
}

#[test]
fn chunked_bodies_are_411() {
    let fx = fixture();
    let req = format!(
        "POST /api/groups HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Perms: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        fx.host(),
        fx.cookie
    );
    assert_eq!(raw(fx.port, req.as_bytes()).status, 411);
    fx.stop();
}

#[test]
fn path_traversal_and_junk_requests_are_refused() {
    let fx = fixture();
    let host = fx.host();
    for target in [
        "/../etc/passwd",
        "/api/../api/state",
        "/%2e%2e/secret",
        "/api/groups/%2e%2e%2fdefault",
        "/api/groups/a%5c..%5cb",
        "/a%00b",
    ] {
        let req = format!(
            "GET {target} HTTP/1.1\r\nHost: {host}\r\nCookie: {}\r\n\r\n",
            fx.cookie
        );
        assert_eq!(raw(fx.port, req.as_bytes()).status, 400, "{target}");
    }
    assert_eq!(raw(fx.port, b"garbage\r\n\r\n").status, 400);
    let put = format!("PUT / HTTP/1.1\r\nHost: {host}\r\n\r\n");
    assert_eq!(raw(fx.port, put.as_bytes()).status, 405);
    assert_eq!(fx.get("/nothing/here").status, 404);
    assert_eq!(fx.get("/api/nothing/here").status, 404);
    assert!(fx.svc.group("default").is_some());
    fx.stop();
}

#[test]
fn head_requests_have_no_body() {
    let fx = fixture();
    let req = format!("HEAD / HTTP/1.1\r\nHost: {}\r\n\r\n", fx.host());
    let reply = raw(fx.port, req.as_bytes());
    assert_eq!(reply.status, 200);
    assert!(reply.body.is_empty());
    assert!(
        reply
            .header("content-length")
            .expect("length")
            .parse::<usize>()
            .expect("n")
            > 0
    );
    fx.stop();
}

#[test]
fn verbose_toggle_and_entries_are_kept() {
    let fx = fixture();
    fx.svc
        .player_joined(A, "Alice", crate::model::ContextSet::global())
        .expect("join");
    assert_eq!(fx.get("/api/verbose").json()["enabled"], false);
    assert_eq!(
        fx.post("/api/verbose", json!({ "enabled": true })).status,
        200
    );
    fx.svc.check(A, "a.b");
    let first = fx.get("/api/verbose").json();
    assert_eq!(first["enabled"], true);
    assert_eq!(first["entries"][0]["node"], "a.b");
    assert!(first["entries"][0]["result"].is_null());
    let second = fx.get("/api/verbose").json();
    assert_eq!(
        second["entries"].as_array().expect("entries").len(),
        1,
        "not drained"
    );
    assert_eq!(
        fx.post("/api/verbose", json!({ "enabled": true, "uuid": "zz" }))
            .status,
        400
    );
    assert_eq!(
        fx.post("/api/verbose", json!({ "enabled": false })).status,
        200
    );
    assert_eq!(fx.get("/api/verbose").json()["enabled"], false);
    fx.stop();
}

#[test]
fn backup_writes_a_file() {
    let dir = std::env::temp_dir().join(format!(
        "perms-web-backup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let fx = fixture_with(60, Some(dir.clone()));
    let reply = fx.post("/api/backup", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let file = reply.json()["file"].as_str().expect("file").to_owned();
    assert!(file.starts_with("backup-") && file.ends_with(".json"));
    assert!(dir.join(&file).is_file());
    fx.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_without_a_directory_is_a_500() {
    let fx = fixture();
    assert_eq!(fx.post("/api/backup", json!({})).status, 500);
    fx.stop();
}

#[test]
fn clear_with_and_without_a_body() {
    let fx = fixture();
    fx.post("/api/groups", json!({ "name": "g" }));
    fx.post(
        "/api/holders/group/g/nodes",
        json!({ "node": { "key": "a" } }),
    );
    fx.post(
        "/api/holders/group/g/nodes",
        json!({ "node": { "key": "b" } }),
    );
    let cleared = fx.call("POST", "/api/holders/group/g/clear", None);
    assert_eq!(cleared.json()["removed"], 2);
    let bad_kind = fx.call("POST", "/api/holders/cat/g/clear", None);
    assert_eq!(bad_kind.status, 400);
    fx.stop();
}

#[test]
fn stop_joins_all_threads_quickly_even_with_a_stalled_client() {
    let fx = fixture();
    let _idle = TcpStream::connect(("127.0.0.1", fx.port)).expect("connect");
    let mut partial = TcpStream::connect(("127.0.0.1", fx.port)).expect("connect");
    partial.write_all(b"GET / HTT").expect("write");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let started = Instant::now();
    fx.stop();
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

#[test]
fn binding_an_used_port_fails() {
    let fx = fixture();
    let store = Arc::new(MemoryStorage::new());
    let settings = ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
    };
    let svc = Arc::new(PermsService::new(store, settings, Arc::new(|| 0)).expect("service"));
    let config = WebConfig {
        bind: "127.0.0.1".to_owned(),
        port: fx.port,
        session_minutes: 5,
        backup_dir: None,
        backups_keep: 0,
    };
    let second = super::start_with(svc, config);
    assert!(second.is_err());
    fx.stop();
}
