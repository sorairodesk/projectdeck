//! 外部 PR の一覧（`GET /v2/external-prs`、#319）：開いている PR のうち、Deck の自動の流れ（独立レビュー・
//! 自動でキューに入れる）に入れない PR と、その理由。取り込むかは利用者が決める。
//!
//! 公開のリポジトリでは誰でも fork から PR を出せる。**題・作者・ブランチの名前は外の人が書ける文字なので、
//! エージェントに渡さない。** このためルートを [`crate::Route`] に入れず、MCP（統括 bot・Duet・窓口）の
//! 道具も、作業セッションが使える `deck-cli` のコマンドも作らない。画面は飾りのない文字として出す。
//!
//! 読むだけの口で、取り込む操作は今ある [`crate::MergeQueueRoute::EnqueuePr`] と Track の API を使う。
//! 使うのは Web の看板だけなので、Swift に書き出さない（typeshare なし）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{IssueNumber, PrState, ProjectId, RepoRef, Timestamp};

/// 外部 PR の一覧を返す口（問い合わせは [`ExternalPrQuery`]、応答は [`ExternalPrList`]）。
pub const EXTERNAL_PRS_PATH: &str = "/v2/external-prs";

/// [`EXTERNAL_PRS_PATH`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPrQuery {
    /// この企画のリポジトリだけ。省くと全部の企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// [`EXTERNAL_PRS_PATH`] の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPrList {
    /// マージキューを設定したリポジトリごと（設定の順）。設定がなければ空。
    pub repos: Vec<ExternalPrRepo>,
}

/// リポジトリ1つの外部 PR。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPrRepo {
    pub project: ProjectId,
    pub repo: RepoRef,
    /// マージキューの merge 先のブランチ。これと違うブランチ向けの PR は、利用者でもキューに入れられない。
    pub queue_base: String,
    /// `prs` を GitHub から読んだ時刻。まだ一度も読めていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<Timestamp>,
    /// fork から出たものを先に、その中では番号の大きいものから。
    pub prs: Vec<ExternalPr>,
    /// 開いている PR が、1回に読む数に届いた。ここに出ていない外部 PR があるかもしれない。
    pub more: bool,
    /// 最後の読み取りが失敗したときの理由。あるときの `prs` は前に読めたもので、空でも「外部 PR は
    /// ない」とは言えない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 外部 PR 1つ。`title`・`author`・`base`・`head_branch`・`reason` からは、見えない文字と向きを変える文字を
/// 除いてある。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPr {
    pub number: IssueNumber,
    pub title: String,
    /// PR を出した GitHub のアカウント（login）。アカウントが消えていれば空。
    pub author: String,
    /// GitHub の PR のページ。
    pub url: String,
    /// `open` か `draft`。
    pub state: PrState,
    /// merge する先のブランチ。
    pub base: String,
    pub head_branch: String,
    pub head_sha: String,
    /// head のブランチが、このリポジトリの外（fork、または消えた fork）にある。`true` の PR は、利用者でも
    /// キューに入れられない（中身を確かめて GitHub で merge する）。
    pub from_fork: bool,
    /// GitHub の自動マージが有効。Deck の自動の流れには入らなくても、必須の検査が通れば GitHub が merge
    /// する。
    pub auto_merge: bool,
    /// 自動の流れに入れない理由。
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repo_that_was_never_read_says_so() {
        let repo = ExternalPrRepo {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            queue_base: "develop".into(),
            fetched_at: None,
            prs: Vec::new(),
            more: false,
            error: Some("読めない".into()),
        };
        let json = serde_json::json!({
            "project": "p",
            "repo": { "owner": "o", "name": "r" },
            "queue_base": "develop",
            "prs": [],
            "more": false,
            "error": "読めない",
        });
        assert_eq!(serde_json::to_value(&repo).unwrap(), json);
        assert_eq!(
            serde_json::from_value::<ExternalPrRepo>(json).unwrap(),
            repo
        );
    }
}
