//! マージキューの前の段：独立レビューと、キューに入れるかの判断（[`deck_api::PrReview`]）。
//!
//! 定期の処理（[`Service::advance_reviews`]）が、`auto_enqueue` のリポジトリの開いている PR ごとに次を行う。
//!
//! 1. 独立レビュー：まだ読んでいない head の PR を、独立したレビュー担当（[`deck_agent::PrReviewer`]）に
//!    読ませる。CI は待たず、別のスレッドで並列に（`review_parallel` 件まで）読む。Draft は head が
//!    [`DRAFT_QUIET_SECS`] 変わっていないものだけ（作業セッションが書いている途中の PR を読まないため）。
//!    書いている Deck の作業セッションがどれも手を止めていれば、待つのは
//!    [`super::notices::DRAFT_IDLE_QUIET_SECS`] でよい。
//!    通さなければ「差し戻し」で止め、差分か題・本文が変わる push か、題・本文の直し
//!    （[`super::reread`]）があれば読み直す。AI が差し戻した head と差分も題・本文も同じ push は、
//!    AI を呼ばずに同じ理由で差し戻す（#2216）。AI を呼ぶ前に決まった検査
//!    （[`super::prechecks`]）を通し、書きかけの印と秘密の形はその場で差し戻す。差分と
//!    題・本文が前に通した head と同じなら（develop の取り込みだけ）、読み直さずに前の判断を引き継ぐ。
//! 2. キューに入れるかの判断：レビューを通した PR を、決まり（[`super::rules`]）で「今キューに
//!    入れてよいか」を決める。入れてよければキューに入れ（Draft なら先に Ready にする）、見送ったら定期の
//!    処理のたびに決め直す（GitHub を読み直さず AI も使わないので軽い）。理由が変わったときだけ記録を書く。
//! 3. ここから先はマージキュー（入った順に、CI が通り次第 merge する）。
//!
//! 1人目が通した PR のうち、決めた区画かファイルに触るものは、2人目のレビュー担当（[`SecondReview`]、
//! 別の会社のモデル。#685）にも読ませる。2人目の指摘は「別の目の指摘」としてレビューの記録に足し、
//! merge を止めるのは再現を付けた「誤り」だけにする。2人目が読めなかったときは
//! 「別の目のレビューなし（理由）」を残して先へ進める。
//!
//! レビューは `claude` を動かして時間がかかるので、キューのロック（`queue_lock`）を持ったまま
//! 待たない。別のスレッドの結果を [`Jobs`] に残し、次の回の定期の処理が受け取って記録する。記録は
//! 保存するので、サービスを入れ替えても同じ head を読み直さない（途中だった件だけやり直す）。
//!
//! bot の停止中と、リポジトリが保護中のあいだ（#773）も、読むことと結果の保存は続ける
//! （[`Service::review_only_repo`]）。通した件は「判断中」で止め、キューに入れるか・Ready 化・判断待ちは、
//! 再開後に今の PR と head を見て決める。結果の回収は、始めたあとに対象から外れた PR でも行う。

use std::collections::{HashMap, HashSet};

use std::sync::Arc;

use deck_agent::{
    AgentError, KIND_NEEDS_REPRO, MAX_REVIEW_DIFF_CHARS, PrReviewRequest, PrReviewer, PrVerdict,
    escaped_review_len,
};
use deck_api::{PrReview, PrReviewId, PrReviewState, ReviewBasis, ReviewSource};
use deck_sources::{MergeQueueGitHub, QueuePr};

use super::super::bot_control::Tracked;
use super::prechecks::Prints;
use super::reread::TextAsk;
use super::review_costs::{self, ReviewMeter};
use super::*;

/// レビューに失敗したら、この長さ待ってからやり直す。
const RETRY_SECS: i64 = 600;

/// 続けて失敗すると待つ長さを倍にしていき、この長さで止める。
const RETRY_MAX_SECS: i64 = 3600;

/// `failures` 回続けて失敗したあとに待つ長さ。
fn retry_secs(failures: u32) -> i64 {
    let doubled = RETRY_SECS << failures.saturating_sub(1).min(10);
    doubled.min(RETRY_MAX_SECS)
}

/// Draft の PR は、head がこの長さ変わらなかったらレビューする（作業セッションが書いている途中の
/// PR を読まないため）。
pub(crate) const DRAFT_QUIET_SECS: i64 = 30 * 60;

/// fork からの PR を読まずに止めたときの理由。
pub(crate) const FORK_REASON: &str =
    "fork からの PR は自動では読まない。人が中身を確かめて GitHub で merge してください";

/// レビューを通して、キューに入れるかを決めている件の文。
const PASSED_MESSAGE: &str = "レビューを通した。決まりでキューに入れるかを確かめている";

/// Ready にするのを断られている件の文の頭。
const READY_REFUSED: &str = "Ready にするのを断られた";

/// レビューの記録で、2人目の指摘が始まる印。
pub(crate) const SECOND_FINDINGS: &str = "［別の目の指摘］";

/// 2人目が読めなかったときに記録に残す言葉。
const SECOND_NONE: &str = "別の目のレビューなし";

/// 区画の表（2人目に読ませるかを、変えたファイルの区画で決める）。merge 先のブランチのものを読む
/// （PR の中で表を書き換えて外れることができないように）。
const LANES_TABLE: &str = "docs/lanes.md";

/// 2人目のレビュー担当（別の会社のモデル、#685）。1人目が通した PR のうち、`lanes`（区画の表の名前）か
/// `paths`（ファイルの道のりか `/**` で終わるフォルダ）に触るものだけを読む。
#[derive(Clone)]
pub struct SecondReview {
    pub reviewer: Arc<dyn PrReviewer>,
    pub lanes: Vec<String>,
    pub paths: Vec<String>,
}

/// 差分で触ったファイル（足した・変えた・消した・名前を変えた前後）。2つ目は、道のりを読めなかった
/// ファイルがあったか（そのときは念のため2人目に読ませる）。git が引用符で囲む道のり（ASCII でない文字・
/// `"`・制御文字を含むもの、`core.quotePath`）は、C の形の書き方を戻して読む。
fn touched_files(diff: &str) -> (Vec<String>, bool) {
    let mut files: Vec<String> = Vec::new();
    let mut unread = false;
    // 今のファイルの頭で、道のりを1つでも読めたか（読めなければ `unread`）。
    let mut block: Option<bool> = None;
    let mut in_header = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if block == Some(false) {
                unread = true;
            }
            in_header = true;
            let mut found = false;
            // 中身のない変更（名前だけ・バイナリ）も拾う。空白を含む道のりは下の行で拾い直す。
            if let Some((a, b)) = rest
                .strip_prefix("a/")
                .and_then(|rest| rest.split_once(" b/"))
            {
                found |= push_path(&mut files, a);
                found |= push_path(&mut files, b);
            }
            block = Some(found);
            continue;
        }
        if !in_header {
            continue;
        }
        if line.starts_with("@@") {
            in_header = false;
            continue;
        }
        let value = ["--- ", "+++ ", "rename from ", "rename to "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix));
        let Some(value) = value else {
            continue;
        };
        let value = match value.starts_with('"') {
            true => match unquote(value.trim_end()) {
                Some(value) => value,
                None => continue,
            },
            false => value.trim_end().to_string(),
        };
        if value == "/dev/null" {
            block = block.map(|_| true);
            continue;
        }
        let path = match line.starts_with("rename ") {
            true => Some(value.as_str()),
            false => value
                .strip_prefix("a/")
                .or_else(|| value.strip_prefix("b/")),
        };
        if let Some(path) = path
            && push_path(&mut files, path)
        {
            block = Some(true);
        }
    }
    if block == Some(false) {
        unread = true;
    }
    (files, unread)
}

/// 道のりを足す（重ならないように）。足せる道のりなら `true`。
fn push_path(files: &mut Vec<String>, path: &str) -> bool {
    let path = path.trim_end();
    if path.is_empty() || path.contains('"') {
        return false;
    }
    if !files.iter().any(|f| f == path) {
        files.push(path.to_string());
    }
    true
}

/// git が引用符で囲んだ道のり（`"a/\346\227\245.md"` など）を戻す。読めなければ `None`。
fn unquote(text: &str) -> Option<String> {
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = Vec::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        let byte = match chars.next()? {
            'n' => b'\n',
            't' => b'\t',
            'r' => b'\r',
            'a' => 7,
            'b' => 8,
            'f' => 12,
            'v' => 11,
            '"' => b'"',
            '\\' => b'\\',
            d @ '0'..='3' => {
                let mut value = d.to_digit(8)?;
                for _ in 0..2 {
                    value = value * 8 + chars.next()?.to_digit(8)?;
                }
                u8::try_from(value).ok()?
            }
            _ => return None,
        };
        bytes.push(byte);
    }
    String::from_utf8(bytes).ok()
}

