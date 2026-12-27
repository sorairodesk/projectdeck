//! アカウントごとの利用枠切れの記録と、順番の中で「今使える先頭」を選ぶところ（#683・#1223）。
//!
//! 動いているセッションから届いた枠切れを、枠の種類・戻る時刻・見た時刻・出所と一緒に
//! `<data_dir>/claude-account-limits.json` に残し、戻る時刻を過ぎたら使えるとみなす（確かめるための空の起動は
//! しない）。要求が枠の中で通ったと分かれば、時刻の前でも消す。壊れたファイルは `.json.bad` へ寄せ、全部使える
//! ものとして始める。なくしても、次の枠切れで書き直す。
//!
//! 戻る時刻が分からない枠切れは30分後に試し直すことにし、そのあともまた断られたら、1時間・2時間・4時間と延ばす。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_agent::{RateLimit, RateLimitKind, RateLimitSource};
use deck_api::Timestamp;
use serde::{Deserialize, Serialize};

use super::write_durable;
use crate::config::AccountSlot;
use crate::service::lock;

/// 戻る時刻が分からないときに、初めに試し直すまでの秒数。断られるたびに倍にする。
const FIRST_RETRY_SECS: i64 = 30 * 60;
/// 試し直すまでの、いちばん長い秒数。
const LONGEST_RETRY_SECS: i64 = 4 * 3600;
/// 戻る時刻から、試し始めるまでの余裕（秒）。この間に届いた枠切れは、同じ枠切れの続きとみなす。
const MARGIN_SECS: i64 = 60;
/// 試し始めてからこの秒数、枠切れが届かなければ、終わったものとして忘れる（延ばした間隔も初めに戻す）。
const FORGET_SECS: i64 = 3600;
/// 戻ったかが分からない間に、1件ずつ試す間隔（秒）。止まった会話の続きと、新しい作業を合わせて数える。
pub(in crate::service) const TRY_EVERY_SECS: i64 = 5 * 60;

/// アカウントの枠の様子。枠切れで止まった会話の続き（`limit_resume.rs`、#1223）が、いつ・どれだけ頼むかに使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::service) enum LimitPhase {
    /// 切れている。`until` は戻る時刻で、`known` は Claude Code が知らせた時刻か。
    Open { until: Timestamp, known: bool },
    /// 戻る時刻を過ぎたが、戻ったかはまだ分からない。`let_at` は、最後に試しに1件通した時刻。
    HalfOpen { let_at: Option<Timestamp> },
    /// 切れていない。
    Closed,
}

/// 1つのアカウントの、切れている枠。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AccountLimit {
    /// アカウントの名前（[`super::login_name`]）。
    pub(super) account: String,
    pub(super) kind: RateLimitKind,
    /// この時刻を過ぎたら、また使えるとみなす。
    pub(super) until: Timestamp,
    /// `until` は Claude Code が知らせた時刻か。`false` は、分からないので Deck が決めた。
    known: bool,
    /// `until` を過ぎて試し、また断られた回数（時刻が分からないものだけ数える）。
    tries: u32,
    /// 戻る時刻を過ぎてから、止まった会話の続きを最後に試した時刻（#1223）。
    let_at: Option<Timestamp>,
    seen_at: Timestamp,
    source: RateLimitSource,
}

impl AccountLimit {
    /// `until` は、Claude Code が知らせた時刻か。
    pub(super) fn known(&self) -> bool {
        self.known
    }

    /// まだ待つ間か。
    pub(super) fn waiting(&self, now: Timestamp) -> bool {
        self.until.secs_until(now) < MARGIN_SECS
    }

    /// 戻る時刻を過ぎたが、枠切れが届かないまま [`FORGET_SECS`] 秒はたっていないか。
    fn half_open(&self, now: Timestamp) -> bool {
        !self.waiting(now) && self.until.secs_until(now) < MARGIN_SECS + FORGET_SECS
    }

    /// 戻ったとみなして忘れてよいか。
    fn over(&self, now: Timestamp) -> bool {
        !self.waiting(now) && !self.half_open(now)
    }

