//! `BotControl` の区画の HTTP の振り分け（#773）。

use super::*;
use crate::BotActor;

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
    match route {
        BotControlRoute::GetBotControl => json(service.bot_status()?),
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
            // 認証した主体をそのまま渡す。トークンは所有者、Tailscale の見出しだけの要求は運用管理者（所有者が
            // 発行した grant の範囲だけ。回収・取消・発行は所有者だけ、はサービスの認可が決める）。
            let actor = match principal {
                auth::Authenticated::Token => BotActor::Owner("deck".into()),
                auth::Authenticated::Tailscale(login) => BotActor::Operator(login.clone()),
            };
            let command: BotControlCommand = body(headers, payload)?;
            let origin = match headers.get("x-deck-client").and_then(|v| v.to_str().ok()) {
                Some("cli") => "cli",
                _ => "web",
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
