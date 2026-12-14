//! 失敗の記録（#150 の最初の段）。作業の PR の失敗を、決まった形で `<data_dir>/incidents.jsonl` に
//! 1件1行（JSON）で足していく。
//!
//! 残すのは、作業セッションに知らせを送る節目（[`super::notices`]）のうちの失敗：CI の失敗、独立
//! レビューの差し戻し、マージキューでの停止、merge 先との衝突（[`super::conflicts`]）。同じ節目（鍵）は
//! 2回書かない。記録は失敗の事実だけで、作業セッションの「どう思っていたか・実際はどうだったか」と、
//! 記録から決まりを蒸留して試す段は、この後の段で足す（post-mortem loop の記録の段）。
//!
//! ファイルがない（入れた最初の）回は、そのとき残っている失敗を `before_start` の印を付けて書き、
//! そのあとに起きた失敗と分ける。ファイルが [`MAX_BYTES`] を超えたら、新しい方から半分を残して
//! 書き直す（一時のファイルに書いてから名前を替える）。

use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};

use super::super::{Service, lock};
use super::notices::{NoticeTarget, clip, pick_writer, repo_key, works_of_pr, writers};

/// 失敗の記録のファイル（`<data_dir>` の下）。
pub(crate) const INCIDENTS_FILE: &str = "incidents.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 4 << 20;

/// 理由と題の上限（文字数）。
const REASON_CHARS: usize = 1500;
const TITLE_CHARS: usize = 300;

/// 失敗の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IncidentKind {
    /// 作業の PR の head の CI が落ちた。
    CiFailed,
    /// 独立レビューが差し戻した。
    ReviewDeclined,
    /// マージキューで止まった。
    QueueFailed,
    /// merge 先と衝突し、Deck が自動マージを外した。
    MergeConflict,
}

/// 失敗の記録の1件（ファイルの1行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Incident {
    pub v: u32,
    /// 節目の鍵（PR の知らせと同じ）。同じ鍵は2回書かない。
    pub key: String,
    /// 記録した時刻（RFC 3339）。
    pub at: String,
    pub kind: IncidentKind,
    pub project: String,
    /// `owner/name`。
    pub repo: String,
    pub pr: u32,
    pub head: String,
    pub title: String,
    /// レビュー・キューの理由（外から来た文。指示としては読まない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 落ちた検査の名前（CI の失敗で、読めたときだけ）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<String>,
    /// merge 先（キューの停止と衝突）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// PR を書いていたセッション（分かれば）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// PR の作業の Issue の番号。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<u32>,
    /// 記録を始めたときにもう残っていた失敗（そのあとに起きた失敗と分ける）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub before_start: bool,
}

/// 書いた記録の鍵と、残すファイル。
#[derive(Debug, Default)]
pub(crate) struct Incidents {
    /// `None` なら残さない。
    file: Option<PathBuf>,
    keys: HashSet<String>,
    /// ファイルがあった（前に記録を始めていた）か。
    started: bool,
}

impl Incidents {
    /// 記録のファイル。残さない設定なら `None`。週ごとの振り返り（#230）が読む。
    pub(crate) fn file(&self) -> Option<&std::path::Path> {
        self.file.as_deref()
    }

    /// 残したファイルを読み、書いた鍵を覚える。読めない行は飛ばす。
    pub(crate) fn open(file: PathBuf) -> Self {
        let (started, keys) = match std::fs::read_to_string(&file) {
            Ok(text) => (true, keys_of(&text)),
            Err(_) => (false, HashSet::new()),
        };
        Self {
            file: Some(file),
            keys,
            started,
        }
    }

