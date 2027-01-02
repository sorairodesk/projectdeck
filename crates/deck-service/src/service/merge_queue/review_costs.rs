//! 独立レビューの費用の記録（#2832）。レビュー担当を1回呼ぶごとに、`<data_dir>/review-costs.jsonl` に
//! 1行（JSON）足す。使い捨てのレビュー担当はターンの記録を残さないので、費用の台帳
//! （[`super::super::costs`]）はこのファイルから足して数える。予算の決まりと費用の見張りは数えない。
//!
//! - 呼んだスレッドがその場で足すので、失敗した回、読み直した回、結果を受け取る前にサービスを入れ替えた回も
//!   残る。前の判断の引き継ぎと決まった検査は担当を呼ばないので、行がない。
//! - 数を返さない担当（2人目の Antigravity）や、結果が届かなかった回は、`cost_usd` と `tokens` を省く
//!   （0 とは書かない）。
//! - 担当を起動できなかった回と、飛ばした回（ログインしていない、枠が切れた、など）は、何も使っていないので
//!   残さない。
//! - 消さない（Track の始めからの累計に使う）。読めない行は飛ばす。

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_agent::{AgentError, PrReviewReply};
use deck_api::{ProjectId, Timestamp, Usage};
use serde::{Deserialize, Serialize};

use crate::Clock;

/// 記録のファイル。[`super::review_findings`] のファイルと同じフォルダに置く。
const REVIEW_COSTS_FILE: &str = "review-costs.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// 使ったトークンの数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::service) struct Tokens {
    pub input: u32,
    pub output: u32,
    pub cache_read: u32,
}

/// 記録の1行。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::service) struct ReviewCost {
    pub v: u32,
    /// 行の種類。今はレビュー（`review`）だけ。
    pub kind: String,
    /// 担当が終わった時刻。
    pub at: Timestamp,
    pub project: ProjectId,
    /// `owner/name`（小文字）。
    pub repo: String,
    pub pr: u32,
    pub head: String,
    /// レビュー担当（モデルの指定と指示の版）。
    pub reviewer: String,
    /// 判断が返ったか。
    pub ok: bool,
    /// 実際に動いたモデル。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// API の単価に直した費用。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
}

impl ReviewCost {
    /// 台帳が数える量。費用もトークンも分からない行は `None`。
    pub(in crate::service) fn usage(&self) -> Option<Usage> {
        if self.cost_usd.is_none() && self.tokens.is_none() {
            return None;
        }
        let tokens = self.tokens.unwrap_or(Tokens {
            input: 0,
            output: 0,
            cache_read: 0,
        });
        Some(Usage {
            input_tokens: tokens.input,
            output_tokens: tokens.output,
            cache_read_tokens: tokens.cache_read,
            cost_usd: self.cost_usd.unwrap_or(0.0),
        })
    }
}

/// 1件の PR のレビューで担当を呼んだ分を足す先。レビューのスレッドに持たせる。
#[derive(Clone)]
pub(super) struct ReviewMeter {
    /// `None` なら残さない。
    pub file: Option<PathBuf>,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub project: ProjectId,
    pub repo: String,
    pub pr: u32,
    pub head: String,
}

impl ReviewMeter {
    /// 担当を1回呼んだ結果を残す。残せなくてもレビューは止めない。
    pub(super) fn note(&self, reviewer: &str, reply: &PrReviewReply) {
        let Some(file) = &self.file else {
            return;
        };
        if matches!(
            reply.verdict,
            Err(AgentError::Spawn(_) | AgentError::ReviewSkipped(_))
        ) {
            return;
        }
        let tokens = reply
            .usage
            .as_ref()
            .map(|usage| Tokens {
                input: usage.input_tokens,
                output: usage.output_tokens,
                cache_read: usage.cache_read_tokens,
            })
            .filter(|t| t.input > 0 || t.output > 0 || t.cache_read > 0);
        let line = ReviewCost {
            v: VERSION,
            kind: "review".into(),
            at: self.clock.now(),
            project: self.project.clone(),
            repo: self.repo.clone(),
            pr: self.pr,
            head: self.head.clone(),
            reviewer: reviewer.into(),
            ok: reply.verdict.is_ok(),
            model: reply.model.clone(),
            cost_usd: reply
                .usage
                .as_ref()
                .map(|usage| usage.cost_usd)
                .filter(|cost| cost.is_finite() && *cost > 0.0),
            tokens,
        };
        if let Err(error) = append(file, &line) {
            eprintln!(
                "deck-service: レビューの費用（{}）を残せない: {error}",
                file.display()
            );
        }
    }
}

