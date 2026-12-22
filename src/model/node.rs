//! Nodes: everything a group or user holds is a node, like in LuckPerms.
//!
//! The key decides what a node means:
//!
//! | Key | Meaning |
//! |---|---|
//! | `some.permission` | a permission, `*` and `a.b.*` are wildcards |
//! | `group.<name>` | membership of a group (inheritance) |
//! | `prefix.<weight>.<text>` | a chat prefix |
//! | `suffix.<weight>.<text>` | a chat suffix |
//! | `meta.<key>.<value>` | a meta value |
//! | `weight.<n>` | the weight of a group |
//! | `displayname.<text>` | the display name of a group |

use serde::{Deserialize, Serialize};

/// Where a node applies. A field that is `None` means "everywhere".
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContextSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamemode: Option<String>,
}

impl ContextSet {
    /// A context that applies everywhere.
    pub fn global() -> Self {
        Self::default()
    }

    pub fn is_global(&self) -> bool {
        self.server.is_none() && self.world.is_none() && self.gamemode.is_none()
    }

    /// How many fields are set: a more specific context wins over a less specific one.
    pub fn specificity(&self) -> usize {
        [&self.server, &self.world, &self.gamemode]
            .iter()
            .filter(|field| field.is_some())
            .count()
    }

    /// Whether a node with this context applies where the player currently is.
    /// Every set field must equal the player's field (ignoring case).
    pub fn applies_in(&self, current: &ContextSet) -> bool {
        fn field(wanted: &Option<String>, actual: &Option<String>) -> bool {
            match (wanted, actual) {
                (None, _) => true,
                (Some(w), Some(a)) => w.eq_ignore_ascii_case(a),
                (Some(_), None) => false,
            }
        }
        field(&self.server, &current.server)
            && field(&self.world, &current.world)
            && field(&self.gamemode, &current.gamemode)
    }
}

/// One permission, group membership or meta entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub key: String,
    /// `false` negates the node (a denied permission, a removed prefix).
    #[serde(default = "granted")]
    pub value: bool,
    /// Unix time in milliseconds when the node stops applying; `None` is permanent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "ContextSet::is_global")]
    pub context: ContextSet,
}

fn granted() -> bool {
    true
}

