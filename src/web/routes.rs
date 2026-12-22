//! The JSON routes under `/api/`, see `docs/WEB-API.md`.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::model::{ContextSet, Node};
use crate::resolve::meta;
use crate::service::{HolderRef, Moved, SetOutcome, TempMode, format_uuid, parse_uuid};
use crate::storage::{Bundle, UserSummary};

use super::api::{ApiCtx, ApiError, ApiResult};
use super::http::{Method, Request, Response};

type Segments<'a> = &'a [&'a str];

/// Routes a request below `/api/`. `session` is the id of the caller's session.
pub fn dispatch(ctx: &ApiCtx, req: &Request, session: &str, rest: Segments) -> ApiResult {
    let method = if req.method == Method::Head {
        Method::Get
    } else {
        req.method
    };
    match (method, rest) {
        (Method::Post, ["logout"]) => {
            ctx.auth.end_session(session);
            Ok(ok())
        }
        (Method::Get, ["state"]) => state(ctx),
        (Method::Get, ["export"]) => export(ctx),
        (Method::Post, ["import"]) => import(ctx, req),
        (Method::Post, ["backup"]) => backup(ctx),
        (Method::Get, ["verbose"]) => verbose_get(ctx),
        (Method::Post, ["verbose"]) => verbose_set(ctx, req),
        (Method::Post, ["reload"]) => {
            ctx.service.reload()?;
            Ok(ok())
        }
        (Method::Get, ["check"]) => check(ctx, req),
        (Method::Get, ["tracks"]) => Ok(Response::json(200, &tracks_json(ctx))),
        (Method::Post, ["tracks"]) => {
            let b: NameBody = body(req)?;
            ctx.service.create_track(&b.name)?;
            Ok(ok())
        }
        (Method::Delete, ["tracks", name]) => {
            ctx.service.delete_track(name)?;
            Ok(ok())
        }
        (Method::Post, ["tracks", name, "add"]) => {
            let b: TrackAddBody = body(req)?;
            ctx.service.track_add(name, &b.group, b.index)?;
            Ok(ok())
        }
        (Method::Post, ["tracks", name, "remove"]) => {
            let b: GroupBody = body(req)?;
            ctx.service.track_remove(name, &b.group)?;
            Ok(ok())
        }
        (_, ["groups", ..]) => groups(ctx, req, method, &rest[1..]),
        (_, ["users", ..]) => users(ctx, req, method, &rest[1..]),
        (_, ["holders", kind, id, action]) => holders(ctx, req, method, kind, id, action),
        _ => Err(ApiError::new(404, "not found")),
    }
}

// --- request bodies ---------------------------------------------------------------------

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct ToBody {
    to: String,
}

#[derive(Deserialize)]
struct WeightBody {
    weight: i32,
}

#[derive(Deserialize)]
struct DisplayBody {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct GroupBody {
    group: String,
}

#[derive(Deserialize)]
struct TrackBody {
    track: String,
}

#[derive(Deserialize)]
struct TrackAddBody {
    group: String,
    #[serde(default)]
    index: Option<usize>,
}

#[derive(Deserialize)]
struct NodeBody {
    node: Node,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Deserialize)]
struct UnsetBody {
    key: String,
    #[serde(default)]
    context: ContextSet,
    #[serde(default)]
    temporary_only: bool,
}

#[derive(Deserialize, Default)]
struct ClearBody {
    #[serde(default)]
    context: Option<ContextSet>,
    #[serde(default)]
    keep_parents: bool,
}

#[derive(Deserialize)]
struct ParentBody {
    group: String,
    #[serde(default)]
    context: ContextSet,
    #[serde(default)]
    expiry_ms: Option<i64>,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Deserialize)]
struct UnparentBody {
    group: String,
    #[serde(default)]
    context: ContextSet,
    #[serde(default)]
    temporary_only: bool,
}

#[derive(Deserialize)]
struct VerboseBody {
    enabled: bool,
    #[serde(default)]
    uuid: Option<String>,
}

