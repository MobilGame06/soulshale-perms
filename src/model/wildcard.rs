//! Wildcard matching of permission nodes.
//!
//! Rules:
//! * a wildcard is `*` (everything) or `a.b.*` (everything below `a.b`, and `a.b` itself);
//! * nodes are compared lower-case (ASCII);
//! * [`covering_wildcards`]`("a.b.c")` returns the wildcard keys that cover the node from the
//!   most specific to the least: `["a.b.c.*", "a.b.*", "a.*", "*"]`. The node itself followed
//!   by `.*` is included because `x.*` covers `x`;
//! * `covering_wildcards("*")` is `["*"]`, and a wildcard input yields itself followed by the
//!   broader wildcards (`"a.b.*"` gives `["a.b.*", "a.*", "*"]`);
//! * an empty string has no covering wildcards (`[]`);
//! * a node with an empty segment (leading, trailing or doubled dot, e.g. `.a`, `a.`, `a..b`)
//!   is malformed: only the global `*` covers it, so the result is `["*"]`.

/// The wildcard keys that cover `node`, most specific first.
pub fn covering_wildcards(node: &str) -> Vec<String> {
    let node = node.to_ascii_lowercase();
    if node.is_empty() {
        return Vec::new();
    }
    if node == "*" || node.split('.').any(str::is_empty) {
        return vec!["*".to_owned()];
    }
    // A wildcard `a.b.*` is covered by itself and by everything above its base.
    let base = node.strip_suffix(".*");
    let mut result = Vec::new();
    if base.is_none() {
        result.push(format!("{node}.*"));
    }
    let mut rest = base.unwrap_or(&node);
    if base.is_some() {
        result.push(node.clone());
    }
    while let Some(index) = rest.rfind('.') {
        rest = &rest[..index];
        result.push(format!("{rest}.*"));
    }
    result.push("*".to_owned());
    result
}

/// Whether `key` is a wildcard (`*` or ends in `.*`).
pub fn is_wildcard(key: &str) -> bool {
    key == "*" || key.ends_with(".*")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(node: &str) -> Vec<String> {
        covering_wildcards(node)
    }

    #[test]
    fn three_segments_list_every_wildcard() {
        assert_eq!(cover("a.b.c"), ["a.b.c.*", "a.b.*", "a.*", "*"]);
    }

    #[test]
    fn single_segment() {
        assert_eq!(cover("a"), ["a.*", "*"]);
    }

    #[test]
    fn global_wildcard_is_only_itself() {
        assert_eq!(cover("*"), ["*"]);
    }

    #[test]
    fn empty_has_no_wildcards() {
        assert!(cover("").is_empty());
    }

    #[test]
    fn malformed_nodes_are_only_covered_globally() {
        assert_eq!(cover(".a"), ["*"]);
        assert_eq!(cover("a."), ["*"]);
        assert_eq!(cover("a..b"), ["*"]);
        assert_eq!(cover("."), ["*"]);
    }

    #[test]
    fn wildcard_input_lists_itself_and_broader() {
        assert_eq!(cover("a.b.*"), ["a.b.*", "a.*", "*"]);
        assert_eq!(cover("a.*"), ["a.*", "*"]);
    }

    #[test]
    fn input_is_lower_cased() {
        assert_eq!(cover("A.B"), ["a.b.*", "a.*", "*"]);
    }

    #[test]
    fn is_wildcard_detects_both_forms() {
        assert!(is_wildcard("*"));
        assert!(is_wildcard("a.*"));
        assert!(is_wildcard("a.b.*"));
    }

    #[test]
    fn is_wildcard_rejects_plain_keys() {
        assert!(!is_wildcard(""));
        assert!(!is_wildcard("a.b"));
        assert!(!is_wildcard("a*"));
        assert!(!is_wildcard("*.a"));
        assert!(!is_wildcard("a.*.b"));
    }
}
