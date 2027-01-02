//! CI の直しの繰り返し（fix loop）の止めどころ。
//!
//! 作業セッションの PR の CI が落ちると、`merge_queue/notices.rs` が書いているセッションに head ごとに
//! 1回知らせ、セッションは直して push し直す。これだけでは止まる条件がなく、直しても落ちる PR では
//! いつまでも回り続ける。ここでは PR（`owner/repo#番号`）ごとに CI の失敗の知らせを数え、次のどれかに
//! 当たったら、作業セッションへの直しの知らせをやめて、利用者の判断待ち（選択肢つきの判断待ち。期限なし、
//! `hold`）を開く：
//!
//! - 知らせた回数が上限（設定の `fix_loop_max_rounds`、既定 [`DEFAULT_MAX_ROUNDS`]）に達したあとに、
//!   また新しい head が落ちた。直しの知らせは1つの PR に上限の回数まで送る。
//! - 続けて2つの head で、同じ検査（落ちた検査の名前の集まりが同じ）が落ちた。検査の名前は
//!   [`FailedChecks`] で読み、読めないか、その head の検査がまだ出そろっていない（終わっていない check
//!   run か pending の commit status がある）ときは分からないとして扱う。CI の失敗は、ほかの検査が
//!   まだ動いているうちに分かることが多いので、分からないまま知らせた head は、そのあとの回に（head が
//!   同じで CI が落ちたままなら）検査を読み直し、出そろったところで前の head と比べる。同じならその
//!   ときに止める。検査は名前でしか比べないので、1つの job で lint とテストをまとめて走らせる
//!   リポジトリでは、別の理由で落ちても同じ検査に見える。
//! - 最初の失敗の知らせから、上限（設定の `fix_loop_max_minutes`、既定 [`DEFAULT_MAX_MINUTES`]）分を
//!   過ぎてから、また新しい head が落ちた。時刻はサービスの時計（[`crate::Clock`]）で測る。直しを進められない間は
//!   数えない：書いている会話が利用枠の戻りを待つ間、bot の停止中（#2163）、作業の採用を取り消している間
//!   （#1797）、今の head の検査が走らないままの間（#1979）は待った分を差し引き、作業フォルダの守りの間（#90）は守りが解けてから測り直す。
//!
//! 落ちた検査がなく、走らなかった検査（始められなかった・承認待ち・古くなった）だけなら、コードの失敗ではない。
//! 「直して」とは頼まず、わけを確かめるよう1回だけ知らせ、回数にも時間にも数えない（#1979）。そのあと同じ head の検査が
//! 走って落ちたら、ふつうの失敗として知らせ直す。時間切れと取り消しは、ほかの検査が落ちたせいのことも、無限ループの
//! こともあるので、失敗と同じく数え、知らせの文でだけ見分けられるようにする（#1346）。
//!
//! 止めたあとは、その PR の CI がまた落ちても（head が変わっても、セッションを再開しても）知らせない。
//! マージキューの失敗の知らせ（CI の失敗のこともある）も、その PR には送らない。数え直すのは次のときだけ
//! にする：
//!
//! - CI が通った（その head の CI が `passed`）。前に失敗を知らせていたセッションには、新しく通った
//!   head なら1回だけ「CI が通りました」と知らせる。同じ head の再実行で通ったときは、知らせずに
//!   数え直す。開いている判断待ちは失効させる。
//! - PR が merge されたか閉じた（開いている作業の PR でなくなった）。開いている判断待ちは失効させる。
//! - 利用者が判断待ちで「直しを続けさせる」を選んだ。回数と時間を数え直し、今の head の失敗を
//!   もう一度知らせる。「止めたままにする」か、答えずに閉じたときは止めたままにする。
//!
//! 判断待ちの ID は PR と head から決める（`fix-loop:{owner}:{repo}:{番号}:{head の先頭12文字}`）。
//! 開けなかったときは、次の回にもう一度開く。どの記録からも指されていない、開いている止めの判断待ちは
//! 失効させる。
//!
//! 記録（回数・最初の知らせの時刻・前の head と落ちた検査・止めたか）は、知らせ済みの節目と一緒に
//! `<data_dir>/pr-notices.json` に残す（`merge_queue/notices.rs` の [`super::merge_queue::NoticeMemory`]）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use deck_sources::SystemRunner;

use super::bot_control::Opening;
use super::merge_queue::notices::{
    self, NoticeTarget, ci_passed_key, recorded_writer, repo_key, works_of_pr, writers,
};
use super::*;

/// 直しの知らせを送る回数の既定（1つの PR あたり）。
pub const DEFAULT_MAX_ROUNDS: u32 = 5;
/// 最初の失敗の知らせから、直しを待つ長さの既定（分）。
pub const DEFAULT_MAX_MINUTES: u32 = 120;
/// `fix_loop_max_rounds` の範囲。
pub const MAX_ROUNDS_RANGE: std::ops::RangeInclusive<u32> = 1..=50;
/// `fix_loop_max_minutes` の範囲（5分から7日）。
pub const MAX_MINUTES_RANGE: std::ops::RangeInclusive<u32> = 5..=7 * 24 * 60;

/// 判断待ちの ID の頭。
const FIX_STOP_PREFIX: &str = "fix-loop:";

/// CI の直しを止めたことを聞く判断待ちか。
pub(crate) fn is_fix_stop(id: &AttentionId) -> bool {
    id.0.starts_with(FIX_STOP_PREFIX)
}

/// 判断待ちの選択肢。先頭が「続けさせる」。
const STOP_OPTIONS: [&str; 2] = [
    "直しを続けさせる（回数と時間を数え直す）",
    "止めたままにする",
];

/// 判断待ちに出す落ちた検査の名前の上限（件数）。
const CHECKS_SHOWN: usize = 10;

/// 検査がまだ出そろっていない head の検査を、読み直すまでに空ける長さ（秒）。
const CHECKS_REREAD_SECS: i64 = 60;
/// 走らなかったと知らせた head の検査を、走って落ちていないか読み直す間隔（秒）。承認待ちは長く続くので、間を空ける。
const NOT_RUN_REREAD_SECS: i64 = 300;

/// 止めどころの設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixLoopSettings {
    /// 直しの知らせを送る回数（1つの PR あたり）。
    pub max_rounds: u32,
    /// 最初の失敗の知らせから、直しを待つ長さ（分）。
    pub max_minutes: u32,
}

impl Default for FixLoopSettings {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_MAX_ROUNDS,
            max_minutes: DEFAULT_MAX_MINUTES,
        }
    }
}

/// head の検査の結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckResults {
    /// 落ちた検査（check run の名前と commit status の context）。時間切れと取り消しも入る。
    pub failed: Vec<String>,
    /// `failed` のうち、時間切れで終わったもの。
    pub timed_out: Vec<String>,
    /// `failed` のうち、取り消されて終わったもの。
    pub cancelled: Vec<String>,
    /// 走らなかった検査（`startup_failure`・`action_required`・`stale`）。`failed` には入らない。
    pub not_run: Vec<String>,
    /// まだ終わっていない検査がある（`completed` でない check run か、`pending` の commit status）。
    pub pending: bool,
}

