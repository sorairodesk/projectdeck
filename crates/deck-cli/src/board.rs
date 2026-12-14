//! GitHub の看板からの復旧（`board drift` と `board take`）。Deck は GitHub の Status やラベルで
//! Track を動かさないので、Deck の記録を作り直したときなどに、管理者がずれを見て選んで取り込む
//! （#299、`docs/github.md`）。

use deck_api::{
    BoardDrift, BoardDriftList, BoardDriftSource, Column, IdempotencyKey, ProjectRoute, Track,
    TrackId, TrackRoute, UpdateTrackRequest, percent_encode,
};

use crate::http::{get_json, post_json};
use crate::{CliError, DEFAULT_SERVER, Endpoint, args};

pub const BOARD_USAGE: &str = "deck-cli board drift [--project <企画のID>] [--server <URL>]

deck-cli board take --track <Track の ID> [--track <Track の ID>]... [--column <列>]
    [--server <URL>] [--key <再送の鍵>]
    列は idea todo in_progress preview done。--column を省けるのは、Track のずれが1つのときだけ。";

/// `board drift` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftCommand {
    pub server: Endpoint,
    pub project: Option<String>,
}

/// `board take` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeCommand {
    pub server: Endpoint,
    pub tracks: Vec<TrackId>,
    pub column: Option<Column>,
    /// Track ごとの鍵は `<key>-<Track の ID>`。途中で止まったら、同じ指定でもう一度送ればよい
    /// （取り込み済みの Track はずれがなくなっているので飛ばす）。
    pub key: String,
}

pub enum BoardCommand {
    Drift(DriftCommand),
    Take(TakeCommand),
}