fn body<T: DeserializeOwned>(req: &Request) -> Result<T, ApiError> {
    if req.body.is_empty() {
        return Err(ApiError::bad("a JSON body is required"));
    }
    serde_json::from_slice(&req.body).map_err(|e| ApiError::bad(format!("invalid JSON: {e}")))
}

fn body_or_default<T: DeserializeOwned + Default>(req: &Request) -> Result<T, ApiError> {
    if req.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    body(req)
}

// --- helpers ----------------------------------------------------------------------------

fn ok() -> Response {
    Response::json(200, &json!({ "ok": true }))
}

fn json_ok(value: &Value) -> ApiResult {
    Ok(Response::json(200, value))
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn parse_mode(mode: Option<&str>) -> Result<TempMode, ApiError> {
    match mode {
        None | Some("replace") => Ok(TempMode::Replace),
        Some("accumulate") => Ok(TempMode::Accumulate),
        Some("deny") => Ok(TempMode::Deny),
        Some(other) => Err(ApiError::bad(format!(
            "unknown mode {other:?}: use accumulate, replace or deny"
        ))),
    }
}

fn outcome_json(outcome: SetOutcome) -> Value {
    match outcome {
        SetOutcome::Added => json!({ "outcome": "added" }),
        SetOutcome::Replaced => json!({ "outcome": "replaced" }),
        SetOutcome::Extended(at) => json!({ "outcome": "extended", "expiry_ms": at }),
        SetOutcome::Unchanged => json!({ "outcome": "unchanged" }),
        SetOutcome::Denied => json!({ "outcome": "denied" }),
    }
}

fn holder(kind: &str, id: &str) -> Result<HolderRef, ApiError> {
    match kind {
        "group" => Ok(HolderRef::Group(id.to_ascii_lowercase())),
        "user" => Ok(HolderRef::User(parse_uuid(id)?)),
        _ => Err(ApiError::bad("the kind must be group or user")),
    }
}

fn summary_json(u: &UserSummary) -> Value {
    json!({ "uuid": format_uuid(u.uuid), "name": u.name, "primary_group": u.primary_group })
}

/// The context a query runs in: this server, everywhere else.
fn server_context(ctx: &ApiCtx) -> ContextSet {
    ContextSet {
        server: Some(ctx.server.clone()),
        ..ContextSet::default()
    }
}

/// The groups a node list points to with a granted `group.<name>` node.
fn parents_of(nodes: &[Node]) -> Vec<String> {
    let mut parents: Vec<String> = Vec::new();
    for node in nodes {
        if let crate::model::NodeKind::Parent(p) = node.kind()
            && node.value
        {
            let p = p.to_ascii_lowercase();
            if !parents.contains(&p) {
                parents.push(p);
            }
        }
    }
    parents
}

// --- state, groups, tracks --------------------------------------------------------------

fn tracks_json(ctx: &ApiCtx) -> Value {
    let tracks: Vec<Value> = ctx
        .service
        .track_names()
        .iter()
        .filter_map(|name| ctx.service.track(name))
        .map(|t| json!({ "name": t.name, "groups": t.groups }))
        .collect();
    Value::Array(tracks)
}

fn state(ctx: &ApiCtx) -> ApiResult {
    let names = ctx.service.group_names();
    let counts = ctx.member_counts(&names);
    let groups: Vec<Value> = names
        .iter()
        .filter_map(|name| ctx.service.group(name))
        .map(|g| {
            json!({
                "name": g.name,
                "display_name": g.display_name(),
                "weight": g.weight(),
                "parents": parents_of(&g.nodes),
                "node_count": g.nodes.len(),
                "member_count": counts.get(&g.name).copied().unwrap_or(0),
            })
        })
        .collect();
    let online: Vec<Value> = ctx
        .service
        .online_uuids()
        .into_iter()
        .filter_map(|uuid| ctx.service.view(uuid))
        .map(|v| {
            json!({ "uuid": format_uuid(v.uuid), "name": v.name, "primary_group": v.primary_group })
        })
        .collect();
    json_ok(&json!({
        "server": ctx.server,
        "default_group": ctx.default_group,
        "version": env!("CARGO_PKG_VERSION"),
        "groups": groups,
        "tracks": tracks_json(ctx),
        "online": online,
    }))
}

fn groups(ctx: &ApiCtx, req: &Request, method: Method, rest: Segments) -> ApiResult {
    match (method, rest) {
        (Method::Post, []) => {
            let b: NameBody = body(req)?;
            ctx.service.create_group(&b.name)?;
            Ok(ok())
        }
        (Method::Get, [name]) => {
            let group = ctx
                .service
                .group(name)
                .ok_or_else(|| ApiError::new(404, format!("group {name} does not exist")))?;
            json_ok(&json!({
                "name": group.name,
                "display_name": group.display_name(),
                "weight": group.weight(),
                "nodes": to_json(&group.nodes),
                "parents": parents_of(&group.nodes),
            }))
        }
        (Method::Delete, [name]) => {
            ctx.service.delete_group(name)?;
            Ok(ok())
        }
        (Method::Post, [name, "rename"]) => {
            let b: ToBody = body(req)?;
            ctx.service.rename_group(name, &b.to)?;
            Ok(ok())
        }
        (Method::Post, [name, "clone"]) => {
            let b: ToBody = body(req)?;
            ctx.service.clone_group(name, &b.to)?;
            Ok(ok())
        }
        (Method::Post, [name, "weight"]) => {
            let b: WeightBody = body(req)?;
            ctx.service.set_weight(name, b.weight)?;
            Ok(ok())
        }
        (Method::Post, [name, "displayname"]) => {
            let b: DisplayBody = body(req)?;
            ctx.service.set_display_name(name, b.name.as_deref())?;
            Ok(ok())
        }
        _ => Err(ApiError::new(404, "not found")),
    }
}

// --- users ------------------------------------------------------------------------------

fn users(ctx: &ApiCtx, req: &Request, method: Method, rest: Segments) -> ApiResult {
    match (method, rest) {
        (Method::Get, []) => list_users(ctx, req),
        (Method::Get, [id]) => user_detail(ctx, parse_uuid(id)?),
        (Method::Delete, [id]) => {
            ctx.service.delete_user(parse_uuid(id)?)?;
            Ok(ok())
        }
        (Method::Post, [id, "primary"]) => {
            let b: GroupBody = body(req)?;
            ctx.service.set_primary_group(parse_uuid(id)?, &b.group)?;
            Ok(ok())
        }
        (Method::Post, [id, action @ ("promote" | "demote")]) => {
            let b: TrackBody = body(req)?;
            let uuid = parse_uuid(id)?;
            let moved = if *action == "promote" {
                ctx.service.promote(uuid, &b.track)?
            } else {
                ctx.service.demote(uuid, &b.track)?
            };
            json_ok(&match moved {
                Moved::To { from, to } => json!({ "moved": "to", "from": from, "to": to }),
                Moved::AtEnd => json!({ "moved": "end", "from": null, "to": null }),
            })
        }
        (Method::Post, [id, "clear"]) => {
            ctx.service.clear_user(parse_uuid(id)?)?;
            Ok(ok())
        }
        _ => Err(ApiError::new(404, "not found")),
    }
}

/// Lists users: an empty query lists the online players, a UUID finds that user, anything
/// else matches online names by prefix and stored names exactly.
fn list_users(ctx: &ApiCtx, req: &Request) -> ApiResult {
    let query = req.query_value("query").unwrap_or("").trim();
    let limit = match req.query_value("limit") {
        None | Some("") => 50,
        Some(text) => text
            .parse::<usize>()
            .map_err(|_| ApiError::bad("limit must be a number"))?
            .clamp(1, 200),
    };
    let mut found: Vec<UserSummary> = Vec::new();
    let lower = query.to_ascii_lowercase();
    if let Ok(uuid) = parse_uuid(query) {
        if let Some(user) = ctx.service.user(uuid)? {
            found.push(UserSummary {
                uuid: user.uuid,
                name: user.name,
                primary_group: user.primary_group,
            });
        }
    } else {
        for uuid in ctx.service.online_uuids() {
            if let Some(view) = ctx.service.view(uuid)
                && view.name.to_ascii_lowercase().starts_with(&lower)
            {
                found.push(UserSummary {
                    uuid,
                    name: view.name.clone(),
                    primary_group: view.primary_group.clone(),
                });
            }
        }
        if !query.is_empty()
            && let Some(user) = ctx.service.find_user_by_name(query)?
            && !found.iter().any(|u| u.uuid == user.uuid)
        {
            found.push(user);
        }
    }
    found.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then(a.uuid.cmp(&b.uuid))
    });
    found.truncate(limit);
    json_ok(&Value::Array(found.iter().map(summary_json).collect()))
}

