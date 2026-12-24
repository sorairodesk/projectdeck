use deck_api::{
    CancelLimitResumeRequest, LIMIT_RESUME_CANCEL_PATH, LIMIT_RESUME_PATH, LIMIT_RESUME_SCREEN,
    LimitResumeList, SessionId, SetLimitResumeRequest,
};

use super::{ClientError, json_call, json_text, screen_call};

/// 利用枠が切れて止まった会話と、枠が戻ったら自動で続けるかの設定（`GET /v2/limit-resume`、#1223）。
pub async fn fetch_limit_resume() -> Result<LimitResumeList, ClientError> {
    json_call("GET", LIMIT_RESUME_PATH, None).await
}

/// 自動で続けるかを、全体で決める。何度送っても同じ状態になるので、鍵は付けない。
/// Deck の画面からだけ変えられる。
pub async fn set_limit_resume(enabled: bool) -> Result<LimitResumeList, ClientError> {
    let body = json_text(&SetLimitResumeRequest { enabled })?;
    screen_call(LIMIT_RESUME_PATH, LIMIT_RESUME_SCREEN, Some(body)).await
}

/// 1つの会話の、自動の続きをやめる。
pub async fn cancel_limit_resume(session: SessionId) -> Result<LimitResumeList, ClientError> {
    let body = json_text(&CancelLimitResumeRequest { session })?;
    json_call("POST", LIMIT_RESUME_CANCEL_PATH, Some(body)).await
}
