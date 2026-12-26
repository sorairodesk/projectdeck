//! 判断待ちの通知（ntfy）の設定を、画面から変えて残す（#355）。
//!
//! 初めの値は設定ファイルの `ntfy`。画面で変えた値だけを `<data_dir>/notifications.json` に残し、設定
//! ファイルの値に重ねる（項目ごとに、画面の値があればそちら）。鍵（`token_file`）は設定ファイルにだけ
//! 書け、サーバーを設定ファイルと別のものに変えたら付けない（ほかのサーバーへ鍵を渡さない）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use deck_api::{
    MAX_NOTIFICATION_DELAY_SECS, NotificationAttempt, NotificationSettings,
    RENOTIFY_AFTER_MINUTES_DEFAULT, RENOTIFY_AFTER_MINUTES_MAX, RENOTIFY_AFTER_MINUTES_MIN,
    RENOTIFY_MAX_DEFAULT, RENOTIFY_MAX_LIMIT, SetNotificationSettingsRequest, Timestamp,
};
use deck_sources::{CommandRunner, SystemRunner};
use serde::{Deserialize, Serialize};

use super::push::{Ntfy, NtfySettings};

/// 設定ファイルに `ntfy` がないときのサーバー。
const DEFAULT_SERVER: &str = "https://ntfy.sh";
/// 設定ファイルに `ntfy` がないときの、開いてから送るまでの秒数。
const DEFAULT_DELAY_SECS: u32 = 10;
/// 送れなかったわけに入れる長さの上限（文字）。
const MAX_ERROR_CHARS: usize = 300;

/// 画面で変えた値。どれも省ける（省いたものは設定ファイルの値）。項目を足しても前のファイルを読める。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<bool>,
    /// 空の文字列は「押しても何も開かない」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    click: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delay_secs: Option<u32>,
    /// 知らせ直すまでの分（#237）。設定ファイルには書けない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renotify_after_minutes: Option<u32>,
    /// 知らせ直す回数の上限（#237）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renotify_max: Option<u32>,
}

impl Saved {
    fn is_empty(&self) -> bool {
        self == &Saved::default()
    }
}

/// 答えのない重い判断待ちを知らせ直す間隔と回数（#237）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenotifyPolicy {
    /// 前の知らせから、知らせ直すまで待つ時間。
    pub after: Duration,
    /// 1件を知らせ直す回数の上限。0 なら知らせ直さない。
    pub max: u32,
}

struct State {
    saved: Saved,
    last: Option<NotificationAttempt>,
}

/// 通知の設定。画面からの変更と、最後に送った結果を持つ。
pub struct Notifications {
    base: Option<NtfySettings>,
    file: Option<PathBuf>,
    runner: Arc<dyn CommandRunner>,
    state: Mutex<State>,
}

/// 設定ファイルの値と画面の値を重ねたもの。
struct Effective {
    enabled: bool,
    server: String,
    topic: Option<String>,
    token_file: Option<PathBuf>,
    detail: bool,
    click: Option<String>,
    delay: Duration,
}

impl Notifications {
    /// `file` に画面で変えた値を残す。ファイルがなければ設定ファイルの値だけで始める。
    pub fn load(base: Option<NtfySettings>, file: PathBuf) -> Result<Self, String> {
        let runner = SystemRunner {
            timeout: Duration::from_secs(20),
            ..Default::default()
        };
        Self::load_with(base, file, Arc::new(runner))
    }