fn user_detail(ctx: &ApiCtx, uuid: u128) -> ApiResult {
    let user = ctx
        .service
        .user(uuid)?
        .ok_or_else(|| ApiError::new(404, format!("user {} does not exist", format_uuid(uuid))))?;
    let resolved = ctx
        .service
        .resolved_nodes(&HolderRef::User(uuid), &server_context(ctx))?;
    let view = ctx.service.view(uuid);
    let groups: Vec<String> = match &view {
        Some(v) => v.groups.clone(),
        None => {
            let mut list = vec![user.primary_group.clone()];
            for r in &resolved {
                if let Some(name) = r.source.strip_prefix("group:")
                    && !list.iter().any(|g| g == name)
                {
                    list.push(name.to_owned());
                }
            }
            list
        }
    };
    let meta_pairs: Vec<Value> = meta::all_meta(&resolved)
        .into_iter()
        .map(|(k, v)| json!([k, v]))
        .collect();
    json_ok(&json!({
        "uuid": format_uuid(uuid),
        "name": user.name,
        "primary_group": user.primary_group,
        "online": view.is_some(),
        "nodes": to_json(&user.nodes),
        "groups": groups,
        "prefix": meta::prefix(&resolved),
        "suffix": meta::suffix(&resolved),
        "meta": meta_pairs,
    }))
}

