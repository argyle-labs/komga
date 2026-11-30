//! Execute-plan helpers for this plugin's mutating tools.

use std::collections::BTreeSet;

/// Split the operator's confirmed ids against the current plan:
/// `(act_on, dropped)`. Confirmed ids no longer in the plan are reported,
/// never acted on.
pub fn intersect(confirmed: &[String], current: &[String]) -> (Vec<String>, Vec<String>) {
    let now: BTreeSet<&str> = current.iter().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    let mut act = Vec::new();
    let mut dropped = Vec::new();
    for item in confirmed {
        if !seen.insert(item.as_str()) {
            continue;
        }
        if now.contains(item.as_str()) {
            act.push(item.clone());
        } else {
            dropped.push(item.clone());
        }
    }
    (act, dropped)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersect_acts_only_on_confirmed_ids_still_planned() {
        let confirmed = vec!["a".to_string(), "b".to_string(), "a".to_string()];
        let current = vec!["b".to_string(), "c".to_string()];
        let (act, dropped) = intersect(&confirmed, &current);
        assert_eq!(act, vec!["b"]);
        assert_eq!(dropped, vec!["a"]);
    }
}