    fn hits(&self, account: &str, model: Option<&str>) -> bool {
        self.account == account && self.kind.applies_to(model)
    }
}

/// ファイルの中身。知らない欄は読み飛ばす（後の版が足しても読める）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedLimits {
    /// 読むときは1件ずつ確かめる（後の版が知らない種類を足しても、ほかの件は読める）。
    #[serde(default)]
    limits: Vec<serde_json::Value>,
}

fn known_by_default() -> bool {
    true
}

/// ファイルの1件。
#[derive(Debug, Serialize, Deserialize)]
struct SavedLimit {
    account: String,
    kind: String,
    until: Timestamp,
    seen_at: Timestamp,
    source: String,
    #[serde(default = "known_by_default")]
    known: bool,
    #[serde(default)]
    tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    let_at: Option<Timestamp>,
}

impl SavedLimit {
    fn read(value: serde_json::Value) -> Option<AccountLimit> {
        let saved: Self = serde_json::from_value(value).ok()?;
        Some(AccountLimit {
            kind: RateLimitKind::from_name(&saved.kind)?,
            source: RateLimitSource::from_name(&saved.source)?,
            account: saved.account,
            until: saved.until,
            known: saved.known,
            tries: saved.tries,
            let_at: saved.let_at,
            seen_at: saved.seen_at,
        })
    }

    fn of(limit: &AccountLimit) -> Self {
        Self {
            account: limit.account.clone(),
            kind: limit.kind.name().into(),
            until: limit.until,
            seen_at: limit.seen_at,
            source: limit.source.name().into(),
            known: limit.known,
            tries: limit.tries,
            let_at: limit.let_at,
        }
    }
}

/// 残してある枠切れ。
pub(crate) struct AccountLimits {
    /// 残すファイル。`None` は残さない（試験）。
    file: Option<PathBuf>,
    limits: Mutex<Vec<AccountLimit>>,
}

impl AccountLimits {
    /// ファイルを読む。なければ、または読めなければ、全部使えるものとして始める（起動は止めない）。
    pub(super) fn open(file: Option<PathBuf>) -> Self {
        let limits = file.as_deref().map(load).unwrap_or_default();
        Self {
            file,
            limits: Mutex::new(limits),
        }
    }

    /// 今の記録。
    pub(super) fn all(&self) -> Vec<AccountLimit> {
        lock(&self.limits).clone()
    }

    /// 枠切れを1つ残し、記録が変わったら、残したものを返す。ファイルに残せなくても、動いている間は使う。
    ///
    /// 同じアカウントの同じ枠は置き換える。ただし時刻の分からない枠切れは、次のときは記録を変えない
    /// （CLI は同じプロセスの2回目の枠切れを文だけで知らせるので、分かっている時刻を失わないため）。
    /// - その枠を含む枠切れが、知らされた時刻まで続いている。
    /// - 同じ枠切れの、まだ待つ間に届いた（4つの会話が同時に止まっても、間隔を延ばさない）。
    pub(super) fn note(
        &self,
        account: &str,
        limit: RateLimit,
        now: Timestamp,
    ) -> Option<AccountLimit> {
        let mut limits = lock(&self.limits);
        let told = |known: &AccountLimit| {
            known.account == account
                && known.known
                && known.waiting(now)
                && known.kind.covers(limit.kind)
        };
        if limit.until.is_none() && limits.iter().any(told) {
            return None;
        }
        let same = limits
            .iter()
            .find(|known| known.account == account && known.kind == limit.kind);
        let (until, tries) = match (limit.until, same) {
            (Some(until), Some(same)) if same.known && same.until == until => return None,
            (Some(until), _) => (until, 0),
            (None, Some(same)) if same.waiting(now) => return None,
            (None, same) => {
                let tries = same
                    .filter(|same| {
                        !same.known && same.until.secs_until(now) < MARGIN_SECS + FORGET_SECS
                    })
                    .map_or(0, |same| same.tries.saturating_add(1));
                let wait = (FIRST_RETRY_SECS << tries.min(8)).min(LONGEST_RETRY_SECS);
                (Timestamp::from_unix_secs(now.unix_secs() + wait)?, tries)
            }
        };
        let noted = AccountLimit {
            account: account.into(),
            kind: limit.kind,
            until,
            known: limit.until.is_some(),
            tries,
            let_at: None,
            seen_at: now,
            source: limit.source,
        };
        limits.retain(|known| {
            known.until.secs_until(now) < MARGIN_SECS + FORGET_SECS
                && !(known.account == account && known.kind == limit.kind)
        });
        limits.push(noted.clone());
        self.keep(&limits);
        Some(noted)
    }

