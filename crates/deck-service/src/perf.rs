//! 画面の表示時間の記録（#243 の最初の段）。
//!
//! Web の画面が測って送った長さ（[`deck_api::PerfBatch`]）を、受け取った時刻を付けて
//! `<data_dir>/perf.jsonl` に1件1行で足し、メモリにも [`KEEP_DAYS`] 日分を持つ。読み出し
//! （[`deck_api::PerfReport`]）は、操作ごとの回数と p50・p95・最大を、そのたびに数える。
//!
//! 版の切り替えで消えないようファイルに残す。起動のときにファイルを読み、[`KEEP_DAYS`] 日より古い行は
//! 読み捨てる。ファイルが [`MAX_BYTES`] を超えたら、メモリにある分だけで書き直す（一時のファイルに
//! 書いてから名前を替える）。読めない行は飛ばす（行の形を変えても古い版が止まらないように）。

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::{
    ApiError, PERF_BATCH_MAX, PERF_MS_MAX, PerfBatch, PerfOp, PerfOpStats, PerfQuery, PerfReport,
    Timestamp, percentile,
};
use serde::{Deserialize, Serialize};

use crate::Service;
use crate::service::{invalid, lock};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const PERF_FILE: &str = "perf.jsonl";

/// 持つ日数。読み出しの日数の上限も同じ。
const KEEP_DAYS: u32 = 30;
/// 読み出しの既定の日数。
const DEFAULT_DAYS: u32 = 7;
/// メモリに持つ件数の上限。超えたら古い方から捨てる。
const MAX_SAMPLES: usize = 100_000;
/// ファイルの大きさの上限（バイト）。超えたらメモリにある分で書き直す。
const MAX_BYTES: u64 = 8 << 20;

const DAY_SECS: i64 = 24 * 60 * 60;

/// ファイルの1行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    /// 受け取った時刻（UNIX 時刻の秒）。
    at: i64,
    op: PerfOp,
    ms: u32,
    #[serde(default)]
    narrow: bool,
}

/// 新しい方から [`MAX_BYTES`] の半分に収まる行を集め、古い順につないだ本文と、残す行数を返す。
/// 先頭へ足す形（`insert_str(0, …)`）は、本文が大きいほど二乗の時間がかかるので、集めてから逆順につなぐ。
fn newest_half(lines: &VecDeque<Line>) -> std::io::Result<(String, usize)> {
    let mut texts: Vec<String> = Vec::new();
    let mut size = 0usize;
    for line in lines.iter().rev() {
        let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
        text.push('\n');
        if (size + text.len()) as u64 > MAX_BYTES / 2 {
            break;
        }
        size += text.len();
        texts.push(text);
    }
    let kept = texts.len();
    texts.reverse();
    Ok((texts.concat(), kept))
}

/// 記録。サービスに1つ。
#[derive(Debug, Default)]
pub(crate) struct PerfLog {
    /// `None` はファイルに書かない（試験）。
    file: Option<PathBuf>,
    lines: VecDeque<Line>,
}

impl PerfLog {
    /// ファイルを読んで開く。ファイルがなければ空で始める。
    pub(crate) fn open(file: PathBuf, now: Timestamp) -> Self {
        let oldest = now.unix_secs() - i64::from(KEEP_DAYS) * DAY_SECS;
        let mut lines: VecDeque<Line> = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Line>(line).ok())
            .filter(|line| line.at >= oldest)
            .collect();
        while lines.len() > MAX_SAMPLES {
            lines.pop_front();
        }
        Self {
            file: Some(file),
            lines,
        }
    }

    /// 足す。長さが [`PERF_MS_MAX`] を超えるものは捨てる。足した数を返す。
    fn record(&mut self, batch: &PerfBatch, now: Timestamp) -> std::io::Result<usize> {
        let added: Vec<Line> = batch
            .samples
            .iter()
            .filter(|sample| sample.ms <= PERF_MS_MAX)
            .map(|sample| Line {
                at: now.unix_secs(),
                op: sample.op,
                ms: sample.ms,
                narrow: sample.narrow,
            })
            .collect();
        if added.is_empty() {
            return Ok(0);
        }
        self.lines.extend(added.iter().copied());
        while self.lines.len() > MAX_SAMPLES {
            self.lines.pop_front();
        }
        let Some(file) = &self.file else {
            return Ok(added.len());
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = String::new();
        for line in &added {
            text.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(text.as_bytes())?;
        drop(out);
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.rewrite(now)?;
        }
        Ok(added.len())
    }

    /// [`KEEP_DAYS`] 日より古いものを捨て、メモリにある分でファイルを書き直す。
    fn rewrite(&mut self, now: Timestamp) -> std::io::Result<()> {
        let oldest = now.unix_secs() - i64::from(KEEP_DAYS) * DAY_SECS;
        self.lines.retain(|line| line.at >= oldest);
        // それでも大きいときは、新しい方の半分を残す。
        let (body, kept) = newest_half(&self.lines)?;
        let drop_count = self.lines.len() - kept;
        self.lines.drain(..drop_count);
        let Some(file) = &self.file else {
            return Ok(());
        };
        let tmp = file.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, file)
    }

    /// `days` 日の集計。
    fn report(&self, days: u32, now: Timestamp) -> PerfReport {
        let oldest = now.unix_secs() - i64::from(days) * DAY_SECS;
        let mut ops = Vec::new();
        for op in PerfOp::ALL {
            let mut ms: Vec<u32> = Vec::new();
            let mut narrow = 0u32;
            for line in self.lines.iter().filter(|l| l.op == op && l.at >= oldest) {
                ms.push(line.ms);
                narrow += u32::from(line.narrow);
            }
            if ms.is_empty() {
                continue;
            }
            ms.sort_unstable();
            ops.push(PerfOpStats {
                op,
                count: u32::try_from(ms.len()).unwrap_or(u32::MAX),
                p50_ms: percentile(&ms, 50),
                p95_ms: percentile(&ms, 95),
                max_ms: ms.last().copied().unwrap_or(0),
                narrow,
            });
        }
        PerfReport {
            generated_at: now,
            days,
            ops,
        }
    }
}

