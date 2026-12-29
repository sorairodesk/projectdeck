//! 確認への答えの組み立て（#90）。`accept` は、確認を使う版の行から作った札がなければ書けない。

#![cfg(unix)]

use serde_json::json;

use super::launch_inputs::{Approvals, KnownVersion};
use crate::approval::RpcId;

/// `accept` を組み立ててよい印。中身を作れるのは、このファイルだけ。
#[derive(Debug, Clone, Copy)]
pub(super) struct AcceptPass(());

impl AcceptPass {
    pub(super) fn of(known: &KnownVersion) -> Option<Self> {
        matches!(known.approvals, Approvals::Asked).then_some(Self(()))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Decision {
    Accept(AcceptPass),
    Decline,
    Cancel,
}

pub(super) fn rpc_reply(rpc: &RpcId, decision: Decision) -> String {
    let decision = match decision {
        Decision::Accept(_) => "accept",
        Decision::Decline => "decline",
        Decision::Cancel => "cancel",
    };
    json!({ "id": rpc.to_value(), "result": { "decision": decision } }).to_string()
}

#[cfg(test)]
mod tests {
    use super::super::KNOWN_VERSIONS;
    use super::super::launch_inputs::tests::{KNOWN, NEVER};
    use super::*;

    /// 本物の版の行は、どれも確認を使わない。使う行を足すなら、隔離の設計（段3）から見直す。
    #[test]
    fn no_real_version_can_accept() {
        let accepts = |rows: &[KnownVersion]| rows.iter().any(|row| AcceptPass::of(row).is_some());
        assert!(accepts(&[NEVER, KNOWN]));
        assert!(!accepts(&[NEVER]));
        assert!(!accepts(KNOWN_VERSIONS));
    }

    /// 確認を使わない版の行を足すときは、始める前の説明（`START_NOTES`）を先に直す。
    #[test]
    fn the_start_notes_match_versions_without_approvals() {
        let screen = include_str!("../../../deck-web/src/codex.rs");
        let stale = |rows: &[KnownVersion], notes: &str| {
            let old = ["1つずつ確認が出ます", "確認に10分答えないと"];
            rows.iter().any(|row| row.profile().is_some())
                && old.iter().any(|old| notes.contains(old))
        };
        assert!(stale(&[KNOWN, NEVER], "確認に10分答えないと、断ります"));
        assert!(!stale(&[KNOWN], "確認に10分答えないと、断ります"));
        assert!(!stale(KNOWN_VERSIONS, screen));
        // 版の表が空でも、画面の文は確認を言わない。行を足しても古くならない。
        assert!(!stale(&[KNOWN], screen));
    }
}