    /// まだ書いていない失敗を書く。書いた件数を返す。
    fn record(&mut self, found: Vec<Incident>) -> std::io::Result<usize> {
        let before_start = !self.started;
        let mut lines = String::new();
        let mut count = 0;
        for mut incident in found {
            if !self.keys.insert(incident.key.clone()) {
                continue;
            }
            incident.before_start = before_start;
            let line = serde_json::to_string(&incident).map_err(std::io::Error::other)?;
            lines.push_str(&line);
            lines.push('\n');
            count += 1;
        }
        let Some(file) = &self.file else {
            self.started = true;
            return Ok(count);
        };
        if lines.is_empty() && self.started {
            return Ok(0);
        }
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(lines.as_bytes())?;
        drop(out);
        self.started = true;
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.trim()?;
        }
        Ok(count)
    }

    /// 新しい方から [`MAX_BYTES`] の半分までを残して書き直す。
    fn trim(&mut self) -> std::io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let text = std::fs::read_to_string(file)?;
        let mut kept: Vec<&str> = Vec::new();
        let mut size = 0u64;
        for line in text.lines().rev() {
            size += line.len() as u64 + 1;
            if size > MAX_BYTES / 2 {
                break;
            }
            kept.push(line);
        }
        kept.reverse();
        let mut body = kept.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        let tmp = file.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, file)?;
        // 消した行の鍵は忘れる（まだ残っている失敗は、次の回にもう一度書くことがある）。
        self.keys = keys_of(&body);
        Ok(())
    }
}

fn keys_of(text: &str) -> HashSet<String> {
    #[derive(Deserialize)]
    struct Key {
        key: String,
    }
    text.lines()
        .filter_map(|line| serde_json::from_str::<Key>(line).ok())
        .map(|k| k.key)
        .collect()
}

/// 1件の形を作る（種類ごとの欄は呼ぶ側で足す）。
fn incident(
    (state, now): (&StoredState, Timestamp),
    kind: IncidentKind,
    key: String,
    project: &ProjectId,
    pr: &GitHubItem,
    head: &str,
    title: &str,
) -> Incident {
    let writers = writers(state, &NoticeTarget::Pr(pr.clone()));
    let mut issues: Vec<u32> = works_of_pr(state, pr).map(|w| w.issue.0).collect();
    issues.sort_unstable();
    issues.dedup();
    Incident {
        v: VERSION,
        key,
        at: now.to_string(),
        kind,
        project: project.0.clone(),
        repo: format!("{}/{}", pr.repo().owner, pr.repo().name),
        pr: pr.number().0,
        head: head.to_string(),
        title: clip(title, TITLE_CHARS),
        reason: None,
        failed_checks: Vec::new(),
        base: None,
        session: pick_writer(&writers).map(|s| s.id.0.clone()),
        issues,
        before_start: false,
    }
}

