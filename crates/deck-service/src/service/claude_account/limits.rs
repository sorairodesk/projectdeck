//! アカウントごとの利用枠切れの記録と、順番の中で「今使える先頭」を選ぶところ（#683）。
//!
//! 枠切れは、枠の種類・戻る時刻・見た時刻・出所と一緒に `<data_dir>/claude-account-limits.json` に残し、
//! 戻る時刻を過ぎたら使えるとみなす（確かめるための空の起動はしない）。壊れたファイルは `.json.bad` へ寄せ、
//! 全部使えるものとして始める。なくしても、次の枠切れで書き直す。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_agent::{RateLimit, RateLimitKind, RateLimitSource};
use deck_api::Timestamp;
use serde::{Deserialize, Serialize};

use super::write_durable;
use crate::config::AccountSlot;
use crate::service::lock;

/// 1つのアカウントの、切れている枠。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AccountLimit {
    /// 順番に書く名前（既定のログインは `default`）。
    pub(super) account: String,
    pub(super) limit: RateLimit,
    seen_at: Timestamp,
}

/// ファイルの中身。知らない欄は読み飛ばす（後の版が足しても読める）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedLimits {
    /// 読むときは1件ずつ確かめる（後の版が知らない種類を足しても、ほかの件は読める）。
    #[serde(default)]
    limits: Vec<serde_json::Value>,
}

/// ファイルの1件。
#[derive(Debug, Serialize, Deserialize)]
struct SavedLimit {
    account: String,
    kind: String,
    until: Timestamp,
    seen_at: Timestamp,
    source: String,
}

impl SavedLimit {
    fn read(value: serde_json::Value) -> Option<AccountLimit> {
        let saved: Self = serde_json::from_value(value).ok()?;
        Some(AccountLimit {
            limit: RateLimit {
                kind: RateLimitKind::from_name(&saved.kind)?,
                until: saved.until,
                source: RateLimitSource::from_name(&saved.source)?,
            },
            account: saved.account,
            seen_at: saved.seen_at,
        })
    }

    fn of(limit: &AccountLimit) -> Self {
        Self {
            account: limit.account.clone(),
            kind: limit.limit.kind.name().into(),
            until: limit.limit.until,
            seen_at: limit.seen_at,
            source: limit.limit.source.name().into(),
        }
    }
}

/// 残してある枠切れ。
pub(super) struct AccountLimits {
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

    /// 枠切れを1つ残す。同じアカウントの同じ枠は置き換える（まだ切れている枠の読めた時刻は、当て推量の
    /// 時刻では置き換えない）。戻った枠は、このときに消す。ファイルに残せなくても、動いている間は使う。
    pub(super) fn note(&self, account: &AccountSlot, limit: RateLimit, now: Timestamp) {
        let mut limits = lock(&self.limits);
        limits.retain(|known| known.limit.until > now);
        let same = limits
            .iter()
            .position(|known| known.account == account.name() && known.limit.kind == limit.kind);
        if let Some(index) = same {
            let known = limits[index].limit.source != RateLimitSource::Guess;
            if known && limit.source == RateLimitSource::Guess {
                return;
            }
            limits.remove(index);
        }
        limits.push(AccountLimit {
            account: account.name().into(),
            limit,
            seen_at: now,
        });
        if let Some(file) = &self.file
            && let Err(error) = save(file, &limits)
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

/// `slot` の、`model` で始める作業に当たる枠のうち、いちばん遅く戻るもの（5時間と週の両方が切れていれば、
/// 遅いほうまで使わない）。どれも切れていなければ `None`（使える）。
pub(super) fn blocking<'a>(
    slot: &AccountSlot,
    limits: &'a [AccountLimit],
    model: Option<&str>,
    now: Timestamp,
) -> Option<&'a AccountLimit> {
    limits
        .iter()
        .filter(|known| known.account == slot.name())
        .filter(|known| known.limit.until > now && known.limit.kind.applies_to(model))
        .max_by_key(|known| known.limit.until)
}