impl SecondReview {
    /// この PR を2人目に読ませるか。区画の表を読めなかったときは、念のため読ませる。
    fn wanted(
        &self,
        github: &dyn MergeQueueGitHub,
        repo: &RepoRef,
        base: &str,
        diff: &str,
    ) -> bool {
        let (files, unread) = touched_files(diff);
        if unread
            || files
                .iter()
                .any(|file| crate::config::path_listed(&self.paths, file))
        {
            return true;
        }
        if self.lanes.is_empty() || files.is_empty() {
            return false;
        }
        match github.file_text(repo, LANES_TABLE, base) {
            Ok(Some(text)) => {
                let table = crate::service::lane_drift::LaneTable::parse(&text);
                files.iter().any(|file| {
                    matches!(table.lane_of(file),
                        crate::service::lane_drift::Lane::Named(lane) if self.lanes.contains(&lane))
                })
            }
            Ok(None) => false,
            Err(error) => {
                eprintln!(
                    "deck-service: 別の目のレビュー: {} の {LANES_TABLE} を読めないので、念のため読ませる: {error}",
                    repo_key(repo)
                );
                true
            }
        }
    }

    /// 1人目が通した判断（`first`、担当 `who`）に2人目の判断を合わせる。止めるのは再現を付けた「誤り」
    /// だけで、そのときの担当は2人目。それ以外は1人目の判断のまま、理由に2人目の指摘か、読めなかった
    /// 理由を足す。当たり外れの記録には、1人目の判断（足す前の理由）と、止めたときだけ2人目の判断を残す。
    fn look(
        &self,
        request: &PrReviewRequest,
        first: PrVerdict,
        who: String,
        meter: &ReviewMeter,
    ) -> Looked {
        let name = self.reviewer.name();
        let mut findings = vec![(who.clone(), first.clone())];
        let mut reviewers = vec![who.clone()];
        let noted = |text: String| PrVerdict {
            reason: format!("{}\n\n{text}", first.reason),
            ..first.clone()
        };
        let reply = self.reviewer.review_counted(request);
        meter.note(&name, &reply);
        let verdict = match reply.verdict.and_then(with_reason) {
            Ok(mut second) => {
                // 2人目の理由はモデルが PR を読んで書くので、記録の文を切る印を含めない。
                second.reason = unmark(&second.reason);
                // 再現の印は deck-agent が付ける（`verdict_from`）。印のない「誤り」は止めない。
                let reproduced = second.kind.as_deref() == Some(KIND_NEEDS_REPRO)
                    && second.reason.contains(REPRO_MARK);
                if !second.pass && reproduced {
                    let reason = format!(
                        "{SECOND_FINDINGS}{name}：差し戻し（{KIND_NEEDS_REPRO}。再現あり）\n{}\n\n\
                         1人目のレビュー（通した）：\n{}",
                        second.reason, first.reason
                    );
                    findings.push((name.clone(), second.clone()));
                    return Looked {
                        verdict: PrVerdict {
                            pass: false,
                            reason,
                            test_ideas: first.test_ideas,
                            kind: second.kind,
                        },
                        reviewers: vec![name, who],
                        findings,
                    };
                }
                let what = match (second.pass, second.kind.as_deref()) {
                    (true, _) => "通す".to_string(),
                    (false, Some(kind)) => format!("差し戻し相当（{kind}）。merge は止めない"),
                    (false, None) => "差し戻し相当。merge は止めない".to_string(),
                };
                reviewers.push(name.clone());
                noted(format!(
                    "{SECOND_FINDINGS}{name}：{what}\n{}",
                    second.reason
                ))
            }
            Err(AgentError::ReviewSkipped(reason)) => {
                let reason = crate::redact::redacted_note(&reason);
                noted(format!("{SECOND_NONE}（{reason}）"))
            }
            Err(error) => {
                let error = crate::redact::redacted_note(&error.to_string());
                let error: String = error.chars().take(200).collect();
                eprintln!(
                    "deck-service: 別の目のレビュー: {} の #{} を読めなかった: {error}",
                    request.repo, request.number
                );
                noted(format!("{SECOND_NONE}（読めなかった: {error}）"))
            }
        };
        Looked {
            verdict,
            reviewers,
            findings,
        }
    }
}

/// 再現の印（deck-agent の `verdict_from` が理由に足すもの。review_findings の `repro` と同じ）。
const REPRO_MARK: &str = "\n\n再現:\n";

/// レビューの記録の文で区切りに使う印を、似た形の文字に置き換える（通知や作業セッションへの差し戻しが
/// 印で文を切るため）。
fn unmark(text: &str) -> String {
    text.replace(super::test_map::SECTION, "[テストの対応]")
        .replace(super::test_ideas::SECTION, "[テストの案]")
        .replace(SECOND_FINDINGS, "[別の目の指摘]")
}

/// 理由が空の判断は、判断として扱わない（#302）。読めなかったのと同じく、読み直す。
fn with_reason(verdict: PrVerdict) -> Result<PrVerdict, AgentError> {
    if verdict.reason.trim().is_empty() {
        return Err(AgentError::Review("判断に理由がない".into()));
    }
    // 2人の理由は、つなぐ前に別々に伏せる（片方の伏字が、もう片方の文を消さないように）。理由と再現も、間の印を
    // 残すために別々に伏せる（印で差し戻すかを決める）。
    let note = crate::redact::redacted_note;
    let parts: Vec<String> = verdict.reason.split(REPRO_MARK).map(note).collect();
    Ok(PrVerdict {
        pass: verdict.pass,
        reason: parts.join(REPRO_MARK),
        test_ideas: verdict.test_ideas.as_deref().map(note),
        kind: verdict.kind.as_deref().map(note),
    })
}

/// 理由のない判断の記録か（前の版のもの）。理由がなければ次の一手を決められないので、読み直す。
fn without_reason(review: &PrReview) -> bool {
    let judged = matches!(
        review.state,
        PrReviewState::Declined | PrReviewState::Judging | PrReviewState::Held
    );
    judged && review.review.as_deref().is_none_or(|r| r.trim().is_empty())
}

/// 2人目と合わせた結果。
struct Looked {
    verdict: PrVerdict,
    /// 読んだ担当。先頭が、判断を決めた担当。
    reviewers: Vec<String>,
    /// 当たり外れの記録に残す（担当, 判断）。
    findings: Vec<(String, PrVerdict)>,
}

/// 1つのレビューの鍵：`owner/name`（小文字）、PR の番号、読んだ head。
type JobKey = (String, u32, String);

/// レビューの結果と、そのときの変更の指紋（差分を読めたときだけ）。
struct Outcome {
    verdict: PrVerdict,
    print: Option<Prints>,
    /// 前に読んだ head（ここに入る）と同じ変更なので、読まずに判断（`verdict.pass`）を引き継いだ。
    inherited: Option<String>,
    /// 変えたファイルとテストの対応表（[`super::test_map`]）か、作れなかったわけ。要らなければ `None`。
    tests: Option<String>,
    /// 完了の条件を読めずに飛ばした Issue（[`super::done_checks::of_issues`]）。
    unread: Option<String>,
    /// 読んだ担当（モデルと指示の版、足した AI の構成）。先頭が、判断を決めた担当。担当を呼ばなければ空（#249）。
    reviewers: Vec<String>,
    /// 当たった決まった検査の名前。AI を呼ばずに差し戻したときだけ。
    check: Option<&'static str>,
    /// 差分の変えた行だけの指紋（[`super::prechecks::diff_print`]）。差分を読めたときだけ（#249）。
    diff: Option<String>,
    /// 当たり外れの記録に残す判断（担当, 判断）の並び。`None` なら（`reviewers` の先頭, `verdict`）を残す。
    /// 2人目も読んだときに、記録の文に足した2人目の指摘を混ぜずに担当ごとの判断を残すため（#685）。
    findings: Option<Vec<(String, PrVerdict)>>,
}

enum Slot {
    Running,
    Done(Result<Box<Outcome>, String>),
    /// この時刻（Unix 秒）までやり直さない。
    RetryAt(i64),
}

/// 動いているレビューと判断と、その結果。サービスを止めると消える（記録が途中の件はやり直す）。
#[derive(Default)]
pub(crate) struct Jobs {
    slots: HashMap<JobKey, Slot>,
    /// Draft の PR ごとの、今の head とそれを最初に見た時刻。
    draft_heads: HashMap<(String, u32), (String, Timestamp)>,
    /// PR ごとの、最後に通した変更の指紋（[`Prints`]）と、レビュー担当が実際に
    /// 読んだ head（引き継ぎが続いても、最初に読んだ head のまま）。メモリだけに持つので、サービスを
    /// 入れ替えたあとの最初の新しい head は読み直す。
    passed: HashMap<(String, u32), (Prints, String)>,
    /// PR ごとの、AI が最後に差し戻した変更。通したら消す。`passed` と同じく、メモリだけに持つ。
    declined: HashMap<(String, u32), Declined>,
    /// PR ごとの、レビューを続けて読めなかった回数。読めたら消す。
    failures: HashMap<(String, u32), u32>,
    /// リポジトリごとの、GitHub から読んだ開いている PR（Draft を含む）の番号。定期の処理が読むたびに
    /// 置き換える。応答に出す終わったレビューを、PR が開いているかで分けるのに使う。まだ読んでいない
    /// リポジトリは、開いている PR がないものとして扱う。
    open_prs: HashMap<String, HashSet<u32>>,
}