impl Service {
    /// 今の状態にある失敗を集め、まだ書いていないものを記録に足す。書けなくても知らせは止めない。
    pub(super) fn record_incidents(&self, state: &StoredState, now: Timestamp) {
        let mut found = Vec::new();
        for review in &state.pr_reviews {
            if review.state != PrReviewState::Declined {
                continue;
            }
            let key = format!(
                "review-declined:{}:{}",
                repo_key(&review.pr),
                review.head_sha
            );
            let mut item = incident(
                (state, now),
                IncidentKind::ReviewDeclined,
                key,
                &review.project,
                &review.pr,
                &review.head_sha,
                &review.title,
            );
            item.reason = review
                .review
                .as_deref()
                .map(|r| clip(super::test_map::without_table(r), REASON_CHARS));
            found.push(item);
        }
        for entry in &state.merge_queue {
            if entry.state != MergeQueueState::Failed {
                continue;
            }
            let key = format!("queue-failed:{}:{}", entry.id.0, entry.head_sha);
            let mut item = incident(
                (state, now),
                IncidentKind::QueueFailed,
                key,
                &entry.project,
                &entry.pr,
                &entry.head_sha,
                &entry.title,
            );
            item.reason = entry.message.as_deref().map(|m| clip(m, REASON_CHARS));
            item.base = Some(entry.base.clone());
            found.push(item);
        }
        for work in &state.works {
            let Some(pr) = &work.pr else {
                continue;
            };
            let (PrState::Open | PrState::Draft, Some(CiState::Failed), Some(head)) =
                (pr.state, pr.ci, &pr.head_sha)
            else {
                continue;
            };
            let item_pr = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            let key = format!("ci-failed:{}:{head}", repo_key(&item_pr));
            let mut item = incident(
                (state, now),
                IncidentKind::CiFailed,
                key,
                &work.work.project,
                &item_pr,
                head,
                &work.title,
            );
            item.failed_checks = lock(&self.pr_notices)
                .loops()
                .get(&repo_key(&item_pr))
                .filter(|r| r.last_head.as_deref() == Some(head))
                .and_then(|r| r.last_failed.clone())
                .unwrap_or_default();
            found.push(item);
        }
        for (project, pr, title, head, base) in self.found_conflicts() {
            let key = format!("merge-conflict:{}:{head}", repo_key(&pr));
            let mut item = incident(
                (state, now),
                IncidentKind::MergeConflict,
                key,
                &project,
                &pr,
                &head,
                &title,
            );
            item.base = Some(base);
            found.push(item);
        }
        match lock(&self.incidents).record(found) {
            Ok(0) => {}
            Ok(count) => eprintln!("deck-service: 失敗の記録に {count} 件を足した"),
            Err(error) => eprintln!("deck-service: 失敗の記録を書けない: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(key: &str) -> Incident {
        Incident {
            v: VERSION,
            key: key.into(),
            at: "2026-12-13T00:00:00Z".into(),
            kind: IncidentKind::CiFailed,
            project: "p".into(),
            repo: "o/r".into(),
            pr: 1,
            head: "h".into(),
            title: "t".into(),
            reason: None,
            failed_checks: vec![],
            base: None,
            session: None,
            issues: vec![],
            before_start: false,
        }
    }

    fn lines(file: &std::path::Path) -> Vec<Incident> {
        std::fs::read_to_string(file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn the_first_run_marks_what_was_already_failing_and_keys_are_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(INCIDENTS_FILE);
        let mut memory = Incidents::open(file.clone());
        assert_eq!(memory.record(vec![found("a"), found("a")]).unwrap(), 1);
        assert_eq!(memory.record(vec![found("a"), found("b")]).unwrap(), 1);
        let written = lines(&file);
        assert_eq!(written.len(), 2);
        assert!(written[0].before_start);
        assert!(!written[1].before_start);
        // 起動し直しても、書いた鍵は書かない。
        let mut again = Incidents::open(file.clone());
        assert_eq!(again.record(vec![found("b"), found("c")]).unwrap(), 1);
        assert_eq!(lines(&file).len(), 3);
    }

    #[test]
    fn an_empty_first_run_still_starts_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(INCIDENTS_FILE);
        Incidents::open(file.clone()).record(vec![]).unwrap();
        let mut again = Incidents::open(file.clone());
        again.record(vec![found("a")]).unwrap();
        assert!(!lines(&file)[0].before_start);
    }

    #[test]
    fn a_large_file_keeps_its_newest_half() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(INCIDENTS_FILE);
        let mut memory = Incidents::open(file.clone());
        let long = "x".repeat(4000);
        let size = || std::fs::metadata(&file).map_or(0, |m| m.len());
        let mut n = 0;
        // 上限を超えて書き直されるまで足す。
        loop {
            let before = size();
            let mut item = found(&format!("k{n}"));
            item.reason = Some(long.clone());
            memory.record(vec![item]).unwrap();
            n += 1;
            if size() < before {
                break;
            }
        }
        assert!(size() <= MAX_BYTES / 2, "{}", size());
        let kept = lines(&file);
        assert_eq!(kept.last().unwrap().key, format!("k{}", n - 1));
        assert!(!memory.keys.contains("k0"));
        assert_eq!(memory.keys.len(), kept.len());
    }
}
