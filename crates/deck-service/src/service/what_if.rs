//! 判断の事前シミュレーション（what-if、#258）の1段目：bot の `ask_user` の選択肢ごとに、影響する Track を
//! 問いの下に足す。
//!
//! Deck が持っている記録だけから出し、AI は呼ばない。案のファイル（`impacts[].files`）を、マージキューの
//! merge 先の区画の表（`docs/lanes.md`）で区画に直し、確定の区画（[`Track::lanes`]）が重なる採用済みの
//! Track と、その後ろで待つ Track（[`Track::after`]）の数を並べる。比べた件数と、区画が未確定で比べられない
//! 件数を必ず添え、記録が足りなければ「分からない」と書く。
//!
//! 区画の決まる案には、終わった Track の実績から出した費用と所要時間の推定も足す（`estimate.rs`）。
//!
//! 問いの文の一部として保存するので、判断の記録には、問いを出した時点で利用者に見せた内容がそのまま残る。
//! 時間がたつと中身が変わるので、同じ問いかを比べるときは [`without_what_if`] で外す。

use std::collections::BTreeSet;

use deck_api::*;
use serde_json::Value;

mod estimate;

use self::estimate::History;
use super::lane_drift::{Lane, LaneTable, exempt};
use super::merge_queue::adopted_column;
use super::quoted::quoted;
use super::run_outcomes::RUN_OUTCOMES_FILE;
use super::{Service, lock};

/// 足す節の見出し。選択肢ごとの影響の一覧より後ろに置く（その見出しから後ろを外して問いを読む所が、
/// この節も一緒に外せるように）。
pub(super) const WHAT_IF_HEADING: &str =
    "\n\nDeck の記録から見た影響する Track（問いを出した時点）:";

/// 区画の表の道のり。
const TABLE: &str = "docs/lanes.md";
/// 1つの案に名前を並べる Track の数の上限。残りは件数だけ出す。
const TRACKS_SHOWN: usize = 3;
/// Track の題を出す長さの上限（文字）。
const TITLE_MAX_CHARS: usize = 40;

/// 問いから、Deck が足した節を外す。
pub(super) fn without_what_if(ask: &str) -> &str {
    ask.rsplit_once(WHAT_IF_HEADING)
        .map_or(ask, |(question, _)| question)
}

/// 案ごとの、影響に書いたファイル（`impacts[].files`）。書いていない案は空。引数の形は `parse_ask` が
/// 先に確かめる。
fn option_files(input: &Value, options: usize) -> Vec<Vec<String>> {
    (0..options)
        .map(|index| {
            input["impacts"][index]["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|path| {
                    let path = path.trim().replace('`', "");
                    path.strip_prefix("./").unwrap_or(&path).to_owned()
                })
                .collect()
        })
        .collect()
}

/// 題を1行の短い形にする。題は GitHub の Issue などから来るので、リンクやかっこを作れないようにする。
fn title_text(title: &str) -> String {
    let title: String = quoted(title)
        .chars()
        .map(|c| match c {
            '[' => '［',
            ']' => '］',
            '<' => '＜',
            '`' => '\'',
            other => other,
        })
        .collect();
    match title.char_indices().nth(TITLE_MAX_CHARS) {
        Some((end, _)) => format!("{}…", &title[..end]),
        None => title,
    }
}

/// `track` の後ろで待っている、終わっていない Track の数（間接に待つものも数える）。
fn followers(track: &TrackId, tracks: &[&Track]) -> usize {
    let mut seen: BTreeSet<&TrackId> = BTreeSet::new();
    let mut next = vec![track];
    while let Some(id) = next.pop() {
        for other in tracks {
            if other.id != *track && other.after.contains(id) && seen.insert(&other.id) {
                next.push(&other.id);
            }
        }
    }
    seen.len()
}

fn column_label(column: Column) -> &'static str {
    match column {
        Column::InProgress => "作業中",
        Column::Preview => "Preview",
        _ => "Todo",
    }
}

