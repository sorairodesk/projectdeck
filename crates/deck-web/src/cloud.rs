//! クラウド接続の、サービスの応答の形と画面の文言。ブラウザなしで試験できる。
//!
//! 管理の道（`/v2/cloud`）は `deck_api::Route` の外にあり、`deck-service` が JSON をそのまま返すので、
//! 型はここに置く（Swift の型は作らない）。

use deck_api::{Column, Timestamp, TrackCard, TrackId};
use serde::{Deserialize, Serialize};

use crate::cards;

/// クラウドのエージェントが Track ごとに読めるもの（`deck-service` の `CloudReads` と同じ形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CloudReads {
    pub work: bool,
    pub track_docs: bool,
    pub project_docs: bool,
}

/// クラウド接続のトークンの有無。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CloudToken {
    pub set: bool,
    #[serde(default)]
    pub created_at: Option<Timestamp>,
}

/// 「クラウドで動かす」の印が付いた Track。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CloudTrack {
    pub track: TrackId,
    #[serde(default)]
    pub title: Option<String>,
    pub open: bool,
    pub reads: CloudReads,
    #[serde(default)]
    pub last_seen: Option<Timestamp>,
}

/// Muse の掲示板の様子。設定がなければ `enabled` が `false`。
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct BoardStatus {
    pub enabled: bool,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub token: Option<CloudToken>,
    #[serde(default)]
    pub writes_last_hour: u32,
    #[serde(default)]
    pub writes_per_hour: u32,
    #[serde(default)]
    pub confirmed: Option<u32>,
}

/// クラウド接続の様子（`GET /v2/cloud`）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CloudStatus {
    pub enabled: bool,
    #[serde(default)]
    pub token: Option<CloudToken>,
    #[serde(default)]
    pub tracks: Vec<CloudTrack>,
    #[serde(default)]
    pub board: Option<BoardStatus>,
}

impl CloudStatus {
    /// 掲示板を設定しているか。
    pub fn board_enabled(&self) -> bool {
        self.board.as_ref().is_some_and(|board| board.enabled)
    }

    /// 掲示板のトークンがあるか。
    pub fn board_token_set(&self) -> bool {
        self.board
            .as_ref()
            .and_then(|board| board.token.as_ref())
            .is_some_and(|token| token.set)
    }
}

/// 作り直したトークン。値はこの応答でだけ届く。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewCloudToken {
    pub token: String,
}

/// トークンの行。
pub fn token_line(status: &CloudStatus, now: Timestamp, offset: i64) -> String {
    match status.token.as_ref() {
        Some(token) if token.set => match token.created_at {
            Some(at) => format!("トークン：あり（{} に作成）", cards::clock(at, now, offset)),
            None => "トークン：あり".to_owned(),
        },
        _ => "トークン：なし（クラウドからは使えない）".to_owned(),
    }
}

/// 掲示板の行。リポジトリ、トークンの有無、この1時間の書き込み。
pub fn board_line(board: &BoardStatus, now: Timestamp, offset: i64) -> String {
    let repo = board.repo.as_deref().unwrap_or("-");
    let token = match board.token.as_ref() {
        Some(token) if token.set => match token.created_at {
            Some(at) => format!("トークンあり（{} に作成）", cards::clock(at, now, offset)),
            None => "トークンあり".to_owned(),
        },
        _ => "トークンなし（Muse からは使えない）".to_owned(),
    };
    let confirmed = board
        .confirmed
        .map(|count| format!("、確認済み {count} 件"))
        .unwrap_or_default();
    format!(
        "{repo}：{token}、この1時間の書き込み {}/{}{confirmed}",
        board.writes_last_hour, board.writes_per_hour
    )
}

/// 印を付けられる Track（Done でなく、しまっておらず、まだ印がない）。
pub fn markable(cards: &[TrackCard], status: &CloudStatus) -> Vec<(TrackId, String)> {
    cards
        .iter()
        .map(|card| &card.track)
        .filter(|track| track.column != Column::Done && track.archived_at.is_none())
        .filter(|track| !status.tracks.iter().any(|t| t.track == track.id))
        .map(|track| (track.id.clone(), track.title.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn status(tracks: Vec<CloudTrack>, token: bool) -> CloudStatus {
        CloudStatus {
            enabled: true,
            token: Some(CloudToken {
                set: token,
                created_at: None,
            }),
            tracks,
            board: None,
        }
    }

    #[test]
    fn token_line_says_whether_cloud_can_connect() {
        assert_eq!(
            token_line(&status(vec![], true), at(0), 0),
            "トークン：あり"
        );
        assert_eq!(
            token_line(&status(vec![], false), at(0), 0),
            "トークン：なし（クラウドからは使えない）"
        );
    }

    #[test]
    fn status_reads_the_service_shape() {
        let text = r#"{"enabled":true,"token":{"set":true,"created_at":null},
            "tracks":[{"track":"t1","title":"x","project":"p","column":"todo","open":true,
            "reads":{"work":true,"track_docs":true,"project_docs":false},"since":"2026-12-07T00:00:00Z",
            "thread":null,"last_seen":null}]}"#;
        let parsed: CloudStatus = serde_json::from_str(text).unwrap();
        assert!(parsed.enabled);
        assert_eq!(parsed.tracks[0].track, TrackId("t1".into()));
        assert!(parsed.tracks[0].reads.track_docs);
        let off: CloudStatus = serde_json::from_str(r#"{"enabled":false,"tracks":[]}"#).unwrap();
        assert!(!off.enabled);
        assert!(!off.board_enabled());
    }

    #[test]
    fn board_reads_the_service_shape() {
        let text = r#"{"enabled":true,"tracks":[],"board":{"enabled":true,"repo":"o/muse",
            "labels":["候補"],"token":{"set":true,"created_at":null},"writes_last_hour":3,
            "writes_per_hour":30,"review":null,"confirmed":2}}"#;
        let parsed: CloudStatus = serde_json::from_str(text).unwrap();
        assert!(parsed.board_enabled());
        assert!(parsed.board_token_set());
        assert_eq!(
            board_line(parsed.board.as_ref().unwrap(), at(0), 0),
            "o/muse：トークンあり、この1時間の書き込み 3/30、確認済み 2 件"
        );
        let off: CloudStatus =
            serde_json::from_str(r#"{"enabled":true,"tracks":[],"board":{"enabled":false}}"#)
                .unwrap();
        assert!(!off.board_enabled());
    }
}
