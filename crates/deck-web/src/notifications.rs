//! 通知の設定の画面（#355）に出す値の計算。欄の値の確かめ、保存する要求（変えた項目だけ）、
//! 送った結果の文、知らせ直しの履歴（#237）の行。ブラウザなしで試験できる。

use deck_api::{
    AttentionStatus, MAX_NOTIFICATION_DELAY_SECS, NotificationAttempt, NotificationSettings,
    RENOTIFY_AFTER_MINUTES_MAX, RENOTIFY_AFTER_MINUTES_MIN, RENOTIFY_MAX_LIMIT, RenotifyLog,
    SetNotificationSettingsRequest,
};

use crate::route;
use crate::sort::SmallSort;

/// 欄に出している値。文字の欄は書きかけのまま持ち、保存するときに確かめる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationForm {
    pub enabled: bool,
    pub server: String,
    pub topic: String,
    pub detail: bool,
    pub click: String,
    pub delay: String,
    /// 知らせ直すまでの分（#237）。
    pub renotify_after: String,
    /// 知らせ直す回数（#237）。0 なら知らせ直さない。
    pub renotify_max: String,
}

impl NotificationForm {
    /// サービスの今の値を欄に入れる。
    pub fn from_settings(settings: &NotificationSettings) -> Self {
        Self {
            enabled: settings.enabled,
            server: settings.server.clone(),
            topic: settings.topic.clone().unwrap_or_default(),
            detail: settings.detail,
            click: settings.click.clone().unwrap_or_default(),
            delay: settings.delay_secs.to_string(),
            renotify_after: settings.renotify_after_minutes.to_string(),
            renotify_max: settings.renotify_max.to_string(),
        }
    }

    /// 今の値から変えた欄があるか。
    pub fn is_dirty(&self, settings: &NotificationSettings) -> bool {
        *self != Self::from_settings(settings)
    }

    /// 保存する要求。変えた項目だけを入れる（省いた項目はサービスが変えない）。何も変えていなければ
    /// `None`。決まりに合わない欄があれば、画面に出す理由を返す。
    pub fn request(
        &self,
        settings: &NotificationSettings,
    ) -> Result<Option<SetNotificationSettingsRequest>, String> {
        let server = self.server.trim();
        if !is_web_url(server) {
            return Err("サーバーは http:// か https:// で始めてください".to_owned());
        }
        let topic = self.topic.trim();
        if !topic.is_empty() && !valid_topic(topic) {
            return Err("topic は英数字と - _ の1〜64文字で書いてください".to_owned());
        }
        if topic.is_empty() && settings.topic.is_some() {
            return Err(
                "topic は空にできません。送らないときは「判断待ちを知らせる」を外してください"
                    .to_owned(),
            );
        }
        if self.enabled && topic.is_empty() {
            return Err("知らせるには topic を決めてください".to_owned());
        }
        let click = self.click.trim();
        if !click.is_empty() && !is_web_url(click) {
            return Err(
                "押したときに開く URL は http:// か https:// で始めてください（空なら何も開きません）"
                    .to_owned(),
            );
        }
        let delay = match self.delay.trim().parse::<u32>() {
            Ok(delay) if delay <= MAX_NOTIFICATION_DELAY_SECS => delay,
            _ => {
                return Err(format!(
                    "待つ秒数は 0〜{MAX_NOTIFICATION_DELAY_SECS} の整数で書いてください"
                ));
            }
        };
        let renotify_after = match self.renotify_after.trim().parse::<u32>() {
            Ok(minutes)
                if (RENOTIFY_AFTER_MINUTES_MIN..=RENOTIFY_AFTER_MINUTES_MAX).contains(&minutes) =>
            {
                minutes
            }
            _ => {
                return Err(format!(
                    "知らせ直すまでの分は {RENOTIFY_AFTER_MINUTES_MIN}〜{RENOTIFY_AFTER_MINUTES_MAX} の整数で書いてください"
                ));
            }
        };
        let renotify_max = match self.renotify_max.trim().parse::<u32>() {
            Ok(times) if times <= RENOTIFY_MAX_LIMIT => times,
            _ => {
                return Err(format!(
                    "知らせ直す回数は 0〜{RENOTIFY_MAX_LIMIT} の整数で書いてください（0 なら知らせ直しません）"
                ));
            }
        };

        let mut request = SetNotificationSettingsRequest::default();
        if self.enabled != settings.enabled {
            request.enabled = Some(self.enabled);
        }
        if server != settings.server {
            request.server = Some(server.to_owned());
        }
        if !topic.is_empty() && Some(topic) != settings.topic.as_deref() {
            request.topic = Some(topic.to_owned());
        }
        if self.detail != settings.detail {
            request.detail = Some(self.detail);
        }
        if click != settings.click.as_deref().unwrap_or_default() {
            request.click = Some(click.to_owned());
        }
        if delay != settings.delay_secs {
            request.delay_secs = Some(delay);
        }
        if renotify_after != settings.renotify_after_minutes {
            request.renotify_after_minutes = Some(renotify_after);
        }
        if renotify_max != settings.renotify_max {
            request.renotify_max = Some(renotify_max);
        }
        Ok((request != SetNotificationSettingsRequest::default()).then_some(request))
    }
}