/// 案1つの行の中身と、案の区画（決まらなければ空）。`compared` は区画の決まっている採用済みの Track。
fn option_line(
    files: &[String],
    table: &LaneTable,
    compared: &[&Track],
    open: &[&Track],
) -> (String, BTreeSet<String>) {
    if files.is_empty() {
        return (
            "分からない（ファイルが書かれていない）".into(),
            BTreeSet::new(),
        );
    }
    let mut lanes: BTreeSet<String> = BTreeSet::new();
    let mut unlisted = 0;
    for path in files.iter().filter(|path| !exempt(path)) {
        match table.lane_of(path) {
            Lane::Named(lane) => {
                lanes.insert(lane);
            }
            Lane::Unlisted => unlisted += 1,
        }
    }
    let skipped = match unlisted {
        0 => String::new(),
        n => format!("（区画の表にないファイル {n} 件は数えていない）"),
    };
    if lanes.is_empty() {
        let found = match unlisted {
            0 => "重なる Track はない（区画を持たなくてよいファイルだけ）",
            _ => "分からない（区画の表にあるファイルがない）",
        };
        return (found.into(), lanes);
    }
    let names = lanes.iter().cloned().collect::<Vec<_>>().join("・");
    let hit: Vec<String> = compared
        .iter()
        .filter_map(|track| {
            let shared: Vec<&str> = track
                .lanes
                .iter()
                .filter(|lane| lanes.contains(*lane))
                .map(String::as_str)
                .collect();
            if shared.is_empty() {
                return None;
            }
            let behind = match followers(&track.id, open) {
                0 => String::new(),
                n => format!("、後ろで待つ {n} 件"),
            };
            Some(format!(
                "「{}」（{}、区画 {}{behind}）",
                title_text(&track.title),
                column_label(track.column),
                shared.join("・"),
            ))
        })
        .collect();
    let found = match hit.len() {
        0 => "確定の区画が重なる Track はない".to_owned(),
        n if n > TRACKS_SHOWN => format!(
            "{n} 件：{}、ほか {} 件",
            hit[..TRACKS_SHOWN].join("、"),
            n - TRACKS_SHOWN
        ),
        n => format!("{n} 件：{}", hit.join("、")),
    };
    (format!("区画 {names} → {found}{skipped}"), lanes)
}

/// 節の本文。`table` は区画の表か、読めなかった理由。`history` は実績の台帳で、読めなければ `None`。
fn section(
    options: &[String],
    files: &[Vec<String>],
    table: Result<&LaneTable, &str>,
    project: &ProjectId,
    tracks: &[Track],
    history: Option<&History>,
) -> String {
    let table = match table {
        Ok(table) => table,
        Err(reason) => return format!("{WHAT_IF_HEADING} 分からない（{reason}）"),
    };
    let same_project: Vec<&Track> = tracks
        .iter()
        .filter(|t| &t.project == project && t.archived_at.is_none())
        .collect();
    let open: Vec<&Track> = same_project
        .iter()
        .copied()
        .filter(|t| t.column != Column::Done)
        .collect();
    let adopted: Vec<&Track> = open
        .iter()
        .copied()
        .filter(|t| adopted_column(t.column))
        .collect();
    let compared: Vec<&Track> = adopted
        .iter()
        .copied()
        .filter(|t| !t.lanes.is_empty())
        .collect();
    let lines: Vec<String> = options
        .iter()
        .zip(files)
        .map(|(option, files)| {
            let (found, lanes) = option_line(files, table, &compared, &open);
            let line = format!("- 「{}」 {found}", quoted(option));
            match history {
                Some(history) if !lanes.is_empty() => {
                    format!("{line}\n{}", estimate::line(&lanes, &same_project, history))
                }
                _ => line,
            }
        })
        .collect();
    let estimated = match history {
        Some(_) => {
            "Deck の推定は、確定の区画が案の区画と重なる Done の Track の、作業セッションの実績を Track ごとに足した値（独立レビューと相談の会話は含まない）。頼んだ側が書いた費用・時間とは別。"
        }
        None => "費用と時間の推定は分からない（実績の台帳を読めない）。",
    };
    format!(
        "{WHAT_IF_HEADING}\n{}\n\n根拠：案のファイルを merge 先の `{TABLE}` で区画に直し、採用済み（Todo・作業中・Preview）の Track の確定の区画と比べた。比べた Track は {} 件。区画が未確定の {} 件への影響は分からない。{estimated}",
        lines.join("\n"),
        compared.len(),
        adopted.len() - compared.len(),
    )
}

