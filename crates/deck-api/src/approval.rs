//! 企画の dot の書き込みの、承認の設定（`POST /v2/dot-approvals`）。
//!
//! 企画ごと、書き込みの種類ごとに「自動」と「手動」を選ぶ。「自動」は dot に頼まれたその場で行う。
//! 設定を保存していない種類は「自動」である。サービスは、新しく取り込んだ企画に
//! [`DotApproval::for_new_project`] を保存する。「手動」では権限の確認（[`crate::AttentionKind::Permission`]）の判断待ちを出し、利用者が
//! 許可したときに、見せた内容のとおりに行う。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId};

/// dot の書き込みの種類。
#[typeshare]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DotWriteKind {
    /// Track を作る。
    CreateTrack,
    /// Track の列を動かす。
    MoveTrack,
    /// 作業用のセッションを始める。
    StartSession,
    /// セッションに送る。
    SendMessage,
}

impl DotWriteKind {
    pub const ALL: [DotWriteKind; 4] = [
        DotWriteKind::CreateTrack,
        DotWriteKind::MoveTrack,
        DotWriteKind::StartSession,
        DotWriteKind::SendMessage,
    ];

    /// リスクの段階。Track を作る・動かすのは Deck の中の変更で、戻せる。作業を始める・セッションに
    /// 送るのは、エージェントが動き出して戻せないので `irreversible`。dot の書き込みの承認は利用者が
    /// 決めるもので、段階は判断待ちに添えるだけにし、設定にかかわらず自動では許可しない。
    pub fn risk(self) -> crate::RiskTier {
        match self {
            DotWriteKind::CreateTrack | DotWriteKind::MoveTrack => crate::RiskTier::ReversibleWrite,
            DotWriteKind::StartSession | DotWriteKind::SendMessage => crate::RiskTier::Irreversible,
        }
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            DotWriteKind::CreateTrack => "Track を作る",
            DotWriteKind::MoveTrack => "Track を動かす",
            DotWriteKind::StartSession => "作業を始める",
            DotWriteKind::SendMessage => "セッションに送る",
        }
    }
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Auto,
    Manual,
}

/// 1つの企画の設定。`manual` にない種類は「自動」。`manual` が空の値は、すべて「自動」に戻したことを
/// 表し、スナップショットの一覧には入らない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DotApproval {
    pub project: ProjectId,
    /// 「手動」にした種類。[`DotWriteKind::ALL`] の順で、同じものは2つ入らない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual: Vec<DotWriteKind>,
}

impl DotApproval {
    /// 新しい企画の既定。利用者の指示なしに作業が始まったり指示が送られたりしないように、
    /// 作業の開始と送信を「手動」にする。
    pub fn for_new_project(project: ProjectId) -> Self {
        Self {
            project,
            manual: vec![DotWriteKind::StartSession, DotWriteKind::SendMessage],
        }
    }

    pub fn mode(&self, kind: DotWriteKind) -> ApprovalMode {
        if self.manual.contains(&kind) {
            ApprovalMode::Manual
        } else {
            ApprovalMode::Auto
        }
    }

    /// `kind` を `mode` にした設定。
    pub fn with(&self, kind: DotWriteKind, mode: ApprovalMode) -> Self {
        Self {
            project: self.project.clone(),
            manual: DotWriteKind::ALL
                .into_iter()
                .filter(|other| {
                    if *other == kind {
                        mode == ApprovalMode::Manual
                    } else {
                        self.manual.contains(other)
                    }
                })
                .collect(),
        }
    }
}

/// 企画の1種類の書き込みの承認を変える（`POST /v2/dot-approvals`）。
/// 画面で変えるための操作で、統括エージェント向けの窓口には出さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetDotApprovalRequest {
    pub project: ProjectId,
    pub kind: DotWriteKind,
    pub mode: ApprovalMode,
    pub idempotency_key: IdempotencyKey,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_auto_and_manual_kinds_keep_a_fixed_order() {
        let all_auto = DotApproval {
            project: ProjectId("p".into()),
            manual: Vec::new(),
        };
        assert_eq!(all_auto.mode(DotWriteKind::CreateTrack), ApprovalMode::Auto);
        let some = all_auto
            .with(DotWriteKind::SendMessage, ApprovalMode::Manual)
            .with(DotWriteKind::CreateTrack, ApprovalMode::Manual)
            .with(DotWriteKind::CreateTrack, ApprovalMode::Manual);
        assert_eq!(
            some.manual,
            [DotWriteKind::CreateTrack, DotWriteKind::SendMessage]
        );
        assert_eq!(
            some.with(DotWriteKind::CreateTrack, ApprovalMode::Auto)
                .manual,
            [DotWriteKind::SendMessage]
        );
    }
}