// --- holders ----------------------------------------------------------------------------

fn holders(
    ctx: &ApiCtx,
    req: &Request,
    method: Method,
    kind: &str,
    id: &str,
    action: &str,
) -> ApiResult {
    let holder = holder(kind, id)?;
    match (method, action) {
        (Method::Post, "nodes") => {
            let b: NodeBody = body(req)?;
            let mode = parse_mode(b.mode.as_deref())?;
            let outcome = ctx.service.set_node(&holder, b.node, mode)?;
            json_ok(&outcome_json(outcome))
        }
        (Method::Post, "unset") => {
            let b: UnsetBody = body(req)?;
            let removed = ctx
                .service
                .unset_node(&holder, &b.key, &b.context, b.temporary_only)?;
            json_ok(&json!({ "removed": removed }))
        }
        (Method::Post, "clear") => {
            let b: ClearBody = body_or_default(req)?;
            let removed = ctx
                .service
                .clear_nodes(&holder, b.context.as_ref(), b.keep_parents)?;
            json_ok(&json!({ "removed": removed }))
        }
        (Method::Post, "parents") => {
            let b: ParentBody = body(req)?;
            let mode = parse_mode(b.mode.as_deref())?;
            let outcome =
                ctx.service
                    .add_parent(&holder, &b.group, b.context, b.expiry_ms, mode)?;
            json_ok(&outcome_json(outcome))
        }
        (Method::Post, "unparent") => {
            let b: UnparentBody = body(req)?;
            let removed =
                ctx.service
                    .remove_parent(&holder, &b.group, &b.context, b.temporary_only)?;
            json_ok(&json!({ "removed": removed }))
        }
        (Method::Get, "effective") => {
            let resolved = ctx.service.resolved_nodes(&holder, &server_context(ctx))?;
            let list: Vec<Value> = resolved
                .iter()
                .map(|r| {
                    let mut entry = json!({
                        "key": r.node.key,
                        "value": r.node.value,
                        "source": r.source,
                        "depth": r.depth,
                        "context": to_json(&r.node.context),
                    });
                    if let (Some(at), Some(map)) = (r.node.expiry_ms, entry.as_object_mut()) {
                        map.insert("expiry_ms".to_owned(), json!(at));
                    }
                    entry
                })
                .collect();
            json_ok(&Value::Array(list))
        }
        _ => Err(ApiError::new(404, "not found")),
    }
}