/// AI が差し戻した変更。
#[derive(Clone)]
struct Declined {
    /// 差分と題・本文の指紋（[`Prints::exact`]）。
    print: u64,
    /// レビュー担当が実際に読んだ head。
    read: String,
    /// 差し戻しの理由。
    reason: String,
}

/// PR の、前に AI が読んだ判断。
#[derive(Default)]
struct Known {
    passed: Option<(Prints, String)>,
    declined: Option<Declined>,
}

/// 仕事を受け取った結果。
enum Taken {
    /// まだ動いているか、やり直しを待っている。
    Busy,
    /// 動いていない（サービスを入れ替えた、など）。始めてよい。
    Idle,
    Done(Result<Box<Outcome>, String>),
}

fn repo_key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_lowercase()
}

fn review_id(now: Timestamp, pr: &GitHubItem, head: &str) -> PrReviewId {
    let random = RandomState::new().hash_one((pr, head, now.unix_secs()));
    PrReviewId(format!("rv{:x}-{random:016x}", now.unix_secs()))
}

/// 前の版の bot のレビューが通さなかった件（キューの「キューで停止」として残っている）。今は差し戻しを
/// キューの外に記録するので、この件があっても同じ head をもう一度読み、入れてよい。
fn legacy_declined(entry: &MergeQueueEntry) -> bool {
    entry.state == MergeQueueState::Failed
        && entry
            .message
            .as_deref()
            .is_some_and(|m| m.starts_with("bot がレビューで通さなかった"))
}

/// 利用者（か dot）が今の head で入れた PR が、キューから外れているか。外したのは利用者か、Draft に戻した
/// 書き手か、Actions のキューなので、待つ理由がなくなっても Deck は入れ直さない。
fn taken_off(state: &StoredState, config: &QueueRepo, pr: &QueuePr) -> Option<String> {
    super::withdraw::last_entry(state, config, pr)
        .filter(|e| e.head_sha == pr.head_sha && e.state != MergeQueueState::Waiting)
        .filter(|e| super::withdraw::entered_by(state, e).is_none() && !legacy_declined(e))
        .map(|_| {
            "利用者が入れたあとにキューから外れたので、自動では入れ直さない。カードから入れ直すか、新しい\
             変更を push すれば入れる"
                .into()
        })
}

/// 独立レビューをして判断を返す。差分が大きすぎて読めない PR は読ませずに通さない。決まった検査に
/// 当たれば AI を呼ばずに差し戻し、変更が前に AI が読んだ head（`known`）と同じなら前の判断を引き継ぐ。
fn run_review(
    github: &dyn MergeQueueGitHub,
    (reviewer, second, meter): (&dyn PrReviewer, Option<&SecondReview>, &ReviewMeter),
    (repo, base): (&RepoRef, &str),
    pr: &QueuePr,
    known: Known,
    (guide_files, who): (Vec<std::path::PathBuf>, String),
    issues: Vec<u32>,
) -> Result<Outcome, String> {
    let fork = || Outcome {
        verdict: PrVerdict {
            pass: false,
            reason: FORK_REASON.into(),
            test_ideas: None,
            kind: None,
        },
        print: None,
        inherited: None,
        tests: None,
        unread: None,
        reviewers: Vec::new(),
        check: Some("fork からの PR"),
        diff: None,
        findings: None,
    };
    if pr.from_fork {
        // 公開のリポジトリでは誰でも fork から PR を出せる。本文や差分に指示を書いて自動の merge まで
        // 進められないよう、GitHub も AI も読まずに止める（読み直した head でも下でもう一度確かめる）。
        return Ok(fork());
    }
    let material = github
        .review_material(repo, pr.number, &pr.head_sha)
        .map_err(|error| error.to_string())?;
    if material.from_fork {
        return Ok(fork());
    }
    // 差分を読めたら、変えたファイルとテストの対応表を作る（判断には使わず、記録に足すだけ。#251）。
    // 表を作れなかったわけは、記録にだけ残す。レビュー担当には渡さない（#2155）。
    let (table, tests) = match material
        .diff
        .as_deref()
        .map(|diff| super::test_map::table(github, repo, &pr.head_sha, diff))
    {
        Some(Ok(table)) => (table.clone(), table),
        Some(Err(unread)) => (None, Some(unread)),
        None => (None, None),
    };
    let diff_print = material.diff.as_deref().map(super::prechecks::diff_print);
    let outcome = |pass: bool, reason: String| Outcome {
        verdict: PrVerdict {
            pass,
            reason,
            test_ideas: None,
            kind: None,
        },
        print: None,
        inherited: None,
        tests: tests.clone(),
        unread: None,
        reviewers: Vec::new(),
        check: None,
        diff: diff_print.clone(),
        findings: None,
    };
    let declined = |check: &'static str, reason: String| {
        Ok(Outcome {
            check: Some(check),
            ..outcome(false, reason)
        })
    };
    let too_large = |what: String| {
        let reason = format!("{what}ので、読まずに止めた。人が見てキューに入れてください");
        declined("差分の大きさ", reason)
    };
    let diff = match material.diff {
        None => return too_large("差分が GitHub の出せる大きさを超えている".into()),
        Some(diff) if escaped_review_len(&diff) > MAX_REVIEW_DIFF_CHARS => {
            let size = escaped_review_len(&diff);
            return too_large(format!("差分が大きすぎる（{size} 文字）"));
        }
        Some(diff) => diff,
    };
    if let Some(reason) = super::prechecks::decline_reason(&pr.title, &material.body, &diff) {
        return declined("書きかけの印と秘密の形", reason);
    }
    // 作業の Issue に書いた完了の条件の結果が本文にそろっていなければ、AI を呼ばずに差し戻す（#146）。
    let (checks, unread) = super::done_checks::of_issues(github, repo, &issues);
    if let Some(reason) = super::done_checks::decline_reason(&checks, &material.body) {
        return declined("Issue の完了の条件", reason).map(|o| Outcome { unread, ..o });
    }
    let print = Prints::of(&pr.title, &material.body, &diff);
    // 通したら差し戻しの覚えは消すので、両方に当たるときは差し戻しの方が新しい。
    if let Some(before) = known.declined.filter(|before| before.print == print.exact) {
        let reason = format!(
            "{}\n\n（前の head と同じ変更なので、読み直していない。レビュー担当が読んだ head は {}）",
            before.reason,
            before.read.get(..12).unwrap_or(&before.read)
        );
        return Ok(Outcome {
            print: Some(print),
            inherited: Some(before.read),
            unread,
            ..outcome(false, reason)
        });
    }
    if let Some((_, read)) = known
        .passed
        .filter(|(before, _)| before.exact == print.exact)
    {
        let reason = format!(
            "差分と題・本文が前に通した head と同じ（develop の取り込みだけ）なので、\
             読み直さずに前のレビューを引き継いだ（レビュー担当が読んだ head は {}）",
            read.get(..12).unwrap_or(&read)
        );
        return Ok(Outcome {
            print: Some(print),
            inherited: Some(read),
            unread,
            ..outcome(true, reason)
        });
    }
    let request = PrReviewRequest {
        repo: format!("{}/{}", repo.owner, repo.name),
        number: pr.number,
        title: pr.title.clone(),
        body: material.body,
        draft: pr.state == PrState::Draft,
        diff,
        guide_files,
        tests: table,
    };
    let reply = reviewer.review_counted(&request);
    meter.note(&reviewer.name(), &reply);
    let verdict = reply
        .verdict
        .and_then(with_reason)
        .map_err(|error| error.to_string())?;
    // 1人目が通したら、決めた区画かファイルに触る PR だけを2人目にも読ませる（#685）。
    let (verdict, reviewers, findings) = match second {
        Some(second) if verdict.pass && second.wanted(github, repo, base, &request.diff) => {
            let looked = second.look(&request, verdict, who, meter);
            (looked.verdict, looked.reviewers, Some(looked.findings))
        }
        _ => (verdict, vec![who], None),
    };
    Ok(Outcome {
        verdict,
        print: Some(print),
        inherited: None,
        tests,
        unread,
        reviewers,
        check: None,
        diff: diff_print,
        findings,
    })
}

