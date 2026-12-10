//! `Threads` の区画の HTTP の振り分け。

use super::*;

/// 本文が大きいので、まとめて読まずにファイルへ流す handler を持つルート。
pub(super) fn special(route: ThreadRoute) -> Option<axum::routing::MethodRouter<Arc<Service>>> {
    match route {
        ThreadRoute::CreateThread => Some(post(create_thread_handler)),
        ThreadRoute::AddThreadPost => Some(post(add_thread_post_handler)),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: ThreadRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        headers,
        payload,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        ThreadRoute::ListThreads => json(service.list_threads(&ProjectId(param(0)))?),
        ThreadRoute::CreateThread => {
            unreachable!("create_thread_handler は router で分ける")
        }
        ThreadRoute::GetThread => json(service.get_thread(&ThreadId(param(0)))?),
        ThreadRoute::AddThreadPost => {
            unreachable!("add_thread_post_handler は router で分ける")
        }
        ThreadRoute::SendThreadMessage => {
            let thread = ThreadId(param(0));
            json(service.send_thread_message(&thread, body(headers, payload)?)?)
        }
        ThreadRoute::GetThreadPostMedia => {
            let (path, content_type) = service.thread_post_media(&ThreadPostId(param(0)))?;
            file_response(&path, content_type, headers)
        }
        ThreadRoute::GetThreadPostThumbnail => {
            let (path, content_type) = service.thread_post_thumbnail(&ThreadPostId(param(0)))?;
            file_response(&path, content_type, headers)
        }
        ThreadRoute::UpdateThreadPostDraft => {
            let request: UpdateDraftRequest = body(headers, payload)?;
            json(service.update_draft(&ThreadPostId(param(0)), &request)?)
        }
        ThreadRoute::ConfirmThreadPostDraft => {
            let request: ConfirmDraftRequest = body(headers, payload)?;
            json(service.confirm_draft(&ThreadPostId(param(0)), &request)?)
        }
    }
}

/// スレッドの作成。`Content-Type` が JSON なら文字のみ、動画か画像ならメディア付き。
async fn create_thread_handler(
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
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if content_type == "application/json" {
        let result: Result<_, ApiError> = async {
            let mut stream = body.into_data_stream();
            let mut data = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| invalid(format!("本文を読めない: {e}")))?;
                data.extend_from_slice(&chunk);
                if data.len() > 64 * 1024 {
                    return Err(invalid("本文が大きすぎる".to_string()));
                }
            }
            let req: CreateTextThreadRequest =
                serde_json::from_slice(&data).map_err(|e| invalid(e.to_string()))?;
            let thread = spawn_blocking(move || service.create_text_thread(&project, &req))
                .await
                .map_err(|e| internal(e.to_string()))??;
            json(thread)
        }
        .await;
        result.unwrap_or_else(error_response)
    } else {
        receive_thread_media(service, project, uri, headers, body, None)
            .await
            .unwrap_or_else(|e| e)
    }
}

/// 投稿の追加。`Content-Type` が JSON なら文字のみ、動画か画像ならメディア付き。
async fn add_thread_post_handler(
    State(service): State<Arc<Service>>,
    params: RawPathParams,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let thread = params.iter().map(|(_, v)| ThreadId(v.to_string())).next();
    let Some(thread) = thread else {
        return error_response(internal("スレッドの指定がない".into()));
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if content_type == "application/json" {
        let result: Result<_, ApiError> = async {
            let mut stream = body.into_data_stream();
            let mut data = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| invalid(format!("本文を読めない: {e}")))?;
                data.extend_from_slice(&chunk);
                if data.len() > 64 * 1024 {
                    return Err(invalid("本文が大きすぎる".to_string()));
                }
            }
            let req: AddTextPostRequest =
                serde_json::from_slice(&data).map_err(|e| invalid(e.to_string()))?;
            let post = spawn_blocking(move || service.add_text_post(&thread, &req))
                .await
                .map_err(|e| internal(e.to_string()))??;
            json(post)
        }
        .await;
        result.unwrap_or_else(error_response)
    } else {
        // For media posts, we need a fake ProjectId — it's not in the URL path.
        // We get the project from the thread itself.
        let project_result: Result<ProjectId, ApiError> = {
            let svc = service.clone();
            let t = thread.clone();
            spawn_blocking(move || svc.get_thread(&t).map(|p| p.project))
                .await
                .map_err(|e| internal(e.to_string()))
                .and_then(|r| r)
        };
        let project = match project_result {
            Ok(p) => p,
            Err(e) => return error_response(e),
        };
        receive_thread_media(service, project, uri, headers, body, Some(thread))
            .await
            .unwrap_or_else(|e| e)
    }
}