impl Service {
    /// 画面が測った長さを残す。
    pub(crate) fn record_perf(&self, batch: &PerfBatch) -> Result<(), ApiError> {
        if batch.samples.len() > PERF_BATCH_MAX {
            return Err(invalid(format!(
                "1回に送れる記録は {PERF_BATCH_MAX} 件まで"
            )));
        }
        let now = self.clock.now();
        lock(&self.perf).record(batch, now).map_err(|error| {
            crate::service::internal(format!("表示時間の記録を書けなかった: {error}"))
        })?;
        Ok(())
    }

    /// 表示時間の集計。
    pub(crate) fn perf_report(&self, query: &PerfQuery) -> PerfReport {
        let days = query.days.unwrap_or(DEFAULT_DAYS).clamp(1, KEEP_DAYS);
        lock(&self.perf).report(days, self.clock.now())
    }
}

#[cfg(test)]
mod tests {
    use deck_api::PerfSample;

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn batch(samples: &[(PerfOp, u32, bool)]) -> PerfBatch {
        PerfBatch {
            samples: samples
                .iter()
                .map(|&(op, ms, narrow)| PerfSample { op, ms, narrow })
                .collect(),
        }
    }

    #[test]
    fn reports_p50_p95_and_max_per_op() {
        let mut log = PerfLog::default();
        let now = at(1_000_000_000);
        let samples: Vec<(PerfOp, u32, bool)> = (1..=100)
            .map(|ms| (PerfOp::Thread, ms, ms % 10 == 0))
            .collect();
        assert_eq!(log.record(&batch(&samples), now).unwrap(), 100);
        log.record(&batch(&[(PerfOp::Startup, 900, false)]), now)
            .unwrap();
        let report = log.report(7, now);
        assert_eq!(report.ops.len(), 2);
        assert_eq!(report.ops[0].op, PerfOp::Startup);
        let thread = &report.ops[1];
        assert_eq!(
            (
                thread.count,
                thread.p50_ms,
                thread.p95_ms,
                thread.max_ms,
                thread.narrow
            ),
            (100, 50, 95, 100, 10)
        );
    }

    #[test]
    fn rewrite_keeps_the_newest_half_in_order() {
        let lines: VecDeque<Line> = (0..200_000_i64)
            .map(|at| Line {
                at,
                op: PerfOp::Home,
                ms: 12,
                narrow: false,
            })
            .collect();
        let started = std::time::Instant::now();
        let (body, kept) = newest_half(&lines).unwrap();
        assert!(started.elapsed().as_secs() < 2, "二乗の時間になっている");
        assert!(kept > 0 && kept < lines.len());
        assert!(body.len() as u64 <= MAX_BYTES / 2);
        let ats: Vec<i64> = body
            .lines()
            .map(|l| serde_json::from_str::<Line>(l).unwrap().at)
            .collect();
        assert_eq!(ats.len(), kept);
        // 新しい方を残し、古い順に並ぶ。
        assert_eq!(*ats.last().unwrap(), 199_999);
        assert!(ats.windows(2).all(|w| w[0] + 1 == w[1]));
    }

    #[test]
    fn drops_too_long_samples_and_old_days() {
        let mut log = PerfLog::default();
        log.record(&batch(&[(PerfOp::Home, 10, false)]), at(0))
            .unwrap();
        log.record(
            &batch(&[
                (PerfOp::Home, PERF_MS_MAX + 1, false),
                (PerfOp::Home, 30, false),
            ]),
            at(10 * DAY_SECS),
        )
        .unwrap();
        let report = log.report(7, at(10 * DAY_SECS));
        assert_eq!(report.ops[0].count, 1);
        assert_eq!(report.ops[0].max_ms, 30);
    }

    #[test]
    fn keeps_samples_across_a_restart_and_skips_broken_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PERF_FILE);
        let now = at(100 * DAY_SECS);
        let mut log = PerfLog::open(file.clone(), now);
        log.record(&batch(&[(PerfOp::Session, 250, true)]), now)
            .unwrap();
        // 古い行と、読めない行（行の形を変えたあとの古い版など）を足しておく。
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"at\":0,\"op\":\"session\",\"ms\":1}\nnot json\n{\"at\":1,\"op\":\"unknown_op\",\"ms\":1}\n");
        std::fs::write(&file, text).unwrap();
        let reopened = PerfLog::open(file, now);
        let report = reopened.report(30, now);
        assert_eq!(report.ops.len(), 1);
        assert_eq!(
            (report.ops[0].op, report.ops[0].count, report.ops[0].narrow),
            (PerfOp::Session, 1, 1)
        );
    }

    #[test]
    fn rewriting_keeps_the_newest_half() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PERF_FILE);
        let now = at(100 * DAY_SECS);
        let mut log = PerfLog::open(file.clone(), now);
        log.record(
            &batch(&[(PerfOp::Home, 1, false), (PerfOp::Home, 2, false)]),
            now,
        )
        .unwrap();
        log.rewrite(now).unwrap();
        let reopened = PerfLog::open(file, now);
        assert_eq!(reopened.report(1, now).ops[0].count, 2);
    }
}