    /// `model` の会話の要求が枠の中で通ったので、そのモデルに当たる枠切れを消す。消したものを返す。
    ///
    /// 1つの系統のモデルだけの枠は、まだ待つ間なら消さない。通ったのは、同じ会話の裏で動く、別のモデルの
    /// サブエージェントかもしれない（知らせにモデルの名前はない）。
    pub(super) fn allowed(
        &self,
        account: &str,
        model: Option<&str>,
        now: Timestamp,
    ) -> Vec<AccountLimit> {
        let mut limits = lock(&self.limits);
        let over = |known: &AccountLimit| {
            known.account == account
                && known.kind.applies_to(model)
                && (known.kind.applies_to(None) || !known.waiting(now))
        };
        let gone: Vec<_> = limits.iter().filter(|known| over(known)).cloned().collect();
        if !gone.is_empty() {
            limits.retain(|known| !over(known));
            self.keep(&limits);
        }
        gone
    }

    /// `model` の会話から見た、`account` の枠の様子。
    pub(super) fn phase(&self, account: &str, model: Option<&str>, now: Timestamp) -> LimitPhase {
        let limits = lock(&self.limits);
        let hits = || limits.iter().filter(|known| known.hits(account, model));
        if let Some(last) = hits()
            .filter(|known| known.waiting(now))
            .max_by_key(|known| known.until)
        {
            return LimitPhase::Open {
                until: last.until,
                known: last.known,
            };
        }
        let mut half = hits().filter(|known| known.half_open(now)).peekable();
        match half.peek() {
            Some(_) => LimitPhase::HalfOpen {
                let_at: half.filter_map(|known| known.let_at).max(),
            },
            None => LimitPhase::Closed,
        }
    }

    /// `account` で、`one` と `other` のモデルの両方に当たる枠が切れているか（戻ったかがまだ分からないものを含む）。
    pub(super) fn shared(&self, account: &str, one: &str, other: &str, now: Timestamp) -> bool {
        let limits = lock(&self.limits);
        let mut limits = limits.iter().filter(|known| !known.over(now));
        limits.any(|known| known.hits(account, Some(one)) && known.hits(account, Some(other)))
    }

    /// 戻る時刻を過ぎた枠で、続きを1件試したことを残す。
    pub(super) fn let_through(&self, account: &str, model: Option<&str>, now: Timestamp) {
        let mut limits = lock(&self.limits);
        let mut changed = false;
        for known in limits.iter_mut() {
            if known.hits(account, model) && known.half_open(now) {
                known.let_at = Some(now);
                changed = true;
            }
        }
        if changed {
            self.keep(&limits);
        }
    }

    fn keep(&self, limits: &[AccountLimit]) {
        if let Some(file) = &self.file
            && let Err(error) = save(file, limits)
        {
            eprintln!("deck-service: Claude のアカウントの枠切れを残せない: {error}");
        }
    }
}

fn load(file: &Path) -> Vec<AccountLimit> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!(
                "deck-service: Claude のアカウントの枠切れを読めないので、全部使えるものとして始める: {}: {error}",
                file.display()
            );
            return Vec::new();
        }
    };
    let saved: SavedLimits = match serde_json::from_slice(&bytes) {
        Ok(saved) => saved,
        Err(error) => {
            let aside = file.with_extension("json.bad");
            eprintln!(
                "deck-service: Claude のアカウントの枠切れのファイル {} が壊れているので {} へ寄せ、\
                 全部使えるものとして始める: {error}",
                file.display(),
                aside.display()
            );
            if let Err(error) = std::fs::rename(file, &aside) {
                eprintln!("deck-service: {} を寄せられない: {error}", file.display());
            }
            return Vec::new();
        }
    };
    let mut limits = Vec::new();
    for value in saved.limits {
        let text = value.to_string();
        match SavedLimit::read(value) {
            Some(limit) => limits.push(limit),
            None => {
                eprintln!("deck-service: Claude のアカウントの枠切れの1件を読み飛ばす: {text}");
            }
        }
    }
    limits
}