impl CheckResults {
    /// 出そろっていれば、落ちた検査の名前。
    fn settled(self) -> Option<Vec<String>> {
        (!self.pending).then(|| normalize(self.failed))
    }
}

/// head の検査の結果を読む。本物は [`GhFailedChecks`]。
pub trait FailedChecks: Send + Sync {
    /// `head` の検査の結果。
    fn failed_checks(&self, repo: &RepoRef, head: &str) -> Result<CheckResults, String>;
}

/// `gh api` で、head の check run と commit status から落ちた検査を読む。owner ごとのアカウントを使う。
pub struct GhFailedChecks<R = SystemRunner> {
    accounts: GhAccounts,
    runner: R,
}

impl GhFailedChecks {
    pub fn new(accounts: GhAccounts) -> Self {
        Self::with_runner(
            accounts,
            SystemRunner {
                timeout: Duration::from_secs(30),
                // 読むだけなので、止めるときに途中で切ってよい。
                stop_running: true,
            },
        )
    }
}

impl<R> GhFailedChecks<R> {
    pub fn with_runner(accounts: GhAccounts, runner: R) -> Self {
        Self { accounts, runner }
    }
}

/// check run を1行ずつ「pending<TAB>名前」（終わっていない）か「終わり方<TAB>名前」（終わっていて、成功・
/// 中立・飛ばしたでない）にする。終わり方は `timed_out`・`cancelled`・`not_run`（走らなかった）・`failed`（ほか）。
/// 通ったものは出さない。
const RUNS_JQ: &str = ".check_runs[] | if .status != \"completed\" then \"pending\\t\" + .name \
                       elif .conclusion == \"success\" or .conclusion == \"neutral\" \
                       or .conclusion == \"skipped\" then empty \
                       elif .conclusion == \"timed_out\" or .conclusion == \"cancelled\" \
                       then .conclusion + \"\\t\" + .name \
                       elif .conclusion == \"startup_failure\" or .conclusion == \"action_required\" \
                       or .conclusion == \"stale\" then \"not_run\\t\" + .name \
                       else \"failed\\t\" + .name end";
/// commit status を1行ずつ「pending<TAB>context」か「failed<TAB>context」（failure・error）にする。
const STATUSES_JQ: &str = ".statuses[] | if .state == \"pending\" then \"pending\\t\" + .context \
                           elif .state == \"failure\" or .state == \"error\" \
                           then \"failed\\t\" + .context else empty end";

impl<R: CommandRunner + Clone> FailedChecks for GhFailedChecks<R> {
    fn failed_checks(&self, repo: &RepoRef, head: &str) -> Result<CheckResults, String> {
        // head はパスに入れるので、16進の sha だけにする。
        if head.is_empty() || !head.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("head が sha の形でない: {head:?}"));
        }
        let runner = self.accounts.runner(self.runner.clone(), &repo.owner);
        let base = format!("repos/{}/{}/commits/{head}", repo.owner, repo.name);
        let mut results = CheckResults::default();
        // 1ページは100件まで。--paginate で次のページも読み、100件を超える検査も落とさない。
        for (path, jq) in [
            (format!("{base}/check-runs?per_page=100"), RUNS_JQ),
            (format!("{base}/status?per_page=100"), STATUSES_JQ),
        ] {
            let output = runner
                .run("gh", &["api", &path, "--paginate", "--jq", jq])
                .map_err(|error| error.to_string())?;
            if output.code != Some(0) {
                return Err(output.stderr.trim().chars().take(300).collect());
            }
            for line in output.stdout.lines() {
                let Some((how, name)) = line.split_once('\t') else {
                    continue;
                };
                let name = name.trim().to_string();
                if how == "pending" {
                    results.pending = true;
                }
                if name.is_empty() {
                    continue;
                }
                match how {
                    "timed_out" => results.timed_out.push(name.clone()),
                    "cancelled" => results.cancelled.push(name.clone()),
                    "not_run" => results.not_run.push(name.clone()),
                    _ => {}
                }
                if matches!(how, "failed" | "timed_out" | "cancelled") {
                    results.failed.push(name);
                }
            }
        }
        Ok(results)
    }
}

/// 止めどころの設定と、落ちた検査を読むもの。[`Service::enable_fix_loop`] で渡す。渡さなければ既定の
/// 設定で、検査の名前は読まない（同じ検査が続けて落ちたかは見ない）。
pub struct FixLoop {
    pub settings: FixLoopSettings,
    pub checks: Option<Arc<dyn FailedChecks>>,
}

/// 止めた理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StopReason {
    /// 知らせた回数が上限に達した。
    Rounds,
    /// 続けて2つの head で同じ検査が落ちた。
    SameFailure,
    /// 最初の知らせから上限の時間を過ぎた。
    Time,
}

/// 止めたこと。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LoopStop {
    pub reasons: Vec<StopReason>,
    /// 止めた時刻（Unix 秒）。
    pub at: i64,
    /// 開いた判断待ち。開けなかったときは `None`（次の回にもう一度開く）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// 判断待ちが「続けさせる」以外で閉じたのを確かめた（もう読み直さない）。
    #[serde(default)]
    pub settled: bool,
}

/// 1つの PR の直しの繰り返しの記録。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PrLoop {
    /// 送った（送ることにした）直しの知らせの回数。
    #[serde(default)]
    pub rounds: u32,
    /// 最初の失敗の知らせの時刻（Unix 秒）。直しを進められない間があれば、待った分だけ後ろにずらす。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_at: Option<i64>,
    /// 最後に扱った落ちた head。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_head: Option<String>,
    /// 最後に扱った head で落ちた検査（並べて重なりを除いたもの）。読めないか、検査が出そろって
    /// いなければ `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed: Option<Vec<String>>,
    /// 最後に扱った head で、時間切れで終わった検査。知らせ直すときの文にも使う。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timed_out: Vec<String>,
    /// 最後に扱った head で、取り消されて終わった検査。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancelled: Vec<String>,
    /// 1つ前の head で落ちた検査。最後の head の検査が出そろっていないあいだだけ持ち、出そろったら比べる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_with: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<LoopStop>,
    /// CI が通ったので数え直したが、失敗が続いて Track を止めている（#1052）ので、「CI が通りました」をまだ
    /// 知らせていない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passed: bool,
    /// 走らなかった検査だけだと知らせた head（回数には数えていない）と、初めて知らせた時刻（Unix 秒）。検査が走って
    /// 落ちたら、知らせ直す。同じ PR を持つ作業の値がずれている間は、いくつもある。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub not_run_heads: BTreeMap<String, i64>,
    /// 最後の head の検査を最後に読みに行った時刻（Unix 秒）。ファイルには残さない。
    #[serde(skip)]
    pub checks_read_at: Option<i64>,
}

/// 新しく落ちた head をどうするか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// 作業セッションに知らせる（何回目か）。
    Tell(u32),
    /// 止める（理由）。止めたことは記録してある。
    Stop(Vec<StopReason>),
    /// もう止めてあるので、何もしない。
    Quiet,
}

/// 落ちた検査の名前を並べ、重なりを除く。
fn normalize(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names.dedup();
    names
}

