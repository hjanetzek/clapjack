// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a plugin's rescan of its parameters changed, for the host (CLAPJACK.md "For a host", `#PAR> changed`):
//! - `#PAR> changed all`: the list itself (its ids or their order); `params` gives the new one;
//! - `#PAR> changed info`, then the parameters whose description changed (their `params` lines), then
//!   `#PAR> end N`: a rescan of the info (Surge XT renames its oscillators' parameters after a preset load);
//! - `#PAR> changed text`, the same for the parameters whose value labels changed: a rescan of the text.
//!
//! A rescan that changed nothing prints nothing (a state load reads the parameters again). Main thread.

use crate::tool;
use oscairn_clap_host::Instance;

/// The parameters as last told: (id, `params` line) each, in order, and the rescan counts they were read at
pub struct Seen {
    pub revision: u64,
    pub text: u64,
    pub lines: Vec<(u32, String)>,
}

impl Seen {
    pub fn new(instance: &Instance) -> Seen {
        Seen { revision: instance.revision(), text: instance.text_rescans(), lines: current(instance) }
    }

    /// The lines for what changed since last time (none when nothing did), and the new state remembered
    pub fn report(&mut self, instance: &Instance) -> Vec<String> {
        let (revision, text) = (instance.revision(), instance.text_rescans());
        let kind = if revision != self.revision {
            "info"
        } else if text != self.text {
            "text"
        } else {
            return Vec::new();
        };
        self.revision = revision;
        self.text = text;
        let new = current(instance);
        let lines = changes(kind, &self.lines, &new);
        self.lines = new;
        lines
    }
}

/// The plugin's parameters now, as (id, `params` line)
pub fn current(instance: &Instance) -> Vec<(u32, String)> {
    (0..instance.parameters(|p| p.len())).map(|i| (instance.parameters(|p| p[i].id), tool::param_line(instance, i))).collect()
}

/// What a rescan of `kind` ("info" or "text") changed from `old` to `new`, as `#PAR>` lines
pub fn changes(kind: &str, old: &[(u32, String)], new: &[(u32, String)]) -> Vec<String> {
    if old.len() != new.len() || old.iter().zip(new).any(|(a, b)| a.0 != b.0) {
        return vec!["#PAR> changed all".to_owned()];
    }
    let changed: Vec<&String> = old.iter().zip(new).filter(|(a, b)| a.1 != b.1).map(|(_, b)| &b.1).collect();
    if changed.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!("#PAR> changed {kind}")];
    lines.extend(changed.iter().map(|l| format!("#PAR> {l}")));
    lines.push(format!("#PAR> end {}", changed.len()));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[(u32, &str)]) -> Vec<(u32, String)> {
        items.iter().map(|(id, l)| (*id, l.to_string())).collect()
    }

    #[test]
    fn nothing_changed_says_nothing() {
        let a = list(&[(1, "{a}"), (2, "{b}")]);
        assert!(changes("info", &a, &a).is_empty());
    }

    #[test]
    fn changed_descriptions_come_alone_with_their_count() {
        let a = list(&[(1, "{a}"), (2, "{b}"), (3, "{c}")]);
        let b = list(&[(1, "{a}"), (2, "{B}"), (3, "{C}")]);
        assert_eq!(changes("info", &a, &b), ["#PAR> changed info", "#PAR> {B}", "#PAR> {C}", "#PAR> end 2"]);
        assert_eq!(changes("text", &a, &b)[0], "#PAR> changed text");
    }

    #[test]
    fn another_list_is_all() {
        let a = list(&[(1, "{a}"), (2, "{b}")]);
        assert_eq!(changes("info", &a, &list(&[(1, "{a}")])), ["#PAR> changed all"]);
        assert_eq!(changes("info", &a, &list(&[(2, "{b}"), (1, "{a}")])), ["#PAR> changed all"]);
        assert_eq!(changes("info", &a, &list(&[(1, "{a}"), (3, "{b}")])), ["#PAR> changed all"]);
    }
}
