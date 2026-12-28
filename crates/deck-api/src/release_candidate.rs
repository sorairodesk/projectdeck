//! main へ入れる前の材料と、それを見て main への PR を作るかの判断待ち（#252）。
//!
//! - 頼まれたときだけ集める（`POST`）。裏で集め、できたら判断待ちを1つ開く。Deck が自分から集めることはない。
//! - 判断待ちで「作る」を選ぶと、材料を集めたコミットから Draft の PR を作る。merge はしない。main へ
//!   入れるのは、利用者が GitHub で行う。
//! - 材料には PR の題と本文の行が入る。判断待ちの文には入れず（エージェントも読むため）、数だけを書く。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない。パスは [`release_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AttentionId, ProjectId, RepoRef, Timestamp};

/// パス。
pub mod release_paths {
    /// 企画の材料の一覧（`GET`、`?project=…`）と、集め始める（`POST`、本文は
    /// [`super::StartReleaseRequest`]）。応答はどちらも [`super::ReleaseList`]。
    pub const RELEASE_CANDIDATES: &str = "/v2/release-candidates";
    /// 材料の全部（`GET`、`?id=…`）。応答は [`super::ReleaseMaterialText`]。
    pub const RELEASE_MATERIAL: &str = "/v2/release-candidates/material";
}

/// `GET /v2/release-candidates` の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseQuery {
    pub project: ProjectId,
}

/// `POST /v2/release-candidates` の本文。裏で集めるので、応答は始めた時点の一覧。同じリポジトリでもう
/// 集めているか、前の材料の PR をこれから作るところなら `Conflict`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartReleaseRequest {
    pub project: ProjectId,
    /// 企画のリポジトリが1つなら省ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
}

/// `GET /v2/release-candidates/material` の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseMaterialQuery {
    pub id: AttentionId,
}

/// 材料の全部。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseMaterialText {
    pub id: AttentionId,
    /// Markdown。
    pub markdown: String,
}

/// 企画の、main へ入れられるリポジトリ（マージキューを設定したもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseList {
    pub project: ProjectId,
    pub repos: Vec<ReleaseRepo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseRepo {
    pub repo: RepoRef,
    /// main へ入れるブランチ（マージキューの merge 先）。
    pub head: String,
    /// いちばん新しい1回の集め方。Deck を起動し直すと消える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<ReleaseRun>,
    /// いちばん新しい材料。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<ReleaseCandidate>,
}

/// 材料を集める1回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseRun {
    pub started_at: Timestamp,
    /// なければ、まだ集めている。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ReleaseRun {
    pub fn running(&self) -> bool {
        self.finished_at.is_none()
    }
}

/// 集めた材料1つと、その判断待ちのその後。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseCandidate {
    /// 判断待ちの ID。
    pub id: AttentionId,
    /// 入れる先のブランチと、材料を集めたときのコミット。
    pub base: String,
    pub base_sha: String,
    /// 入れるもののコミット。PR はここから作るので、あとから develop に入ったものは混ざらない。
    pub head_sha: String,
    pub made_at: Timestamp,
    pub counts: ReleaseCounts,
    pub state: ReleaseState,
    /// 作った PR。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<ReleasePrLink>,
    /// PR を作れなかった理由（`failed` と、やり直している間の `creating`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 材料の数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseCounts {
    /// main にまだないコミットと PR。
    pub commits: u32,
    pub prs: u32,
    /// 本文に「確かめていない」「main の前に」などと書いた PR とコミット。
    pub to_check: u32,
    /// 要るかどうかを読み取れない行のある PR とコミット。
    pub unsure: u32,
    /// 読めなかったもの。0 でなければ、材料は欠けている。
    pub unread: u32,
    /// 必須の検査の結果。空なら読めなかった。
    #[serde(default)]
    pub checks: Vec<ReleaseCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseCheck {
    pub name: String,
    /// GitHub の結果の名前（`success`・`failure` など）。まだ終わっていなければ `running`、なければ `missing`。
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleasePrLink {
    pub number: u32,
    pub url: String,
}

/// 材料の今の段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    /// 利用者の答えを待っている。
    Waiting,
    /// 「作る」と答えたので、PR を作っている。
    Creating,
    /// Draft の PR を作った。
    Created,
    /// 作らないと答えたか、新しい材料に替わった。
    Declined,
    /// PR を作れなかった。もう一度、材料から集める。
    Failed,
}
