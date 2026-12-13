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
    SetNotificationSettingsRequest, Timestamp,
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
}

impl Saved {
    fn is_empty(&self) -> bool {
        self == &Saved::default()
    }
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
        let saved = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<Saved>(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        check(&saved)?;
        Ok(Self::with_runner(
            base,
            Some(file),
            saved,
            Arc::new(SystemRunner {
                timeout: Duration::from_secs(20),
                ..Default::default()
            }),
        ))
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
