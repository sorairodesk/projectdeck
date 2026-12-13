//! `Reports` の区画の HTTP の振り分け。

use super::*;

/// 本文が大きいので、まとめて読まずにファイルへ流す handler を持つルート。
pub(super) fn special(route: ReportRoute) -> Option<axum::routing::MethodRouter<Arc<Service>>> {
    match route {
        ReportRoute::PostReport => Some(post(post_report)),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: ReportRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        uri,
        headers,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        ReportRoute::ListProgress => with_etag(headers, &service.progress(&ProjectId(param(0)))?),
        ReportRoute::GetProjectActivity => {
            json(service.project_activity(&ProjectId(param(0)), query(uri)?)?)
        }
        ReportRoute::GetProjectHistory => {
            json(service.project_history(&ProjectId(param(0)), query(uri)?)?)
        }
        ReportRoute::ListMcpCalls => json(service.mcp_calls(&query(uri)?)),
        ReportRoute::PostReport => unreachable!("post_report は router で分ける"),
        ReportRoute::GetReportMedia => {
            let (path, content_type) = service.report_media(&ReportId(param(0)))?;
            file_response(&path, content_type, headers)
        }
        ReportRoute::GetReportThumbnail => {
            let (path, content_type) = service.report_thumbnail(&ReportId(param(0)))?;
            file_response(&path, content_type, headers)
        }
    }
}

/// 旧・節目の報告の投稿ルート。V9 以降はスレッド作成として扱う。
/// `ReportUploadQuery` の `title`・`summary`・`author`・`idempotency_key` を
/// `CreateThreadQuery` に変換して `receive_thread_media` へ転送する。
/// `issues`・`pulls` はスレッドに対応するフィールドがないため捨てる。
async fn post_report(
    State(service): State<Arc<Service>>,
    params: RawPathParams,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let project = params.iter().map(|(_, v)| ProjectId(v.to_string())).next();
    let Some(project) = project else {
        return error_response(internal("企画の指定がない".into()));
    };
    let report_query: ReportUploadQuery = match query(&uri) {
        Ok(q) => q,
        Err(e) => return error_response(e),
    };
    let thread_uri = match report_query_to_thread_uri(&report_query) {
        Ok(u) => u,
        Err(e) => return error_response(e),
    };
    receive_thread_media(service, project, thread_uri, headers, body, None)
        .await
        .unwrap_or_else(|e| e)
}

/// `ReportUploadQuery` の値を `CreateThreadQuery` として URI に変換する。
/// `issues`・`pulls` はスレッドに対応するフィールドがないため捨てる。
fn report_query_to_thread_uri(q: &ReportUploadQuery) -> Result<Uri, ApiError> {
    let title = q.title.trim();
    if title.is_empty() {
        return Err(invalid("title が空".into()));
    }
    let mut s = format!(
        "/?idempotency_key={}&title={}",
        percent_encode(&q.idempotency_key.0),
        percent_encode(title)
    );
    if let Some(body) = q
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        s.push_str(&format!("&body={}", percent_encode(body)));
    }
    if let Some(author) = q.author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        s.push_str(&format!("&author={}", percent_encode(author)));
    }
    s.parse::<Uri>().map_err(|e| internal(e.to_string()))
}