    /// [`Self::load`] を、送る `curl` を差し替えて行う（試験用）。
    pub fn load_with(
        base: Option<NtfySettings>,
        file: PathBuf,
        runner: Arc<dyn CommandRunner>,
    ) -> Result<Self, String> {
        let saved = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<Saved>(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        check(&saved)?;
        Ok(Self::with_runner(base, Some(file), saved, runner))
    }

    /// 判断待ちの最初の知らせの覚え（`push_ledger.rs`、#1850）を置く場所。設定の横に置く。
    pub(super) fn push_ledger_file(&self) -> Option<PathBuf> {
        let file = self.file.as_ref()?;
        Some(file.with_file_name("attention-pushes.json"))
    }

    /// 試験用。ファイルに残さない。
    pub fn in_memory(base: Option<NtfySettings>, runner: Arc<dyn CommandRunner>) -> Self {
        Self::with_runner(base, None, Saved::default(), runner)
    }

    fn with_runner(
        base: Option<NtfySettings>,
        file: Option<PathBuf>,
        saved: Saved,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        Self {
            base,
            file,
            runner,
            state: Mutex::new(State { saved, last: None }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn effective(&self, saved: &Saved) -> Effective {
        let base = self.base.as_ref();
        let server = saved
            .server
            .clone()
            .or_else(|| base.map(|base| base.server.clone()))
            .unwrap_or_else(|| DEFAULT_SERVER.into());
        let topic = saved
            .topic
            .clone()
            .or_else(|| base.map(|base| base.topic.clone()));
        // 鍵は設定ファイルに書いたサーバーにだけ渡す。
        let token_file = base
            .filter(|base| base.server == server)
            .and_then(|base| base.token_file.clone());
        let click = match &saved.click {
            Some(click) if click.is_empty() => None,
            Some(click) => Some(click.clone()),
            None => base.and_then(|base| base.click.clone()),
        };
        let delay = match saved.delay_secs {
            Some(secs) => Duration::from_secs(secs.into()),
            None => base.map_or(Duration::from_secs(DEFAULT_DELAY_SECS.into()), |base| {
                base.delay
            }),
        };
        Effective {
            enabled: topic.is_some() && saved.enabled.unwrap_or(base.is_some()),
            server,
            topic,
            token_file,
            detail: saved.detail.unwrap_or(base.is_some_and(|base| base.detail)),
            click,
            delay,
        }
    }

    /// 今の設定。
    pub fn view(&self) -> NotificationSettings {
        let state = self.lock();
        let effective = self.effective(&state.saved);
        NotificationSettings {
            enabled: effective.enabled,
            server: effective.server,
            topic: effective.topic,
            uses_token: effective.token_file.is_some(),
            detail: effective.detail,
            click: effective.click,
            delay_secs: u32::try_from(effective.delay.as_secs()).unwrap_or(u32::MAX),
            renotify_after_minutes: state
                .saved
                .renotify_after_minutes
                .unwrap_or(RENOTIFY_AFTER_MINUTES_DEFAULT),
            renotify_max: state.saved.renotify_max.unwrap_or(RENOTIFY_MAX_DEFAULT),
            changed_on_screen: !state.saved.is_empty(),
            last: state.last.clone(),
        }
    }

    /// 設定を変えて残す。値が決まりに合わなければ、何も変えずにわけを返す。
    pub fn update(
        &self,
        request: &SetNotificationSettingsRequest,
    ) -> Result<NotificationSettings, String> {
        {
            let mut state = self.lock();
            let mut next = match request.reset {
                true => Saved::default(),
                false => state.saved.clone(),
            };
            let trimmed = |value: &Option<String>| value.as_ref().map(|v| v.trim().to_owned());
            if let Some(enabled) = request.enabled {
                next.enabled = Some(enabled);
            }
            if let Some(server) = trimmed(&request.server) {
                next.server = Some(server.trim_end_matches('/').to_owned());
            }
            if let Some(topic) = trimmed(&request.topic) {
                next.topic = Some(topic);
            }
            if let Some(detail) = request.detail {
                next.detail = Some(detail);
            }
            if let Some(click) = trimmed(&request.click) {
                next.click = Some(click);
            }
            if let Some(delay) = request.delay_secs {
                next.delay_secs = Some(delay);
            }
            if let Some(minutes) = request.renotify_after_minutes {
                next.renotify_after_minutes = Some(minutes);
            }
            if let Some(max) = request.renotify_max {
                next.renotify_max = Some(max);
            }
            check(&next)?;
            if next.enabled == Some(true) && self.effective(&next).topic.is_none() {
                return Err("送り先の topic を決めてから通知を入れる".into());
            }
            if let Some(file) = &self.file {
                save(file, &next)?;
            }
            state.saved = next;
        }
        Ok(self.view())
    }

    /// 判断待ちを知らせる今の送り手。知らせない設定なら `None`。
    pub fn sender(&self) -> Option<Ntfy> {
        let state = self.lock();
        let effective = self.effective(&state.saved);
        if !effective.enabled {
            return None;
        }
        self.ntfy(effective)
    }

    fn ntfy(&self, effective: Effective) -> Option<Ntfy> {
        Some(Ntfy::with_runner(
            NtfySettings {
                server: effective.server,
                topic: effective.topic?,
                token_file: effective.token_file,
                detail: effective.detail,
                click: effective.click,
                delay: effective.delay,
            },
            self.runner.clone(),
        ))
    }

    /// 判断待ちが開いてから送るまで待つ時間。
    pub fn delay(&self) -> Duration {
        let state = self.lock();
        self.effective(&state.saved).delay
    }

    /// 答えのない重い判断待ちを知らせ直す間隔と回数（#237）。通知を切っているかは見ない（送るときに
    /// [`Self::sender`] で見る）。
    pub fn renotify_policy(&self) -> RenotifyPolicy {
        let state = self.lock();
        let minutes = state
            .saved
            .renotify_after_minutes
            .unwrap_or(RENOTIFY_AFTER_MINUTES_DEFAULT);
        RenotifyPolicy {
            after: Duration::from_secs(u64::from(minutes) * 60),
            max: state.saved.renotify_max.unwrap_or(RENOTIFY_MAX_DEFAULT),
        }
    }

    /// 今の送り先にテストの1通を送る。通知を切っていても送る（入れる前に届くかを確かめられる）。
    pub fn send_test(&self, now: Timestamp) -> Result<NotificationAttempt, String> {
        let ntfy = {
            let state = self.lock();
            self.ntfy(self.effective(&state.saved))
        };
        let ntfy = ntfy.ok_or("送り先の topic が決まっていない")?;
        let result = ntfy.send(&ntfy.test_message());
        Ok(self.record(now, true, result))
    }

    /// 送った結果を残す。
    pub fn record(
        &self,
        at: Timestamp,
        test: bool,
        result: Result<(), String>,
    ) -> NotificationAttempt {
        let attempt = NotificationAttempt {
            at,
            test,
            ok: result.is_ok(),
            error: result
                .err()
                .map(|error| error.chars().take(MAX_ERROR_CHARS).collect()),
        };
        self.lock().last = Some(attempt.clone());
        attempt
    }
}

/// 画面の値が、設定ファイルの `ntfy` と同じ決まりに合うか。
fn check(saved: &Saved) -> Result<(), String> {
    if let Some(topic) = &saved.topic {
        let ok = (1..=64).contains(&topic.len())
            && topic
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            return Err("topic は英数字と -・_ の1〜64文字にする".into());
        }
    }
    if let Some(server) = &saved.server
        && !is_http_url(server)
    {
        return Err("サーバーは http:// か https:// で始める".into());
    }
    if let Some(click) = saved.click.as_ref().filter(|click| !click.is_empty())
        && !is_http_url(click)
    {
        return Err("通知を押して開く URL は http:// か https:// で始める".into());
    }
    if saved
        .delay_secs
        .is_some_and(|delay| delay > MAX_NOTIFICATION_DELAY_SECS)
    {
        return Err(format!(
            "送るまで待つ秒数は 0〜{MAX_NOTIFICATION_DELAY_SECS} にする"
        ));
    }
    if saved.renotify_after_minutes.is_some_and(|minutes| {
        !(RENOTIFY_AFTER_MINUTES_MIN..=RENOTIFY_AFTER_MINUTES_MAX).contains(&minutes)
    }) {
        return Err(format!(
            "知らせ直すまでの分は {RENOTIFY_AFTER_MINUTES_MIN}〜{RENOTIFY_AFTER_MINUTES_MAX} にする"
        ));
    }
    if saved
        .renotify_max
        .is_some_and(|max| max > RENOTIFY_MAX_LIMIT)
    {
        return Err(format!("知らせ直す回数は 0〜{RENOTIFY_MAX_LIMIT} にする"));
    }
    Ok(())
}

/// `http://` か `https://` で始まり、その後ろに空白や制御文字がない。
fn is_http_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        !rest.is_empty()
            && url.len() <= 2048
            && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
    })
}