impl Service {
    /// bot の質問の下に足す節。選択肢がないか、選択肢ごとの影響を書いていない質問には足さない。
    ///
    /// 区画の表は GitHub から読むので、`inner` のロックを持たずに呼ぶ。読めなくても問いは出す。
    pub(super) fn what_if(
        &self,
        coordinator: &CoordinatorId,
        question: &str,
        options: &[String],
        input: &Value,
    ) -> Option<String> {
        if options.is_empty() || !question.contains(super::clarify::IMPACTS_HEADING) {
            return None;
        }
        let files = option_files(input, options.len());
        let unknown = |reason: &str| Some(format!("{WHAT_IF_HEADING} 分からない（{reason}）"));
        if files.iter().all(Vec::is_empty) {
            return unknown("どの案にもファイルが書かれていない");
        }
        let (records, state) = {
            let inner = lock(&self.inner);
            (inner.store.coordinators(), inner.store.state())
        };
        let (Ok(records), Ok(state)) = (records, state) else {
            return unknown("Deck の記録を読めない");
        };
        let Some(project) = records
            .into_iter()
            .find(|r| &r.id == coordinator)
            .and_then(|r| r.project)
        else {
            return unknown("この bot の企画が決まらない");
        };
        let queue = self.merge_queue.get();
        let repos: Vec<_> = queue
            .iter()
            .flat_map(|queue| &queue.repos)
            .filter(|repo| repo.project == project)
            .collect();
        let (Some(queue), [repo]) = (queue, repos.as_slice()) else {
            return unknown("区画の表を読むリポジトリが1つに決まらない");
        };
        let table = match queue.github.file_text(&repo.repo, TABLE, &repo.base) {
            Ok(text) => {
                let table = LaneTable::parse(&text.unwrap_or_default());
                match table.is_empty() {
                    true => Err("区画の表がない"),
                    false => Ok(table),
                }
            }
            Err(error) => {
                eprintln!("deck-service: 判断の影響: {TABLE} を読めない: {error}");
                Err("区画の表を読めない")
            }
        };
        // 実績の台帳は、ほかのデータのファイルと同じ data_dir にある（台帳の場所は `run_outcomes.rs` の
        // 中だけが持っている）。区画の表がなければ推定を出せないので読まない。読むのは `inner` の
        // ロックの外。
        let history = table.is_ok().then(|| {
            let file = self.role_models_file.with_file_name(RUN_OUTCOMES_FILE);
            estimate::read_history(&file, &project)
        });
        Some(section(
            options,
            &files,
            table.as_ref().map_err(|reason| *reason),
            &project,
            &state.tracks,
            history.flatten().as_ref(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
| 区画 | 範囲 |
|---|---|
| `api` | `api/**` |
| `tracks` | `tracks.rs` |
";

    fn track(id: &str, column: Column, lanes: &[&str], after: &[&str]) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: format!("題 {id}"),
            column,
            priority: None,
            tags: Vec::new(),
            links: Vec::new(),
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            updated_at: Timestamp::from_unix_secs(0).unwrap(),
            archived_at: None,
            after: after.iter().map(|id| TrackId((*id).into())).collect(),
            auto_start: None,
            lanes: lanes.iter().map(|lane| (*lane).into()).collect(),
            model: None,
        }
    }

    fn shown(files: &[&[&str]], tracks: &[Track]) -> String {
        let options: Vec<String> = (0..files.len()).map(|n| format!("案{n}")).collect();
        let files: Vec<Vec<String>> = files
            .iter()
            .map(|list| list.iter().map(|f| (*f).into()).collect())
            .collect();
        section(
            &options,
            &files,
            Ok(&LaneTable::parse(TEXT)),
            &ProjectId("p".into()),
            tracks,
            Some(&History::new()),
        )
    }

    #[test]
    fn each_option_lists_the_tracks_of_its_lanes_and_says_what_is_unknown() {
        let tracks = [
            track("a", Column::InProgress, &["api"], &[]),
            track("b", Column::Todo, &[], &["a"]),
            track("c", Column::Idea, &["api"], &["b"]),
            track("d", Column::Done, &["tracks"], &[]),
        ];
        let text = shown(
            &[
                &["api/x.rs"],
                &["tracks.rs", "none.txt"],
                &["none.txt"],
                &[],
            ],
            &tracks,
        );
        // 後ろで待つものは間接のもの（c）も数える。Done と採用していない Track は重なりに入れない。
        assert!(
            text.contains(
                "- 「案0」 区画 api → 1 件：「題 a」（作業中、区画 api、後ろで待つ 2 件）"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "- 「案1」 区画 tracks → 確定の区画が重なる Track はない（区画の表にないファイル 1 件は数えていない）"
            ),
            "{text}"
        );
        assert!(
            text.contains("- 「案2」 分からない（区画の表にあるファイルがない）"),
            "{text}"
        );
        assert!(
            text.contains("- 「案3」 分からない（ファイルが書かれていない）"),
            "{text}"
        );
        assert!(text.contains("比べた Track は 1 件"), "{text}");
        assert!(text.contains("区画が未確定の 1 件"), "{text}");
        // 区画の決まる案にだけ推定を足す。案0と案1の2つ。
        assert_eq!(text.matches("Deck の推定：").count(), 2, "{text}");
        assert_eq!(without_what_if(&format!("どれ？{text}")), "どれ？");
    }

    #[test]
    fn an_unreadable_ledger_is_said_once_and_the_tracks_are_still_shown() {
        let text = section(
            &["案".into()],
            &[vec!["api/x.rs".into()]],
            Ok(&LaneTable::parse(TEXT)),
            &ProjectId("p".into()),
            &[track("a", Column::Todo, &["api"], &[])],
            None,
        );
        assert!(text.contains("→ 1 件：「題 a」"), "{text}");
        assert!(!text.contains("Deck の推定："), "{text}");
        assert!(
            text.contains("分からない（実績の台帳を読めない）"),
            "{text}"
        );
    }

    #[test]
    fn many_tracks_are_counted_and_titles_cannot_break_the_line() {
        let mut tracks: Vec<Track> = (0..5)
            .map(|n| track(&n.to_string(), Column::Todo, &["api"], &[]))
            .collect();
        tracks[0].title = format!("「x」\n[y](http://z){}", "長".repeat(60));
        let text = shown(&[&["api/x.rs"]], &tracks);
        assert!(text.contains("→ 5 件：「『x』 ［y］(http://z)長"), "{text}");
        assert!(text.contains("…」"), "{text}");
        assert!(text.contains("、ほか 2 件"), "{text}");
    }
}
