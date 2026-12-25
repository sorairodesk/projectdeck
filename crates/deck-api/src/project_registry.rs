//! 画面から企画を足す・外すところ（#419）。
//!
//! 足した企画は `<data_dir>/projects.json` に残り、起動し直さずに看板へ出る。設定のファイル（`config.json`）の
//! 企画は変えられず、同じ ID か同じリポジトリがあれば設定のファイルが勝つ。
//!
//! 確かめる・足す・clone を用意する・外すのは Deck の画面を開いている人だけで、[`crate::SCREEN_HEADER`] が要る。今は Web 版だけが
//! 使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{IssueNumber, ProjectId, RepoRef, Timestamp};

/// パス。足す・外すの応答は、そのあとの [`ProjectRegistry`]。
pub mod project_registry_paths {
    /// 足した企画の一覧（`GET`）と、足す（`POST`、本文は [`super::AddProjectRequest`]）。
    pub const PROJECT_REGISTRY: &str = "/v2/project-registry";
    /// 足す前に確かめる（`POST`、本文は [`super::CheckProjectRequest`]、応答は [`super::ProjectCheck`]）。
    /// 何も書かない。
    pub const CHECK: &str = "/v2/project-registry/check";
    /// 手元の clone の用意を始めるか、失敗したものをやり直す（`POST`、本文は [`super::CloneProjectRequest`]）。
    pub const CLONE: &str = "/v2/project-registry/clone";
    /// 外す（`POST`、本文は [`super::RemoveProjectRequest`]）。
    pub const REMOVE: &str = "/v2/project-registry/remove";
}

/// この口での [`crate::SCREEN_HEADER`] の値。
pub const PROJECT_REGISTRY_SCREEN: &str = "project-registry";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectRegistry {
    /// 画面から足した企画（足した順）。外した企画も入る。
    pub projects: Vec<RegisteredProject>,
    /// 設定のファイルの企画。
    pub config_projects: Vec<ProjectId>,
    /// `projects.json` にあるが、使っていない件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused: Vec<UnusedProject>,
    /// `projects.json` を読めないわけ。直すまで足せない（起動したときから読めなければ、設定のファイルの企画だけで
    /// 動いている）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
    /// この相手には足せないわけ。足せるなら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
}

/// 画面から足した企画1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisteredProject {
    pub id: ProjectId,
    pub name: String,
    pub repos: Vec<RepoRef>,
    /// 作業を始める起点で、PR の向き先になる枝。GitHub の既定の枝なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    pub added_at: Timestamp,
    /// 外した時刻。使っていれば省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<Timestamp>,
    /// 手元の clone があり、作業を始められるか。`false` なら、看板・Idea・会話だけを使える。
    pub startable: bool,
    /// Deck が用意する clone の様子。用意しない企画（看板だけのものと、設定のファイルに clone の場所があるもの）では
    /// 省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone: Option<ProjectClone>,
}

/// Deck が用意する、企画の手元の clone。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectClone {
    pub state: ProjectCloneState,
    /// 用意できなかったわけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// サービスの PC での場所。まだなければ省く。企画を外しても残る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 別の clone の作業フォルダが残っていて、作業を始められない Issue。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stuck_issues: Vec<IssueNumber>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCloneState {
    /// まだ始めていない。
    Missing,
    /// ほかの clone が終わるのを待っている。
    Queued,
    Cloning,
    Ready,
    /// 用意できなかった。もう一度始めると、初めからやり直す。
    Failed,
}

/// 使っていない件と、そのわけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnusedProject {
    /// 読めなければ空。
    pub id: String,
    pub reason: String,
    /// 設定のファイルの企画が勝ったため（書き間違いではない）。
    pub config_wins: bool,
    /// 前に Deck が用意した clone の場所。設定のファイルの `repos` に書くと、これまでの作業フォルダをそのまま使える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckProjectRequest {
    /// `owner/name` か GitHub の URL。
    pub repo: String,
    /// 作業を始める起点の枝。省くか空なら、GitHub の既定の枝。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// 確かめた結果。`refusals` が空なら、`suggested` の値で足せる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectCheck {
    /// 読んだ GitHub の名義。足すときに [`AddProjectRequest::expected_login`] で返す。
    pub login: String,
    /// 見つからなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<CheckedRepo>,
    /// おすすめの ID と名前。ほかの企画が持っているなど、足しようがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested: Option<SuggestedProject>,
    /// 既定の枝と違う起点の枝（[`CheckProjectRequest::base`]）。既定の枝なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// 足せないわけ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<String>,
    /// 足せるが、知っておくこと。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckedRepo {
    /// GitHub の今の書き方。名前が変わっていれば、新しい名前。
    pub repo: RepoRef,
    pub private: bool,
    /// 空のリポジトリでは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_kib: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedProject {
    pub id: ProjectId,
    pub name: String,
    /// 前にあった企画の続きになる。ID は変えられない（名前は変えられる）。
    pub resumes: bool,
}

/// 企画を足す。同じ中身をもう一度送ると、足りない所だけを進めて、同じ応答を返す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddProjectRequest {
    /// 後から変えられない。
    pub id: ProjectId,
    pub name: String,
    /// `owner/name` か GitHub の URL。
    pub repo: String,
    /// 確かめたときの名義（[`ProjectCheck::login`]）。今の名義と違えば断る。
    pub expected_login: String,
    /// 作業を始められるよう、Deck が手元の clone を用意する。省くと看板だけで、あとから
    /// [`project_registry_paths::CLONE`] で用意できる。設定のファイルに clone の場所があれば、それを使う。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clone: bool,
    /// 作業を始める起点の枝。省くか空なら、GitHub の既定の枝。あとから変えるには、外して足し直す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// 足してある企画の、手元の clone を用意する。用意してあるか、している途中なら、今の様子を返すだけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloneProjectRequest {
    pub id: ProjectId,
    /// まだ決めていない、作業を始める起点の枝。省けば今のまま。もう決めてあれば、違う枝は断る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// 企画を外す。企画・Track・書類・手元の clone は残り、同じ ID とリポジトリで足すと続きになる。もう外してあれば、
/// 足りない所だけを進めて、同じ応答を返す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveProjectRequest {
    pub id: ProjectId,
}