/// 順番の中で、今使える先頭の位置。どれも枠が切れていれば `None`。ログインできるかは見ない。
pub(super) fn first_usable(
    order: &[AccountSlot],
    limits: &[AccountLimit],
    model: Option<&str>,
    now: Timestamp,
) -> Option<usize> {
    order
        .iter()
        .position(|slot| blocking(slot, limits, model, now).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_796_117_400;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(T0 + secs).unwrap()
    }

    fn team() -> AccountSlot {
        AccountSlot::Named("team".into())
    }

    fn order() -> Vec<AccountSlot> {
        vec![team(), AccountSlot::DefaultLogin]
    }

    fn limit(kind: RateLimitKind, until: i64, source: RateLimitSource) -> RateLimit {
        RateLimit {
            kind,
            until: at(until),
            source,
        }
    }

    fn event(kind: RateLimitKind, until: i64) -> RateLimit {
        limit(kind, until, RateLimitSource::Event)
    }

    fn noted(notes: &[(AccountSlot, RateLimit)]) -> Vec<AccountLimit> {
        let limits = AccountLimits::open(None);
        for (slot, limit) in notes {
            limits.note(slot, *limit, at(0));
        }
        limits.all()
    }

    #[test]
    fn the_first_account_with_room_is_used_and_comes_back_after_the_reset() {
        let order = order();
        assert_eq!(first_usable(&order, &[], None, at(0)), Some(0));

        let limits = noted(&[(team(), event(RateLimitKind::Session, 100))]);
        assert_eq!(first_usable(&order, &limits, None, at(99)), Some(1));
        assert_eq!(first_usable(&order, &limits, None, at(100)), Some(0));

        // 両方が切れていれば、使えるものはない。
        let both = noted(&[
            (team(), event(RateLimitKind::Session, 100)),
            (AccountSlot::DefaultLogin, event(RateLimitKind::Weekly, 50)),
        ]);
        assert_eq!(first_usable(&order, &both, None, at(49)), None);
        assert_eq!(first_usable(&order, &both, None, at(50)), Some(1));
        assert_eq!(first_usable(&[], &both, None, at(0)), None);
    }

    #[test]
    fn the_later_of_two_windows_holds_the_account() {
        let limits = noted(&[
            (team(), event(RateLimitKind::Weekly, 500)),
            (team(), event(RateLimitKind::Session, 100)),
        ]);
        let held = blocking(&team(), &limits, None, at(0)).unwrap();
        assert_eq!(held.limit.kind, RateLimitKind::Weekly);
        assert_eq!(first_usable(&order(), &limits, None, at(200)), Some(1));
        assert_eq!(first_usable(&order(), &limits, None, at(500)), Some(0));
    }

    #[test]
    fn a_model_limit_only_moves_work_of_that_model() {
        let limits = noted(&[(team(), event(RateLimitKind::Opus, 100))]);
        let first = |model| first_usable(&order(), &limits, model, at(0));
        assert_eq!(first(Some("opus")), Some(1));
        assert_eq!(first(Some("sonnet")), Some(0));
        assert_eq!(first(None), Some(0));
    }

    #[test]
    fn a_new_note_replaces_the_same_window_but_a_guess_does_not_replace_a_known_time() {
        use RateLimitKind::Session;
        let guess = |until| limit(Session, until, RateLimitSource::Guess);
        let until = |notes: &[RateLimit]| {
            let notes: Vec<_> = notes.iter().map(|limit| (team(), *limit)).collect();
            let all = noted(&notes);
            assert_eq!(all.len(), 1);
            all[0].limit.until
        };
        assert_eq!(until(&[event(Session, 100), event(Session, 80)]), at(80));
        assert_eq!(until(&[event(Session, 100), guess(300)]), at(100));
        assert_eq!(until(&[guess(300), event(Session, 100)]), at(100));

        // 戻った枠は次に残すときに消え、そのあとの当て推量は残る。
        let limits = AccountLimits::open(None);
        limits.note(&team(), event(Session, 100), at(0));
        limits.note(&team(), guess(400), at(100));
        assert_eq!(limits.all().len(), 1);
        assert_eq!(limits.all()[0].limit, guess(400));
    }

    #[test]
    fn limits_are_kept_in_the_file_and_a_broken_one_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-account-limits.json");
        let limits = AccountLimits::open(Some(file.clone()));
        assert!(limits.all().is_empty());
        limits.note(&team(), event(RateLimitKind::Weekly, 500), at(0));
        limits.note(
            &AccountSlot::DefaultLogin,
            limit(RateLimitKind::Opus, 90, RateLimitSource::ResultText),
            at(1),
        );
        let saved = limits.all();
        assert_eq!(saved.len(), 2);
        assert_eq!(AccountLimits::open(Some(file.clone())).all(), saved);

        // 後の版が足した欄と種類は読み飛ばし、読める件は使う。
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(value["limits"][0]["account"], "team");
        assert_eq!(value["limits"][0]["kind"], "weekly");
        assert_eq!(value["limits"][0]["source"], "event");
        assert_eq!(value["limits"][1]["account"], "default");
        value["later"] = serde_json::json!(1);
        value["limits"][0]["later"] = serde_json::json!(1);
        value["limits"][1]["kind"] = serde_json::json!("later");
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(AccountLimits::open(Some(file.clone())).all(), saved[..1]);

        std::fs::write(&file, "{not json").unwrap();
        let broken = AccountLimits::open(Some(file.clone()));
        assert!(broken.all().is_empty());
        assert!(!file.exists());
        let aside = file.with_extension("json.bad");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "{not json");
        broken.note(&team(), event(RateLimitKind::Session, 100), at(0));
        assert_eq!(AccountLimits::open(Some(file)).all(), broken.all());
    }
}
