//! レビューの当たり外れの記録（#249 の最初の段）。独立レビューの担当が出した判断を1件ずつ、
//! `<data_dir>/review-findings.jsonl` に1行（JSON）で残し、差し戻しの指摘には後で結果を足す。
//!
//! - 判断（`"type": "verdict"`）：レビュー担当を呼んだときだけ（決まった検査の差し戻しと、前の判断の
//!   引き継ぎは数えない）。誰の判断か（モデル・指示の版・足した AI の構成、`reviewer`）と、
//!   だれが書いた PR か（実行役とモデル、`author`、#851）、通したか、
//!   当たった項目（`kind`）、再現があったか、理由、読んだ差分の指紋（`diff`）を残す。
//! - 結果（`"type": "outcome"`）：
//!   - 差し戻した PR の次の head の判断が出たとき、差分の指紋が変わっていれば `adopted`（直した）、
//!     同じなら `rejected`（差分は変えず、本文などで押し返した）。どちらか分からなければ書かない。
//!     同じ head のまま題・本文だけを直して読み直した件（[`super::reread`]）も書かない。本文への指摘を
//!     本文で直したのか、差分への指摘を押し返したのかが、差分からは分からないため。
//!   - 差し戻しのまま PR が開いている一覧から消えたら `pr_closed`（閉じたか、レビューの外で merge
//!     された）。
//!   - マージキューで merge された PR が、ほかの PR を戻す PR（題が `Revert` で始まる）なら、戻された
//!     PR に `reverted`（後で問題になった）。これは判断ごとでなく PR ごとに書く。
//!
//! AI のレビューが直しにつながったかを、レビューの後にファイルが変わったかで測る方法
//! （arXiv 2508.18771）を、差分全体の指紋で簡単にしたもの。レビュー担当ごとの採点表は次の段で作る。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::*;
use deck_sources::QueuePr;
use serde::{Deserialize, Serialize};

use super::super::{Service, lock};
use super::QueueRepo;

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const REVIEW_FINDINGS_FILE: &str = "review-findings.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 4 << 20;

/// 理由の上限（文字数）。
const REASON_CHARS: usize = 1500;

/// 差し戻しの指摘の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FindingOutcome {
    /// 次の head で差分が変わった（指摘を採って直した）。
    Adopted,
    /// 次の head でも差分が同じ（指摘を採らずに押し返した）。
    Rejected,
    /// 差し戻しのまま、PR が開いている一覧から消えた。
    PrClosed,
    /// merge のあとで、この PR を戻す PR が merge された（後で問題になった）。
    Reverted,
}

/// 記録の1行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum FindingLine {
    Verdict {
        v: u32,
        /// レビューの記録の ID。結果の行がこれを指す。
        review: String,
        at: String,
        project: String,
        /// `owner/name`（小文字）。
        repo: String,
        pr: u32,
        head: String,
        /// レビュー担当（モデルと指示の版、足した AI の構成）。
        reviewer: String,
        /// PR を書いた作業の実行役とモデル（#851）。分からなければ省く。前の版の行にはない。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        pass: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// 差し戻しに再現（`再現:`）が添えてあったか。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repro: bool,
        reason: String,
        /// 読んだ差分の変えた行の指紋（16進）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
    },
    Outcome {
        v: u32,
        /// 結果が当てはまる判断（`reverted` は PR ごとなので `None`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<String>,
        at: String,
        repo: String,
        pr: u32,
        outcome: FindingOutcome,
        /// 結果を決めた head（`adopted`・`rejected`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        /// 戻した PR の番号（`reverted`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_pr: Option<u32>,
    },
}

/// 結果を待っている差し戻し：レビューの ID と、読んだ差分の指紋。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Open {
    review: String,
    head: String,
    diff: Option<String>,
}

/// 結果を待っている差し戻しと、書いた「戻された」の覚え。
#[derive(Debug, Default)]
pub(crate) struct ReviewFindings {
    /// `None` なら残さない。
    file: Option<PathBuf>,
    /// （リポジトリ, PR）ごとの、最後の差し戻し。
    open: HashMap<(String, u32), Open>,
    /// 書いた（リポジトリ, 戻された PR, 戻した PR）。
    reverted: HashSet<(String, u32, u32)>,
}

impl ReviewFindings {
    /// 残したファイルを読み、結果を待っている差し戻しを覚え直す。読めない行は飛ばす。
    pub(crate) fn open(file: PathBuf) -> Self {
        let mut memory = Self {
            file: Some(file.clone()),
            ..Self::default()
        };
        if let Ok(text) = std::fs::read_to_string(&file) {
            memory.replay(&text);
        }
        memory
    }

    /// 記録のファイル。残さないときは `None`。
    pub(crate) fn path(&self) -> Option<PathBuf> {
        self.file.clone()
    }

