//! 待っている会話を、いまは進められないわけ（#1699）。
//!
//! 今は Web 版だけが使うので、Swift には書き出さない（typeshare なし）。

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::SessionId;

/// ためた発言や続きを、いまは渡さないわけ。[`WaitHold::UsageLimit`] のほかは、待っていても解けず、利用者が解く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitHold {
    /// 失敗が続いて止めている Track の作業（#1052）。
    TrackStopped,
    /// bot を止めている（#773）。
    BotStopped,
    /// 上の2つが重なっている。判断待ちの答えも、bot を再開するまで読まない。
    TrackAndBotStopped,
    /// リポジトリの保護中（#773）。
    RepoProtected,
    /// bot の利用枠が切れている（#1603）。枠が戻れば渡る。bot 宛ての知らせの順番待ちにだけ付く。
    UsageLimit,
    /// 企画を今使っていないか、`projects.json` を読めず使っているか分からない（#2394）。企画が戻れば渡る。bot 宛ての知らせの
    /// 順番待ちにだけ付く。
    ProjectIdle,
}

/// 知らない値は `None` にする。新しい版のサービスが値を足しても、応答の全体を読めなくしない。
pub(crate) fn known_wait_hold<'de, D>(deserializer: D) -> Result<Option<WaitHold>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// 利用枠が切れて止まり、枠が戻ったら同じ会話で続けるのを待っている会話（#1223）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitWaiting {
    pub session: SessionId,
    /// 枠が戻っても、まだ続けられないわけ。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_wait_hold"
    )]
    pub hold: Option<WaitHold>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_hold_is_read_as_none() {
        let read = |hold: &str| -> Option<WaitHold> {
            let text = format!(r#"{{"session":"s","hold":"{hold}"}}"#);
            serde_json::from_str::<LimitWaiting>(&text).unwrap().hold
        };
        assert_eq!(read("bot_stopped"), Some(WaitHold::BotStopped));
        assert_eq!(read("usage_limit"), Some(WaitHold::UsageLimit));
        assert_eq!(read("later_version"), None);
    }
}
