//! The JSON documents of the hosted LuckPerms web editor.
//!
//! * [`build_upload`] turns our groups, tracks and online users into the document the editor
//!   loads (see `docs/research/06-luckperms-editor-protocol.md`, section 2).
//! * [`parse_response`] reads the document the editor saves (section 3) into a [`Response`].
//!
//! Nothing here touches the network or the service; it is pure and unit tested.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Map, Value, json};

use super::LpError;
use crate::model::{ContextSet, Group, Node, NodeKind, Track, User};

/// The name sent as `metadata.platform`.
pub const PLATFORM: &str = "Soulshale";
/// The name sent as `metadata.commandAlias`.
pub const COMMAND_ALIAS: &str = "perms";

/// Who started the upload (`metadata.uploader`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploader {
    pub name: String,
    pub uuid: u128,
}

impl Uploader {
    /// The console: name `Console`, UUID all zeros.
    pub fn console() -> Self {
        Self {
            name: "Console".to_owned(),
            uuid: 0,
        }
    }
}

/// Everything that goes into one upload. Offline users are never part of it.
#[derive(Clone, Debug, Default)]
pub struct UploadData {
    pub groups: Vec<Group>,
    pub tracks: Vec<Track>,
    /// Online users only.
    pub users: Vec<User>,
    /// Permission keys for the editor's autocompletion.
    pub known_permissions: Vec<String>,
    /// This server's name, the only potential context for now.
    pub server: String,
}

/// A UUID with dashes, as the editor and LuckPerms write it.
pub fn dashed_uuid(uuid: u128) -> String {
    let hex = format!("{uuid:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The LuckPerms node type name (`NodeType` in lower case) of one of our nodes.
///
/// Regex permissions are not distinguished: they stay plain permissions here.
pub fn node_type(node: &Node) -> &'static str {
    match node.kind() {
        NodeKind::Permission(_) => "permission",
        NodeKind::Parent(_) => "inheritance",
        NodeKind::Prefix { .. } => "prefix",
        NodeKind::Suffix { .. } => "suffix",
        NodeKind::Meta { .. } => "meta",
        NodeKind::Weight(_) => "weight",
        NodeKind::DisplayName(_) => "display_name",
    }
}

/// Our context as the editor's context object: a single value is a plain string.
pub fn context_json(context: &ContextSet) -> Value {
    let mut map = Map::new();
    if let Some(server) = &context.server {
        map.insert("server".to_owned(), json!(server));
    }
    if let Some(world) = &context.world {
        map.insert("world".to_owned(), json!(world));
    }
    if let Some(gamemode) = &context.gamemode {
        map.insert("gamemode".to_owned(), json!(gamemode));
    }
    Value::Object(map)
}

/// One node as the editor reads it. The expiry is epoch seconds, rounded down so that a node
/// never lives longer than it does here.
pub fn node_json(node: &Node) -> Value {
    let mut map = Map::new();
    map.insert("type".to_owned(), json!(node_type(node)));
    map.insert("key".to_owned(), json!(node.key));
    map.insert("value".to_owned(), json!(node.value));
    if let Some(ms) = node.expiry_ms {
        map.insert("expiry".to_owned(), json!(ms.div_euclid(1000)));
    }
    if !node.context.is_global() {
        map.insert("context".to_owned(), context_json(&node.context));
    }
    Value::Object(map)
}

fn holder_json(kind: &str, id: &str, display: &str, nodes: &[Node]) -> Value {
    json!({
        "type": kind,
        "id": id,
        "displayName": display,
        "nodes": nodes.iter().map(node_json).collect::<Vec<_>>(),
    })
}

/// The upload document. `time_ms` is the current time in milliseconds.
pub fn build_upload(
    data: &UploadData,
    uploader: &Uploader,
    time_ms: i64,
    plugin_version: &str,
) -> Value {
    let mut holders: Vec<Value> = data
        .groups
        .iter()
        .map(|g| holder_json("group", &g.name, g.display_name(), &g.nodes))
        .collect();
    holders.extend(
        data.users
            .iter()
            .map(|u| holder_json("user", &dashed_uuid(u.uuid), &u.name, &u.nodes)),
    );
    let tracks: Vec<Value> = data
        .tracks
        .iter()
        .map(|t| json!({ "type": "track", "id": t.name, "groups": t.groups }))
        .collect();
    let mut known = data.known_permissions.clone();
    known.sort();
    known.dedup();
    json!({
        "metadata": {
            "commandAlias": COMMAND_ALIAS,
            "uploader": { "name": uploader.name, "uuid": dashed_uuid(uploader.uuid) },
            "time": time_ms,
            "pluginVersion": plugin_version,
            "platform": PLATFORM,
        },
        "permissionHolders": holders,
        "tracks": tracks,
        "knownPermissions": known,
        "potentialContexts": { "server": data.server },
    })
}

/// Gzip of a document, as bytebin expects it.
pub fn gzip(data: &[u8]) -> Result<Vec<u8>, LpError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .map_err(|e| LpError::Encoding(e.to_string()))?;
    encoder
        .finish()
        .map_err(|e| LpError::Encoding(e.to_string()))
}