/// `findings`（レビューの当たり外れの記録）と同じフォルダの、費用の記録のファイル。
pub(in crate::service) fn file_beside(findings: &Path) -> PathBuf {
    findings.with_file_name(REVIEW_COSTS_FILE)
}

fn append(file: &Path, line: &ReviewCost) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
    text.push('\n');
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(file)?;
    // 書きかけで止まった行に、この行をつなげない。
    if !crate::service::run_outcomes::ends_with_newline(&mut out)? {
        text.insert(0, '\n');
    }
    out.write_all(text.as_bytes())
}

/// `since` 以後・`until` より前の行。ファイルがなければ空で、読めない行は飛ばす。
pub(in crate::service) fn between(
    file: &Path,
    since: Timestamp,
    until: Timestamp,
) -> Vec<ReviewCost> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "deck-service: レビューの費用（{}）を読めない: {error}",
                    file.display()
                );
            }
            return Vec::new();
        }
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str::<ReviewCost>(line).ok())
        .filter(|cost| cost.at >= since && cost.at < until)
        .collect()
}

#[cfg(test)]
mod tests {
    use deck_agent::PrVerdict;

    use super::*;
    use crate::FixedClock;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    fn meter(file: &Path) -> ReviewMeter {
        ReviewMeter {
            file: Some(file.to_path_buf()),
            clock: Arc::new(FixedClock(at(0))),
            project: ProjectId("deck".into()),
            repo: "example/deck".into(),
            pr: 7,
            head: "h1".into(),
        }
    }

    fn reply(verdict: Result<(), AgentError>, cost_usd: Option<f64>) -> PrReviewReply {
        PrReviewReply {
            verdict: verdict.map(|()| PrVerdict {
                pass: true,
                reason: "よい".into(),
                test_ideas: None,
                kind: None,
            }),
            usage: cost_usd.map(|cost_usd| Usage {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_tokens: 3,
                cost_usd,
            }),
            model: cost_usd.map(|_| "model-a".into()),
        }
    }

    #[test]
    fn unknown_costs_are_omitted_and_broken_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(REVIEW_COSTS_FILE);
        let meter = meter(&file);
        meter.note("claude", &reply(Ok(()), Some(0.5)));
        // 書きかけの行と、UTF-8 でない行。
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"{\"v\":1,\n\xff\xfe\n{\"v\":1")
            .unwrap();
        let failed = Err(AgentError::Review("形が違う".into()));
        meter.note("claude", &reply(failed, Some(0.25)));
        meter.note("agy", &reply(Ok(()), None));
        // 何も使っていない回は残さない。
        let skipped = Err(AgentError::ReviewSkipped("枠が切れた".into()));
        meter.note("agy", &reply(skipped, None));
        let absent = Err(AgentError::Spawn("claude がない".into()));
        meter.note("claude", &reply(absent, None));

        let read = between(&file, at(0), at(1));
        let seen: Vec<_> = read
            .iter()
            .map(|c| (c.reviewer.as_str(), c.ok, c.cost_usd))
            .collect();
        assert_eq!(
            seen,
            [
                ("claude", true, Some(0.5)),
                ("claude", false, Some(0.25)),
                ("agy", true, None),
            ]
        );
        assert!(read[2].usage().is_none());
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        let unknown = text.lines().last().unwrap();
        assert!(!unknown.contains("cost_usd"), "{unknown}");
        assert!(between(&file, at(1), at(2)).is_empty());
        assert!(between(&dir.path().join("none.jsonl"), at(0), at(1)).is_empty());
    }
}
