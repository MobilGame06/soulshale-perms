//! Wildcard matching of permission nodes.
//!
//! Contract (implemented by task T1.2 together with `resolve::effective`):
//! * a wildcard is `*` (everything) or `a.b.*` (everything below `a.b`, and `a.b` itself);
//! * nodes are compared lower-case;
//! * `prefixes("a.b.c")` returns the wildcard keys that could cover it from the most
//!   specific to the least: `["a.b.c.*", "a.b.*", "a.*", "*"]` without the first entry for
//!   the node itself being a wildcard base (so `a.b.c` yields `a.b.*`, `a.*`, `*`
//!   and also `a.b.c.*`, because `x.*` covers `x`).

/// The wildcard keys that cover `node`, most specific first.
pub fn covering_wildcards(_node: &str) -> Vec<String> {
    todo!("T1.2")
}

/// Whether `key` is a wildcard (`*` or ends in `.*`).
pub fn is_wildcard(_key: &str) -> bool {
    todo!("T1.2")
}
