//! 通知の設定の画面（#355）に出す値の計算。欄の値の確かめ、保存する要求（変えた項目だけ）、
//! 送った結果の文。ブラウザなしで試験できる。

use deck_api::{
    MAX_NOTIFICATION_DELAY_SECS, NotificationAttempt, NotificationSettings,
    SetNotificationSettingsRequest,
};

/// 欄に出している値。文字の欄は書きかけのまま持ち、保存するときに確かめる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationForm {
    pub enabled: bool,
    pub server: String,
    pub topic: String,
    pub detail: bool,
    pub click: String,
    pub delay: String,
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
}
