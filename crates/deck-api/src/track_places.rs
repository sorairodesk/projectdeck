//! Track の場所（`GET /v2/track-places`、#488 の1段目）：Track の作業がどの端末のどの worktree と
//! ブランチにあり、どの PR になっているか。
//!
//! Track の型には欄を足さず、Track の ID で引く別の応答にする。企画をまとめて引けるので、画面は
//! カードの数だけ要求を送らなくてよい。
//!
//! worktree・ブランチ・PR は、別々の一覧で返す。1つの作業に1つの worktree とブランチ、が崩れた Track
//! （やり直して2つ目の worktree ができた、別のブランチから PR が出た、など）も、あるものを全部返すため。
//! つながりは、ブランチの（`repo`、名前）で分かる（[`TrackWorktree::branch`]・[`TrackPullRequest::branch`]）。
//!
//! 今は Web 版と CLI だけが使うので、Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない。dot と窓口（MCP）には出さない。worktree の絶対パスは、セッションの応答では伏せている値
//! （[`crate::AgentSession::cwd`]）で、画面から開くために、この応答にだけ入れる。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{HostId, IssueNumber, PrState, ProjectId, RepoRef, SessionId, Timestamp, TrackId};

/// Track の場所を返す口（問い合わせは [`TrackPlacesQuery`]、応答は [`TrackPlacesList`]）。
pub const TRACK_PLACES_PATH: &str = "/v2/track-places";

/// [`TRACK_PLACES_PATH`] の問い合わせ。どちらも省くと、全部の企画の Track。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPlacesQuery {
    /// この企画の Track だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// この Track だけ。ない Track（しまったものを含む）は `not_found`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
}

/// [`TRACK_PLACES_PATH`] の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPlacesList {
    /// 調べた時刻。
    pub generated_at: Timestamp,
    /// Track を作った順。worktree も PR もない Track（まだ始めていない作業）は入らない。
    pub items: Vec<TrackPlaces>,
}

/// Track 1つの場所。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPlaces {
    pub track: TrackId,
    pub project: ProjectId,
    pub title: String,
    /// 作業のセッションの worktree。新しく始めたセッションのものから。同じ worktree は1つにまとめる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<TrackWorktree>,
    /// worktree と PR のブランチ（同じものは1つ）。worktree のもの、PR のものの順。fork から出た PR の
    /// ブランチは、このリポジトリにないので入れない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<TrackBranch>,
    /// つないだ PR。開いているもの、番号の大きいものの順。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<TrackPullRequest>,
}

/// Track の作業の worktree 1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackWorktree {
    /// worktree のある端末。
    pub host: HostId,
    /// 設定（`devices`）にある端末なら、その名前。サービスの PC と、設定にない端末では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    /// `host` の上の絶対パス。
    pub path: String,
    pub state: WorktreeState,
    /// どのリポジトリの worktree か（小文字）。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    /// 今 checkout しているブランチ。`present` で省かれていれば、ブランチの上にいない（detached HEAD）。
    /// ほかの状態で省かれていれば、分からない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// `git worktree add` で作ったものではなく、clone の本体（ほかの作業もブランチを切り替えて使う）。
    /// そのブランチは、この Track のものとは限らないので [`TrackPlaces::branches`] に入れない。
    #[serde(default)]
    pub main: bool,
    /// この worktree で動いた、この Track の作業のセッション。新しく始めた順。
    pub sessions: Vec<SessionId>,
}

/// worktree が今どうなっているか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeState {
    /// サービスの PC にある。
    Present,
    /// もう片付いている（フォルダがない）。`path` は、一覧に残っていなければセッションの作業フォルダ。
    Removed,
    /// サービスの PC ではない端末（SSH の先など）にある。まだあるかは確かめない。
    Remote,
    /// サービスの PC にフォルダはあるが、設定にある clone の worktree として読めなかった（ほかの clone
    /// のもの、git の worktree でないもの、git が時間内に答えなかったとき）。
    Unread,
}

/// Track の作業のブランチ1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackBranch {
    /// ブランチのあるリポジトリ（小文字）。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    pub name: String,
    pub push: BranchPush,
    /// GitHub のブランチのページ。`pushed` で、リポジトリが分かるときだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// ブランチが GitHub にあるか。GitHub には聞かず、開いている PR と、手元の clone が最後に見た origin
/// から決める（GitHub で消したブランチは、clone が片付けるまで `pushed` に見える）。
///
/// 値の順（あとのものほど強い）は、同じブランチを worktree と PR の両方から見たときに選ぶ順。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BranchPush {
    /// push していない。
    NotPushed,
    /// 分からない（閉じた・merge した PR のブランチで、もう消したかもしれない。手元の clone を読めない。
    /// clone の origin が、作業の Issue のリポジトリと違う）。
    Unknown,
    /// push してある。まだ push していないコミットが手元にあるかは見ない。
    Pushed,
}

/// Track につないだ PR 1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPullRequest {
    /// PR のあるリポジトリ（小文字）。
    pub repo: RepoRef,
    pub number: IssueNumber,
    pub url: String,
    /// まだ取得していない PR では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PrState>,
    /// head のブランチ。取得元が読めなかったときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// head のブランチが、このリポジトリの外（fork）にある。
    #[serde(default)]
    pub from_fork: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_push_seen_from_either_side_wins() {
        assert!(BranchPush::Pushed > BranchPush::Unknown);
        assert!(BranchPush::Unknown > BranchPush::NotPushed);
    }

    #[test]
    fn missing_parts_are_left_out() {
        let places = TrackPlaces {
            track: TrackId("t1".into()),
            project: ProjectId("deck".into()),
            title: "題".into(),
            worktrees: vec![TrackWorktree {
                host: HostId("mac".into()),
                host_name: None,
                path: "/w/issue-1".into(),
                state: WorktreeState::Remote,
                repo: None,
                branch: None,
                main: false,
                sessions: vec![SessionId("s1".into())],
            }],
            branches: Vec::new(),
            prs: Vec::new(),
        };
        let json = serde_json::json!({
            "track": "t1",
            "project": "deck",
            "title": "題",
            "worktrees": [{
                "host": "mac",
                "path": "/w/issue-1",
                "state": "remote",
                "main": false,
                "sessions": ["s1"],
            }],
        });
        assert_eq!(serde_json::to_value(&places).unwrap(), json);
        assert_eq!(serde_json::from_value::<TrackPlaces>(json).unwrap(), places);
    }
}