fn save(file: &Path, saved: &Saved) -> Result<(), String> {
    let text = serde_json::to_string_pretty(saved).map_err(|error| error.to_string())?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let temp = file.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|error| format!("{}: {error}", temp.display()))?;
    fs::rename(&temp, file).map_err(|error| format!("{}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use deck_sources::{CommandOutput, SourceError};

    use super::*;

    struct Failing;

    impl CommandRunner for Failing {
        fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
            panic!("本文は標準入力で渡す");
        }

        fn run_input(&self, _: &str, _: &[&str], _: &[u8]) -> Result<CommandOutput, SourceError> {
            Ok(CommandOutput {
                code: Some(6),
                stderr: "curl: (6) Could not resolve host".into(),
                ..CommandOutput::default()
            })
        }
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn screen_changes_survive_a_restart_and_reset_clears_them() {
        let dir = std::env::temp_dir().join(format!("deck-notifications-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("notifications.json");
        let first = Notifications::load(None, file.clone()).unwrap();
        let request = SetNotificationSettingsRequest {
            topic: Some("deck-mine".into()),
            enabled: Some(true),
            delay_secs: Some(30),
            ..Default::default()
        };
        first.update(&request).unwrap();

        let again = Notifications::load(None, file.clone()).unwrap();
        let view = again.view();
        assert!(view.enabled && view.changed_on_screen);
        assert_eq!(view.topic.as_deref(), Some("deck-mine"));
        assert_eq!(view.delay_secs, 30);
        assert!(again.sender().is_some());

        let reset = SetNotificationSettingsRequest {
            reset: true,
            ..Default::default()
        };
        again.update(&reset).unwrap();
        let view = Notifications::load(None, file).unwrap().view();
        assert!(!view.enabled && !view.changed_on_screen);
        assert_eq!(view.topic, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn renotify_has_defaults_keeps_screen_changes_and_refuses_out_of_range() {
        let dir = std::env::temp_dir().join(format!("deck-renotify-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("notifications.json");
        let first = Notifications::load(None, file.clone()).unwrap();
        assert_eq!(
            first.renotify_policy(),
            RenotifyPolicy {
                after: Duration::from_secs(4 * 60 * 60),
                max: 2,
            }
        );
        let view = first.view();
        assert_eq!((view.renotify_after_minutes, view.renotify_max), (240, 2));
        assert!(!view.changed_on_screen);

        let request = SetNotificationSettingsRequest {
            renotify_after_minutes: Some(90),
            renotify_max: Some(0),
            ..Default::default()
        };
        first.update(&request).unwrap();
        let again = Notifications::load(None, file.clone()).unwrap();
        assert_eq!(
            again.renotify_policy(),
            RenotifyPolicy {
                after: Duration::from_secs(90 * 60),
                max: 0,
            }
        );
        assert!(again.view().changed_on_screen);

        for bad in [
            SetNotificationSettingsRequest {
                renotify_after_minutes: Some(29),
                ..Default::default()
            },
            SetNotificationSettingsRequest {
                renotify_after_minutes: Some(24 * 60 + 1),
                ..Default::default()
            },
            SetNotificationSettingsRequest {
                renotify_max: Some(6),
                ..Default::default()
            },
        ] {
            assert!(again.update(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(again.renotify_policy().max, 0);

        let reset = SetNotificationSettingsRequest {
            reset: true,
            ..Default::default()
        };
        again.update(&reset).unwrap();
        assert_eq!(again.renotify_policy().max, 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_send_is_kept_as_the_last_result() {
        let notifications = Notifications::with_runner(
            None,
            None,
            Saved {
                topic: Some("deck-mine".into()),
                ..Saved::default()
            },
            Arc::new(Failing),
        );
        // 通知を切っていても、テストの1通は送れる。
        assert!(notifications.sender().is_none());
        let attempt = notifications.send_test(at(5)).unwrap();
        assert!(attempt.test && !attempt.ok);
        assert!(
            attempt
                .error
                .as_deref()
                .unwrap()
                .contains("Could not resolve host"),
            "{attempt:?}"
        );
        assert_eq!(notifications.view().last, Some(attempt));
    }

    #[test]
    fn a_broken_file_is_refused_at_start() {
        let dir =
            std::env::temp_dir().join(format!("deck-notifications-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notifications.json");
        fs::write(&file, r#"{"topic": "a b"}"#).unwrap();
        assert!(Notifications::load(None, file).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