impl MergeQueue {
    fn jobs(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Draft の PR の head が [`DRAFT_QUIET_SECS`] 変わっていないか。書いている作業セッションが
    /// どれも手を止めていれば（`writers_idle`）、[`super::notices::DRAFT_IDLE_QUIET_SECS`] で足りる。
    fn draft_is_quiet(
        &self,
        repo: &RepoRef,
        pr: &QueuePr,
        now: Timestamp,
        writers_idle: Option<bool>,
    ) -> bool {
        let mut jobs = self.jobs();
        let seen = jobs
            .draft_heads
            .entry((repo_key(repo), pr.number))
            .or_insert_with(|| (pr.head_sha.clone(), now));
        if seen.0 != pr.head_sha {
            *seen = (pr.head_sha.clone(), now);
        }
        let quiet = match writers_idle {
            Some(true) => super::notices::DRAFT_IDLE_QUIET_SECS,
            Some(false) | None => DRAFT_QUIET_SECS,
        };
        seen.1.secs_until(now) >= quiet
    }

    /// 仕事の結果を受け取る。終わっていれば消す。失敗はやり直しの時刻を置く。
    fn take(&self, key: &JobKey, now: Timestamp) -> Taken {
        let mut jobs = self.jobs();
        match jobs.slots.remove(key) {
            Some(Slot::Running) => {
                jobs.slots.insert(key.clone(), Slot::Running);
                Taken::Busy
            }
            Some(Slot::RetryAt(at)) if now.unix_secs() < at => {
                jobs.slots.insert(key.clone(), Slot::RetryAt(at));
                Taken::Busy
            }
            Some(Slot::RetryAt(_)) | None => Taken::Idle,
            Some(Slot::Done(Err(error))) => {
                let failures = jobs.failures.entry((key.0.clone(), key.1)).or_default();
                *failures = failures.saturating_add(1);
                let at = now.unix_secs() + retry_secs(*failures);
                jobs.slots.insert(key.clone(), Slot::RetryAt(at));
                Taken::Done(Err(error))
            }
            Some(Slot::Done(done)) => {
                jobs.failures.remove(&(key.0.clone(), key.1));
                Taken::Done(done)
            }
        }
    }

    /// 上限より少なければ仕事を始める。始めたら `true`。テストではその場で動かす。
    fn spawn(
        &self,
        key: JobKey,
        limit: usize,
        job: impl FnOnce() -> Result<Outcome, String> + Send + 'static,
    ) -> bool {
        {
            let mut jobs = self.jobs();
            let running = jobs
                .slots
                .iter()
                .filter(|((repo, _, _), slot)| *repo == key.0 && matches!(slot, Slot::Running))
                .count();
            if running >= limit {
                return false;
            }
            jobs.slots.insert(key.clone(), Slot::Running);
        }
        let jobs = self.jobs.clone();
        let run = move || {
            let result = job();
            let mut jobs = jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.slots.insert(key, Slot::Done(result.map(Box::new)));
        };
        if self.review_inline {
            run();
        } else {
            std::thread::spawn(run);
        }
        true
    }

    /// `guide` は企画のレビューの決まり（[`Service::review_guide`]）。始めたときだけ、使った AI の構成の
    /// commit をログに残す。
    fn start_review(
        &self,
        config: &QueueRepo,
        pr: &QueuePr,
        guide: crate::ResolvedReview,
        issues: Vec<u32>,
        meter: ReviewMeter,
    ) -> bool {
        let name = repo_key(&config.repo);
        let known = {
            let jobs = self.jobs();
            let of = (name.clone(), pr.number);
            Known {
                passed: jobs.passed.get(&of).cloned(),
                declined: jobs.declined.get(&of).cloned(),
            }
        };
        let key = (name, pr.number, pr.head_sha.clone());
        let (github, reviewer) = (self.github.clone(), self.reviewer.clone());
        let (second, base) = (self.second_review.clone(), config.base.clone());
        let (repo, pr) = (config.repo.clone(), pr.clone());
        let crate::ResolvedReview { files, used } = guide;
        let number = pr.number;
        let names: Vec<String> = used.iter().map(crate::UsedAgentConfig::short).collect();
        let who = match names.is_empty() {
            true => reviewer.name(),
            false => format!("{}・構成 {}", reviewer.name(), names.join(", ")),
        };
        let started = self.spawn(key, config.review_parallel.max(1), move || {
            run_review(
                &*github,
                (&*reviewer, second.as_ref(), &meter),
                (&repo, &base),
                &pr,
                known,
                (files, who),
                issues,
            )
        });
        if started && !names.is_empty() {
            eprintln!(
                "deck-service: {} の #{number} のレビューに AI の構成 {} の決まりを足す",
                repo_key(&config.repo),
                names.join(", ")
            );
        }
        started
    }

    /// 通した変更の指紋と、レビュー担当が実際に読んだ head を覚える。
    fn remember_passed(&self, repo: &RepoRef, number: u32, print: Prints, read: String) {
        self.jobs()
            .passed
            .insert((repo_key(repo), number), (print, read));
    }

    /// AI が差し戻した変更を覚える。
    fn remember_declined(&self, repo: &RepoRef, number: u32, declined: Declined) {
        self.jobs()
            .declined
            .insert((repo_key(repo), number), declined);
    }

    /// 差し戻した変更の覚えを捨てて、次は同じ変更でも AI に読ませる。
    fn forget_declined(&self, repo: &RepoRef, number: u32) {
        self.jobs().declined.remove(&(repo_key(repo), number));
    }

    /// 仕事が終わっていて、結果をまだ受け取っていないか。
    pub(super) fn has_result(&self, key: &JobKey) -> bool {
        matches!(self.jobs().slots.get(key), Some(Slot::Done(_)))
    }

    /// `pr` の差分と題・本文が、最後に通した head（`before`）と同じか（develop を取り込んだだけか）。前に
    /// 通した記録がない（サービスを入れ替えたあとなど）か、差分を読めなければ、違うものとして扱う。
    ///
    /// develop が同じファイルを変えて位置や前後の行が動いたときは、Deck が頼んだ「Update branch」の結果だと
    /// 確かめられて（[`Self::caught_up_by_deck`]）、変えた行も同じなら、同じとみなす（#855）。変えた行も
    /// 比べるのは、GitHub の画面で衝突を直したコミットも同じ形になるため。
    pub(super) fn same_as_passed(&self, config: &QueueRepo, pr: &QueuePr, before: &str) -> bool {
        let repo = &config.repo;
        let key = (repo_key(repo), pr.number);
        let Some((passed, read)) = self.jobs().passed.get(&key).cloned() else {
            return false;
        };
        let material = match self.github.review_material(repo, pr.number, &pr.head_sha) {
            Ok(material) => material,
            Err(error) => {
                eprintln!(
                    "deck-service: {}#{} の新しい head の差分を読めないので、読み直す: {error}",
                    key.0, pr.number
                );
                return false;
            }
        };
        let Some(diff) = material.diff else {
            return false;
        };
        let print = Prints::of(&pr.title, &material.body, &diff);
        if print.exact == passed.exact {
            return true;
        }
        if print.lines != passed.lines || !self.caught_up_by_deck(config, pr, before) {
            return false;
        }
        eprintln!(
            "deck-service: {}#{} は Deck の追いつかせで位置だけが動いたので、レビューを引き継ぐ",
            key.0, pr.number
        );
        self.remember_passed(repo, pr.number, print, read);
        true
    }

    /// 開いている PR の番号を覚え直す（Merged と Closed は含めない）。
    fn remember_open(&self, repo: &RepoRef, open: &[QueuePr]) {
        let numbers = open
            .iter()
            .filter(|pr| matches!(pr.state, PrState::Open | PrState::Draft))
            .map(|pr| pr.number)
            .collect();
        self.jobs().open_prs.insert(repo_key(repo), numbers);
    }

    /// 覚えている開いている PR に `pr` があるか。
    pub(in crate::service) fn is_open_pr(&self, pr: &GitHubItem) -> bool {
        let jobs = self.jobs();
        jobs.open_prs
            .get(&repo_key(pr.repo()))
            .is_some_and(|open| open.contains(&pr.number().0))
    }

    #[cfg(test)]
    pub(super) fn occupy_review_slot(&self, repo: &RepoRef, taken: bool) {
        let key = (repo_key(repo), u32::MAX, String::new());
        let slots = &mut self.jobs().slots;
        match taken {
            true => slots.insert(key, Slot::Running),
            false => slots.remove(&key),
        };
    }

    /// 開いている PR の今の head でなくなった結果と Draft の記録を捨てる（動いているものは残す）。
    fn forget_stale_jobs(&self, repo: &RepoRef, open: &[QueuePr]) {
        let name = repo_key(repo);
        let current = |number: u32, sha: &str| {
            open.iter()
                .any(|pr| pr.number == number && pr.head_sha == sha)
        };
        let mut jobs = self.jobs();
        jobs.slots.retain(|(r, number, sha), slot| {
            *r != name || matches!(slot, Slot::Running) || current(*number, sha)
        });
        jobs.draft_heads
            .retain(|(r, number), (sha, _)| *r != name || current(*number, sha));
        jobs.passed
            .retain(|(r, number), _| *r != name || open.iter().any(|pr| pr.number == *number));
        // 閉じた PR の差し戻しは覚えない（開き直したら読み直す）。
        let live = |number: u32| {
            open.iter()
                .any(|pr| pr.number == number && matches!(pr.state, PrState::Open | PrState::Draft))
        };
        jobs.declined
            .retain(|(r, number), _| *r != name || live(*number));
        jobs.failures
            .retain(|(r, number), _| *r != name || live(*number));
    }
}

/// PR ごとに一番新しい件だけにする。
fn latest_reviews(reviews: Vec<PrReview>) -> Vec<PrReview> {
    let mut latest: Vec<PrReview> = Vec::new();
    for review in reviews {
        match latest
            .iter_mut()
            .find(|r| r.pr == review.pr && r.base == review.base)
        {
            Some(slot) => *slot = review,
            None => latest.push(review),
        }
    }
    latest
}

/// 応答に出すレビュー：PR ごとに一番新しい件のうち、続いている件と差し戻した件のすべてと、開いている PR
/// （`is_open`）の件のすべて、それ以外（merge・close 済み）の終わった件の企画ごとに新しいもの
/// （[`deck_api::PR_REVIEW_RECENT`] 件まで）。長く待つ PR の件が、ほかの PR の件に押し出されて消えない。
pub(in crate::service) fn visible_reviews(
    reviews: Vec<PrReview>,
    is_open: impl Fn(&GitHubItem) -> bool,
) -> Vec<PrReview> {
    let (mut shown, mut finished): (Vec<_>, Vec<_>) = latest_reviews(reviews)
        .into_iter()
        .partition(|r| r.state.is_active() || r.state == PrReviewState::Declined || is_open(&r.pr));
    finished.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    let mut per_project: HashMap<ProjectId, usize> = HashMap::new();
    finished.retain(|r| {
        let count = per_project.entry(r.project.clone()).or_default();
        *count += 1;
        *count <= deck_api::PR_REVIEW_RECENT
    });
    shown.extend(finished);
    shown
}

/// 看板のカードに出すバッジ。キューに入る前の、続いている件と差し戻した件だけ。
pub(in crate::service) fn card_badge(
    reviews: &[PrReview],
    linked: impl Fn(&GitHubItem) -> bool,
) -> Option<CardBadge> {
    let review = reviews
        .iter()
        .filter(|r| linked(&r.pr))
        .max_by_key(|r| r.started_at)?;
    let tone = match review.state {
        PrReviewState::Reviewing | PrReviewState::Judging => CardTone::Working,
        PrReviewState::Declined | PrReviewState::Held => CardTone::Waiting,
        PrReviewState::Enqueued | PrReviewState::Closed => return None,
    };
    Some(CardBadge {
        label: review.state_label().to_string(),
        tone,
    })
}

impl Service {
    pub(super) fn review_records(&self) -> Result<Vec<PrReview>, StoreError> {
        Ok(lock(&self.inner).store.state()?.pr_reviews)
    }

