//! Groups, users and tracks.

use serde::{Deserialize, Serialize};

use super::node::{Node, NodeKind};

/// Anything that holds nodes: a group or a user.
pub trait HasNodes {
    fn nodes(&self) -> &[Node];
    fn nodes_mut(&mut self) -> &mut Vec<Node>;

    /// Adds a node, replacing the entry with the same key and context.
    /// Returns `true` if it replaced one.
    fn set_node(&mut self, node: Node) -> bool {
        let nodes = self.nodes_mut();
        if let Some(existing) = nodes.iter_mut().find(|n| n.same_entry(&node)) {
            *existing = node;
            true
        } else {
            nodes.push(node);
            false
        }
    }

    /// Removes the entry with this key and context. Returns whether one existed.
    fn unset_node(&mut self, key: &str, context: &super::ContextSet) -> bool {
        let nodes = self.nodes_mut();
        let before = nodes.len();
        nodes.retain(|n| !(n.key == key && &n.context == context));
        nodes.len() != before
    }

    /// Drops nodes that have expired. Returns how many went.
    fn remove_expired(&mut self, now_ms: i64) -> usize {
        let nodes = self.nodes_mut();
        let before = nodes.len();
        nodes.retain(|n| !n.is_expired(now_ms));
        before - nodes.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub nodes: Vec<Node>,
}

impl Group {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_ascii_lowercase(),
            nodes: Vec::new(),
        }
    }

    /// The group's weight: the highest `weight.<n>` node, 0 without one.
    pub fn weight(&self) -> i32 {
        self.nodes
            .iter()
            .filter(|n| n.value)
            .filter_map(|n| match n.kind() {
                NodeKind::Weight(w) => Some(w),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// The display name, or the name when none is set.
    pub fn display_name(&self) -> &str {
        self.nodes
            .iter()
            .find_map(|n| match n.kind() {
                NodeKind::DisplayName(name) if n.value => Some(name),
                _ => None,
            })
            .unwrap_or(&self.name)
    }
}

impl HasNodes for Group {
    fn nodes(&self) -> &[Node] {
        &self.nodes
    }
    fn nodes_mut(&mut self) -> &mut Vec<Node> {
        &mut self.nodes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    /// The player's UUID as one number.
    pub uuid: u128,
    /// The last known name, for listings.
    pub name: String,
    /// The group shown first; `default` unless changed.
    pub primary_group: String,
    #[serde(default)]
    pub nodes: Vec<Node>,
}

impl User {
    pub fn new(uuid: u128, name: &str, primary_group: &str) -> Self {
        Self {
            uuid,
            name: name.to_owned(),
            primary_group: primary_group.to_ascii_lowercase(),
            nodes: Vec::new(),
        }
    }
}

impl HasNodes for User {
    fn nodes(&self) -> &[Node] {
        &self.nodes
    }
    fn nodes_mut(&mut self) -> &mut Vec<Node> {
        &mut self.nodes
    }
}

/// An ordered ladder of groups to promote and demote along.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub name: String,
    /// Lowest rank first.
    #[serde(default)]
    pub groups: Vec<String>,
}

impl Track {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_ascii_lowercase(),
            groups: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ContextSet;

    #[test]
    fn setting_a_node_replaces_the_same_entry() {
        let mut group = Group::new("Admin");
        assert!(!group.set_node(Node::permission("a.b", true)));
        assert!(group.set_node(Node::permission("a.b", false)));
        assert_eq!(group.nodes.len(), 1);
        assert!(!group.nodes[0].value);
        // The same key in another context is another entry.
        let world = ContextSet {
            world: Some("w".into()),
            ..Default::default()
        };
        assert!(!group.set_node(Node::permission("a.b", true).in_context(world.clone())));
        assert_eq!(group.nodes.len(), 2);
        assert!(group.unset_node("a.b", &world));
        assert!(!group.unset_node("a.b", &world));
    }

    #[test]
    fn weight_and_display_name() {
        let mut group = Group::new("Mod");
        assert_eq!(group.weight(), 0);
        assert_eq!(group.display_name(), "mod");
        group.set_node(Node::weight(40));
        group.set_node(Node::display_name("Moderators"));
        assert_eq!(group.weight(), 40);
        assert_eq!(group.display_name(), "Moderators");
    }

    #[test]
    fn expired_nodes_are_removed() {
        let mut user = User::new(1, "Steve", "Default");
        user.set_node(Node::permission("a", true).expiring_at(10));
        user.set_node(Node::permission("b", true));
        assert_eq!(user.primary_group, "default");
        assert_eq!(user.remove_expired(10), 1);
        assert_eq!(user.nodes.len(), 1);
    }
}