impl PrLoop {
    /// もう止めてあるか、`head` はもう数えた（検査を読みに行かなくてよい）。
    pub(crate) fn counted(&self, head: &str) -> bool {
        self.stop.is_some() || (self.last_head.as_deref() == Some(head) && self.rounds > 0)
    }

    /// 新しく落ちた head を数える。`failed` は落ちた検査（読めないか出そろっていなければ `None`）、
    /// `now` は Unix 秒。
    pub(crate) fn on_failure(
        &mut self,
        head: &str,
        failed: Option<Vec<String>>,
        now: i64,
        settings: &FixLoopSettings,
    ) -> Step {
        if self.stop.is_some() {
            return Step::Quiet;
        }
        // 同じ head をもう一度（送れずに送り直すときなど）。数えずに同じ回として知らせる。
        if self.last_head.as_deref() == Some(head) && self.rounds > 0 {
            // 守りの間に空にした時刻（`sweep_fix_loops`）は、知らせ直すときから測る。
            self.first_at.get_or_insert(now);
            return Step::Tell(self.rounds);
        }
        let failed = failed.map(normalize);
        let mut reasons = Vec::new();
        if self.rounds >= settings.max_rounds {
            reasons.push(StopReason::Rounds);
        }
        if let (Some(before), Some(now_failed)) = (&self.last_failed, &failed)
            && !now_failed.is_empty()
            && before == now_failed
        {
            reasons.push(StopReason::SameFailure);
        }
        if let Some(first) = self.first_at
            && now.saturating_sub(first) > i64::from(settings.max_minutes) * 60
        {
            reasons.push(StopReason::Time);
        }
        // 今の head の検査が分からなければ、前の head の検査を残して、出そろったときに比べる。
        self.compare_with = if failed.is_none() {
            self.last_failed.take()
        } else {
            None
        };
        self.last_head = Some(head.to_string());
        self.last_failed = failed;
        self.timed_out.clear();
        self.cancelled.clear();
        self.not_run_heads.remove(head);
        self.checks_read_at = None;
        if !reasons.is_empty() {
            self.stop = Some(LoopStop {
                reasons: reasons.clone(),
                at: now,
                attention: None,
                settled: false,
            });
            return Step::Stop(reasons);
        }
        self.rounds += 1;
        self.first_at.get_or_insert(now);
        Step::Tell(self.rounds)
    }

    /// 知らせた head の検査を、出そろうまで読み直すか（`now` は Unix 秒。読み直しの間を空ける）。
    pub(crate) fn wants_checks(&self, head: &str, now: i64) -> bool {
        self.stop.is_none()
            && self.rounds > 0
            && self.last_head.as_deref() == Some(head)
            && self.last_failed.is_none()
            && self.reread_due(now, CHECKS_REREAD_SECS)
    }

    /// `secs` 秒の間、直しを進められなかった。直しの時間の上限から差し引く。`now` は Unix 秒。
    pub(crate) fn wait(&mut self, secs: i64, now: i64) {
        self.first_at = self.first_at.map(|at| at.saturating_add(secs).min(now));
    }

    fn reread_due(&self, now: i64, secs: i64) -> bool {
        self.checks_read_at
            .is_none_or(|at| now.saturating_sub(at) >= secs)
    }

    /// 走らなかったと知らせた head の検査を、また読むか（走って落ちていれば知らせ直すため）。
    pub(crate) fn wants_run(&self, head: &str, now: i64) -> bool {
        self.stop.is_none()
            && self.not_run_heads.contains_key(head)
            && self.reread_due(now, NOT_RUN_REREAD_SECS)
    }

    /// 今の head は、走らなかった検査だけだと知らせたもので、まだ走って落ちても通ってもいないか。
    fn waits_for_run(&self, head: Option<&str>, ci: Option<CiState>) -> bool {
        ci != Some(CiState::Passed)
            && head.is_some_and(|head| self.not_run_heads.contains_key(head))
    }

    /// CI が通ったので数え直す。前の記録を返す。走らなかったと知らせた head は残し、`sweep_fix_loops` が忘れる（同じ PR を
    /// 持つ別の作業の値が、まだその head のままかもしれない）。
    pub(crate) fn restart(&mut self) -> Self {
        let old = std::mem::take(self);
        self.not_run_heads = old.not_run_heads.clone();
        old
    }

    /// 時間切れと取り消しで終わった検査を覚える。
    fn keep_endings(&mut self, results: &CheckResults) {
        self.timed_out = normalize(results.timed_out.clone());
        self.cancelled = normalize(results.cancelled.clone());
    }

    /// 知らせた head の検査が出そろった。落ちた検査を入れ、1つ前の head と同じなら止める（理由を返す）。
    pub(crate) fn on_checks_finished(
        &mut self,
        head: &str,
        failed: Vec<String>,
        now: i64,
    ) -> Option<Vec<StopReason>> {
        if self.stop.is_some()
            || self.last_head.as_deref() != Some(head)
            || self.last_failed.is_some()
        {
            return None;
        }
        let failed = normalize(failed);
        let same = self
            .compare_with
            .take()
            .is_some_and(|before| !failed.is_empty() && before == failed);
        self.last_failed = Some(failed);
        if !same {
            return None;
        }
        let reasons = vec![StopReason::SameFailure];
        self.stop = Some(LoopStop {
            reasons: reasons.clone(),
            at: now,
            attention: None,
            settled: false,
        });
        Some(reasons)
    }
}

/// 止めた理由の文（「〜ため」の前に入る形）。
fn reason_text(reason: StopReason, settings: &FixLoopSettings) -> String {
    match reason {
        StopReason::Rounds => format!("{}回知らせても CI が通らなかった", settings.max_rounds),
        StopReason::SameFailure => "続けて2つの head で同じ検査が落ちた".to_string(),
        StopReason::Time => format!(
            "最初の知らせから{}分を過ぎても CI が通らなかった",
            settings.max_minutes
        ),
    }
}

fn checks_text(failed: Option<&[String]>) -> String {
    match failed {
        Some([]) | None => "（分からない）".to_string(),
        Some(names) => {
            let mut text = names
                .iter()
                .take(CHECKS_SHOWN)
                .map(|n| n.chars().take(100).collect::<String>())
                .collect::<Vec<_>>()
                .join("、");
            if names.len() > CHECKS_SHOWN {
                text.push_str(&format!(" ほか {} 件", names.len() - CHECKS_SHOWN));
            }
            text
        }
    }
}

/// 止めたときに開く判断待ちの問い（2文）。
pub(crate) fn stop_ask(
    pr: &GitHubItem,
    head: &str,
    failed: Option<&[String]>,
    reasons: &[StopReason],
    settings: &FixLoopSettings,
) -> String {
    let reasons: Vec<String> = reasons.iter().map(|r| reason_text(*r, settings)).collect();
    format!(
        "PR {}/{}#{}（head {}）は{}ため、作業セッションへの CI の直しの知らせを止めました\
         （落ちた検査: {}）。直しを続けさせますか？",
        pr.repo().owner,
        pr.repo().name,
        pr.number().0,
        head.get(..7).unwrap_or(head),
        reasons.join("、また"),
        checks_text(failed),
    )
}