    fn replay(&mut self, text: &str) {
        self.open.clear();
        self.reverted.clear();
        for line in text.lines() {
            let Ok(line) = serde_json::from_str::<FindingLine>(line) else {
                continue;
            };
            self.apply(&line);
        }
    }

    /// 1行を覚えに当てる。
    fn apply(&mut self, line: &FindingLine) {
        match line {
            FindingLine::Verdict {
                review,
                repo,
                pr,
                head,
                pass,
                diff,
                ..
            } => {
                let key = (repo.clone(), *pr);
                match pass {
                    true => {
                        self.open.remove(&key);
                    }
                    false => {
                        self.open.insert(
                            key,
                            Open {
                                review: review.clone(),
                                head: head.clone(),
                                diff: diff.clone(),
                            },
                        );
                    }
                }
            }
            FindingLine::Outcome {
                review,
                repo,
                pr,
                outcome,
                by_pr,
                ..
            } => {
                if *outcome == FindingOutcome::Reverted {
                    if let Some(by) = by_pr {
                        self.reverted.insert((repo.clone(), *pr, *by));
                    }
                    return;
                }
                let key = (repo.clone(), *pr);
                if self.open.get(&key).map(|o| Some(&o.review)) == Some(review.as_ref()) {
                    self.open.remove(&key);
                }
            }
        }
    }

    /// 行を覚えに当ててからファイルに足す。
    fn write(&mut self, lines: Vec<FindingLine>) -> std::io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        for line in &lines {
            self.apply(line);
            text.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(text.as_bytes())?;
        drop(out);
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.trim()?;
        }
        Ok(())
    }

    /// 新しい方から [`MAX_BYTES`] の半分までを残して書き直す。
    fn trim(&mut self) -> std::io::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        let text = std::fs::read_to_string(&file)?;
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
        std::fs::rename(&tmp, &file)?;
        self.replay(&body);
        Ok(())
    }
}

fn repo_name(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_lowercase()
}

/// 戻す PR が戻した PR の番号。題が `Revert` で始まるときだけ、題と本文の `#番号` を拾う
/// （GitHub の Revert ボタンの題 `Revert "… (#12)"` と本文 `Reverts owner/name#12`）。
pub(crate) fn reverted_prs(title: &str, body: &str, own: u32) -> Vec<u32> {
    if !title.trim_start().to_lowercase().starts_with("revert") {
        return Vec::new();
    }
    let mut found: Vec<u32> = Vec::new();
    for text in [title, body] {
        let mut rest = text;
        while let Some(at) = rest.find('#') {
            rest = &rest[at + 1..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(number) = digits.parse::<u32>()
                && number != own
                && !found.contains(&number)
            {
                found.push(number);
            }
        }
    }
    found
}

/// 1件の判断の、記録に要る中身。
pub(crate) struct Judged<'a> {
    pub review: &'a PrReview,
    pub reviewer: Option<&'a str>,
    /// PR を書いた作業の実行役とモデル（[`Service::pr_author`]）。
    pub author: Option<&'a str>,
    pub verdict: &'a deck_agent::PrVerdict,
    pub diff: Option<&'a str>,
}

impl Service {
    fn write_findings(&self, lines: Vec<FindingLine>) {
        if let Err(error) = lock(&self.review_findings).write(lines) {
            eprintln!("deck-service: レビューの当たり外れの記録を書けない: {error}");
        }
    }

    /// PR を書いた作業の実行役とモデル（#851）。PR につながる Track の作業セッションの、最後の起動の記録から取る。違うものが
    /// 2つ以上あれば、どれが書いたかは分からないので、全部をつなぐ。起動の記録のモデルは `opus` のような別名のことがあり、
    /// 起こし直すと変わるので、解いた名前（[`SessionProvenance::last_model`]）を先に使う。記録がないか読めなければ `None`。
    pub(super) fn pr_author(&self, pr: &GitHubItem) -> Option<String> {
        let found = self.pr_provenance(pr.clone());
        let found = found
            .map_err(|error| {
                eprintln!("deck-service: PR を書いた作業を読めない: {}", error.message)
            })
            .ok()?;
        let sessions = found.tracks.into_iter().flat_map(|track| track.sessions);
        let authors: BTreeSet<String> = sessions
            .filter_map(|session| {
                let last = session.launches.last()?;
                let model = session.last_model.as_deref().or(last.model.as_deref());
                Some(match model {
                    Some(model) => format!("{} {model}", last.executor),
                    None => last.executor.clone(),
                })
            })
            .collect();
        let authors: Vec<String> = authors.into_iter().collect();
        (!authors.is_empty()).then(|| authors.join(" と "))
    }

