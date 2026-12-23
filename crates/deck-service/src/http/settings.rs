//! `Settings` の区画の HTTP の振り分け。

use super::*;
use crate::service::Principal;

/// 認証の方法から、設定 API の主体を決める。`check_token` を通った要求だけがここに来る。API トークン・
/// Tailscale の利用者の見出し・トークン未設定のローカルは、いずれも全企画を閲覧・管理できる人。どれにも
/// 当たらない要求は、何も許さない主体にする（ここまで来ない想定だが、通す側には倒さない）。
fn principal_of(service: &Service, headers: &HeaderMap) -> Principal {
    let Some(token) = service.api_token() else {
        return Principal::human("local");
    };
    if token.allows(headers) {
        return Principal::human("token");
    }
    let login = headers
        .get("tailscale-user-login")
        .and_then(|value| value.to_str().ok())
        .filter(|login| !login.is_empty());
    match (service.tailscale_identity(), login) {
        (Some(_), Some(login)) => Principal::human(format!("tailscale:{login}")),
        _ => Principal::scoped("unauthenticated", [], []),
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: SettingsRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        headers, payload, ..
    } = *req;
    let req = *req;
    let principal = principal_of(service, headers);
    match route {
        SettingsRoute::SetAgentSettings => {
            json(service.set_agent_settings(body(headers, payload)?)?)
        }
        SettingsRoute::GetAgentDefaults => with_etag(headers, &service.agent_defaults()),
        SettingsRoute::GetHarnesses => with_etag(headers, &service.harnesses()?),
        SettingsRoute::SetProjectHarness => {
            json(service.set_project_harness(body(headers, payload)?)?)
        }
        SettingsRoute::GetClaudeAccounts => json(service.claude_accounts()?),
        SettingsRoute::SetProjectClaudeAccount => {
            json(service.set_project_claude_account(body(headers, payload)?)?)
        }
        SettingsRoute::GetNotificationSettings => json(service.notification_settings()?),
        SettingsRoute::SetNotificationSettings => {
            json(service.set_notification_settings(body(headers, payload)?)?)
        }
        SettingsRoute::TestNotification => json(service.test_notification()?),
        SettingsRoute::GetOvernight => json(service.overnight()),
        SettingsRoute::SetOvernight => json(service.set_overnight(body(headers, payload)?)?),
        SettingsRoute::GetOvernightSummary => json(service.overnight_summary()?),
        SettingsRoute::GetAttentionLimits => json(service.attention_limits()?),
        SettingsRoute::SetAttentionLimit => {
            // 旧 POST も設定専用の冪等口（主体・応答範囲つき）を通る。失敗は状態と識別子（`code`）で返す。
            let request = body(headers, payload)?;
            Ok(match service.set_attention_limit(&principal, request) {
                Ok(limits) => json(limits)?,
                Err(failure) => pressure_error_response(failure),
            })
        }
        SettingsRoute::GetAttentionPressure => Ok(match query::<AttentionPressureQuery>(req.uri) {
            Err(error) => pressure_error_response(PressureFailure::new(
                PressureErrorCode::InvalidRequest,
                error.message,
            )),
            Ok(query) => match service.attention_pressure(&principal, &query.project) {
                Ok(response) => json(response)?,
                Err(failure) => pressure_error_response(failure),
            },
        }),
        SettingsRoute::GetAttentionPressurePolicy => {
            let project = ProjectId(req.params[0].clone());
            Ok(
                match service.attention_pressure_policy(&principal, &project) {
                    Ok((snapshot, etag)) => {
                        let mut response = json(snapshot)?;
                        if let Ok(value) = HeaderValue::from_str(&etag) {
                            response.headers_mut().insert(header::ETAG, value);
                        }
                        response
                    }
                    Err(failure) => pressure_error_response(failure),
                },
            )
        }
        SettingsRoute::SetAttentionPressurePolicy => {
            let project = ProjectId(req.params[0].clone());
            // 最小限の復号（Content-Type・JSON の構文・必須キー・型）。失敗は 400 `invalid_request`。
            let decoded: Result<SetPressurePolicyRequest, String> = if is_json(headers) {
                serde_json::from_slice(payload).map_err(|error| error.to_string())
            } else {
                Err("Content-Type は application/json にする".into())
            };
            let request = match decoded {
                Ok(request) => request,
                Err(message) => {
                    return Ok(pressure_error_response(PressureFailure::new(
                        PressureErrorCode::InvalidRequest,
                        message,
                    )));
                }
            };
            // 複数行の `If-Match` は、1つのリスト（`, ` 区切り）にして全部を照合する。1行のときの値は変えない。
            // 文字列として読めない行があれば、読めない1行のときと同じく、ヘッダーなしとして扱う。
            let if_match = headers
                .get_all(header::IF_MATCH)
                .iter()
                .map(|value| value.to_str().ok())
                .collect::<Option<Vec<_>>>()
                .filter(|lines| !lines.is_empty())
                .map(|lines| lines.join(", "));
            Ok(
                match service.set_pressure_policy(
                    &principal,
                    &project,
                    if_match.as_deref(),
                    request,
                ) {
                    Ok(reply) => {
                        let status = StatusCode::from_u16(reply.status)
                            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                        let mut response = (
                            status,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            )],
                            reply.body,
                        )
                            .into_response();
                        for (name, value) in reply.headers {
                            if let (Ok(name), Ok(value)) = (
                                axum::http::HeaderName::from_bytes(name.as_bytes()),
                                HeaderValue::from_str(&value),
                            ) {
                                response.headers_mut().insert(name, value);
                            }
                        }
                        response
                    }
                    Err(failure) => pressure_error_response(failure),
                },
            )
        }
        SettingsRoute::ListMcpServers => json(service.mcp_servers()),
        SettingsRoute::SetMcpServer => json(service.set_mcp_server(body(headers, payload)?)?),
        SettingsRoute::DeleteMcpServer => json(service.delete_mcp_server(body(headers, payload)?)?),
        SettingsRoute::TestMcpServer => json(service.test_mcp_server(body(headers, payload)?)?),
        SettingsRoute::PreviewMcpImport => {
            json(service.preview_mcp_import(body(headers, payload)?)?)
        }
        SettingsRoute::ImportMcpServers => {
            json(service.import_mcp_servers(body(headers, payload)?)?)
        }
    }
}