/// 止めたときに開く判断待ちの ID。PR と head から決める（同じ止めを2つ開かないため）。
pub(crate) fn fix_stop_id(pr: &GitHubItem, head: &str) -> AttentionId {
    let clean = |text: &str| text.to_lowercase().replace(['/', '#'], "_");
    let head: String = head.chars().take(12).collect();
    AttentionId(format!(
        "{FIX_STOP_PREFIX}{}:{}:{}:{}",
        clean(&pr.repo().owner),
        clean(&pr.repo().name),
        pr.number().0,
        clean(&head)
    ))
}

/// 「続けさせる」を選んだ答えか。
fn continues(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Answered
        && matches!(&item.answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

/// 開いている作業の PR。
struct OpenPr {
    item: GitHubItem,
    head: Option<String>,
    ci: Option<CiState>,
}

/// 開いている作業の PR（鍵は [`repo_key`]）。
fn open_work_prs(state: &StoredState) -> HashMap<String, OpenPr> {
    state
        .works
        .iter()
        .filter_map(|w| {
            let pr = w.pr.as_ref()?;
            if !matches!(pr.state, PrState::Open | PrState::Draft) {
                return None;
            }
            let item = GitHubItem::new(w.work.repo.clone(), IssueNumber(pr.number));
            Some((
                repo_key(&item),
                OpenPr {
                    item,
                    head: pr.head_sha.clone(),
                    ci: pr.ci,
                },
            ))
        })
        .collect()
}

/// 開いている作業の PR ごとの、CI が通っていない head（鍵は [`repo_key`]）。同じ PR を持つ作業の値がずれていれば、全部。
fn unsettled_heads(state: &StoredState) -> HashMap<String, HashSet<String>> {
    let mut found: HashMap<String, HashSet<String>> = HashMap::new();
    for work in &state.works {
        let Some(pr) = &work.pr else { continue };
        if matches!(pr.state, PrState::Open | PrState::Draft)
            && pr.ci != Some(CiState::Passed)
            && let Some(head) = &pr.head_sha
        {
            let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            found
                .entry(repo_key(&item))
                .or_default()
                .insert(head.clone());
        }
    }
    found
}

/// 使っていない企画（`removed`。外したものなど）の作業だけが持つ PR（[`repo_key`]）。
pub(super) fn prs_of_removed(state: &StoredState, removed: &HashSet<ProjectId>) -> HashSet<String> {
    let (gone, live): (Vec<_>, Vec<_>) = state
        .works
        .iter()
        .partition(|w| removed.contains(&w.work.project));
    let key = |w: &WorkSummary| {
        let pr = w.pr.as_ref()?;
        let item = GitHubItem::new(w.work.repo.clone(), IssueNumber(pr.number));
        Some(repo_key(&item))
    };
    let live: HashSet<String> = live.into_iter().filter_map(key).collect();
    let gone = gone.into_iter().filter_map(key);
    gone.filter(|key| !live.contains(key)).collect()
}

/// 検査の名前を、知らせの `<data>` に入れる形にする。
fn listed(names: &[String]) -> String {
    notices::clip(&normalize(names.to_vec()).join("\n"), 1500)
}

/// 検査が走らなかったことの知らせの、頭。渡せなかった知らせがこれかを見分けるのにも使う。
pub(super) fn not_run_head(pr: &GitHubItem, head: &str) -> String {
    format!(
        "{}PR #{}（head {}）の CI に、走らなかった検査があります。落ちた検査は今のところありません。",
        notices::PR_NOTICE,
        pr.number().0,
        notices::short(head)
    )
}

fn not_run_text(pr: &GitHubItem, head: &str, names: &[String]) -> String {
    let number = pr.number().0;
    format!(
        "{}コードの失敗ではないので、この知らせでは直しの回数に数えません。`gh pr checks {number}` と `gh run view` で、\
         始まらなかったわけ（実行環境・利用の上限・承認待ち・ワークフローの書き間違いなど）を確かめてください。この PR の\
         変更が原因のときだけ直して push し、そうでなければコードを変えず、わけと要る操作を報告してください。再実行は、\
         わけを確かめたあとの1回だけにし、したことも報告に書いてください。検査に通ったとは書かないでください。\n\n{}",
        not_run_head(pr, head),
        notices::data_block(&[("not_run_checks", &listed(names))])
    )
}

/// 落ちた検査に、時間切れか取り消しで終わったものがあれば、その説明。なければ空。
fn endings_text(record: &PrLoop) -> String {
    let kinds = [
        ("timed_out_checks", "時間切れ", &record.timed_out),
        ("cancelled_checks", "取り消し", &record.cancelled),
    ];
    let found: Vec<_> = kinds
        .iter()
        .filter(|(.., names)| !names.is_empty())
        .collect();
    if found.is_empty() {
        return String::new();
    }
    let said: Vec<String> = found
        .iter()
        .map(|(tag, how, _)| format!("<{tag}> は{how}"))
        .collect();
    let names: Vec<String> = found.iter().map(|(.., names)| listed(names)).collect();
    let data: Vec<(&str, &str)> = found
        .iter()
        .zip(&names)
        .map(|((tag, ..), names)| (*tag, names.as_str()))
        .collect();
    format!(
        "\n落ちた検査のうち、{}で終わったものです。テストが失敗したとは限らないので、ログでどこまで進んだかを確かめて\
         から、原因がこの PR の変更にあるときだけ直してください。\n\n{}",
        said.join("、"),
        notices::data_block(&data)
    )
}

/// 直しの知らせをどうするか。
pub(crate) enum FixGo {
    /// 送る。本文に足す文と、何回目の知らせか（送信の再送の鍵に入れる）。
    Tell { extra: String, round: u32 },
    /// 検査が走らなかったことを、代わりにこの文で送る。回数には数えない。
    /// `at` は、その head で初めて知らせた時刻（送信の再送の鍵に入れる）。
    NotRun { text: String, at: i64 },
    /// 送らない。
    Skip,
}

impl Service {
    /// CI の直しの止めどころを設定する。1回だけ呼べる。呼ばなければ既定の設定で、検査の名前は読まない。
    pub fn enable_fix_loop(&self, fix_loop: FixLoop) -> Result<(), String> {
        self.fix_loop
            .set(fix_loop)
            .map_err(|_| "CI の直しの止めどころはもう設定してある".to_string())
    }

    fn fix_settings(&self) -> FixLoopSettings {
        self.fix_loop.get().map(|f| f.settings).unwrap_or_default()
    }

    fn reads_checks(&self) -> bool {
        self.fix_loop.get().is_some_and(|f| f.checks.is_some())
    }

    /// head の検査の結果。読むものがないか、読めなければ `None`。ロックを持たずに呼ぶ。
    fn check_results(&self, pr: &GitHubItem, head: &str) -> Option<CheckResults> {
        let checks = self.fix_loop.get()?.checks.as_ref()?;
        match checks.failed_checks(pr.repo(), head) {
            Ok(results) => Some(results),
            Err(error) => {
                eprintln!("deck-service: {pr} の落ちた検査を読めない: {error}");
                None
            }
        }
    }

    /// 直しを止めてある PR（[`repo_key`]）。ロックを持たずに呼ぶ。
    pub(super) fn fix_stopped_prs(&self) -> HashSet<String> {
        let memory = lock(&self.pr_notices);
        let stopped = memory.loops().iter().filter(|(_, r)| r.stop.is_some());
        stopped.map(|(key, _)| key.clone()).collect()
    }

    /// その PR の直しを止めてあるか。ロックを持たずに呼ぶ。
    pub(super) fn fix_stopped(&self, pr: &GitHubItem) -> bool {
        lock(&self.pr_notices)
            .loops()
            .get(&repo_key(pr))
            .is_some_and(|r| r.stop.is_some())
    }

    /// 定期の回の初めに、直しの繰り返しの記録を今の状態に合わせる。
    ///
    /// - 開いている作業の PR でなくなった（merge されたか閉じた）PR と、今の head の CI が通っていて
    ///   その「CI が通りました」の節目はもう扱った（同じ head の再実行で通ったなど）PR の記録は捨て、
    ///   判断待ちを失効させる。新しく通った head は、知らせの側（[`Service::fix_passed`]）で数え直す。
    /// - 止めた PR の判断待ちで利用者が「続けさせる」を選んでいれば、数え直して今の失敗をもう一度
    ///   知らせるようにする。判断待ちを開けなかった止めは、開き直す。
    /// - 検査が出そろわないうちに知らせた head は、検査を読み直し、出そろったら前の head と比べる。
    /// - 書いている会話が利用枠の戻りを待つ間（#2163）、作業の採用を取り消している間（#1797）、今の head の検査が走らない
    ///   ままの間（#1979）は、直しの時間の上限から差し引く。
    /// - 作業フォルダの守りで作業を起こせない間（#90）は、直しの時間の上限を数えない。解けたあとに失敗を知らせるとき
    ///   から測り直す。
    /// - どの記録からも指されていない、開いている止めの判断待ちは失効させる。
    /// - 外した企画の PR は、足し直すまで記録も判断待ちもそのままにして、検査も読まない（#419）。
    ///
    /// ロックを持たずに呼ぶ。
    pub(super) fn sweep_fix_loops(&self, state: &StoredState, now: Timestamp) {
        let prs = open_work_prs(state);
        let unused = self.unused_projects(state);
        let paused = prs_of_removed(state, &unused);
        let unsettled = unsettled_heads(state);
        let reads_checks = self.reads_checks();
        let secs = now.unix_secs();
        let mut close: Vec<String> = Vec::new();
        let mut reopen: Vec<GitHubItem> = Vec::new();
        let mut reread: Vec<(GitHubItem, String)> = Vec::new();
        let guarded = self.guarded_prs(state, prs.values().map(|pr| &pr.item), &unused);
        // 採用の記録は保存から読むので、直しの記録のある PR だけを見る。
        let recorded: Vec<&GitHubItem> = {
            let memory = lock(&self.pr_notices);
            let recorded = prs
                .iter()
                .filter(|(key, _)| memory.loops().contains_key(*key));
            recorded.map(|(_, pr)| &pr.item).collect()
        };
        let waiting = self.waiting_prs(state, recorded.into_iter(), &unused);
        let mut rerun: Vec<(GitHubItem, String)> = Vec::new();
        {
            let mut memory = lock(&self.pr_notices);
            memory.pass_time(secs, |key, record| {
                let not_run = |pr: &OpenPr| record.waits_for_run(pr.head.as_deref(), pr.ci);
                waiting.contains(key) || prs.get(key).is_some_and(not_run)
            });
            let keys: Vec<String> = memory.loops().keys().cloned().collect();
            for key in keys.into_iter().filter(|key| !paused.contains(key)) {
                let pr = prs.get(&key);
                memory.forget_not_run(&key, unsettled.get(&key));
                let reset = match pr {
                    None => true,
                    Some(pr) => {
                        pr.ci == Some(CiState::Passed)
                            && pr
                                .head
                                .as_deref()
                                .is_some_and(|head| memory.is_seen(&ci_passed_key(&pr.item, head)))
                    }
                };
                if reset {
                    let old = memory.restart_loop(&key);
                    close.extend(old.and_then(|old| old.stop?.attention));
                    continue;
                }
                let (Some(pr), Some(record)) = (pr, memory.loops_mut().get_mut(&key)) else {
                    continue;
                };
                if guarded.contains(&key) {
                    record.first_at = None;
                }
                match &record.stop {
                    // 判断待ちを開いてあるものの答えは、下の `take_fix_answers` で読む。
                    Some(stop) => {
                        if stop.attention.is_none() {
                            reopen.push(pr.item.clone());
                        }
                    }
                    None => {
                        if reads_checks
                            && pr.ci == Some(CiState::Failed)
                            && let Some(head) = &pr.head
                        {
                            let list = match () {
                                () if record.wants_run(head, secs) => &mut rerun,
                                () if record.wants_checks(head, secs) => &mut reread,
                                () => continue,
                            };
                            record.checks_read_at = Some(secs);
                            list.push((pr.item.clone(), head.clone()));
                        }
                    }
                }
            }
            let referenced: HashSet<&str> = memory
                .loops()
                .values()
                .filter_map(|r| r.stop.as_ref()?.attention.as_deref())
                .collect();
            for item in &state.open_attention {
                if item.status == AttentionStatus::Open
                    && item.id.0.starts_with(FIX_STOP_PREFIX)
                    && !referenced.contains(item.id.0.as_str())
                    && !close.contains(&item.id.0)
                {
                    close.push(item.id.0.clone());
                }
            }
        }
        for attention in close {
            self.close_fix_stop(&attention, now);
        }
        self.take_fix_answers(&paused);
        for pr in reopen {
            self.raise_fix_stop(state, &pr, now);
        }
        for (pr, head) in rerun {
            let results = self.check_results(&pr, &head);
            if results.is_none_or(|results| results.failed.is_empty()) {
                continue;
            }
            // 走って落ちた。この回が、ふつうの失敗として知らせ直す。
            let key = repo_key(&pr);
            let mut memory = lock(&self.pr_notices);
            let Some(record) = memory.loops_mut().get_mut(&key) else {
                continue;
            };
            record.not_run_heads.remove(&head);
            memory.forget_prefix(&format!("ci-failed:{key}:{head}"));
        }
        for (pr, head) in reread {
            let Some(results) = self.check_results(&pr, &head).filter(|r| !r.pending) else {
                continue;
            };
            let stopped = {
                let mut memory = lock(&self.pr_notices);
                let Some(record) = memory.loops_mut().get_mut(&repo_key(&pr)) else {
                    continue;
                };
                if record.last_head.as_ref() == Some(&head) {
                    record.keep_endings(&results);
                }
                record
                    .on_checks_finished(&head, results.failed, secs)
                    .is_some()
            };
            if stopped {
                eprintln!("deck-service: {pr} の CI の直しを止めて、利用者の判断を待つ");
                self.raise_fix_stop(state, &pr, now);
            }
        }
    }

    /// 直しを止めた判断待ちの答えを読む：「続けさせる」なら記録を捨てて、同じ head の失敗ももう一度知らせるように
    /// する。`paused` は読まない PR（外した企画の分）。ロックを持たずに呼ぶ。
    fn take_fix_answers(&self, paused: &HashSet<String>) {
        let asked: Vec<(String, String)> = lock(&self.pr_notices)
            .loops()
            .iter()
            .filter(|(key, _)| !paused.contains(*key))
            .filter_map(|(key, record)| {
                let stop = record.stop.as_ref().filter(|stop| !stop.settled)?;
                Some((key.clone(), stop.attention.clone()?))
            })
            .collect();
        for (key, attention) in asked {
            let item = match lock(&self.inner).store.attention(&AttentionId(attention)) {
                Ok(item) => item,
                // 判断待ちがなくなっていれば、次の回に開き直す。
                Err(StoreError::NotFound) => {
                    if let Some(stop) = lock(&self.pr_notices)
                        .loops_mut()
                        .get_mut(&key)
                        .and_then(|r| r.stop.as_mut())
                    {
                        stop.attention = None;
                    }
                    continue;
                }
                Err(error) => {
                    eprintln!("deck-service: 直しを止めた判断待ちを読めない: {error}");
                    continue;
                }
            };
            if item.status == AttentionStatus::Open {
                continue;
            }
            let mut memory = lock(&self.pr_notices);
            if continues(&item) {
                memory.loops_mut().remove(&key);
                memory.forget_prefix(&format!("ci-failed:{key}:"));
            } else if let Some(stop) = memory
                .loops_mut()
                .get_mut(&key)
                .and_then(|r| r.stop.as_mut())
            {
                // 「止めたままにする」か、答えずに閉じた。CI が通るか PR が閉じるまで止めたまま。
                stop.settled = true;
            }
        }
    }

    /// Track を再開した。続けて直しも「続けさせる」と答えていれば、その分の知らせも、これから渡すものに数える
    /// （`notices_waiting_for`）。次の回まで読まないと、同じ失敗の直しを bot にも頼んでしまう（#1747）。ロックを
    /// 持たずに呼ぶ。
    pub(super) fn take_fix_answers_now(&self, state: &StoredState) {
        self.take_fix_answers(&prs_of_removed(state, &self.removed_projects()));
    }

    /// 新しく落ちた head を数え、直しの知らせを送るか決める。止めどころに当たったら判断待ちを開く。
    /// ロックを持たずに呼ぶ。
    pub(super) fn fix_failure(
        &self,
        state: &StoredState,
        pr: &GitHubItem,
        head: &str,
        now: Timestamp,
    ) -> FixGo {
        let settings = self.fix_settings();
        let key = repo_key(pr);
        // 止めてある PR と、もう数えた head では、検査を読みに行かない。
        let counted = lock(&self.pr_notices)
            .loops()
            .get(&key)
            .is_some_and(|r| r.counted(head));
        let results = if counted {
            None
        } else {
            self.check_results(pr, head)
        };
        if let Some(results) = &results
            && results.failed.is_empty()
            && !results.not_run.is_empty()
        {
            let mut memory = lock(&self.pr_notices);
            let record = memory.loops_mut().entry(key).or_default();
            let at = record.not_run_heads.entry(head.to_owned());
            let at = *at.or_insert(now.unix_secs());
            record.checks_read_at = Some(now.unix_secs());
            let text = not_run_text(pr, head, &results.not_run);
            return FixGo::NotRun { text, at };
        }
        let failed = results.clone().and_then(CheckResults::settled);
        let (step, shown, endings) = {
            let mut memory = lock(&self.pr_notices);
            let record = memory.loops_mut().entry(key).or_default();
            let step = record.on_failure(head, failed, now.unix_secs(), &settings);
            if let Some(results) = results.filter(|_| step != Step::Quiet) {
                record.keep_endings(&results);
            }
            (step, record.last_failed.clone(), endings_text(record))
        };
        match step {
            Step::Tell(round) => {
                let mut extra = format!(
                    "\n（この PR の CI の直しの知らせは{}回中{round}回目です。続けて落ちると、Deck は\
                     知らせるのをやめて利用者の判断を待ちます。）",
                    settings.max_rounds
                );
                extra.push_str(&endings);
                if let Some(names) = shown.as_deref().filter(|n| !n.is_empty()) {
                    let list = names.join("\n");
                    extra.push_str(&format!(
                        "\n\n{}",
                        notices::data_block(&[("failed_checks", &notices::clip(&list, 1500))])
                    ));
                }
                FixGo::Tell { extra, round }
            }
            Step::Quiet => FixGo::Skip,
            Step::Stop(_) => {
                eprintln!("deck-service: {pr} の CI の直しを止めて、利用者の判断を待つ");
                self.raise_fix_stop(state, pr, now);
                FixGo::Skip
            }
        }
    }

    /// CI が通った head。前に失敗を知らせていれば記録を捨てて `true`（「CI が通りました」を送る）。
    /// 止めていたなら判断待ちを失効させる。ロックを持たずに呼ぶ。
    pub(super) fn fix_passed(&self, pr: &GitHubItem, now: Timestamp) -> bool {
        let Some(record) = lock(&self.pr_notices).restart_loop(&repo_key(pr)) else {
            return false;
        };
        if let Some(attention) = record.stop.as_ref().and_then(|s| s.attention.as_ref()) {
            self.close_fix_stop(attention, now);
        }
        record.rounds > 0 || record.passed
    }

    /// CI が通ったが、失敗が続いて Track を止めているので、まだ知らせられない。数え直して、止めた判断待ちは今
    /// 失効させ、知らせることだけを残す（#1593）。ロックを持たずに呼ぶ。
    pub(super) fn fix_passed_unsaid(&self, pr: &GitHubItem, now: Timestamp) {
        let stop = {
            let mut memory = lock(&self.pr_notices);
            let Some(record) = memory.loops_mut().get_mut(&repo_key(pr)) else {
                return;
            };
            let old = record.restart();
            record.passed = old.passed || old.rounds > 0;
            old.stop
        };
        if let Some(attention) = stop.as_ref().and_then(|s| s.attention.as_ref()) {
            self.close_fix_stop(attention, now);
        }
    }

    /// 止めた記録（判断待ちをまだ開いていないもの）の判断待ちを開き、記録に書く。開けなければ記録は
    /// そのままにし、次の回（[`Service::sweep_fix_loops`]）にもう一度開く。ロックを持たずに呼ぶ。
    fn raise_fix_stop(&self, state: &StoredState, pr: &GitHubItem, now: Timestamp) {
        let settings = self.fix_settings();
        let key = repo_key(pr);
        let found = lock(&self.pr_notices).loops().get(&key).and_then(|r| {
            let stop = r.stop.as_ref().filter(|s| s.attention.is_none())?;
            Some((
                r.last_head.clone()?,
                r.last_failed.clone(),
                stop.reasons.clone(),
            ))
        });
        let Some((head, failed, reasons)) = found else {
            return;
        };
        let ask = stop_ask(pr, &head, failed.as_deref(), &reasons, &settings);
        match self.open_fix_stop(state, pr, &head, ask, now) {
            Ok(None) => {}
            Ok(Some(id)) => {
                if let Some(stop) = lock(&self.pr_notices)
                    .loops_mut()
                    .get_mut(&key)
                    .and_then(|r| r.stop.as_mut())
                {
                    stop.attention = Some(id.0);
                }
            }
            Err(error) => {
                eprintln!(
                    "deck-service: {pr} の直しの判断待ちを開けない（次の回に開き直す）: {error}"
                );
            }
        }
    }

    /// 止めたことを、利用者の判断待ちとして開く。同じ ID の判断待ちが開いていれば、それを使う。bot の停止中か
    /// リポジトリが保護中なら、開かずに `None`（保留）。
    fn open_fix_stop(
        &self,
        state: &StoredState,
        pr: &GitHubItem,
        head: &str,
        ask: String,
        now: Timestamp,
    ) -> Result<Option<AttentionId>, StoreError> {
        let target = NoticeTarget::Pr(pr.clone());
        let writers = writers(state, &target);
        let session = recorded_writer(&writers).map(|s| s.id.clone());
        let work = works_of_pr(state, pr).next().cloned();
        let base = fix_stop_id(pr, head);
        let known = lock(&self.inner).store.attention(&base);
        let id = match known {
            // 前に開いて、記録に書く前に止まったもの。
            Ok(item) if item.status == AttentionStatus::Open => return Ok(Some(base)),
            // 同じ head で前に閉じた判断待ちがある（ID は使い回せない）。時刻を足して別にする。
            Ok(_) => AttentionId(format!("{}:{:x}", base.0, now.unix_secs())),
            Err(_) => base,
        };
        let item = AttentionItem {
            id: id.clone(),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask,
            options: STOP_OPTIONS.iter().map(|o| (*o).to_owned()).collect(),
            multi_select: false,
            recommended: None,
            work,
            session,
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            // 続けるかは利用者だけが決めるので、期限なしで待つ。
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        };
        // 停止中と保護中は開かない。記録に ID を書かないので、再開後の回が開く。
        match self.bot_open_attention(pr.repo(), item, |_| Ok(true))? {
            Opening::Opened => Ok(Some(id)),
            // 時刻を足した ID も使われていた。次の回に、別の時刻で開き直す。
            Opening::Exists | Opening::Held | Opening::Moot => Ok(None),
        }
    }

    /// 止めたときの判断待ちが開いていれば、失効させる（CI が通ったか PR が閉じたか、記録がない）。
    fn close_fix_stop(&self, attention: &str, now: Timestamp) {
        let id = AttentionId(attention.to_string());
        let mut inner = lock(&self.inner);
        let open = match inner.store.attention(&id) {
            Ok(item) => item.status == AttentionStatus::Open,
            Err(_) => false,
        };
        if !open {
            return;
        }
        let resolved = AttentionResolved {
            id,
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: now,
            resolution: Some(AttentionResolution::Superseded),
        };
        if let Err(error) = self.record(&mut inner, now, DeckEvent::AttentionResolved(resolved)) {
            eprintln!("deck-service: 直しを止めた判断待ちを閉じられない: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;

    fn settings() -> FixLoopSettings {
        FixLoopSettings {
            max_rounds: 3,
            max_minutes: 60,
        }
    }

    fn names(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|s| (*s).to_string()).collect())
    }

    #[test]
    fn the_rounds_limit_stops_the_next_failure() {
        let mut record = PrLoop::default();
        for (i, head) in ["a1", "b2", "c3"].into_iter().enumerate() {
            let step = record.on_failure(head, names(&[head]), T + i as i64, &settings());
            assert_eq!(step, Step::Tell(i as u32 + 1));
        }
        let step = record.on_failure("d4", names(&["d4"]), T + 10, &settings());
        assert_eq!(step, Step::Stop(vec![StopReason::Rounds]));
        // 止めたあとは、head が変わっても知らせない。
        assert_eq!(
            record.on_failure("e5", names(&["e5"]), T + 20, &settings()),
            Step::Quiet
        );
        assert!(record.counted("e5"));
    }

    /// 守りの間に時計を空にした後は、同じ head を知らせ直すときから測る。
    #[test]
    fn telling_the_same_head_again_restarts_an_emptied_clock() {
        let mut record = PrLoop::default();
        record.on_failure("a1", names(&["a1"]), T, &settings());
        record.first_at = None;
        let later = T + 86_400;
        for (after, step) in [(0, Step::Tell(1)), (3_000, Step::Tell(1))] {
            let again = record.on_failure("a1", names(&["a1"]), later + after, &settings());
            assert_eq!(again, step);
        }
        assert_eq!(
            record.on_failure("b2", names(&["b2"]), later + 3_601, &settings()),
            Step::Stop(vec![StopReason::Time])
        );
    }

    #[test]
    fn the_same_failing_checks_on_two_heads_stop() {
        let mut record = PrLoop::default();
        assert_eq!(
            record.on_failure("a1", names(&["test", "clippy"]), T, &settings()),
            Step::Tell(1)
        );
        // 違う検査なら続ける。
        assert_eq!(
            record.on_failure("b2", names(&["test"]), T + 1, &settings()),
            Step::Tell(2)
        );
        // 並びと重なりは問わない。
        let mut record = PrLoop::default();
        record.on_failure("a1", names(&["test", "clippy"]), T, &settings());
        assert_eq!(
            record.on_failure("b2", names(&["clippy", "test", "test"]), T + 1, &settings()),
            Step::Stop(vec![StopReason::SameFailure])
        );
        // 検査が読めなければ、この条件は見ない。
        let mut record = PrLoop::default();
        record.on_failure("a1", None, T, &settings());
        assert_eq!(
            record.on_failure("b2", None, T + 1, &settings()),
            Step::Tell(2)
        );
    }

    /// 検査が出そろわないうちに知らせた head は、出そろってから前の head と比べる。
    #[test]
    fn checks_that_finish_later_are_compared_then() {
        let mut record = PrLoop::default();
        assert_eq!(record.on_failure("a1", None, T, &settings()), Step::Tell(1));
        assert!(record.wants_checks("a1", T));
        // 前の head がないので、出そろっても比べない。
        assert_eq!(
            record.on_checks_finished("a1", vec!["test".into()], T),
            None
        );
        assert!(!record.wants_checks("a1", T + 100));
        // 次の head も出そろわないうちは比べずに知らせ、前の head の検査を持っておく。
        assert_eq!(
            record.on_failure("b2", None, T + 1, &settings()),
            Step::Tell(2)
        );
        assert_eq!(record.compare_with, names(&["test"]));
        // 違う head の結果は入れない。
        assert_eq!(
            record.on_checks_finished("a1", vec!["test".into()], T),
            None
        );
        assert_eq!(record.last_failed, None);
        assert_eq!(
            record.on_checks_finished("b2", vec!["test".into(), "test".into()], T + 2),
            Some(vec![StopReason::SameFailure])
        );
        assert!(record.stop.is_some());
        assert_eq!(
            record.on_failure("c3", names(&["x"]), T + 3, &settings()),
            Step::Quiet
        );

        // 出そろった検査が違えば続ける。
        let mut record = PrLoop::default();
        record.on_failure("a1", names(&["test"]), T, &settings());
        record.on_failure("b2", None, T + 1, &settings());
        assert_eq!(
            record.on_checks_finished("b2", vec!["fmt".into()], T + 2),
            None
        );
        assert!(record.stop.is_none());
        assert_eq!(record.compare_with, None);
    }

    #[test]
    fn checks_are_read_again_after_a_pause() {
        let mut record = PrLoop::default();
        record.on_failure("a1", None, T, &settings());
        record.checks_read_at = Some(T);
        assert!(!record.wants_checks("a1", T + CHECKS_REREAD_SECS - 1));
        assert!(record.wants_checks("a1", T + CHECKS_REREAD_SECS));
        assert!(!record.wants_checks("b2", T + CHECKS_REREAD_SECS));
        // 出そろった head は読み直さない。
        record.on_failure("b2", names(&["test"]), T + 1, &settings());
        assert!(!record.wants_checks("b2", T + 1000));
        assert!(record.counted("b2"));
        assert!(!record.counted("c3"));
    }

    #[test]
    fn the_time_limit_counts_from_the_first_notice() {
        let mut record = PrLoop::default();
        assert_eq!(record.on_failure("a1", None, T, &settings()), Step::Tell(1));
        assert_eq!(
            record.on_failure("b2", None, T + 60 * 60, &settings()),
            Step::Tell(2)
        );
        assert_eq!(
            record.on_failure("c3", None, T + 60 * 60 + 1, &settings()),
            Step::Stop(vec![StopReason::Time])
        );
    }

    #[test]
    fn the_same_head_again_is_the_same_round() {
        let mut record = PrLoop::default();
        assert_eq!(record.on_failure("a1", None, T, &settings()), Step::Tell(1));
        assert_eq!(
            record.on_failure("a1", None, T + 5, &settings()),
            Step::Tell(1)
        );
        assert_eq!(record.rounds, 1);
    }

    fn pr7() -> GitHubItem {
        GitHubItem::new(
            RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            IssueNumber(7),
        )
    }

    #[test]
    fn the_ask_names_the_reason_the_pr_and_the_checks() {
        let failed = ["clippy".to_string(), "test".to_string()];
        let ask = stop_ask(
            &pr7(),
            "abcdef1234",
            Some(&failed),
            &[StopReason::Rounds, StopReason::Time],
            &settings(),
        );
        assert_eq!(
            ask,
            "PR o/r#7（head abcdef1）は3回知らせても CI が通らなかった、また最初の知らせから60分を\
             過ぎても CI が通らなかったため、作業セッションへの CI の直しの知らせを止めました\
             （落ちた検査: clippy、test）。直しを続けさせますか？"
        );
        let unknown = stop_ask(&pr7(), "ab", None, &[StopReason::SameFailure], &settings());
        assert!(unknown.contains("落ちた検査: （分からない）"), "{unknown}");
        assert!(
            unknown.contains("は続けて2つの head で同じ検査が落ちたため、"),
            "{unknown}"
        );
    }

    #[test]
    fn the_stop_id_comes_from_the_pr_and_the_head() {
        assert_eq!(
            fix_stop_id(&pr7(), "abcdef1234567890").0,
            "fix-loop:o:r:7:abcdef123456"
        );
        let odd = GitHubItem::new(
            RepoRef {
                owner: "O/x".into(),
                name: "R#y".into(),
            },
            IssueNumber(8),
        );
        assert_eq!(fix_stop_id(&odd, "ab/c#d").0, "fix-loop:o_x:r_y:8:ab_c_d");
    }

    #[derive(Clone, Default)]
    struct Runner {
        calls: Arc<Mutex<Vec<String>>>,
        pending: bool,
    }

    impl CommandRunner for Runner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
        ) -> Result<deck_sources::CommandOutput, SourceError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            let stdout = if args[1].ends_with("/check-runs?per_page=100") {
                if self.pending {
                    "failed\tbuild\npending\tlint\n"
                } else {
                    "failed\tbuild\ntimed_out\ttest\ncancelled\tlint\nnot_run\tdeploy\nnoise\n"
                }
            } else {
                "failed\tci/legacy\n"
            };
            Ok(deck_sources::CommandOutput {
                code: Some(0),
                stdout: stdout.into(),
                stderr: String::new(),
            })
        }
    }

    /// `gh` に渡す式を、本物の `jq` で動かす（なければ飛ばす）。
    #[test]
    fn the_check_run_query_tells_how_each_check_ended() {
        use std::io::Write;
        let ends = [
            "success",
            "neutral",
            "skipped",
            "failure",
            "timed_out",
            "cancelled",
            "startup_failure",
            "action_required",
            "stale",
        ];
        let mut runs: Vec<serde_json::Value> = ends
            .iter()
            .map(|end| serde_json::json!({ "name": end, "status": "completed", "conclusion": end }))
            .collect();
        runs.push(serde_json::json!({ "name": "odd", "status": "completed", "conclusion": null }));
        runs.push(serde_json::json!({ "name": "now", "status": "queued", "conclusion": null }));
        let jq = std::process::Command::new("jq")
            .args(["-r", RUNS_JQ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn();
        let mut jq = match jq {
            Ok(jq) => jq,
            Err(error) => {
                eprintln!("jq がないので飛ばす: {error}");
                return;
            }
        };
        let body = serde_json::json!({ "check_runs": runs }).to_string();
        let mut stdin = jq.stdin.take().unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
        drop(stdin);
        let output = jq.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "failed\tfailure\ntimed_out\ttimed_out\ncancelled\tcancelled\nnot_run\tstartup_failure\n\
             not_run\taction_required\nnot_run\tstale\nfailed\todd\npending\tnow\n"
        );
    }

    #[test]
    fn gh_reads_failed_check_runs_and_statuses() {
        let runner = Runner::default();
        let checks = GhFailedChecks::with_runner(GhAccounts::default(), runner.clone());
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        assert_eq!(
            checks.failed_checks(&repo, "abc123").unwrap(),
            CheckResults {
                failed: ["build", "test", "lint", "ci/legacy"]
                    .map(Into::into)
                    .into(),
                timed_out: vec!["test".into()],
                cancelled: vec!["lint".into()],
                not_run: vec!["deploy".into()],
                pending: false,
            }
        );
        let calls = runner.calls.lock().unwrap().clone();
        assert!(calls[0].starts_with("gh api repos/o/r/commits/abc123/check-runs"));
        assert!(calls[1].starts_with("gh api repos/o/r/commits/abc123/status"));
        // 100件を超えても読めるよう、次のページも読む。
        assert!(
            calls.iter().all(|c| c.contains(" --paginate ")),
            "{calls:?}"
        );
        // sha でない head はパスに入れない。
        assert!(checks.failed_checks(&repo, "../x").is_err());
        assert_eq!(runner.calls.lock().unwrap().len(), 2);

        // 終わっていない検査があれば、出そろっていないと分かる。
        let pending = GhFailedChecks::with_runner(
            GhAccounts::default(),
            Runner {
                pending: true,
                ..Runner::default()
            },
        );
        let results = pending.failed_checks(&repo, "abc123").unwrap();
        assert!(results.pending);
        assert_eq!(results.failed, ["build", "ci/legacy"]);
    }
}