fn check(ctx: &ApiCtx, req: &Request) -> ApiResult {
    let kind = req.query_value("kind").unwrap_or("user");
    let id = req
        .query_value("id")
        .ok_or_else(|| ApiError::bad("the id parameter is required"))?;
    let node = req
        .query_value("node")
        .ok_or_else(|| ApiError::bad("the node parameter is required"))?;
    let mut context = server_context(ctx);
    context.world = req.query_value("world").map(str::to_owned);
    context.gamemode = req.query_value("gamemode").map(str::to_owned);
    let e = ctx.service.explain(&holder(kind, id)?, node, &context)?;
    json_ok(&json!({
        "node": e.node,
        "result": e.result,
        "matched_key": e.matched_key,
        "source": e.source,
    }))
}

// --- data -------------------------------------------------------------------------------

fn export(ctx: &ApiCtx) -> ApiResult {
    let bundle = ctx.service.export()?;
    let bytes = serde_json::to_vec_pretty(&bundle)
        .map_err(|e| ApiError::new(500, format!("export failed: {e}")))?;
    Ok(
        Response::new(200, "application/json; charset=utf-8", bytes).with_header(
            "Content-Disposition",
            "attachment; filename=\"perms-export.json\"".to_owned(),
        ),
    )
}

fn import(ctx: &ApiCtx, req: &Request) -> ApiResult {
    let bundle: Bundle = body(req)?;
    ctx.service.import(&bundle)?;
    Ok(ok())
}

fn backup(ctx: &ApiCtx) -> ApiResult {
    let dir = ctx
        .backup_dir
        .as_ref()
        .ok_or_else(|| ApiError::new(500, "backups are not available"))?;
    let bundle = ctx.service.export()?;
    let mut text = serde_json::to_string_pretty(&bundle)
        .map_err(|e| ApiError::new(500, format!("backup failed: {e}")))?;
    text.push('\n');
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let file = format!("backup-{secs}.json");
    std::fs::create_dir_all(dir).map_err(|e| ApiError::new(500, format!("backup failed: {e}")))?;
    crate::storage::json::atomic_write(&dir.join(&file), text.as_bytes())?;
    if ctx.backups_keep > 0 {
        crate::storage::backup::prune_backups(dir, ctx.backups_keep)?;
    }
    json_ok(&json!({ "file": file }))
}

fn verbose_get(ctx: &ApiCtx) -> ApiResult {
    let entries: Vec<Value> = ctx
        .verbose_entries()
        .iter()
        .map(|e| {
            json!({
                "at_ms": e.at_ms,
                "uuid": format_uuid(e.uuid),
                "node": e.node,
                "result": e.result,
            })
        })
        .collect();
    json_ok(&json!({ "enabled": ctx.service.verbose_enabled(), "entries": entries }))
}

fn verbose_set(ctx: &ApiCtx, req: &Request) -> ApiResult {
    let b: VerboseBody = body(req)?;
    let only = match b.uuid.as_deref() {
        None | Some("") => None,
        Some(text) => Some(parse_uuid(text)?),
    };
    if b.enabled {
        ctx.clear_verbose();
    }
    ctx.service.set_verbose(b.enabled, only);
    Ok(ok())
}