/// Inflates a gzip document, refusing to produce more than `limit` bytes.
pub fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, LpError> {
    let mut out = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    GzDecoder::new(data)
        .take(cap)
        .read_to_end(&mut out)
        .map_err(|e| LpError::Encoding(e.to_string()))?;
    if out.len() > limit {
        return Err(LpError::TooLarge);
    }
    Ok(out)
}

/// Which kind of holder a change is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HolderType {
    User,
    Group,
}

/// A node the editor saved, already converted to our model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedNode {
    pub node: Node,
}

/// One entry of `changes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Holder {
        kind: HolderType,
        id: String,
        nodes: Vec<EditedNode>,
    },
    Track {
        id: String,
        groups: Vec<String>,
    },
}

/// The document the editor saves, converted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    pub session_id: String,
    pub changes: Vec<Change>,
    pub user_deletions: Vec<String>,
    pub group_deletions: Vec<String>,
    pub track_deletions: Vec<String>,
    /// Entries that could not be converted and were left out.
    pub warnings: Vec<String>,
}

/// Seconds to milliseconds without overflow.
fn seconds_to_ms(seconds: i64) -> Option<i64> {
    seconds.checked_mul(1000)
}

/// Reads a context object. A key we do not have, an empty value, an ambiguous key (the same
/// key twice in different case) or several values for one key is an error text: such a node
/// must not be applied without its context. A list with exactly one text counts as that text.
fn parse_context(value: Option<&Value>) -> Result<ContextSet, String> {
    let Some(value) = value else {
        return Ok(ContextSet::global());
    };
    let Some(map) = value.as_object() else {
        return Err("context is not an object".to_owned());
    };
    let mut set = ContextSet::global();
    for (key, entry) in map {
        let text = match entry {
            Value::String(text) => Some(text.as_str()),
            Value::Array(list) if list.len() == 1 => list[0].as_str(),
            _ => None,
        };
        let Some(text) = text else {
            return Err(format!("context {key} has several values or is not text"));
        };
        if text.is_empty() {
            return Err(format!("context {key} has an empty value"));
        }
        let slot = match key.to_ascii_lowercase().as_str() {
            "server" => &mut set.server,
            "world" => &mut set.world,
            "gamemode" => &mut set.gamemode,
            other => return Err(format!("unsupported context key {other:?}")),
        };
        if slot.is_some() {
            return Err(format!("context key {key} is given twice"));
        }
        *slot = Some(text.to_owned());
    }
    Ok(set)
}