    pub(super) fn save_review(&self, review: &PrReview) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        self.record(
            &mut inner,
            review.updated_at,
            DeckEvent::PrReviewUpdated(review.clone()),
        )
    }

    /// `auto_enqueue` のリポジトリで、開いている PR（`open`、その回に1度だけ読んだ一覧）を独立レビューにかけ、通したものを決まりで判断して
    /// キューに入れる。`review` が `off` なら、Draft でない PR をそのままキューに入れる（CI はキューが待つ）。
    ///
    /// 同じ PR を同じ head でキューに入れたことがあれば（利用者が外した件、CI が落ちた件も）入れないので、
    /// 新しい push があるまで戻らない。
    /// PR の作業の Issue（同じリポジトリのもの）。作業の Issue と、PR が入っている Track につないだ Issue。
    fn pr_issues(&self, config: &QueueRepo, pr: &QueuePr) -> Result<Vec<u32>, QueueError> {
        let state = lock(&self.inner).store.state()?;
        let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
        let mut issues: Vec<u32> = super::notices::works_of_pr(&state, &item)
            .map(|w| w.issue.0)
            .collect();
        if let Some(track) = super::notices::track_of(&state, &item) {
            for link in &track.links {
                if let deck_api::TrackItem::Issue(issue) = &link.item
                    && super::notices::same_repo(issue.repo(), &config.repo)
                {
                    issues.push(issue.number().0);
                }
            }
        }
        issues.sort_unstable();
        issues.dedup();
        Ok(issues)
    }

    /// 停止中と保護中（#773）に、レビューの実行と結果の保存だけを進める。GitHub からは読むだけで、書き込み・
    /// 判断待ち・Issue は作らない（[`Self::judge_review`] が `bot_repo_writable` で止める）。`queue_lock` を
    /// 持って呼ぶ。
    pub(super) fn review_only_repo(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut super::take_off::OpenList<'_>,
    ) -> Result<(), QueueError> {
        if !(config.auto_enqueue && config.agent_review) {
            return Ok(());
        }
        let open = open.read()?.to_vec();
        self.advance_reviews(queue, config, open)
    }

    /// 終わったレビューの結果を全部保存する。PR が開いていて head が同じなら、始めたあとに対象から外れた PR
    /// （外部 PR になった、Draft に戻った、手でキューに入れた、など）の結果も残す。
    fn collect_reviews(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
        now: Timestamp,
    ) -> Result<(), QueueError> {
        for review in latest_reviews(self.review_records()?) {
            if review.state != PrReviewState::Reviewing
                || !same_repo(review.pr.repo(), &config.repo)
                || review.base != config.base
            {
                continue;
            }
            let number = review.pr.number().0;
            let found = open
                .iter()
                .find(|pr| pr.number == number && pr.head_sha == review.head_sha);
            let key = (repo_key(&config.repo), number, review.head_sha.clone());
            if let Some(pr) = found.filter(|_| queue.has_result(&key)) {
                self.receive_review(queue, config, pr, review, now)?;
            }
        }
        Ok(())
    }