fn save(file: &Path, limits: &[AccountLimit]) -> Result<(), String> {
    let limits = limits
        .iter()
        .map(|limit| serde_json::to_value(SavedLimit::of(limit)))
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    let text =
        serde_json::to_string_pretty(&SavedLimits { limits }).map_err(|error| error.to_string())?;
    write_durable(file, &text)
}

/// `account` の、`model` で始める作業に当たる枠のうち、いちばん遅く戻るもの（5時間と週の両方が切れていれば、
/// 遅いほうまで使わない）。どれも切れていなければ `None`（使える）。
pub(super) fn blocking<'a>(
    account: &str,
    limits: &'a [AccountLimit],
    model: Option<&str>,
    now: Timestamp,
) -> Option<&'a AccountLimit> {
    limits
        .iter()
        .filter(|known| known.account == account)
        .filter(|known| known.until > now && known.kind.applies_to(model))
        .max_by_key(|known| known.until)
}

/// 順番の中で、今使える先頭の位置。どれも枠が切れていれば `None`。ログインできるかは見ない。`name` は、順番の
/// アカウントの、記録での名前。
pub(super) fn first_usable(
    order: &[AccountSlot],
    name: impl Fn(&AccountSlot) -> String,
    limits: &[AccountLimit],
    model: Option<&str>,
    now: Timestamp,
) -> Option<usize> {
    order
        .iter()
        .position(|slot| blocking(&name(slot), limits, model, now).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_796_117_400;
    const HOUR: i64 = 3600;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(T0 + secs).unwrap()
    }

    fn order() -> Vec<AccountSlot> {
        vec![AccountSlot::Named("team".into()), AccountSlot::DefaultLogin]
    }

    fn event(kind: RateLimitKind, until: i64) -> RateLimit {
        RateLimit {
            kind,
            until: Some(at(until)),
            source: RateLimitSource::Event,
            overage: false,
        }
    }

    /// 2回目からの枠切れ：`result` の文だけで、時刻はない。
    fn text(kind: RateLimitKind) -> RateLimit {
        RateLimit {
            until: None,
            source: RateLimitSource::ResultText,
            ..event(kind, 0)
        }
    }

    fn noted(notes: &[(&str, RateLimit)]) -> Vec<AccountLimit> {
        let limits = AccountLimits::open(None);
        for (account, limit) in notes {
            limits.note(account, *limit, at(0));
        }
        limits.all()
    }

    fn first(limits: &[AccountLimit], model: Option<&str>, now: i64) -> Option<usize> {
        let name = |slot: &AccountSlot| slot.name().to_owned();
        first_usable(&order(), name, limits, model, at(now))
    }

    #[test]
    fn the_first_account_with_room_is_used_and_comes_back_at_the_reset_time() {
        use RateLimitKind::{Session, Weekly};
        assert_eq!(first(&[], None, 0), Some(0));
        let limits = noted(&[("team", event(Session, 100))]);
        assert_eq!(first(&limits, None, 99), Some(1));
        assert_eq!(first(&limits, None, 100), Some(0), "戻る時刻で先頭に戻る");
        let both = noted(&[
            ("team", event(Session, 100)),
            ("default", event(Weekly, 50)),
        ]);
        assert_eq!(first(&both, None, 49), None);
        assert_eq!(first(&both, None, 50), Some(1));
    }

    #[test]
    fn the_later_of_two_windows_holds_the_account() {
        let limits = noted(&[
            ("team", event(RateLimitKind::Weekly, 500)),
            ("team", event(RateLimitKind::Session, 100)),
        ]);
        let held = blocking("team", &limits, None, at(0)).unwrap();
        assert_eq!(held.kind, RateLimitKind::Weekly);
        assert_eq!(first(&limits, None, 200), Some(1));
        assert_eq!(first(&limits, None, 500), Some(0));
    }

    #[test]
    fn a_model_limit_only_moves_work_of_that_model() {
        let limits = noted(&[("team", event(RateLimitKind::Opus, 100))]);
        assert_eq!(first(&limits, Some("opus"), 0), Some(1));
        assert_eq!(first(&limits, Some("sonnet"), 0), Some(0));
        assert_eq!(first(&limits, None, 0), Some(0));
    }

    /// 分かっている時刻を、時刻のない枠切れで失わない。
    #[test]
    fn a_limit_without_a_time_does_not_replace_a_told_time() {
        use RateLimitKind::*;
        let limits = AccountLimits::open(None);
        limits.note("team", event(Weekly, 500), at(0)).unwrap();
        let told = limits.all();
        // どの種類の文も、全モデルの枠切れに含まれる。時刻を過ぎてすぐの間も同じ。
        for (kind, now) in [(Weekly, 1), (Session, 2), (Opus, 3), (Weekly, 559)] {
            assert_eq!(limits.note("team", text(kind), at(now)), None, "{kind:?}");
        }
        assert_eq!(limits.all(), told);
        // 別のアカウントと、時刻を知らせる行は残す。
        assert!(limits.note("default", text(Weekly), at(4)).is_some());
        assert!(limits.note("team", event(Weekly, 600), at(4)).is_some());
        assert_eq!(limits.note("team", event(Weekly, 600), at(5)), None, "同じ");

        // 1つの系統だけの枠切れは、全モデルの枠切れを含まない。
        let limits = AccountLimits::open(None);
        limits.note("team", event(Opus, 500), at(0)).unwrap();
        assert_eq!(limits.note("team", text(Opus), at(1)), None);
        assert!(limits.note("team", text(Session), at(1)).is_some());
        assert_eq!(limits.all().len(), 2);
    }

    #[test]
    fn unknown_times_are_retried_after_longer_and_longer_waits() {
        use RateLimitKind::Session;
        let limits = AccountLimits::open(None);
        let mut now = 0;
        for wait in [HOUR / 2, HOUR, 2 * HOUR, 4 * HOUR, 4 * HOUR] {
            let noted = limits.note("team", text(Session), at(now)).unwrap();
            assert_eq!(noted.until, at(now + wait));
            // 待つ間に届いた分では延ばさない。
            for early in [now, now + wait + 59] {
                assert_eq!(limits.note("team", text(Session), at(early)), None);
            }
            now += wait + 60;
        }
        // 試し始めて1時間、枠切れがなければ、初めの間隔に戻る。
        let last = limits.all()[0].until.unix_secs() - T0;
        now = last + 60 + HOUR;
        let noted = limits.note("team", text(Session), at(now)).unwrap();
        assert_eq!(noted.until, at(now + HOUR / 2));
        // 時刻が分かれば、それを使う。その時刻のあとにまた断られたら、初めの間隔から。
        let told = event(Session, now + 100);
        assert_eq!(
            limits.note("team", told, at(now)).unwrap().until,
            at(now + 100)
        );
        let noted = limits.note("team", text(Session), at(now + 160)).unwrap();
        assert_eq!(noted.until, at(now + 160 + HOUR / 2));
        assert_eq!(limits.all().len(), 1);
    }

    #[test]
    fn an_allowed_request_clears_the_limits_of_that_model() {
        use RateLimitKind::*;
        let limits = AccountLimits::open(None);
        for (account, kind) in [("team", Weekly), ("team", Opus), ("default", Session)] {
            limits.note(account, event(kind, 500), at(0)).unwrap();
        }
        let kinds = |gone: Vec<AccountLimit>| gone.iter().map(|l| l.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(limits.allowed("team", Some("sonnet"), at(0))),
            [Weekly]
        );
        assert_eq!(kinds(limits.allowed("team", Some("sonnet"), at(0))), []);
        // 通ったのは、裏で動く別のモデルのサブエージェントかもしれない。
        assert_eq!(kinds(limits.allowed("team", Some("opus"), at(0))), []);
        assert_eq!(kinds(limits.allowed("team", Some("opus"), at(560))), [Opus]);
        assert_eq!(limits.all().len(), 1, "ほかのアカウントは変えない");
    }

    #[test]
    fn limits_are_kept_in_the_file_and_a_broken_one_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-account-limits.json");
        let limits = AccountLimits::open(Some(file.clone()));
        assert!(limits.all().is_empty());
        limits.note("team", event(RateLimitKind::Weekly, 500), at(0));
        limits.note("default", text(RateLimitKind::Opus), at(1));
        limits.note("default", text(RateLimitKind::Opus), at(1 + 1860));
        let saved = limits.all();
        assert_eq!((saved.len(), saved[1].tries), (2, 1));
        assert_eq!(AccountLimits::open(Some(file.clone())).all(), saved);

        // 後の版が足した欄と種類は読み飛ばし、読める件は使う。
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(value["limits"][0]["account"], "team");
        assert_eq!(value["limits"][0]["kind"], "weekly");
        assert_eq!(value["limits"][0]["source"], "event");
        assert_eq!(value["limits"][1]["account"], "default");
        assert_eq!(value["limits"][1]["known"], false);
        value["later"] = serde_json::json!(1);
        value["limits"][0]["later"] = serde_json::json!(1);
        // 前の版が書いた件には、足した欄がない。
        let first = value["limits"][0].as_object_mut().unwrap();
        first.remove("known");
        first.remove("tries");
        value["limits"][1]["kind"] = serde_json::json!("later");
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(AccountLimits::open(Some(file.clone())).all(), saved[..1]);

        std::fs::write(&file, "{not json").unwrap();
        let broken = AccountLimits::open(Some(file.clone()));
        assert!(broken.all().is_empty());
        assert!(!file.exists());
        let aside = file.with_extension("json.bad");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "{not json");
        broken.note("team", event(RateLimitKind::Session, 100), at(0));
        assert_eq!(AccountLimits::open(Some(file.clone())).all(), broken.all());
        // 枠が使えると分かれば、ファイルからも消える。
        broken.allowed("team", None, at(0));
        assert!(AccountLimits::open(Some(file)).all().is_empty());
    }

    /// 止まった会話の続き（#1223）から見た様子：戻る時刻と余裕までは開いていて、1時間は少しずつ試し、そのあとは閉じる。
    /// 試した時刻は、起こし直しても残る。1つの系統だけの枠は、ほかの系統の会話を止めない。
    #[test]
    fn the_phase_follows_the_reset_time() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-account-limits.json");
        let limits = AccountLimits::open(Some(file.clone()));
        assert_eq!(limits.phase("team", None, at(0)), LimitPhase::Closed);
        limits.note("team", event(RateLimitKind::Session, HOUR), at(0));
        limits.note("team", event(RateLimitKind::Opus, 5 * HOUR), at(0));
        let open = |hours: i64| LimitPhase::Open {
            until: at(hours * HOUR),
            known: true,
        };
        let sonnet = Some("claude-sonnet-x");
        assert_eq!(limits.phase("team", sonnet, at(HOUR + 59)), open(1));
        assert_eq!(limits.phase("team", Some("opus"), at(HOUR + 60)), open(5));
        assert_eq!(limits.phase("other", sonnet, at(0)), LimitPhase::Closed);
        let half = |let_at| LimitPhase::HalfOpen { let_at };
        assert_eq!(limits.phase("team", sonnet, at(HOUR + 60)), half(None));
        limits.let_through("team", sonnet, at(HOUR + 70));
        let again = AccountLimits::open(Some(file));
        let now = at(HOUR + 100);
        assert_eq!(again.phase("team", sonnet, now), half(Some(at(HOUR + 70))));
        // 試した1件がまた断られたら、待ち直す。
        again.note("team", text(RateLimitKind::Session), now);
        let retry = LimitPhase::Open {
            until: at(HOUR + 100 + FIRST_RETRY_SECS),
            known: false,
        };
        assert_eq!(again.phase("team", sonnet, now), retry);
        let over = at(HOUR + 60 + FORGET_SECS);
        assert_eq!(limits.phase("team", sonnet, over), LimitPhase::Closed);
    }
}