fn parse_node(entry: &Value, holder: &str, warnings: &mut Vec<String>) -> Option<EditedNode> {
    let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
    if key.is_empty() {
        warnings.push(format!("{holder}: a node without a key was skipped"));
        return None;
    }
    let Some(value) = entry.get("value").and_then(Value::as_bool) else {
        warnings.push(format!(
            "{holder}: node {key} has no true or false value, skipped"
        ));
        return None;
    };
    let expiry_ms = match entry.get("expiry") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64().and_then(seconds_to_ms) {
            Some(ms) => Some(ms),
            None => {
                warnings.push(format!(
                    "{holder}: node {key} has an invalid expiry, skipped"
                ));
                return None;
            }
        },
    };
    let context = match parse_context(entry.get("context")) {
        Ok(context) => context,
        Err(reason) => {
            warnings.push(format!("{holder}: node {key} skipped ({reason})"));
            return None;
        }
    };
    let mut node = Node::new(key, value).in_context(context);
    node.expiry_ms = expiry_ms;
    Some(EditedNode { node })
}

fn parse_change(entry: &Value, out: &mut Response) {
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
    let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
    match kind {
        "user" | "group" => {
            let holder = if kind == "user" {
                HolderType::User
            } else {
                HolderType::Group
            };
            let label = format!("{kind} {id}");
            let Some(nodes) = entry.get("nodes").and_then(Value::as_array) else {
                out.warnings.push(format!("{label}: no node list, skipped"));
                return;
            };
            let nodes = nodes
                .iter()
                .filter_map(|n| parse_node(n, &label, &mut out.warnings))
                .collect();
            out.changes.push(Change::Holder {
                kind: holder,
                id: id.to_owned(),
                nodes,
            });
        }
        "track" => {
            let Some(groups) = entry.get("groups").and_then(Value::as_array) else {
                out.warnings
                    .push(format!("track {id}: no group list, skipped"));
                return;
            };
            let groups = texts(groups, &format!("track {id}"), &mut out.warnings);
            out.changes.push(Change::Track {
                id: id.to_owned(),
                groups,
            });
        }
        other => out
            .warnings
            .push(format!("unknown change type {other:?} skipped")),
    }
}

/// The texts of a list. Entries that are not text, and a value that is not a list, are
/// reported in `warnings` under `what`.
fn strings(value: Option<&Value>, what: &str, warnings: &mut Vec<String>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Some(list) = value.as_array() else {
        warnings.push(format!("{what}: not a list, ignored"));
        return Vec::new();
    };
    texts(list, what, warnings)
}

/// The texts of a list; other entries are reported in `warnings`.
fn texts(list: &[Value], what: &str, warnings: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for entry in list {
        match entry.as_str() {
            Some(text) => out.push(text.to_owned()),
            None => warnings.push(format!("{what}: an entry that is not text was ignored")),
        }
    }
    out
}

