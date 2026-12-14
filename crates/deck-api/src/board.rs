//! GitHub の看板と Deck の Track のずれ（`GET /v2/board/drift`）。復旧で、管理者が見て選んで
//! 取り込むための一覧（#299、`docs/github.md`）。
//!
//! 管理者の道具（`deck-cli board`）だけが使うので、Swift の型（typeshare）と、Swift の準拠テストが読む
//! Schema・見本（`schema/api/`、`tests/fixtures/api/`）は作らない（`send_queue.rs` の型と同じ）。見本は
//! `crates/deck-cli/tests/fixtures/board_drift_list.json`。ルートは [`crate::ProjectRoute`] に入れる。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Column, GitHubItem, ProjectId, Timestamp, TrackId};

/// GitHub のどこから見た列か。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardDriftSource {
    /// GitHub Projects の Status。
    Status,
    /// 採用のラベル（掲示板の `adopted_label`、省くと「採用」）。付いていれば Todo と見る。
    AdoptedLabel,
}

/// ずれを示す GitHub の項目1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardDriftItem {
    pub item: GitHubItem,
    pub source: BoardDriftSource,
}

/// Track 1つの、GitHub から見た列1つ分のずれ。Track の項目が別々の列を示せば、列ごとに1件になる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardDrift {
    pub track: TrackId,
    pub project: ProjectId,
    pub title: String,
    /// Deck の Track の今の列。
    pub column: Column,
    /// GitHub から見た列。取り込むと Track をこの列にする（`POST /v2/tracks/{track}` の `column`）。
    pub github: Column,
    /// この列を示す項目。
    pub items: Vec<BoardDriftItem>,
}

/// ずれの一覧。Deck は GitHub の値で Track を動かさないので、ここに出たものは管理者が選んで
/// 取り込む。GitHub の Done と Done の Track は出さない（Done は Issue の close・PR のマージを
/// 取得して Deck が動かす）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardDriftList {
    /// 企画の ID、Track の ID、GitHub の列の順。
    pub drifts: Vec<BoardDrift>,
    /// サービスが起動してから、最後にすべての Project の Status を取得できた時刻。まだなら省く。
    /// 省いていても、前に保存した Status は一覧に使う。この時刻より後に GitHub で変えた Status は
    /// 入っていない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<Timestamp>,
}