/// What a node means, decided by its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind<'a> {
    Permission(&'a str),
    Parent(&'a str),
    Prefix { weight: i32, text: &'a str },
    Suffix { weight: i32, text: &'a str },
    Meta { key: &'a str, value: &'a str },
    Weight(i32),
    DisplayName(&'a str),
}

impl Node {
    pub fn new(key: impl Into<String>, value: bool) -> Self {
        Self {
            key: key.into(),
            value,
            expiry_ms: None,
            context: ContextSet::global(),
        }
    }

    pub fn permission(key: &str, value: bool) -> Self {
        Self::new(key.to_ascii_lowercase(), value)
    }

    pub fn parent(group: &str) -> Self {
        Self::new(format!("group.{}", group.to_ascii_lowercase()), true)
    }

    pub fn prefix(weight: i32, text: &str) -> Self {
        Self::new(format!("prefix.{weight}.{text}"), true)
    }

    pub fn suffix(weight: i32, text: &str) -> Self {
        Self::new(format!("suffix.{weight}.{text}"), true)
    }

    pub fn meta(key: &str, value: &str) -> Self {
        Self::new(format!("meta.{key}.{value}"), true)
    }

    pub fn weight(weight: i32) -> Self {
        Self::new(format!("weight.{weight}"), true)
    }

    pub fn display_name(name: &str) -> Self {
        Self::new(format!("displayname.{name}"), true)
    }

    /// The same node that stops applying at `expiry_ms`.
    pub fn expiring_at(mut self, expiry_ms: i64) -> Self {
        self.expiry_ms = Some(expiry_ms);
        self
    }

    /// The same node limited to a context.
    pub fn in_context(mut self, context: ContextSet) -> Self {
        self.context = context;
        self
    }

    pub fn is_temporary(&self) -> bool {
        self.expiry_ms.is_some()
    }

    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expiry_ms.is_some_and(|at| at <= now_ms)
    }

    /// Whether two nodes are the same entry: same key and same context. Setting a node
    /// replaces the one it matches.
    pub fn same_entry(&self, other: &Node) -> bool {
        self.key == other.key && self.context == other.context
    }

    pub fn kind(&self) -> NodeKind<'_> {
        let key = self.key.as_str();
        if let Some(name) = key.strip_prefix("group.")
            && !name.is_empty()
        {
            return NodeKind::Parent(name);
        }
        if let Some(rest) = key.strip_prefix("prefix.")
            && let Some((weight, text)) = rest.split_once('.')
            && let Ok(weight) = weight.parse()
        {
            return NodeKind::Prefix { weight, text };
        }
        if let Some(rest) = key.strip_prefix("suffix.")
            && let Some((weight, text)) = rest.split_once('.')
            && let Ok(weight) = weight.parse()
        {
            return NodeKind::Suffix { weight, text };
        }
        if let Some(rest) = key.strip_prefix("meta.")
            && let Some((name, value)) = rest.split_once('.')
            && !name.is_empty()
        {
            return NodeKind::Meta { key: name, value };
        }
        if let Some(weight) = key.strip_prefix("weight.")
            && let Ok(weight) = weight.parse()
        {
            return NodeKind::Weight(weight);
        }
        if let Some(name) = key.strip_prefix("displayname.") {
            return NodeKind::DisplayName(name);
        }
        NodeKind::Permission(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_decide_the_kind() {
        assert_eq!(Node::parent("Admin").kind(), NodeKind::Parent("admin"));
        assert_eq!(
            Node::prefix(10, "&c[Admin] ").kind(),
            NodeKind::Prefix {
                weight: 10,
                text: "&c[Admin] "
            }
        );
        assert_eq!(
            Node::suffix(-5, "x.y").kind(),
            NodeKind::Suffix {
                weight: -5,
                text: "x.y"
            }
        );
        assert_eq!(
            Node::meta("rank", "vip").kind(),
            NodeKind::Meta {
                key: "rank",
                value: "vip"
            }
        );
        assert_eq!(Node::weight(100).kind(), NodeKind::Weight(100));
        assert_eq!(
            Node::display_name("Admins").kind(),
            NodeKind::DisplayName("Admins")
        );
        assert_eq!(
            Node::permission("A.B.c", true).kind(),
            NodeKind::Permission("a.b.c")
        );
    }

    #[test]
    fn malformed_keys_are_plain_permissions() {
        assert_eq!(
            Node::new("group.", true).kind(),
            NodeKind::Permission("group.")
        );
        assert_eq!(
            Node::new("prefix.x.y", true).kind(),
            NodeKind::Permission("prefix.x.y")
        );
        assert_eq!(
            Node::new("weight.abc", true).kind(),
            NodeKind::Permission("weight.abc")
        );
        assert_eq!(
            Node::new("meta..v", true).kind(),
            NodeKind::Permission("meta..v")
        );
    }

    #[test]
    fn expiry_is_exclusive_of_the_moment() {
        let node = Node::permission("a", true).expiring_at(1000);
        assert!(!node.is_expired(999));
        assert!(node.is_expired(1000));
        assert!(!Node::permission("a", true).is_expired(i64::MAX));
    }

    #[test]
    fn contexts_apply_when_every_set_field_matches() {
        let here = ContextSet {
            server: Some("lobby".into()),
            world: Some("World".into()),
            gamemode: None,
        };
        assert!(ContextSet::global().applies_in(&here));
        let wants_world = ContextSet {
            world: Some("world".into()),
            ..Default::default()
        };
        assert!(wants_world.applies_in(&here));
        let wants_other = ContextSet {
            world: Some("nether".into()),
            ..Default::default()
        };
        assert!(!wants_other.applies_in(&here));
        let wants_mode = ContextSet {
            gamemode: Some("survival".into()),
            ..Default::default()
        };
        assert!(!wants_mode.applies_in(&here));
        assert_eq!(wants_world.specificity(), 1);
        assert_eq!(ContextSet::global().specificity(), 0);
    }

    #[test]
    fn json_round_trip_keeps_defaults_short() {
        let node = Node::permission("a.b", true);
        let json = serde_json::to_string(&node).unwrap();
        assert_eq!(json, r#"{"key":"a.b","value":true}"#);
        assert_eq!(
            serde_json::from_str::<Node>(r#"{"key":"a.b"}"#).unwrap(),
            node
        );
        let temp = Node::permission("a", false).expiring_at(5);
        let back: Node = serde_json::from_str(&serde_json::to_string(&temp).unwrap()).unwrap();
        assert_eq!(back, temp);
    }
}