/// `http://` か `https://` で始まり、その後ろに何かある。
fn is_web_url(value: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|scheme| value.len() > scheme.len() && value.starts_with(scheme))
}

/// 英数字と `-`・`_` の1〜64文字（サービスと同じ決まり）。
fn valid_topic(topic: &str) -> bool {
    (1..=64).contains(&topic.chars().count())
        && topic
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 今の様子の1行（「判断待ちを ntfy.sh の topic「…」に送っています」）。
pub fn status_line(settings: &NotificationSettings) -> String {
    match (&settings.topic, settings.enabled) {
        (None, _) => "送っていません。送り先（topic）がまだ決まっていません。".to_owned(),
        (Some(_), false) => "送っていません（判断待ちを知らせる、が外れています）。".to_owned(),
        (Some(topic), true) => format!(
            "判断待ちを {} の topic「{topic}」に送っています。",
            host(&settings.server)
        ),
    }
}

/// URL のホストの部分（`https://ntfy.sh/` → `ntfy.sh`）。
fn host(server: &str) -> &str {
    let rest = server
        .strip_prefix("https://")
        .or_else(|| server.strip_prefix("http://"))
        .unwrap_or(server);
    rest.split('/').next().unwrap_or(rest)
}

/// 鍵（トークン）の扱いの1行。鍵は設定ファイルにだけ書ける。
pub fn token_line(settings: &NotificationSettings) -> &'static str {
    if settings.uses_token {
        "鍵（トークン）を付けて送ります。鍵は設定ファイルの ntfy.token_file で決まり、この画面からは変えられません。"
    } else {
        "鍵（トークン）は付けません。付けるときは設定ファイルの ntfy.token_file に書きます。サーバーを設定ファイルと別のものに変えると、鍵はほかのサーバーへ渡さないよう付けません。"
    }
}

/// 知らせ直しの今の決まりの1行（#237）。
pub fn renotify_line(settings: &NotificationSettings) -> String {
    if settings.renotify_max == 0 {
        return "知らせ直しません。答えのない判断待ちも、開いたときの1回だけ知らせます。"
            .to_owned();
    }
    format!(
        "答えのない重い判断待ち（リスクが高いか戻せないもの）を、前の知らせから {}おきに最大 {} 回知らせ直します。",
        minutes_text(settings.renotify_after_minutes),
        settings.renotify_max
    )
}

/// 「90 分」「4 時間」「1 時間 30 分」。
pub fn minutes_text(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} 分"),
        (h, 0) => format!("{h} 時間"),
        (h, m) => format!("{h} 時間 {m} 分"),
    }
}

/// 知らせ直しの履歴の初めに出す件数と、「もっと見る」で足す件数。
pub const RENOTIFY_LOG_PAGE: usize = 20;

/// 知らせ直しの履歴の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenotifyRow {
    pub key: String,
    /// 判断待ちの問い。分からなければ判断待ちの ID。
    pub title: String,
    /// 開いている判断待ちへのリンク。閉じたもの・見つからないものは `None`（文字だけ出す）。
    pub href: Option<String>,
    /// 「2 回目」。
    pub round: String,
    pub at: deck_api::Timestamp,
    /// 送れずにその回を諦めた。
    pub gave_up: bool,
    /// 「送った」「送れずに諦めた」。
    pub outcome: &'static str,
    /// 「答え済み」など。開いていれば `None`。
    pub state: Option<&'static str>,
}

