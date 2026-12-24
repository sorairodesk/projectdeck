//! 判断待ちの通知の設定（#355）。設定を読み、変え、テストの1通を送る。

use std::sync::Arc;

use deck_api::*;
use serde_json::json;

use super::{Service, api_error, invalid, lock};
use crate::Notifications;

impl Service {
    /// 通知の設定を使えるようにする。1回だけ呼べる。
    pub fn enable_notifications(&self, notifications: Arc<Notifications>) -> Result<(), String> {
        self.notifications
            .set(notifications)
            .map_err(|_| "通知はもう設定してある".to_string())
    }

    fn notifications(&self) -> Result<&Arc<Notifications>, ApiError> {
        self.notifications
            .get()
            .ok_or_else(|| api_error(ApiErrorKind::NotFetched, "通知の設定をまだ読み込んでいない"))
    }

    /// 通知の今の設定と、最後に送った結果。
    pub fn notification_settings(&self) -> Result<NotificationSettings, ApiError> {
        Ok(self.notifications()?.view())
    }

    /// 通知の設定を変える。利用者の操作だけで、bot の道具には出さない。
    pub fn set_notification_settings(
        &self,
        request: SetNotificationSettingsRequest,
    ) -> Result<NotificationSettings, ApiError> {
        self.notifications()?.update(&request).map_err(invalid)
    }

    /// トークンの要求（エージェント）が端末を開いたことを知らせる（#170）。人が画面で開いたときは呼ばない。
    /// 見ていない間に開かれたことに気付けるように、おやすみモードでも送る（音の鳴らない優先度にする）。
    /// どの PC・どの Track かは、中身も送る設定のときだけ入れる。
    pub(super) fn notify_terminal_opened(&self, terminal: &TerminalSummary) {
        let Some(notifications) = self.notifications.get() else {
            return;
        };
        let Some(ntfy) = notifications.sender() else {
            return;
        };
        let mut message = "身に覚えがなければ、Deck の画面で閉じられます".to_string();
        if notifications.view().detail {
            let title = terminal.track.as_ref().and_then(|id| {
                let state = lock(&self.inner).store.state().ok()?;
                let track = state.tracks.into_iter().find(|track| &track.id == id)?;
                Some(track.title)
            });
            message = format!(
                "PC：{}\n作業：{}\n{message}",
                terminal.host,
                title.unwrap_or_else(|| "Track なし".into())
            );
        }
        let mut body = ntfy.test_message();
        body["title"] = json!("Deck: エージェントが端末を開きました");
        body["message"] = json!(message);
        body["tags"] = json!(["computer"]);
        body["priority"] = json!(if self.is_overnight() { 2 } else { 3 });
        let result = ntfy.send(&body);
        if let Err(error) = &result {
            eprintln!("deck-service: 端末を開いた知らせを ntfy に送れなかった: {error}");
        }
        notifications.record(self.clock.now(), false, result);
    }

    /// 今の送り先にテストの1通を送る。送れなくても結果を返す（`ok` が `false`）。
    pub fn test_notification(&self) -> Result<NotificationAttempt, ApiError> {
        self.notifications()?
            .send_test(self.clock.now())
            .map_err(invalid)
    }
}
