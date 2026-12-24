//! `BotControl` の区画の HTTP の振り分け（#773）。

use deck_api::BOT_CONTROL_SCREEN;

use super::person::{NotPerson, check_person};
use super::*;
use crate::BotActor;
use crate::terminal::access::Ask;

/// Tailscale の利用者が、画面から所有者としてできる操作か。画面の印は偽れるので（docs/security.md）、画面が出す
/// ものだけにする。引き渡しを伴う停止は、画面から解放も再開もできないので入れない。
fn screen_offers(command: &BotControlCommand) -> bool {
    match command.op {
        BotOperation::Pause => command.handoff_mode == Some(BotHandoffMode::Without),
        BotOperation::Resume | BotOperation::CancelPause | BotOperation::ResolveLocalHold => true,
        // 確かめて閉じるだけ。承認を使ってラベルを外すのは、画面にない。
        BotOperation::ResolveHandoff => command.approval_id.is_none(),
        _ => false,
    }
}

fn read_only(why: NotPerson) -> String {
    match why {
        NotPerson::NoToken => {
            "この Deck には API のトークンがないので、画面からは止められない（設定の api_token_file）"
        }
        NotPerson::OtherOrigin => "別のオリジンからは、bot を止められない",
        NotPerson::NotFromScreen => {
            "bot を止められるのは、Deck の画面を開いている人と、トークンを持つ所有者だけ"
        }
    }
    .into()
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: BotControlRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        headers,
        payload,
        authenticated,
        mod_origin_only,
        ..
    } = *req;
    let person = |ask| check_person(service, headers, authenticated, BOT_CONTROL_SCREEN, ask);
    match route {
        BotControlRoute::GetBotControl => {
            let mut status = service.bot_status()?;
            // 画面として読んだときだけ、押せないわけを付ける（CLI とほかの読み手には関係がない）。
            if headers.contains_key(SCREEN_HEADER) {
                status.read_only = person(Ask::Read).err().map(read_only);
            }
            json(status)
        }
        BotControlRoute::PostBotControl => {
            // 変更操作は、認証できた Deck の所有者だけ。mod のオリジンだけで通した要求と、認証のない構成
            // （トークンも Tailscale の利用者もない）は受けない。
            let Some(principal) = authenticated.filter(|_| !mod_origin_only) else {
                return Err(ApiError {
                    hint: None,
                    approval_kind: None,
                    kind: ApiErrorKind::Forbidden,
                    message: "bot の停止・再開は、トークンなどで認証した Deck の所有者だけができる"
                        .into(),
                });
            };
            let command: BotControlCommand = body(headers, payload)?;
            let screen = person(Ask::Write).is_ok();
            // トークンは所有者。Tailscale の利用者は、Deck の画面を開いている人なら、画面が出す操作に限って所有者。
            // 見出しだけの要求（画面の印がない、ほかの操作）は運用管理者（所有者が発行した grant の範囲だけ。
            // 回収・発行は所有者だけ、はサービスの認可が決める）。
            let actor = match principal {
                auth::Authenticated::Token => BotActor::Owner("deck".into()),
                auth::Authenticated::Tailscale(login) if screen && screen_offers(&command) => {
                    BotActor::Owner(login.clone())
                }
                auth::Authenticated::Tailscale(login) => BotActor::Operator(login.clone()),
            };
            let origin = match headers.get("x-deck-client").and_then(|v| v.to_str().ok()) {
                Some("cli") => "cli",
                _ if screen => "web",
                _ => "api",
            };
            let op = command.op;
            let response = service.bot_command(&actor, origin, command)?;
            // 実測（最大30秒）は応答を待たせず、別のスレッドで進める。定期の進行も同じ処理を呼ぶ。
            if matches!(
                op,
                BotOperation::Pause | BotOperation::ForceInterrupt | BotOperation::ForceTerminate
            ) {
                let service = service.clone();
                std::thread::spawn(move || {
                    if let Err(error) = service.bot_drive() {
                        eprintln!("deck-service: bot 停止の進行に失敗した: {}", error.message);
                    }
                });
            }
            json(response)
        }
    }
}
