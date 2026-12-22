//! The permission data model. Pure data and logic: no I/O, no SDK calls.

pub mod duration;
pub mod holder;
pub mod node;
pub mod wildcard;

pub use holder::{Group, HasNodes, Track, User};
pub use node::{ContextSet, Node, NodeKind};
