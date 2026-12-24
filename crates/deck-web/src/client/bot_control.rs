use deck_api::{BOT_CONTROL_SCREEN, BotControlCommand, BotControlRoute, BotControlStatus};

use super::{ClientError, json_text, screen_call};

/// bot の停止の今の状態（`GET /v2/bot-control`、#773）。画面の印を付けて読むので、この画面から操作できない
/// ときは、わけ（`read_only`）が付く。
pub async fn fetch_bot_control() -> Result<BotControlStatus, ClientError> {
    let path = BotControlRoute::GetBotControl.path();
    screen_call(path, BOT_CONTROL_SCREEN, None).await
}

/// 止める・再開する・停止を取り消す（`POST /v2/bot-control`）。応答の状態は使わないので読まない（読み直して決める）。
pub async fn send_bot_control(command: &BotControlCommand) -> Result<(), ClientError> {
    let path = BotControlRoute::PostBotControl.path();
    let body = Some(json_text(command)?);
    let _: serde::de::IgnoredAny = screen_call(path, BOT_CONTROL_SCREEN, body).await?;
    Ok(())
}
