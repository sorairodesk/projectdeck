//! 判断待ちの通知の設定（#355）。設定を読み、変え、テストの1通を送る。

use std::sync::Arc;

use deck_api::*;

use super::{Service, api_error, invalid};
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

    /// 今の送り先にテストの1通を送る。送れなくても結果を返す（`ok` が `false`）。
    pub fn test_notification(&self) -> Result<NotificationAttempt, ApiError> {
        self.notifications()?
            .send_test(self.clock.now())
            .map_err(invalid)
    }
}