pub fn parse_board(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<BoardCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{BOARD_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "board" {
        return Err(usage("知らないコマンド"));
    }
    let mut server = server;
    match action.as_str() {
        "drift" => {
            let mut project = None;
            args::split(rest, false, &usage, |name, value| {
                match name {
                    "--project" => project = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            Ok(BoardCommand::Drift(DriftCommand {
                server: endpoint(server),
                project,
            }))
        }
        "take" => {
            let (mut tracks, mut column, mut key) = (Vec::new(), None, None);
            let mut bad_column = None;
            args::split(rest, false, &usage, |name, value| {
                match name {
                    "--track" => tracks.push(TrackId(value)),
                    "--column" => match column_from(&value) {
                        Some(c) => column = Some(c),
                        None => bad_column = Some(value),
                    },
                    "--server" => server = Some(value),
                    "--key" => key = Some(value),
                    _ => return false,
                }
                true
            })?;
            if let Some(value) = bad_column {
                return Err(usage(&format!("知らない列 {value}")));
            }
            if tracks.is_empty() {
                return Err(usage("--track がない"));
            }
            Ok(BoardCommand::Take(TakeCommand {
                server: endpoint(server),
                tracks,
                column,
                key: key.unwrap_or_else(now_key),
            }))
        }
        _ => Err(usage("知らないコマンド")),
    }
}

pub(crate) fn endpoint(server: Option<String>) -> Endpoint {
    Endpoint {
        base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
    }
}

pub(crate) fn column_from(text: &str) -> Option<Column> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

pub(crate) fn column_name(column: Column) -> String {
    match serde_json::to_value(column) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{column:?}"),
    }
}

pub fn fetch_drift(server: &Endpoint) -> Result<BoardDriftList, CliError> {
    get_json(server, ProjectRoute::GetBoardDrift.path())
}

/// ずれの一覧を、人が読む行にする。各ずれのあとに、取り込むコマンドを書く。
pub fn drift_lines(list: &BoardDriftList, project: Option<&str>) -> Vec<String> {
    let drifts: Vec<&BoardDrift> = list
        .drifts
        .iter()
        .filter(|d| project.is_none_or(|p| d.project.0 == p))
        .collect();
    let mut lines = Vec::new();
    for drift in &drifts {
        let items: Vec<String> = drift
            .items
            .iter()
            .map(|i| {
                let source = match i.source {
                    BoardDriftSource::Status => "Status",
                    BoardDriftSource::AdoptedLabel => "採用のラベル",
                };
                format!(
                    "{}/{}#{} の{source}",
                    i.item.repo().owner,
                    i.item.repo().name,
                    i.item.number().0
                )
            })
            .collect();
        lines.push(format!(
            "{} {}「{}」 Deck: {} / GitHub: {}（{}）",
            drift.project.0,
            drift.track.0,
            drift.title,
            column_name(drift.column),
            column_name(drift.github),
            items.join("、")
        ));
        lines.push(format!(
            "  取り込む: deck-cli board take --track {} --column {}",
            drift.track.0,
            column_name(drift.github)
        ));
    }
    if drifts.is_empty() {
        lines.push("ずれはない".into());
    }
    lines.push(match list.checked_at {
        Some(at) => format!("GitHub の Status を最後に取得した時刻: {at}"),
        None => {
            "サービスの起動のあと、GitHub の Status をまだ取得できていない（前に保存した Status を見た）"
                .into()
        }
    });
    lines
}

/// `board take` の Track 1つ分の手順。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeStep {
    /// Track をこの列に動かす。
    Take(TrackId, Column),
    /// 一覧にずれがない。もう取り込んだか、ID が違う。同じ鍵で送り直したときに、取り込み済みの
    /// Track で止まらないよう、飛ばして続ける。
    NoDrift(TrackId),
}

/// 取り込む Track と列を決める。一覧にない列には動かさない（GitHub が示していない列に動かさない）。
/// 列を選べない Track があれば、どれも動かす前に断る。同じ Track は1回だけにする。
pub fn take_plan(
    list: &BoardDriftList,
    tracks: &[TrackId],
    column: Option<Column>,
) -> Result<Vec<TakeStep>, CliError> {
    let mut plan = Vec::new();
    for (index, track) in tracks.iter().enumerate() {
        if tracks[..index].contains(track) {
            continue;
        }
        let found: Vec<Column> = list
            .drifts
            .iter()
            .filter(|d| &d.track == track)
            .map(|d| d.github)
            .collect();
        let step = match (column, found.as_slice()) {
            (_, []) => TakeStep::NoDrift(track.clone()),
            (Some(c), _) if found.contains(&c) => TakeStep::Take(track.clone(), c),
            (Some(c), _) => {
                return Err(CliError::Usage(format!(
                    "{track} の GitHub の列は {} で、{} ではない",
                    names(&found),
                    column_name(c)
                )));
            }
            (None, [only]) => TakeStep::Take(track.clone(), *only),
            (None, _) => {
                return Err(CliError::Usage(format!(
                    "{track} は GitHub の列が {} に分かれている。--column で選ぶ",
                    names(&found)
                )));
            }
        };
        plan.push(step);
    }
    Ok(plan)
}

fn names(columns: &[Column]) -> String {
    columns
        .iter()
        .map(|&c| column_name(c))
        .collect::<Vec<_>>()
        .join("・")
}

/// 一覧を取り直してから、選んだ Track を GitHub の列に動かす。済んだ Track ごとに `done` を呼ぶ
/// （途中で失敗しても、それまでに動かした Track が分かるように）。ずれのない Track は
/// `Ok(None)` で知らせる。
pub fn run_take(
    command: &TakeCommand,
    mut done: impl FnMut(&TrackId, Option<&Track>),
) -> Result<(), CliError> {
    let list = fetch_drift(&command.server)?;
    for step in take_plan(&list, &command.tracks, command.column)? {
        let (track, column) = match step {
            TakeStep::Take(track, column) => (track, column),
            TakeStep::NoDrift(track) => {
                done(&track, None);
                continue;
            }
        };
        let path = TrackRoute::UpdateTrack
            .path()
            .replace("{track}", &percent_encode(&track.0));
        let request = UpdateTrackRequest {
            title: None,
            column: Some(column),
            priority: None,
            clear_priority: false,
            tags: None,
            idempotency_key: IdempotencyKey(format!("{}-{}", command.key, track.0)),
            clear_model: false,
            model: None,
        };
        let moved: Track = post_json(&command.server, &path, &request)?;
        done(&track, Some(&moved));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// deck-api の Schema（`schema/api/BoardDriftList.schema.json`）に合わせた見本。Swift では使わない型
    /// なので、deck-api の見本（`tests/fixtures/api/`）には置かない。
    const FIXTURE: &str = include_str!("../tests/fixtures/board_drift_list.json");

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    fn list() -> BoardDriftList {
        serde_json::from_str(FIXTURE).unwrap()
    }

    #[test]
    fn arguments_are_read() {
        let Ok(BoardCommand::Take(take)) = parse_board(
            &args(&[
                "board",
                "take",
                "--track",
                "a",
                "--track",
                "b",
                "--column",
                "in_progress",
            ]),
            None,
            || "k".into(),
        ) else {
            panic!("take として読めない");
        };
        assert_eq!(take.tracks, [TrackId("a".into()), TrackId("b".into())]);
        assert_eq!(take.column, Some(Column::InProgress));
        assert_eq!(take.key, "k");
        assert_eq!(take.server.base_url, DEFAULT_SERVER);

        let Ok(BoardCommand::Drift(drift)) = parse_board(
            &args(&["board", "drift", "--project", "p"]),
            Some("http://h:1".into()),
            || "k".into(),
        ) else {
            panic!("drift として読めない");
        };
        assert_eq!(drift.project.as_deref(), Some("p"));
        assert_eq!(drift.server.base_url, "http://h:1");

        for bad in [
            &["board", "take"][..],
            &["board", "take", "--track", "a", "--column", "doing"],
            &["board", "drift", "--track", "a"],
            &["board", "fix"],
        ] {
            assert!(matches!(
                parse_board(&args(bad), None, || "k".into()),
                Err(CliError::Usage(_))
            ));
        }
    }

    #[test]
    fn drift_is_shown_with_the_command_to_take_it() {
        let lines = drift_lines(&list(), None);
        assert_eq!(
            lines[0],
            "project-deck tr6a1f0000-0123456789abcdef「dot と Track の型と保存」 Deck: idea / GitHub: in_progress（example/project-deck#127 のStatus）"
        );
        assert_eq!(
            lines[1],
            "  取り込む: deck-cli board take --track tr6a1f0000-0123456789abcdef --column in_progress"
        );
        assert!(lines[2].contains(
            "example/project-deck#140 のStatus、example/project-deck#140 の採用のラベル"
        ));
        assert_eq!(lines.len(), 5);
        assert!(lines[4].starts_with("GitHub の Status を最後に取得した時刻: 2026-12-12"));

        let other = drift_lines(&list(), Some("other"));
        assert_eq!(other[0], "ずれはない");
    }

    #[test]
    fn take_follows_only_what_github_shows() {
        let list = list();
        let one = TrackId("tr6a1f0000-0123456789abcdef".into());
        let none = TrackId("tr-none".into());
        assert_eq!(
            take_plan(&list, &[one.clone(), none.clone(), one.clone()], None).unwrap(),
            [
                TakeStep::Take(one.clone(), Column::InProgress),
                TakeStep::NoDrift(none)
            ]
        );
        assert!(take_plan(&list, std::slice::from_ref(&one), Some(Column::Done)).is_err());

        let mut split = list.clone();
        let mut other = split.drifts[0].clone();
        other.github = Column::Preview;
        split.drifts.push(other);
        let track = split.drifts[0].track.clone();
        assert!(take_plan(&split, &[TrackId("tr-none".into()), track.clone()], None).is_err());
        assert_eq!(
            take_plan(&split, std::slice::from_ref(&track), Some(Column::Preview)).unwrap(),
            [TakeStep::Take(track, Column::Preview)]
        );
    }
}