/// 履歴を新しい順（同じ時刻なら回の多い順）の行にする。
pub fn renotify_rows(log: &RenotifyLog) -> Vec<RenotifyRow> {
    let mut entries: Vec<_> = log.entries.iter().collect();
    entries.small_sort_by(|a, b| b.at.cmp(&a.at).then(b.round.cmp(&a.round)));
    entries
        .into_iter()
        .map(|entry| {
            let open = entry.status == Some(AttentionStatus::Open);
            RenotifyRow {
                key: format!("{}-{}", entry.attention.0, entry.round),
                title: entry
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| entry.attention.0.clone()),
                href: open.then(|| route::attention_href(&entry.attention)),
                round: format!("{} 回目", entry.round),
                at: entry.at,
                gave_up: !entry.sent,
                outcome: if entry.sent {
                    "送った"
                } else {
                    "送れずに諦めた"
                },
                state: match entry.status {
                    Some(AttentionStatus::Open) => None,
                    Some(AttentionStatus::Answered) => Some("答え済み"),
                    Some(AttentionStatus::Dismissed) => Some("閉じた"),
                    None => Some("見つからない"),
                },
            }
        })
        .collect()
}

/// 送った結果の文（時刻は画面で前に付ける）。
pub fn attempt_text(attempt: &NotificationAttempt) -> String {
    let kind = if attempt.test {
        "テストの1通"
    } else {
        "判断待ちの知らせ"
    };
    if attempt.ok {
        format!("{kind}：サーバーが受け取りました。スマホに届いたかは、スマホで確かめてください。")
    } else {
        match &attempt.error {
            Some(error) => format!("{kind}：送れませんでした（{error}）"),
            None => format!("{kind}：送れませんでした"),
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn settings() -> NotificationSettings {
        NotificationSettings {
            enabled: true,
            server: "https://ntfy.sh".into(),
            topic: Some("deck-abc".into()),
            uses_token: false,
            detail: false,
            click: Some("https://deck.example/web/".into()),
            delay_secs: 60,
            renotify_after_minutes: 240,
            renotify_max: 2,
            changed_on_screen: false,
            last: None,
        }
    }

    fn form() -> NotificationForm {
        NotificationForm::from_settings(&settings())
    }

    #[test]
    fn unchanged_form_sends_nothing() {
        assert!(!form().is_dirty(&settings()));
        assert_eq!(form().request(&settings()), Ok(None));
    }

    #[test]
    fn only_changed_fields_are_sent() {
        let mut form = form();
        form.detail = true;
        form.delay = " 120 ".into();
        form.click = String::new();
        let request = form.request(&settings()).unwrap().unwrap();
        assert_eq!(
            request,
            SetNotificationSettingsRequest {
                detail: Some(true),
                click: Some(String::new()),
                delay_secs: Some(120),
                ..Default::default()
            }
        );
    }

    #[test]
    fn rules_match_the_service() {
        let mut bad = form();
        bad.server = "ntfy.sh".into();
        assert!(bad.request(&settings()).is_err());

        let mut bad = form();
        bad.topic = "日本語".into();
        assert!(bad.request(&settings()).is_err());

        let mut bad = form();
        bad.topic = "a".repeat(65);
        assert!(bad.request(&settings()).is_err());

        let mut bad = form();
        bad.topic = String::new();
        assert!(
            bad.request(&settings())
                .unwrap_err()
                .contains("空にできません")
        );

        let mut bad = form();
        bad.click = "javascript:alert(1)".into();
        assert!(bad.request(&settings()).is_err());

        let mut bad = form();
        bad.delay = "3601".into();
        assert!(bad.request(&settings()).is_err());
        bad.delay = "-1".into();
        assert!(bad.request(&settings()).is_err());
    }

    #[test]
    fn enabling_needs_a_topic() {
        let mut none = settings();
        none.topic = None;
        none.enabled = false;
        let mut form = NotificationForm::from_settings(&none);
        form.enabled = true;
        assert!(form.request(&none).unwrap_err().contains("topic"));
        form.topic = "deck_new-1".into();
        let request = form.request(&none).unwrap().unwrap();
        assert_eq!(request.enabled, Some(true));
        assert_eq!(request.topic.as_deref(), Some("deck_new-1"));
    }

    #[test]
    fn words_the_status_and_results() {
        assert!(status_line(&settings()).contains("ntfy.sh の topic「deck-abc」"));
        let mut off = settings();
        off.enabled = false;
        assert!(status_line(&off).starts_with("送っていません"));
        off.topic = None;
        assert!(status_line(&off).contains("決まっていません"));

        let ok = NotificationAttempt {
            at: Timestamp::from_unix_secs(0).unwrap(),
            test: true,
            ok: true,
            error: None,
        };
        assert!(attempt_text(&ok).starts_with("テストの1通：サーバーが受け取りました"));
        let failed = NotificationAttempt {
            test: false,
            ok: false,
            error: Some("401".into()),
            ..ok
        };
        assert_eq!(
            attempt_text(&failed),
            "判断待ちの知らせ：送れませんでした（401）"
        );
        assert!(token_line(&settings()).contains("付けません"));
    }

    #[test]
    fn renotify_fields_follow_the_api_limits() {
        let mut form = form();
        form.renotify_after = "90".into();
        form.renotify_max = "0".into();
        let request = form.request(&settings()).unwrap().unwrap();
        assert_eq!(request.renotify_after_minutes, Some(90));
        assert_eq!(request.renotify_max, Some(0));
        assert_eq!(request.delay_secs, None);

        for (after, max) in [
            (
                (RENOTIFY_AFTER_MINUTES_MIN - 1).to_string(),
                "2".to_string(),
            ),
            (
                (RENOTIFY_AFTER_MINUTES_MAX + 1).to_string(),
                "2".to_string(),
            ),
            ("1.5".to_string(), "2".to_string()),
            ("240".to_string(), (RENOTIFY_MAX_LIMIT + 1).to_string()),
            ("240".to_string(), "-1".to_string()),
        ] {
            let mut bad = self::form();
            bad.renotify_after = after.clone();
            bad.renotify_max = max.clone();
            assert!(bad.request(&settings()).is_err(), "{after} {max}");
        }
        let mut edge = self::form();
        edge.renotify_after = RENOTIFY_AFTER_MINUTES_MAX.to_string();
        edge.renotify_max = RENOTIFY_MAX_LIMIT.to_string();
        assert!(edge.request(&settings()).is_ok());
    }

    #[test]
    fn renotify_line_reads_zero_as_off() {
        assert!(renotify_line(&settings()).contains("4 時間おきに最大 2 回"));
        let mut off = settings();
        off.renotify_max = 0;
        assert!(renotify_line(&off).starts_with("知らせ直しません"));
        assert_eq!(minutes_text(30), "30 分");
        assert_eq!(minutes_text(90), "1 時間 30 分");
        assert_eq!(minutes_text(1440), "24 時間");
    }

    #[test]
    fn renotify_rows_are_newest_first_and_mark_given_up_rounds() {
        use deck_api::{AttentionId, RenotifyLogEntry};
        let entry = |id: &str, round, secs, sent, status| RenotifyLogEntry {
            attention: AttentionId(id.into()),
            round,
            at: Timestamp::from_unix_secs(secs).unwrap(),
            sent,
            title: Some(format!("{id} の問い")),
            status,
            resolved_at: None,
        };
        let log = RenotifyLog {
            entries: vec![
                entry("a", 1, 100, true, Some(AttentionStatus::Answered)),
                entry("b", 2, 300, false, Some(AttentionStatus::Open)),
                entry("b", 1, 200, true, Some(AttentionStatus::Open)),
                RenotifyLogEntry {
                    title: None,
                    ..entry("c", 1, 300, true, None)
                },
            ],
        };
        let rows = renotify_rows(&log);
        let keys: Vec<_> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["b-2", "c-1", "b-1", "a-1"]);
        assert!(rows[0].gave_up);
        assert_eq!(rows[0].outcome, "送れずに諦めた");
        assert_eq!(rows[0].round, "2 回目");
        assert_eq!(rows[0].href.as_deref(), Some("#/attention/b"));
        assert_eq!(rows[0].state, None);
        assert_eq!(rows[1].title, "c");
        assert_eq!(rows[1].href, None);
        assert_eq!(rows[1].state, Some("見つからない"));
        assert!(!rows[3].gave_up);
        assert_eq!(rows[3].href, None);
        assert_eq!(rows[3].state, Some("答え済み"));
    }
}