/// Converts the saved document. Fails when it is not an object or has no `sessionId`.
pub fn parse_response(doc: &Value) -> Result<Response, LpError> {
    let Some(map) = doc.as_object() else {
        return Err(LpError::BadResponse(
            "the document is not an object".to_owned(),
        ));
    };
    let session_id = map
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LpError::BadResponse("the document has no sessionId".to_owned()))?;
    let mut out = Response {
        session_id: session_id.to_owned(),
        ..Response::default()
    };
    out.user_deletions = strings(map.get("userDeletions"), "userDeletions", &mut out.warnings);
    out.group_deletions = strings(
        map.get("groupDeletions"),
        "groupDeletions",
        &mut out.warnings,
    );
    out.track_deletions = strings(
        map.get("trackDeletions"),
        "trackDeletions",
        &mut out.warnings,
    );
    match map.get("changes") {
        None | Some(Value::Null) => {}
        Some(Value::Array(changes)) => {
            for entry in changes {
                parse_change(entry, &mut out);
            }
        }
        Some(_) => out.warnings.push("changes: not a list, ignored".to_owned()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uploader() -> Uploader {
        Uploader {
            name: "Alex".to_owned(),
            uuid: 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef,
        }
    }

    fn data() -> UploadData {
        UploadData {
            server: "main".to_owned(),
            ..UploadData::default()
        }
    }

    #[test]
    fn uuids_get_dashes() {
        assert_eq!(dashed_uuid(0), "00000000-0000-0000-0000-000000000000");
        assert_eq!(
            dashed_uuid(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef),
            "01234567-89ab-cdef-0123-456789abcdef"
        );
    }

    #[test]
    fn upload_has_the_documented_shape() {
        let mut vip = Group::new("vip");
        vip.nodes.push(Node::permission("essentials.fly", true));
        let doc = build_upload(
            &UploadData {
                groups: vec![vip],
                ..data()
            },
            &uploader(),
            1_766_400_000_000,
            "0.1.0",
        );
        let expected = json!({
            "metadata": {
                "commandAlias": "perms",
                "uploader": { "name": "Alex", "uuid": "01234567-89ab-cdef-0123-456789abcdef" },
                "time": 1_766_400_000_000i64,
                "pluginVersion": "0.1.0",
                "platform": "Soulshale"
            },
            "permissionHolders": [{
                "type": "group", "id": "vip", "displayName": "vip",
                "nodes": [{ "type": "permission", "key": "essentials.fly", "value": true }]
            }],
            "tracks": [],
            "knownPermissions": [],
            "potentialContexts": { "server": "main" }
        });
        assert_eq!(doc, expected);
    }

    #[test]
    fn temporary_node_with_context_uses_seconds() {
        let node = Node::permission("essentials.kit.vip", true)
            .expiring_at(1_766_486_400_999)
            .in_context(ContextSet {
                server: Some("survival".to_owned()),
                world: Some("nether".to_owned()),
                gamemode: None,
            });
        assert_eq!(
            node_json(&node),
            json!({
                "type": "permission", "key": "essentials.kit.vip", "value": true,
                "expiry": 1_766_486_400i64,
                "context": { "server": "survival", "world": "nether" }
            })
        );
    }

    #[test]
    fn node_types_follow_the_key() {
        let cases = [
            (Node::parent("vip"), "inheritance"),
            (Node::prefix(100, "&a[VIP] "), "prefix"),
            (Node::suffix(1, "x"), "suffix"),
            (Node::meta("rank", "vip"), "meta"),
            (Node::weight(5), "weight"),
            (Node::display_name("Very Important"), "display_name"),
            (Node::permission("a.b", false), "permission"),
        ];
        for (node, expected) in cases {
            assert_eq!(node_type(&node), expected, "{}", node.key);
        }
        assert_eq!(
            node_json(&Node::prefix(100, "&a[VIP] ")),
            json!({ "type": "prefix", "key": "prefix.100.&a[VIP] ", "value": true })
        );
    }

    #[test]
    fn tracks_users_and_known_permissions_are_written() {
        let mut user = User::new(0xabc, "Steve", "default");
        user.nodes.push(Node::parent("vip"));
        let doc = build_upload(
            &UploadData {
                tracks: vec![Track {
                    name: "ranks".to_owned(),
                    groups: vec!["default".to_owned(), "vip".to_owned()],
                }],
                users: vec![user],
                known_permissions: vec!["b.x".to_owned(), "a.y".to_owned(), "b.x".to_owned()],
                ..data()
            },
            &Uploader::console(),
            5,
            "0.1.0",
        );
        assert_eq!(
            doc["tracks"],
            json!([{ "type": "track", "id": "ranks", "groups": ["default", "vip"] }])
        );
        assert_eq!(
            doc["permissionHolders"][0],
            json!({
                "type": "user",
                "id": "00000000-0000-0000-0000-000000000abc",
                "displayName": "Steve",
                "nodes": [{ "type": "inheritance", "key": "group.vip", "value": true }]
            })
        );
        assert_eq!(doc["knownPermissions"], json!(["a.y", "b.x"]));
        assert_eq!(
            doc["metadata"]["uploader"],
            json!({ "name": "Console", "uuid": "00000000-0000-0000-0000-000000000000" })
        );
    }

    #[test]
    fn group_display_name_is_used() {
        let mut g = Group::new("admin");
        g.nodes.push(Node::display_name("Admins"));
        let doc = build_upload(
            &UploadData {
                groups: vec![g],
                ..data()
            },
            &uploader(),
            0,
            "0.1.0",
        );
        assert_eq!(doc["permissionHolders"][0]["displayName"], "Admins");
    }

    #[test]
    fn gzip_round_trips_and_limits() {
        let text = br#"{"a":1}"#.repeat(100);
        let packed = gzip(&text).expect("gzip");
        assert_eq!(&packed[..2], &[0x1f, 0x8b]);
        assert_eq!(gunzip(&packed, 10_000).expect("gunzip"), text);
        assert!(matches!(gunzip(&packed, 10), Err(LpError::TooLarge)));
    }

    #[test]
    fn response_is_converted_with_millisecond_expiry() {
        let doc = json!({
            "sessionId": "abc",
            "changes": [
                { "type": "group", "id": "vip", "nodes": [
                    { "key": "essentials.fly", "value": true },
                    { "key": "kit.vip", "value": false, "expiry": 1_766_486_400i64,
                      "context": { "server": "main" } }
                ]},
                { "type": "track", "id": "ranks", "groups": ["default", "vip"] }
            ],
            "userDeletions": ["x"], "groupDeletions": ["g"], "trackDeletions": ["t"]
        });
        let r = parse_response(&doc).expect("parse");
        assert_eq!(r.session_id, "abc");
        assert_eq!(r.user_deletions, ["x"]);
        assert_eq!(r.group_deletions, ["g"]);
        assert_eq!(r.track_deletions, ["t"]);
        assert!(r.warnings.is_empty());
        let Change::Holder { kind, id, nodes } = &r.changes[0] else {
            panic!("holder change expected");
        };
        assert_eq!((*kind, id.as_str()), (HolderType::Group, "vip"));
        assert_eq!(nodes[1].node.expiry_ms, Some(1_766_486_400_000));
        assert_eq!(nodes[1].node.context.server.as_deref(), Some("main"));
        assert!(!nodes[1].node.value);
        assert_eq!(
            r.changes[1],
            Change::Track {
                id: "ranks".to_owned(),
                groups: vec!["default".to_owned(), "vip".to_owned()]
            }
        );
    }

    #[test]
    fn unsupported_contexts_are_skipped_with_a_warning() {
        let doc = json!({
            "sessionId": "abc",
            "changes": [{ "type": "user", "id": "u", "nodes": [
                { "key": "a", "value": true, "context": { "dimension": "nether" } },
                { "key": "b", "value": true, "context": { "world": ["a", "b"] } },
                { "key": "c", "value": true, "context": { "World": "x" } }
            ]}]
        });
        let r = parse_response(&doc).expect("parse");
        let Change::Holder { nodes, .. } = &r.changes[0] else {
            panic!("holder change expected");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node.key, "c");
        assert_eq!(nodes[0].node.context.world.as_deref(), Some("x"));
        assert_eq!(r.warnings.len(), 2);
        assert!(r.warnings[0].contains("dimension"));
    }

    #[test]
    fn unknown_types_and_broken_entries_warn() {
        let doc = json!({
            "sessionId": "abc",
            "changes": [
                { "type": "world", "id": "w" },
                { "type": "group", "id": "g" },
                { "type": "track", "id": "t" },
                { "type": "group", "id": "g2", "nodes": [
                    { "key": "", "value": true },
                    { "key": "k" },
                    { "key": "k2", "value": true, "expiry": "soon" }
                ]}
            ]
        });
        let r = parse_response(&doc).expect("parse");
        assert_eq!(r.changes.len(), 1);
        assert_eq!(r.warnings.len(), 6);
    }

    #[test]
    fn missing_session_id_is_an_error() {
        for doc in [
            json!({ "changes": [] }),
            json!({ "sessionId": "" }),
            json!([1]),
        ] {
            assert!(matches!(parse_response(&doc), Err(LpError::BadResponse(_))));
        }
    }
}