    /// レビューの判断が出たときに呼ぶ。前の差し戻しの結果を決め、レビュー担当の判断なら記録する。
    pub(super) fn note_review_finding(&self, judged: Judged<'_>, now: Timestamp) {
        let review = judged.review;
        let repo = repo_name(review.pr.repo());
        let pr = review.pr.number().0;
        let mut lines = Vec::new();
        let open = lock(&self.review_findings)
            .open
            .get(&(repo.clone(), pr))
            .cloned();
        if let Some(open) = open
            && open.head != review.head_sha
            && let (Some(before), Some(after)) = (&open.diff, judged.diff)
        {
            let outcome = match before.as_str() == after {
                true => FindingOutcome::Rejected,
                false => FindingOutcome::Adopted,
            };
            lines.push(FindingLine::Outcome {
                v: VERSION,
                review: Some(open.review),
                at: now.to_string(),
                repo: repo.clone(),
                pr,
                outcome,
                head: Some(review.head_sha.clone()),
                by_pr: None,
            });
        }
        if let Some(reviewer) = judged.reviewer {
            let verdict = judged.verdict;
            let reason: String = verdict.reason.chars().take(REASON_CHARS).collect();
            lines.push(FindingLine::Verdict {
                v: VERSION,
                review: review.id.0.clone(),
                at: now.to_string(),
                project: review.project.0.clone(),
                repo,
                pr,
                head: review.head_sha.clone(),
                reviewer: reviewer.to_string(),
                author: judged.author.map(str::to_string),
                pass: verdict.pass,
                kind: verdict.kind.clone(),
                repro: !verdict.pass && verdict.reason.contains("\n\n再現:\n"),
                reason,
                diff: judged.diff.map(str::to_string),
            });
        }
        self.write_findings(lines);
    }

    /// 開いている PR の一覧（`open`）にない PR の、結果を待っている差し戻しを `pr_closed` にする。
    pub(super) fn close_findings(&self, config: &QueueRepo, open: &[QueuePr], now: Timestamp) {
        let repo = repo_name(&config.repo);
        let gone: Vec<(u32, String)> = lock(&self.review_findings)
            .open
            .iter()
            .filter(|((r, number), _)| *r == repo && !open.iter().any(|p| p.number == *number))
            .map(|((_, number), o)| (*number, o.review.clone()))
            .collect();
        let lines = gone
            .into_iter()
            .map(|(pr, review)| FindingLine::Outcome {
                v: VERSION,
                review: Some(review),
                at: now.to_string(),
                repo: repo.clone(),
                pr,
                outcome: FindingOutcome::PrClosed,
                head: None,
                by_pr: None,
            })
            .collect();
        self.write_findings(lines);
    }

    /// merge された PR が戻す PR なら、戻された PR に `reverted` を書く。
    pub(super) fn note_revert(&self, repo: &RepoRef, merged: u32, title: &str, body: &str) {
        let name = repo_name(repo);
        let now = self.clock.now();
        let lines: Vec<FindingLine> = reverted_prs(title, body, merged)
            .into_iter()
            .filter(|pr| {
                !lock(&self.review_findings)
                    .reverted
                    .contains(&(name.clone(), *pr, merged))
            })
            .map(|pr| FindingLine::Outcome {
                v: VERSION,
                review: None,
                at: now.to_string(),
                repo: name.clone(),
                pr,
                outcome: FindingOutcome::Reverted,
                head: None,
                by_pr: Some(merged),
            })
            .collect();
        self.write_findings(lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revert_prs_name_the_reverted_number() {
        assert_eq!(
            reverted_prs(
                "Revert \"通知をまとめる (#12)\"",
                "Reverts sorairodesk/projectdeck#12",
                30
            ),
            [12]
        );
        assert!(reverted_prs("通知をまとめる (#12)", "", 30).is_empty());
        assert_eq!(reverted_prs("Revert #5 と #6", "", 5), [6]);
    }

    #[test]
    fn reopening_the_file_keeps_only_findings_without_an_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(REVIEW_FINDINGS_FILE);
        let verdict = |review: &str, pr: u32, pass: bool| FindingLine::Verdict {
            v: VERSION,
            review: review.into(),
            at: "t".into(),
            project: "p".into(),
            repo: "o/r".into(),
            pr,
            head: format!("h-{review}"),
            reviewer: "fake".into(),
            author: None,
            pass,
            kind: None,
            repro: false,
            reason: "r".into(),
            diff: Some("d".into()),
        };
        let mut memory = ReviewFindings::open(file.clone());
        memory
            .write(vec![
                verdict("a", 1, false),
                verdict("b", 2, false),
                FindingLine::Outcome {
                    v: VERSION,
                    review: Some("a".into()),
                    at: "t".into(),
                    repo: "o/r".into(),
                    pr: 1,
                    outcome: FindingOutcome::Adopted,
                    head: None,
                    by_pr: None,
                },
                verdict("c", 3, false),
                verdict("d", 3, true),
            ])
            .unwrap();
        let again = ReviewFindings::open(file);
        let open: Vec<&String> = again.open.values().map(|o| &o.review).collect();
        assert_eq!(open, ["b"]);
    }
}