    pub(super) fn advance_reviews(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: Vec<QueuePr>,
    ) -> Result<(), QueueError> {
        queue.forget_stale_jobs(&config.repo, &open);
        queue.remember_open(&config.repo, &open);
        let now = self.clock.now();
        if config.agent_review {
            self.close_stale_reviews(config, &open, now)?;
            self.close_findings(config, &open, now);
            let state = lock(&self.inner).store.state()?;
            self.close_text_asks(queue, config, &state, &open, now)?;
            self.collect_reviews(queue, config, &open, now)?;
        }
        // 外部 PR（Deck の作業セッションのブランチから出ていない PR。[`super::gate`]）はレビュー担当に
        // 読ませず、自動でも入れない。取り込むかは利用者がカードから決める。
        let state = lock(&self.inner).store.state()?;
        let mut ours: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| (queue.pr_gate)(&state, &config.repo, pr).is_ok())
            .collect();
        drop(state);
        // `merge:priority` の PR を先に読み、先に入れる（#93）。
        ours.sort_by_key(|pr| super::rules::queue_order(pr));
        for pr in ours {
            let draft = pr.state == PrState::Draft;
            let readable =
                pr.state == PrState::Open || (draft && config.agent_review && config.review_drafts);
            if !readable {
                continue;
            }
            let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
            let entries = self.queue_entries()?;
            if entries.iter().any(|e| e.pr == item && self.queue_active(e)) {
                continue;
            }
            let reviews = self.review_records()?;
            // 引き戻したあとに push があり、また前の head に戻った PR は、入れたことがあるとみなさない。そのあと
            // 利用者が入れて外していれば、入れ直さない。
            let last_here = entries
                .iter()
                .filter(|e| e.pr == item && e.head_sha == pr.head_sha)
                .max_by_key(|e| e.enqueued_at);
            let came_back = last_here.is_some_and(|e| {
                let mut entered = reviews.iter().rev();
                entered
                    .find(|r| r.entry.as_ref() == Some(&e.id))
                    .is_some_and(super::withdraw::withdrawn)
            });
            let queued_before = !came_back
                && entries
                    .iter()
                    .any(|e| e.pr == item && e.head_sha == pr.head_sha && !legacy_declined(e));
            if !config.agent_review {
                // 停止中と保護中は入れない（#773）。
                if !self.bot_repo_writable(&config.repo) {
                    continue;
                }
                // レビューを挟まないときも、作者の「まだ入れない」（`hold`・`WIP:`）は守る（#93）。
                if !queued_before && super::rules::declared_hold(pr).is_none() {
                    let message =
                        "Draft でない PR なので、自動でキューに入れた（CI はキューが待つ）";
                    if let Some((entry, ticket)) = self.auto_add(config, &item, pr, message.into())
                    {
                        self.save_entry(&entry)?;
                        self.bot_issue_settle(&ticket);
                    }
                }
                continue;
            }
            // 終わった記録（閉じた、別の head になった）は使わない。同じ head に戻ったら、もう一度読む。
            let of_head = |r: &&PrReview| {
                r.pr == item
                    && r.base == config.base
                    && r.head_sha == pr.head_sha
                    && r.state != PrReviewState::Closed
            };
            let current = reviews.iter().rev().find(of_head).cloned();
            // 同じ変更を AI が何度も差し戻していれば、題か本文だけの直しでは、利用者に聞いてから読む（#892）。
            let limited = current
                .clone()
                .filter(|r| super::reread::text_is_not_enough(&reviews, r));
            let allowed = match &limited {
                Some(declined) => self.text_ask(declined)? == TextAsk::Allowed,
                None => false,
            };
            // 差し戻したあとに題か本文だけを直した PR は、同じ head でも読み直す（#786）。
            let reread = allowed
                || current
                    .as_ref()
                    .is_some_and(|r| super::reread::wanted(r, pr) || without_reason(r));
            match current.filter(|_| !reread) {
                None if queued_before => {}
                None => {
                    let writers_idle = match draft {
                        true => {
                            super::notices::writers_idle(&lock(&self.inner).store.state()?, &item)
                        }
                        false => None,
                    };
                    if draft && !queue.draft_is_quiet(&config.repo, pr, now, writers_idle) {
                        continue;
                    }
                    // 本文だけの直しは push がないので、上の待ちでは、書いている途中かが分からない。
                    if reread && writers_idle == Some(false) {
                        continue;
                    }
                    if let Some(declined) = &limited
                        && !self.may_read_text_again(config, declined, pr, now)?
                    {
                        continue;
                    }
                    // 利用者が「もう1度」と許した読み直しは、題と本文を戻していても AI に読ませる。
                    if limited.is_some() {
                        queue.forget_declined(&config.repo, pr.number);
                    }
                    let issues = self.pr_issues(config, pr)?;
                    if queue.start_review(
                        config,
                        pr,
                        self.review_guide(&config.project),
                        issues,
                        self.review_meter(config, pr),
                    ) {
                        let review = PrReview {
                            id: review_id(now, &item, &pr.head_sha),
                            project: config.project.clone(),
                            pr: item.clone(),
                            title: pr.title.clone(),
                            url: pr.url.clone(),
                            base: config.base.clone(),
                            head_sha: pr.head_sha.clone(),
                            state: PrReviewState::Reviewing,
                            review: None,
                            judgment: None,
                            entry: None,
                            message: Some("独立したレビュー担当が読んでいる".into()),
                            text_print: Some(super::reread::text_print(pr)),
                            basis: None,
                            started_at: now,
                            updated_at: now,
                        };
                        self.save_review(&review)?;
                        // テストでその場で動かしたときは、同じ回で結果を受け取る。
                        if queue.review_inline {
                            self.step_review(queue, config, &open, pr, review, now)?;
                        }
                    }
                }
                Some(mut review) => {
                    // 前の版の差し戻しには指紋がない。今の題と本文を覚え、このあとの直しで読み直す（#892）。
                    if review.state == PrReviewState::Declined && review.text_print.is_none() {
                        review.text_print = Some(super::reread::text_print(pr));
                        self.save_review(&review)?;
                    }
                    self.step_review(queue, config, &open, pr, review, now)?;
                }
            }
        }
        Ok(())
    }

    /// `pr` のレビューで担当を呼んだ分を残す先（[`review_costs`]）。
    fn review_meter(&self, config: &QueueRepo, pr: &QueuePr) -> ReviewMeter {
        let findings = lock(&self.review_findings).path();
        ReviewMeter {
            file: findings.map(|path| review_costs::file_beside(&path)),
            clock: self.clock.clone(),
            project: config.project.clone(),
            repo: repo_key(&config.repo),
            pr: pr.number,
            head: pr.head_sha.clone(),
        }
    }

    /// 企画のレビューの決まり：AI の構成（`agent_repos` の `skills` の `review`）の今の `current` の、
    /// skill の本文のファイル。用意がなければ空（組み込みの指示だけで読む）。
    /// 独立レビューの指示の後ろに足すもの：AI の構成の決まり（設定の `skills` の `review`）と、企画が
    /// 選んだハーネスの `review.append`。ハーネスを読めないときは、組み込みと設定の決まりだけで
    /// レビューを続ける（マージキューを止めない。作業セッションはその企画では始まらない）。
    fn review_guide(&self, project: &ProjectId) -> crate::ResolvedReview {
        let mut guide = self
            .agent_plugins
            .get()
            .map(|plugins| plugins.resolve_review(&project.0))
            .unwrap_or_default();
        match self.project_harness(project) {
            Ok(Some(harness)) => {
                if let Some(append) = harness.harness.review_append {
                    guide.files.push(append);
                    guide.used.push(harness.used);
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "deck-service: レビューにハーネスの決まりを足さない: {}",
                error.message
            ),
        }
        guide
    }

    /// 記録が途中の件を1つ進める。
    fn step_review(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
        pr: &QueuePr,
        review: PrReview,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        match self.receive_review(queue, config, pr, review, now)? {
            Some(review) => self.judge_review(queue, config, open, pr, review, now),
            None => Ok(()),
        }
    }

    /// 「レビュー中」の件の結果を受け取って保存する。停止中と保護中も行う（#773）。動いていなければ始める。
    /// キューに入れるかを決める段の件（前からそうだったものも）を返す。
    fn receive_review(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        mut review: PrReview,
        now: Timestamp,
    ) -> Result<Option<PrReview>, QueueError> {
        let repo = repo_key(&config.repo);
        if review.state == PrReviewState::Reviewing {
            let key = (repo.clone(), pr.number, pr.head_sha.clone());
            match queue.take(&key, now) {
                Taken::Busy => return Ok(None),
                Taken::Idle => {
                    let issues = self.pr_issues(config, pr)?;
                    if queue.start_review(
                        config,
                        pr,
                        self.review_guide(&config.project),
                        issues,
                        self.review_meter(config, pr),
                    ) {
                        // 前に読み始めてから題か本文が変わっていれば、今から読む方の指紋にする。
                        let print = Some(super::reread::text_print(pr));
                        if review.text_print != print {
                            review.text_print = print;
                            self.save_review(&review)?;
                        }
                        if queue.review_inline {
                            return self.receive_review(queue, config, pr, review, now);
                        }
                    }
                    return Ok(None);
                }
                Taken::Done(Err(error)) => {
                    self.bot_boundary("result_taken");
                    let error = crate::redact::redacted_note(&error);
                    eprintln!(
                        "deck-service: マージキュー {repo} の #{} をレビューできなかった: {error}",
                        pr.number
                    );
                    review.updated_at = now;
                    review.message = Some(format!(
                        "レビューできなかったので、少しして読み直す（{}）",
                        error.chars().take(200).collect::<String>()
                    ));
                    self.save_review(&review)?;
                    return Ok(None);
                }
                Taken::Done(Ok(outcome)) => {
                    let Outcome {
                        verdict,
                        print,
                        inherited,
                        tests,
                        unread,
                        reviewers,
                        check,
                        diff,
                        findings,
                    } = *outcome;
                    let reviewer = reviewers.first().cloned();
                    self.bot_boundary("result_taken");
                    let from = inherited.as_deref().map(|head| (head, verdict.pass));
                    let basis = self.basis_of(&review, reviewers, check, from)?;
                    eprintln!(
                        "deck-service: マージキュー {repo} の #{}（{}）のレビュー {}: {}。根拠: {}",
                        pr.number,
                        pr.head_sha.get(..12).unwrap_or(&pr.head_sha),
                        review.id,
                        if verdict.pass {
                            "通した"
                        } else {
                            "差し戻し"
                        },
                        basis.evidence
                    );
                    review.basis = Some(basis);
                    review.updated_at = now;
                    // 指摘ごとの当たり外れを残す（#249）。2人目も読んだときは担当ごとに（#685）。
                    let judged: Vec<(Option<String>, PrVerdict)> = match findings {
                        Some(findings) => findings
                            .into_iter()
                            .map(|(who, verdict)| (Some(who), verdict))
                            .collect(),
                        None => vec![(reviewer, verdict.clone())],
                    };
                    let author = self.pr_author(&review.pr);
                    // 引き継いだ差し戻しは、当たり外れの記録に何も足さない（同じ差分の head が「棄却」に
                    // ならないように）。
                    let carried_decline = inherited.is_some() && !verdict.pass;
                    for (reviewer, judged) in judged.iter().filter(|_| !carried_decline) {
                        self.note_review_finding(
                            super::review_findings::Judged {
                                review: &review,
                                reviewer: reviewer.as_deref(),
                                author: author.as_deref(),
                                verdict: judged,
                                diff: diff.as_deref(),
                            },
                            now,
                        );
                    }
                    // AI の差し戻し（決まった検査でも引き継ぎでもないもの）は、同じ変更で呼び直さないように覚える。
                    if !verdict.pass
                        && check.is_none()
                        && inherited.is_none()
                        && let Some(print) = &print
                    {
                        let declined = Declined {
                            print: print.exact,
                            read: pr.head_sha.clone(),
                            reason: verdict.reason.clone(),
                        };
                        queue.remember_declined(&config.repo, pr.number, declined);
                    }
                    // テストの案は、対応が見つからない本体のファイルがあるときだけ使う（#251）。
                    let ideas = verdict
                        .test_ideas
                        .filter(|_| tests.as_deref().is_some_and(super::test_map::has_missing));
                    // 「テストの対応」の印より後ろは知らせから外れるので、読めなかった条件はその前に置く。
                    let ideas_text = ideas
                        .as_ref()
                        .map(|ideas| format!("{}\n{ideas}", super::test_ideas::SECTION));
                    let parts = [Some(verdict.reason), unread, tests, ideas_text];
                    review.review =
                        Some(parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n"));
                    if !verdict.pass {
                        review.state = PrReviewState::Declined;
                        let mut records = self.review_records()?;
                        records.retain(|r| r.id != review.id);
                        records.push(review.clone());
                        let message = match super::reread::text_is_not_enough(&records, &review) {
                            _ if carried_decline => {
                                "差し戻した（前の head と同じ変更なので、読み直していない）。差分が変わる \
                                 push か、題・本文の直しがあれば読み直す"
                            }
                            true => {
                                "差し戻した。同じ変更を何度も差し戻しているので、差分が変わる push があれば読み直す"
                            }
                            false => {
                                "差し戻した。差分が変わる push か、題・本文の直しがあれば読み直す"
                            }
                        };
                        review.message = Some(message.into());
                        self.save_review(&review)?;
                        return Ok(None);
                    }
                    // 案は、レビューの記録より先に書く（間で落ちても、案が使われないだけで済む）。聞くのは、
                    // キューに入れるかを決めるとき。
                    let exact = print.as_ref().map(|print| print.exact);
                    match (exact, &inherited) {
                        (Some(print), Some(_)) => {
                            self.carry_test_ideas(config, pr, print, now)?;
                        }
                        _ => self.keep_test_ideas(config, pr, exact, ideas.as_deref(), now)?,
                    }
                    self.bot_boundary("ideas_saved");
                    if inherited.is_none() {
                        queue.forget_declined(&config.repo, pr.number);
                    }
                    if let Some(print) = print {
                        let read = inherited.unwrap_or_else(|| pr.head_sha.clone());
                        queue.remember_passed(&config.repo, pr.number, print, read);
                    }
                    review.state = PrReviewState::Judging;
                    review.message = Some(
                        match self.bot_repo_writable(&config.repo) {
                            true => PASSED_MESSAGE,
                            false => {
                                "レビューを通した。停止中なので、再開後にキューに入れるかを決める"
                            }
                        }
                        .into(),
                    );
                    self.save_review(&review)?;
                    // 結果は保存済みで、次の副作用は未発行。
                    self.bot_boundary("judging_saved");
                }
            }
        }
        let judging = matches!(review.state, PrReviewState::Judging | PrReviewState::Held);
        Ok(judging.then_some(review))
    }

    /// 判断の出どころ。引き継いだ判断は、前に読んだ記録を指す。
    fn basis_of(
        &self,
        review: &PrReview,
        reviewers: Vec<String>,
        check: Option<&'static str>,
        inherited: Option<(&str, bool)>,
    ) -> Result<ReviewBasis, StoreError> {
        if let Some(name) = check {
            return Ok(ReviewBasis {
                source: ReviewSource::Check,
                reviewers,
                evidence: format!("決まった検査：{name}"),
            });
        }
        let line = |id: &PrReviewId| {
            let file = super::review_findings::REVIEW_FINDINGS_FILE;
            format!("{file} の review {id}")
        };
        let Some((head, pass)) = inherited else {
            return Ok(ReviewBasis {
                source: ReviewSource::Ai,
                reviewers,
                evidence: line(&review.id),
            });
        };
        let mut records = self.review_records()?.into_iter().rev();
        let read = records.find(|r| {
            let ai = |b: &ReviewBasis| b.source == ReviewSource::Ai;
            let same = (r.state != PrReviewState::Declined) == pass && r.review.is_some();
            r.pr == review.pr && r.head_sha == head && same && r.basis.as_ref().is_none_or(ai)
        });
        Ok(ReviewBasis {
            source: ReviewSource::Inherited,
            evidence: match &read {
                Some(read) => line(&read.id),
                None => format!("head {head} のレビュー（記録は残っていない）"),
            },
            reviewers: read
                .and_then(|r| r.basis)
                .map_or(reviewers, |basis| basis.reviewers),
        })
    }

    /// レビューを通した件を、決まりで判断してキューに入れる。停止中と保護中は何もしない（再開後に、その回に
    /// 読んだ PR と head で決める）。
    fn judge_review(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
        pr: &QueuePr,
        mut review: PrReview,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        if !self.bot_repo_writable(&config.repo) {
            return Ok(());
        }
        // 案を聞けなければ、判断中のまま次の回にやり直す。
        if !self.ask_test_ideas(config, pr, now) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let mut waiting: Vec<&MergeQueueEntry> = in_repo(&state.merge_queue, config)
            .filter(|e| e.state == MergeQueueState::Waiting)
            .collect();
        waiting.sort_by_key(|e| e.position);
        let waiting: Vec<GitHubItem> = waiting.iter().map(|e| e.pr.clone()).collect();
        let reason = taken_off(&state, config, pr)
            .or_else(|| super::withdraw::returned_to_draft(&state, config, pr))
            .or_else(|| super::rules::hold_reason(&state, &config.repo, pr, open, &waiting));
        if let Some(reason) = reason {
            // 理由が変わったときだけ記録を書く（決まりは毎回見直すので、同じ理由では書かない）。
            if review.state != PrReviewState::Held || review.judgment.as_deref() != Some(&reason) {
                review.state = PrReviewState::Held;
                review.updated_at = now;
                review.judgment = Some(reason);
                review.message =
                    Some("決まりに当たるので、今はキューに入れない。外れたら入れる".into());
                self.save_review(&review)?;
            }
            return Ok(());
        }
        drop(state);
        // 断られたあと、人か作業セッションが Ready にした。断られた文は残さない。
        let refused_before = review
            .message
            .as_deref()
            .is_some_and(|m| m.starts_with(READY_REFUSED));
        if pr.state != PrState::Draft && refused_before {
            self.note_judging(&mut review, PASSED_MESSAGE.into(), now)?;
        }
        // `mark_ready` と `auto_add` の外部発行の直前にも再照合する。`mark_ready` 待ちの間に停止されたら、
        // 返答の再照合だけで `auto_add` へ進まない。
        self.bot_boundary("before_ready");
        if !self.bot_repo_writable(&config.repo) {
            return Ok(());
        }
        // 件を記録するまで自動マージが有効にならないよう、Draft には先に印を付ける。印は、件ができたあとの回に外す
        // （[`super::withdraw`]）。途中で止まっても、読んでいない head は入らない。
        //
        // Ready なのに自動マージが有効でない PR（衝突したまま開いて `auto-merge.yml` が動かなかった、など）にも
        // 付ける。外すときに有効になるので、入れ直しと同じ道で見届けられる。
        if (pr.state == PrState::Draft || !pr.auto_merge)
            && !super::withdraw::held(pr)
            && self.write_held(queue, config, pr, true, false) != Tracked::Applied
        {
            return Ok(());
        }
        if pr.state == PrState::Draft {
            // 送信の前に、世代・repo つきの発行記録を台帳へ永続化する（外部発行ロックの内側で Running・保護範囲を
            // 再照合する）。断られたら、この回は送らない。送信中・結果不明の記録は、停止側が引き渡しを確定する
            // のを止める。
            let repo_id = format!("{}/{}", config.repo.owner, config.repo.name);
            let target = super::bot_control::IssueTarget {
                kind: super::bot_control::ledger::IssuanceKind::MarkReady,
                repo: Some(&repo_id),
                pr: pr.number,
                head_sha: &pr.head_sha,
                label: None,
                entry_id: None,
            };
            // 前に送った結果が分からない。もう Ready になっていれば、送らずに進む。
            let ready = match self.bot_issue_unknown(&target) {
                Ok(Some(_)) => queue.github.pr(&config.repo, pr.number)?.state != PrState::Draft,
                Ok(None) => false,
                Err(_) => return Ok(()),
            };
            if !ready {
                // 断られている間（GitHub の利用制限、権限がない）は、見直しのたびに頼み直さず、間隔を延ばす。
                // ほかの PR は、そのあいだも進める。
                let key = (super::conflicts::repo_name(config), pr.number);
                let refused = lock(&queue.ready_refused)
                    .get(&key)
                    .filter(|refused| refused.head == pr.head_sha)
                    .map(|refused| (refused.retry, refused.why.clone()));
                if let Some((retry, why)) = &refused
                    && !retry.may_ask(now)
                {
                    // 待つ間に `hold` などで見送って外れたあとも、古いわけを残さない。
                    return self.note_ready_refused(&mut review, *retry, why, now);
                }
                let before = refused.map(|(retry, _)| retry);
                let Ok(ticket) = self.bot_issue_begin(&target) else {
                    return Ok(());
                };
                match queue.github.mark_ready(&config.repo, pr.number) {
                    Ok(()) => {
                        lock(&queue.ready_refused).remove(&key);
                        self.bot_issue_finish(&ticket, super::bot_control::IssueResult::Applied);
                        self.bot_issue_settle(&ticket);
                        // このあと停止などで抜けても、断られた文は残さない。
                        self.note_judging(&mut review, PASSED_MESSAGE.into(), now)?;
                    }
                    Err(error) => {
                        self.bot_issue_finish(&ticket, super::bot_control::IssueResult::of(&error));
                        if matches!(error, SourceError::Refused(_)) {
                            eprintln!(
                                "deck-service: {}#{} を Ready にするのを断られた: {error}",
                                key.0, key.1
                            );
                            let retry = super::withdraw::Retry::refused(before, now);
                            let why = crate::redact::redacted_note(&error.to_string());
                            let why: String = why.chars().take(200).collect();
                            let value = super::ReadyRefused {
                                head: pr.head_sha.clone(),
                                retry,
                                why: why.clone(),
                            };
                            lock(&queue.ready_refused).insert(key, value);
                            return self.note_ready_refused(&mut review, retry, &why, now);
                        }
                        return Err(error.into());
                    }
                }
            }
            self.bot_boundary("ready_sent");
            if !self.bot_repo_writable(&config.repo) {
                return Ok(());
            }
        }
        self.bot_boundary("before_auto_add");
        let reason = "独立レビューを通り、キューに入れるのを止める決まりにも当たらなかった";
        let message = format!("{reason}ので、キューに入れた");
        review.updated_at = now;
        review.judgment = Some(reason.into());
        match self.auto_add(config, &review.pr, pr, message) {
            Some((entry, ticket)) => {
                review.state = PrReviewState::Enqueued;
                review.entry = Some(entry.id.clone());
                review.message = Some("キューに入れた".into());
                // 件だけが残ると利用者が入れた件に見えるので、一緒に記録する。
                let events = vec![
                    DeckEvent::MergeQueueUpdated(entry),
                    DeckEvent::PrReviewUpdated(review),
                ];
                self.record_all(&mut lock(&self.inner), now, events)?;
                self.bot_issue_settle(&ticket);
            }
            None => {
                review.message = Some("キューに入れられなかったので、次の回に入れ直す".into());
                self.save_review(&review)?;
            }
        }
        Ok(())
    }

    /// Ready にするのを断られたわけと、次に頼む時刻を記録に書く（カードに出る）。
    fn note_ready_refused(
        &self,
        review: &mut PrReview,
        retry: super::withdraw::Retry,
        why: &str,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        let next = retry.next_ask().unwrap_or(now);
        let offset = i64::from(self.last_utc_offset());
        let local = Timestamp::from_unix_secs(next.unix_secs() + offset).unwrap_or(next);
        let text = local.to_string();
        let time = text.get(11..16).unwrap_or(&text);
        let message = format!("{READY_REFUSED}（{why}）。{time} ごろにもう一度頼む");
        self.note_judging(review, message, now)
    }

    /// 件を「判断中」にして `message` を書く。前の見送りの理由は消す。変わらなければ書かない。
    fn note_judging(
        &self,
        review: &mut PrReview,
        message: String,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        if review.state == PrReviewState::Judging
            && review.judgment.is_none()
            && review.message.as_deref() == Some(&message)
        {
            return Ok(());
        }
        review.state = PrReviewState::Judging;
        review.judgment = None;
        review.message = Some(message);
        review.updated_at = now;
        self.save_review(review)?;
        Ok(())
    }

    /// 開いている PR の今の head でなくなった、途中と差し戻しの件を閉じる。
    fn close_stale_reviews(
        &self,
        config: &QueueRepo,
        open: &[QueuePr],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let reviews = self.review_records()?;
        // 閉じる対象は続いている件と差し戻しだけなので、終わった件の絞り込みは要らない。
        let latest = latest_reviews(reviews);
        for mut review in latest {
            if !same_repo(review.pr.repo(), &config.repo) || review.base != config.base {
                continue;
            }
            let found = open.iter().find(|pr| pr.number == review.pr.number().0);
            let message = match found {
                None if review.state.is_active() || review.state == PrReviewState::Declined => {
                    "PR が閉じられたので、読むのをやめた"
                }
                Some(pr) if pr.head_sha != review.head_sha && review.state.is_active() => {
                    "新しい push があったので、新しい head を読み直す"
                }
                _ => continue,
            };
            review.state = PrReviewState::Closed;
            review.updated_at = now;
            review.message = Some(message.into());
            self.save_review(&review)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(project: &str, number: u32, state: PrReviewState, at: i64) -> PrReview {
        let time = Timestamp::from_unix_secs(at).unwrap();
        PrReview {
            id: PrReviewId(format!("rv-{project}-{number}")),
            project: ProjectId(project.into()),
            pr: GitHubItem::new(
                RepoRef {
                    owner: "o".into(),
                    name: project.into(),
                },
                IssueNumber(number),
            ),
            title: String::new(),
            url: String::new(),
            base: "develop".into(),
            head_sha: "h".into(),
            state,
            review: None,
            judgment: None,
            entry: None,
            message: None,
            text_print: None,
            basis: None,
            started_at: time,
            updated_at: time,
        }
    }

    fn numbers(reviews: &[PrReview], project: &str) -> Vec<u32> {
        let mut found: Vec<u32> = reviews
            .iter()
            .filter(|r| r.project.0 == project)
            .map(|r| r.pr.number().0)
            .collect();
        found.sort();
        found
    }

    #[test]
    fn open_prs_are_always_shown_and_closed_ones_are_capped_per_project() {
        let limit = deck_api::PR_REVIEW_RECENT as u32;
        let mut reviews = Vec::new();
        // 企画 a：#1 は古いが開いている。#2〜 は終わって閉じた PR。
        reviews.push(review("a", 1, PrReviewState::Enqueued, 0));
        for n in 2..(limit + 4) {
            reviews.push(review("a", n, PrReviewState::Enqueued, i64::from(n)));
        }
        // 企画 b：閉じた PR が少しだけ。企画 a が多くても押し出されない。
        reviews.push(review("b", 1, PrReviewState::Closed, 1));
        reviews.push(review("b", 2, PrReviewState::Enqueued, 2));
        let shown = visible_reviews(reviews, |pr| pr.number().0 == 1 && pr.repo().name == "a");
        let a = numbers(&shown, "a");
        // 開いている #1 と、閉じた PR の新しい `limit` 件。
        assert_eq!(a.len(), limit as usize + 1);
        assert!(a.contains(&1));
        assert!(!a.contains(&2), "古い閉じた件は切る: {a:?}");
        assert!(a.contains(&(limit + 3)));
        assert_eq!(numbers(&shown, "b"), [1, 2]);
    }

    #[test]
    fn active_and_declined_reviews_are_never_cut() {
        let limit = deck_api::PR_REVIEW_RECENT as u32;
        let mut reviews: Vec<PrReview> = (1..=limit * 2)
            .map(|n| review("a", n, PrReviewState::Declined, 0))
            .collect();
        reviews.extend((1..=3).map(|n| review("a", 100 + n, PrReviewState::Held, 0)));
        let shown = visible_reviews(reviews, |_| false);
        assert_eq!(shown.len(), limit as usize * 2 + 3);
    }

    #[test]
    fn touched_files_include_deleted_renamed_and_binary_files() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n\
                    -x\n+--- a/not/a/file.rs\n\
                    diff --git a/src/gone.rs b/src/gone.rs\ndeleted file mode 100644\n\
                    --- a/src/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
                    diff --git a/src/old.rs b/src/new.rs\nsimilarity index 100%\n\
                    rename from src/old.rs\nrename to src/new.rs\n\
                    diff --git a/img/a.png b/img/a.png\nBinary files a/img/a.png and b/img/a.png differ\n";
        assert_eq!(
            touched_files(diff),
            (
                vec![
                    "src/a.rs".to_string(),
                    "src/gone.rs".into(),
                    "src/old.rs".into(),
                    "src/new.rs".into(),
                    "img/a.png".into()
                ],
                false
            )
        );
    }

    #[test]
    fn quoted_paths_are_read_and_unreadable_ones_are_flagged() {
        // ASCII でない名前は、git が引用符で囲み、バイトを8進で書く。
        let diff = "diff --git \"a/h/\\346\\227\\245.md\" \"b/h/\\346\\227\\245.md\"\n\
                    new file mode 100644\n--- /dev/null\n+++ \"b/h/\\346\\227\\245.md\"\n@@ -0,0 +1 @@\n+x\n";
        assert_eq!(touched_files(diff), (vec!["h/日.md".to_string()], false));
        // 中身のない変更で、道のりが引用符つきの1行にしかないものは読めない扱い。
        let diff = "diff --git \"a/\\346.png\" \"b/\\346.png\"\nBinary files differ\n";
        assert_eq!(touched_files(diff), (vec![], true));
        assert_eq!(unquote(r#""a\"b\\c\tq""#).as_deref(), Some("a\"b\\c\tq"));
        assert_eq!(unquote(r#""\9""#), None);
    }

    #[test]
    fn only_the_latest_review_of_a_pr_is_kept() {
        let reviews = vec![
            review("a", 1, PrReviewState::Closed, 1),
            review("a", 1, PrReviewState::Reviewing, 2),
        ];
        let shown = visible_reviews(reviews, |_| false);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].state, PrReviewState::Reviewing);
    }
}
