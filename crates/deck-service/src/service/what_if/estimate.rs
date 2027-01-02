//! 案ごとの費用と所要時間の推定（#258 の2段目）。
//!
//! 案の区画と同じ区画を持つ、終わった（Done の列の）Track の実績（`run-outcomes.jsonl`、#247）から、
//! Track ごとの合計の中央値と幅を出す。AI は呼ばない。比べられる実績が [`MIN_TRACKS`] 件より少なければ、
//! 数字を出さない。
//!
//! - Track の値は、その Track の作業セッションの合計。独立レビューと相談の会話は台帳にないので入らない。
//! - ほかの Track と共有したセッションのある Track は比べない（台帳の行には全額が入っていて、Track の分を
//!   切り分けられないため）。
//! - 費用が取れないセッション（測れない実行役、ターンの終わりがない、0 ドル）があれば、その Track の
//!   費用は「一部が取れない」として取れた分を使う。全部が取れなければ比べない。時間も同じ。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read as _;
use std::path::Path;

use deck_api::*;

use super::super::run_outcomes::{OutcomeLine, RunRecord};

/// 数字を出すのに要る、比べられる実績の件数。
const MIN_TRACKS: usize = 3;
/// 台帳を読む量の上限（バイト）。書く側は 4 MiB を超えたら古い半分を捨てる。
const MAX_BYTES: u64 = 8 << 20;
/// 費用と所要時間を測れない実行役（Codex、[`RunTallyRow::measured`] と同じ）。
const UNMEASURED_EXECUTOR: &str = "codex_app_server";

/// Track ごとの、作業セッションの実績。
pub(super) type History = HashMap<TrackId, BTreeMap<String, RunRecord>>;

/// 台帳の本文から、`project` の実績を読む。同じ（Track, セッション）は後の行が前の行に代わる。読めない
/// 行は飛ばす。
pub(super) fn parse_history(text: &str, project: &ProjectId) -> History {
    let mut history = History::new();
    for line in text.lines() {
        if let Ok(OutcomeLine::Run {
            project: of,
            track,
            run,
            ..
        }) = serde_json::from_str(line)
            && &of == project
        {
            history
                .entry(track)
                .or_default()
                .insert(run.session.0.clone(), *run);
        }
    }
    history
}

/// 台帳を読む。まだファイルがなければ実績0件、ほかの理由で読めなければ `None`。
pub(super) fn read_history(file: &Path, project: &ProjectId) -> Option<History> {
    let mut bytes = Vec::new();
    match std::fs::File::open(file) {
        Ok(opened) => {
            if let Err(error) = opened.take(MAX_BYTES).read_to_end(&mut bytes) {
                eprintln!("deck-service: 判断の影響: 実績の台帳を読めない: {error}");
                return None;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            eprintln!("deck-service: 判断の影響: 実績の台帳を読めない: {error}");
            return None;
        }
    }
    Some(parse_history(&String::from_utf8_lossy(&bytes), project))
}

/// 比べる Track の値を集めたもの。
#[derive(Default)]
struct Samples {
    values: Vec<u64>,
    /// `values` のうち、一部のセッションが取れず、実際はそれ以上のものの数。
    partial: usize,
}

impl Samples {
    /// Track 1つ分を足す。`runs` の値がどれも取れなければ足さない。
    fn add<'a>(
        &mut self,
        runs: impl Iterator<Item = &'a RunRecord>,
        value: impl Fn(&RunRecord) -> Option<u64>,
    ) {
        let mut total = None;
        let mut missing = false;
        for run in runs {
            match value(run) {
                Some(value) => total = Some(total.unwrap_or(0u64).saturating_add(value)),
                None => missing = true,
            }
        }
        if let Some(total) = total {
            self.values.push(total);
            self.partial += usize::from(missing);
        }
    }

    /// 中央値と幅と件数の文。件数が足りなければ「分からない」。
    fn text(mut self, format: impl Fn(u64) -> String) -> String {
        let count = self.values.len();
        if count < MIN_TRACKS {
            return format!("分からない（実績 {count} 件）");
        }
        self.values.sort_unstable();
        let mid = count / 2;
        let median = match count % 2 {
            1 => self.values[mid],
            _ => {
                let (low, high) = (self.values[mid - 1], self.values[mid]);
                low + (high - low) / 2
            }
        };
        let partial = match self.partial {
            0 => String::new(),
            n => format!("、うち {n} 件は一部が取れず実際はそれ以上"),
        };
        format!(
            "中央値 {}（{}〜{}、実績 {count} 件{partial}）",
            format(median),
            format(self.values[0]),
            format(self.values[count - 1]),
        )
    }
}

fn measured(run: &RunRecord) -> bool {
    run.executor.as_deref() != Some(UNMEASURED_EXECUTOR) && run.turns > 0
}

fn cost(run: &RunRecord) -> Option<u64> {
    u64::try_from(run.cost_micro_usd)
        .ok()
        .filter(|cost| measured(run) && *cost > 0)
}

fn time(run: &RunRecord) -> Option<u64> {
    measured(run).then_some(run.active_ms)
}

fn dollars(micro_usd: u64) -> String {
    let cents = micro_usd.saturating_add(5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn duration(ms: u64) -> String {
    let minutes = ms.saturating_add(30_000) / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "1分未満".into(),
        (0, m) => format!("{m}分"),
        (h, 0) => format!("{h}時間"),
        (h, m) => format!("{h}時間{m}分"),
    }
}

/// 区画 `lanes` の案の推定の1行。`tracks` は同じ企画の Track。
pub(super) fn line(lanes: &BTreeSet<String>, tracks: &[&Track], history: &History) -> String {
    let mut costs = Samples::default();
    let mut times = Samples::default();
    for track in tracks {
        if track.column != Column::Done || !track.lanes.iter().any(|lane| lanes.contains(lane)) {
            continue;
        }
        let Some(runs) = history.get(&track.id) else {
            continue;
        };
        if runs.values().any(|run| run.tracks_bound > 1) {
            continue;
        }
        costs.add(runs.values(), cost);
        times.add(runs.values(), time);
    }
    format!(
        "  - Deck の推定：費用（API換算） {} ／ 時間 {}",
        costs.text(dollars),
        times.text(duration)
    )
}

#[cfg(test)]
mod tests;
