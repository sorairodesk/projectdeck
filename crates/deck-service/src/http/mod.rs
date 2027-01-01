//! HTTP の層。`deck_api` の冒頭の「HTTP の取り決め」に従う。

use std::convert::Infallible;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{
    DefaultBodyLimit, Extension, FromRequestParts, MatchedPath, Query, RawPathParams, Request,
    State,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method as HttpMethod, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, on, post};
use deck_api::*;
use deck_store::{AttachmentError, IconError, PickImageError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};

use crate::limits::{BodyError, JSON_BODY_MAX, announced_length, read_limited, shown_limit};
use crate::media::{Format, too_large};
use crate::service::{
    HeldWorkColumns, NOTE_ISSUE_NO_TARGET, hide_delivery_error, media_error, url_origin,
};
use crate::{Intervals, Service, Subscription, view, web};

mod attention;
mod attention_feedback;
mod attention_groups;
mod auth;
mod bot_control;
mod calibration_stats;
mod decision_explanation;
mod delegation;
mod devices;
mod dot;
mod export;
mod external_prs;
mod icon_suggest;
mod idea_judgments;
mod ideas;
mod limit_resume;
mod mcp_scopes;
mod measurement;
mod merge_queue;
mod person;
mod preview;
mod project_registry;
mod projects;
mod release_candidates;
mod reports;
mod role_models;
mod run_tally;
mod schedules;
mod screen_photos;
mod search_log;
mod sessions;
mod settings;
mod start_stats;
mod state;
mod terminals;
mod threads;
mod time_use;
mod track_places;
mod track_provenance;
mod tracks;
mod ui_pick;
mod vault;

/// 投稿の本文がこの時間届かなければ打ち切る。
const UPLOAD_IDLE: Duration = Duration::from_secs(60);
/// 本文の受け取り全体にかけてよい時間。少しずつ送り続けて、枠を持ち続けないようにする。
const UPLOAD_TOTAL: Duration = Duration::from_secs(30 * 60);
/// 動画と画像を送るときに、1度に読む大きさ。
const CHUNK_BYTES: usize = 64 * 1024;

/// `Route::all()` のすべてを持つ router。
pub fn router(service: Arc<Service>) -> Router {
    router_with_web(service, None)
}

/// [`router`] に、`web_dir` の中のファイル（deck-ui の Web）を同じオリジンで配る分を足す。
/// `/v2` から始まるパスは API だけが答える。
pub fn router_with_web(service: Arc<Service>, web_dir: Option<PathBuf>) -> Router {
    let web_dir = web_dir.map(|dir| Arc::new(web::WebFiles::new(dir)));
    let mut router = Router::new();
    for route in Route::all() {
        // 本文が大きいので、まとめて読まずにファイルへ流す。
        let special = match route {
            Route::Reports(route) => reports::special(route),
            Route::Threads(route) => threads::special(route),
            _ => None,
        };
        if let Some(method_router) = special {
            router = router.route(route.path(), method_router);
            continue;
        }
        let filter = match route.method() {
            Method::Get => MethodFilter::GET,
            Method::Post => MethodFilter::POST,
            Method::Put => MethodFilter::PUT,
        };
        let handler = move |State(service): State<Arc<Service>>,
                            mod_origin_only: Option<Extension<auth::ModOriginOnly>>,
                            authenticated: Option<Extension<auth::Authenticated>>,
                            params: RawPathParams,
                            uri: Uri,
                            headers: HeaderMap,
                            body: Body| async move {
            let mod_origin_only = mod_origin_only.is_some();
            let authenticated = authenticated.map(|Extension(principal)| principal);
            let params: Vec<String> = params.iter().map(|(_, v)| v.to_string()).collect();
            if route == Route::State(StateRoute::StreamEvents) {
                return state::stream_events(service, &uri, &headers)
                    .unwrap_or_else(error_response);
            }
            // 受けない種類の画像は、本文を読む前に断る。
            if let Some(refused) = refused_before_body(route, &headers) {
                return refused;
            }
            // 上限を超える本文は、読み切る前に断る。
            let limit = body_limit(route);
            let body = match read_limited(body, &headers, limit).await {
                Ok(body) => body,
                Err(error) => {
                    return body_error_response(error, || too_large_message(route, limit));
                }
            };
            // 会話の記録から添付を読む要求は、同時に読む数を抑える（空くまで待つ）。
            let slot = match route {
                Route::Sessions(SessionRoute::GetBlock) => {
                    match service.block_read_slots().acquire_owned().await {
                        Ok(slot) => Some(slot),
                        Err(error) => return error_response(internal(error.to_string())),
                    }
                }
                // worktree の変更を読む要求、チェックポイントの一覧と差分も、同時に動かす git の数を抑える。
                // チェックポイントを残す・戻す要求は、ここでは枠を取らない（worktree ごとの鍵で1つずつ
                // 動くので、待っている間に枠を持ったままにして変更を読む要求を止めないように）。
                Route::Sessions(
                    SessionRoute::GetSessionDiff
                    | SessionRoute::ListCheckpoints
                    | SessionRoute::GetCheckpointDiff,
                ) => match service.diff_read_slots().acquire_owned().await {
                    Ok(slot) => Some(slot),
                    Err(error) => return error_response(internal(error.to_string())),
                },
                _ => None,
            };
            // 保存と子プロセスの操作は同期の処理なので、実行環境のスレッドを塞がないようにする。
            spawn_blocking(move || {
                let _slot = slot;
                let req = Req {
                    params: &params,
                    uri: &uri,
                    headers: &headers,
                    payload: &body,
                    mod_origin_only,
                    authenticated: authenticated.as_ref(),
                };
                dispatch(&service, route, &req)
            })
            .await
            .unwrap_or_else(|error| {
                Err(ApiError {
                    hint: None,
                    kind: ApiErrorKind::Internal,
                    message: error.to_string(),
                    approval_kind: None,
                })
            })
            .unwrap_or_else(|error| error_response(shown_error(error, mod_origin_only)))
        };
        router = router.route(route.path(), on(filter, handler));
    }
    router
        .merge(crate::cloud::admin_routes())
        .merge(send_queue_routes())
        .merge(trace_routes())
        .merge(weekly_review_routes())
        .merge(time_use::routes())
        .merge(merge_queue::review_score_routes())
        .merge(search_log::routes())
        .merge(measurement::routes())
        .merge(idea_judgments::routes())
        .merge(release_candidates::routes())
        .merge(schedules::routes())
        .merge(export::routes())
        .merge(external_prs::routes())
        .merge(icon_suggest::routes())
        .merge(project_registry::routes())
        .merge(decision_explanation::routes())
        .merge(mcp_usage_routes())
        .merge(mcp_scopes::routes())
        .merge(attention_stats_routes())
        .merge(attention_feedback::routes())
        .merge(renotify_log_routes())
        .merge(run_tally::routes())
        .merge(calibration_stats::routes())
        .merge(track_provenance::routes())
        .merge(preview::routes())
        .merge(screen_photos::routes())
        .merge(terminals::routes())
        .merge(track_places::routes())
        .merge(limit_resume::routes())
        .merge(role_models::routes())
        .merge(start_stats::routes())
        .merge(delegation::routes())
        .merge(perf_routes())
        .merge(drain_routes())
        .merge(auth::routes())
        .fallback(move |method: HttpMethod, uri: Uri, headers: HeaderMap| {
            let web_dir = web_dir.clone();
            async move {
                let path = uri.path().to_string();
                let api = path == API_PREFIX || path.starts_with(&format!("{API_PREFIX}/"));
                let readable = method == HttpMethod::GET || method == HttpMethod::HEAD;
                let versioned = web::is_versioned(uri.query());
                let file = match web_dir {
                    Some(files) if readable && !api => {
                        spawn_blocking(move || files.response(&path, versioned, &headers))
                            .await
                            .ok()
                            .flatten()
                    }
                    _ => None,
                };
                file.unwrap_or_else(|| {
                    error_response(ApiError {
                        hint: None,
                        kind: ApiErrorKind::NotFound,
                        message: "そのパスはない".into(),
                        approval_kind: None,
                    })
                })
            }
        })
        .method_not_allowed_fallback(|| async {
            error_response(invalid("そのメソッドは使えない".into()))
        })
        // 本文は各ルートが `read_limited` で上限を決めて読む。axum の extractor（`Bytes` など）で読む
        // ルートを足したときにも、既定の上限が効くようにしておく。
        .layer(DefaultBodyLimit::max(JSON_BODY_MAX))
        // 書き込みの本文の種類。`check_origin` で通した書き込みにも効かせるため、その内側に置く。
        .layer(middleware::from_fn(check_write_content_type))
        // `check_host` より内側に置く（`layer` は後に足したものが先に動く）。
        .layer(middleware::from_fn_with_state(
            service.clone(),
            check_origin,
        ))
        // `check_origin` で断った応答にも CORS の許しを付けるため、その外側に置く。
        .layer(middleware::from_fn_with_state(
            service.clone(),
            ui_pick::pick_cors,
        ))
        // トークンの検査。`check_host` の内側、CORS と `check_origin` の外側に置く。
        .layer(middleware::from_fn_with_state(
            service.clone(),
            auth::check_token,
        ))
        .layer(middleware::from_fn_with_state(service.clone(), check_host))
        .layer(middleware::from_fn_with_state(service.clone(), add_rev))
        .layer(middleware::from_fn(isolate))
        // SSE と画像は既定の条件で圧縮の対象から外れる。動画も外す（範囲の指定が使えなくなる）。
        .layer(
            CompressionLayer::new()
                .compress_when(DefaultPredicate::new().and(NotForContentType::const_new("video/"))),
        )
        .with_state(service)
}

/// 待ち受ける。`listener` の場所は [`crate::check_bind`] で確かめてから渡す。
pub async fn serve(service: Arc<Service>, listener: TcpListener) -> std::io::Result<()> {
    axum::serve(listener, router(service)).await
}

/// ホストごとの空きを測り直す間隔。
const HOST_CAPACITY_EVERY: Duration = Duration::from_secs(60);

/// 保存先を古い版で開けない理由と、過去の起動を見直す間隔。
const BOT_REVIEW_EVERY: Duration = Duration::from_secs(60 * 60);

/// 前の起動の Codex が残っているかを確かめ直す間隔（#90）。
const EXECUTOR_REVIEW_EVERY: Duration = Duration::from_secs(60);
/// Codex のディスクの空きを見る間隔と、終わった会話の無視されるものを消す間隔（#90）。
const CODEX_DISK_EVERY: Duration = Duration::from_secs(5);
/// 使い終わった Codex の写しを消す間隔（#90）。
const CODEX_TIDY_EVERY: Duration = Duration::from_secs(60);

/// 出来事の取り出し、`freshness` の判定、取得元の定期取得を始める。
/// 取得が遅くてもほかが止まらないように、別々の task にする。
pub fn spawn_background(service: Arc<Service>, every: Intervals) -> Vec<JoinHandle<()>> {
    fn repeat(
        service: Arc<Service>,
        period: Duration,
        run: fn(&Service) -> Result<(), deck_store::StoreError>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticks = interval(period);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let service = service.clone();
                match spawn_blocking(move || run(&service)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("deck-service: 定期の処理に失敗した: {error}"),
                    Err(error) => eprintln!("deck-service: 定期の処理が異常終了した: {error}"),
                }
            }
        })
    }
    let mut tasks = vec![
        repeat(service.clone(), every.runtime, |s| {
            s.pump_runtime();
            Ok(())
        }),
        // 停止の進行（#773）：Pausing の確認対象を実測し、そろえば Paused に確定する。Running では何もしない。
        repeat(service.clone(), every.runtime, |s| {
            if let Err(error) = s.bot_drive() {
                eprintln!("deck-service: bot 停止の進行に失敗した: {}", error.message);
            }
            Ok(())
        }),
        // 過去の起動の観測と、時間がたつとなくなる理由での `min_reader` の計算し直し（#773）。
        repeat(service.clone(), BOT_REVIEW_EVERY, Service::bot_hourly),
        // 前の起動の Codex が残っているかの確かめ直し（#90）。守りがなければ何もしない。
        repeat(service.clone(), EXECUTOR_REVIEW_EVERY, |s| {
            s.review_executor_guards();
            Ok(())
        }),
        // Codex のディスクの見張りと、写しの片付け（#90）。写しがなければ何もしない。
        repeat(service.clone(), CODEX_DISK_EVERY, |s| {
            s.watch_codex_disk();
            Ok(())
        }),
        repeat(service.clone(), CODEX_DISK_EVERY, |s| {
            s.prune_codex_copies();
            Ok(())
        }),
        repeat(service.clone(), CODEX_TIDY_EVERY, |s| {
            s.tidy_codex_copies();
            Ok(())
        }),
        repeat(service.clone(), every.freshness, Service::refresh_freshness),
        repeat(service.clone(), every.agents, Service::poll_agents),
        repeat(service.clone(), every.owned, Service::observe_owned),
        repeat(service.clone(), every.coordinators, |s| {
            s.tick_coordinators();
            Ok(())
        }),
        repeat(
            service.clone(),
            every.coordinators,
            Service::show_waits_again,
        ),
        repeat(service.clone(), every.outbox, Service::send_board_moves),
        // 前の Track が終わった Track の自動の開始。merge は取得で知るので、取得より短い間隔で見る。
        repeat(service.clone(), every.coordinators, |s| {
            s.measure_before_first_start();
            s.start_ready_tracks()
        }),
        repeat(
            service.clone(),
            every.coordinators,
            Service::advance_track_progress,
        ),
        // 作業の始まっていない Todo の Track を dot に知らせる（止まっていれば起こす）。
        repeat(
            service.clone(),
            every.coordinators,
            Service::notify_todo_tracks,
        ),
        // PR が merge されたまま Done に入らない Track を dot に知らせる（#808）。
        repeat(
            service.clone(),
            every.coordinators,
            Service::watch_leftover_tracks,
        ),
        // 開発の止まりを見張る（5分おき。中で間隔を数える）。
        repeat(service.clone(), every.coordinators, Service::watch_stalls),
        // 並列の作業が merge でぶつかりそうかを見張る（15分おき。中で間隔を数える）。
        repeat(service.clone(), every.coordinators, Service::watch_overlaps),
        // 区画の外を触り始めた Track を dot に知らせる（#248）。15分より詰めない。
        repeat(
            service.clone(),
            every.coordinators,
            Service::watch_lane_drift,
        ),
        // Issue の本文から区画の見込みを出す（#309）。15分より詰めない。
        repeat(
            service.clone(),
            every.coordinators,
            Service::watch_lane_plan,
        ),
        // 判断の答え合わせを週に1回開く（#216。中で間隔を数える）。
        repeat(
            service.clone(),
            every.coordinators,
            Service::ask_calibration,
        ),
        // 保存先の整合性を週に1回調べる（#242 の③。読むだけ。中で間隔を数える）。
        repeat(
            service.clone(),
            every.coordinators,
            Service::watch_integrity,
        ),
        repeat(service.clone(), every.boards, Service::fetch_boards),
        // 看板の振り分け（看板にない Issue を足す。列は上げない）。取得のあとの値で決める。
        repeat(service.clone(), every.boards, Service::triage_board),
        repeat(service.clone(), every.boards, Service::poll_github_changes),
        repeat(
            service.clone(),
            every.merge_queue,
            Service::advance_merge_queue,
        ),
        repeat(service.clone(), every.works, Service::poll_works),
        // ホストごとの空き。端末は SSH で読むので、1分ごとにとどめる。
        repeat(service.clone(), HOST_CAPACITY_EVERY, |s| {
            s.refresh_host_capacity();
            Ok(())
        }),
    ];
    // 決めた時刻に Track を作る（#843）。確かめのコマンドを待つスレッドが `Arc` を持つので、`repeat` は使えない。
    tasks.push(tokio::spawn({
        let service = service.clone();
        async move {
            let mut ticks = interval(every.coordinators);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let service = service.clone();
                match spawn_blocking(move || service.tick_schedules()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("deck-service: 予定の処理に失敗した: {error}"),
                    Err(error) => eprintln!("deck-service: 予定の処理が異常終了した: {error}"),
                }
            }
        }
    }));
    // 予定のために読むブランチの CI。`gh` を待つので、上の予定の処理とは分ける。中で間隔をあける。
    tasks.push(repeat(
        service.clone(),
        every.coordinators,
        Service::read_branch_ci,
    ));
    // 作業セッションが書いている PR の CI。全件の取得より短い間隔で、その PR だけを読む。
    if let Some(period) = every.work_prs {
        tasks.push(repeat(service, period, Service::poll_work_prs));
    }
    tasks
}

/// `Host` が IP アドレス、`localhost`、設定した名前のどれかであることを確かめる。
/// 認証がないので、別のサイトの名前をこのPCのアドレスに向け直す攻撃（DNS rebinding）を断る。
async fn check_host(State(service): State<Arc<Service>>, request: Request, next: Next) -> Response {
    // `Host` のない要求はブラウザからは来ない。
    match request.headers().get(header::HOST) {
        Some(host) if !host_allowed(host, service.host_names()) => error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message: "この Host では受けない".into(),
            approval_kind: None,
        }),
        _ => next.run(request).await,
    }
}

pub(crate) fn host_allowed(host: &HeaderValue, names: &[String]) -> bool {
    let Ok(host) = host.to_str() else {
        return false;
    };
    if host.parse::<SocketAddr>().is_ok() {
        return true;
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        _ => host,
    };
    let bare = name.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<IpAddr>().is_ok()
        || name.eq_ignore_ascii_case("localhost")
        || names
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed))
}

/// ブラウザが別のサイトのページから送った書き込みを断る（認証がないため）。書き込みのルートの
/// 検査はここだけで行うので、ハンドラでは呼ばない。例外は UI pick の4つの POST で、企画の mod に
/// あるオリジンも通す。
async fn check_origin(
    State(service): State<Arc<Service>>,
    request: Request,
    next: Next,
) -> Response {
    if request.method().is_safe() || origin_allowed(request.headers()) {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    match pick_write_allowed(service, &mut parts).await {
        Ok(true) => next.run(Request::from_parts(parts, body)).await,
        Ok(false) => error_response(other_site()),
        // トークンのない要求（`check_token` が mod のオリジンだからと通したもの）も来るので、
        // 内部の文は見せずに決まった文で断る。元の文はログに残す。
        Err(error) => {
            eprintln!("deck-service: 別のオリジンからの書き込みを確かめられない: {error:?}");
            error_response(internal(ORIGIN_CHECK_FAILED.into()))
        }
    }
}

/// [`check_origin`] と [`ui_pick::pick_cors`] が、オリジンを確かめられなかったときに返す文。
const ORIGIN_CHECK_FAILED: &str = "書き込みを受けてよいオリジンかを確かめられなかった";

/// トークンなしで通した要求（[`auth::ModOriginOnly`]）に返す、取得元の失敗の文。
const UPSTREAM_HIDDEN: &str = "取得元の処理に失敗した（詳しくは Deck のログを見る）";
/// トークンなしで通した要求に返す、内部の失敗の文。
const INTERNAL_HIDDEN: &str = "Deck の中で失敗した（詳しくは Deck のログを見る）";

/// 応答に載せる誤り。トークンなしで通した要求（`mod_origin_only`）には、取得元と内部の失敗の文を
/// 決まった文にする。元の文はパス、リポジトリの設定、`gh` の標準エラーを含みうる（#108）。
/// 元の文はログに残し、トークンのある要求にはそのまま返す。
fn shown_error(error: ApiError, mod_origin_only: bool) -> ApiError {
    if !mod_origin_only {
        return error;
    }
    let message = match error.kind {
        ApiErrorKind::Upstream => UPSTREAM_HIDDEN,
        ApiErrorKind::Internal => INTERNAL_HIDDEN,
        _ => return error,
    };
    eprintln!(
        "deck-service: トークンのない UI pick の要求に失敗した（応答では伏せた）: {:?}: {}",
        error.kind, error.message
    );
    ApiError {
        hint: None,
        kind: error.kind,
        message: message.into(),
        approval_kind: None,
    }
}

/// 別のオリジンからの UI pick の書き込みを通すか。ルートの企画（送り直しと Issue では指示メモの
/// 企画）の mod にあるオリジンだけを、完全に一致するときだけ通す。本文は読まない。
///
/// [`auth::check_token`] も、トークンのない要求をこれで通すかを決める（#108）。
async fn pick_write_allowed(service: Arc<Service>, parts: &mut Parts) -> Result<bool, ApiError> {
    if parts.method != HttpMethod::POST {
        return Ok(false);
    }
    let Some(route) = parts.extensions.get::<MatchedPath>().and_then(|path| {
        [
            Route::UiPick(UiPickRoute::CreateUiNote),
            Route::UiPick(UiPickRoute::ResendUiNote),
            Route::UiPick(UiPickRoute::CreateUiNoteIssue),
            Route::UiPick(UiPickRoute::UploadPickImage),
        ]
        .into_iter()
        .find(|route| route.path() == path.as_str())
    }) else {
        return Ok(false);
    };
    let origin = parts.headers.get(header::ORIGIN);
    let Some(origin) = origin.and_then(|v| v.to_str().ok()).map(str::to_owned) else {
        return Ok(false);
    };
    // `null`（ファイルや sandbox のページ）は、どの企画のオリジンとも見なさない。
    if origin == "null" {
        return Ok(false);
    }
    let Ok(params) = RawPathParams::from_request_parts(parts, &()).await else {
        return Ok(false);
    };
    let Some(id) = params.iter().next().map(|(_, v)| v.to_owned()) else {
        return Ok(false);
    };
    spawn_blocking(move || match route {
        Route::UiPick(UiPickRoute::ResendUiNote | UiPickRoute::CreateUiNoteIssue) => {
            service.pick_resend_origin_allowed(&UiNoteId(id), &origin)
        }
        _ => service.pick_origin_allowed(&ProjectId(id), &origin),
    })
    .await
    .map_err(|error| internal(error.to_string()))?
}

/// トークンなしで `GET /v2/ui-pick/context` を通すか（#108）。mod の画面が自分のページの持ち主と
/// 送り先を読むためのもの。`Origin` がどれかの企画の有効な mod の画面の指定にあるオリジンと完全に
/// 一致し、問い合わせの `url` のオリジン（保存した mod のオリジンと同じ形にそろえたもの）が、その
/// `Origin` と同じときだけ通す。`url` がない、読めない、`http`・`https` でないときは通さない。
/// HEAD は通さない。
async fn pick_context_allowed(service: Arc<Service>, parts: &Parts) -> Result<bool, ApiError> {
    if parts.method != HttpMethod::GET {
        return Ok(false);
    }
    let context = Route::UiPick(UiPickRoute::GetPickContext);
    if parts
        .extensions
        .get::<MatchedPath>()
        .is_none_or(|path| path.as_str() != context.path())
    {
        return Ok(false);
    }
    let origin = parts.headers.get(header::ORIGIN);
    let Some(origin) = origin.and_then(|v| v.to_str().ok()).map(str::to_owned) else {
        return Ok(false);
    };
    // `null`（ファイルや sandbox のページ）は、どの企画のオリジンとも見なさない。
    if origin == "null" {
        return Ok(false);
    }
    // ハンドラと同じ読み方で読む。ほかのオリジンのページの持ち主は聞かせない。
    let Ok(PickContextQuery { url }) = query::<PickContextQuery>(&parts.uri) else {
        return Ok(false);
    };
    if url_origin(&url).as_deref() != Some(origin.as_str()) {
        return Ok(false);
    }
    spawn_blocking(move || service.pick_cors_origin(&origin))
        .await
        .map_err(|error| internal(error.to_string()))?
}

fn other_site() -> ApiError {
    ApiError {
        hint: None,
        kind: ApiErrorKind::Forbidden,
        message: "別のサイトからの書き込みは受けない".into(),
        approval_kind: None,
    }
}

/// ブラウザが事前の確認（CORS preflight）なしに別のサイトへ送れる `Content-Type`。
const SIMPLE_CONTENT_TYPES: [&str; 3] = [
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "text/plain",
];

/// 書き込み（GET・HEAD・OPTIONS 以外）の本文の種類を確かめる。本文があるのに `Content-Type` が
/// ないもの（`fetch` の `no-cors` で送れる）と、フォームと `text/plain` を 415 で断る。
/// `Origin` の検査（[`check_origin`]）が古いブラウザや拡張で抜けても、別のサイトのページからは
/// 事前の確認なしに書き込めないようにする。本文のない書き込み（ボタンの操作）はそのまま通す。
async fn check_write_content_type(request: Request, next: Next) -> Response {
    if request.method().is_safe() {
        return next.run(request).await;
    }
    let headers = request.headers();
    let media_type = headers.get(header::CONTENT_TYPE).map(|value| {
        value
            .to_str()
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    });
    let has_body = headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .is_some_and(|length| length > 0);
    let refused = match &media_type {
        Some(media_type) => {
            media_type.is_empty() || SIMPLE_CONTENT_TYPES.contains(&media_type.as_str())
        }
        None => has_body,
    };
    if !refused {
        return next.run(request).await;
    }
    let error =
        invalid("書き込みの本文は application/json（画像・動画はその Content-Type）で送る".into());
    (StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(error)).into_response()
}

/// `Origin` がない（ブラウザでないクライアント）か、`Host` と一致する。
pub(crate) fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    origin
        .to_str()
        .ok()
        .and_then(|origin| origin.split_once("://"))
        .is_some_and(|(_, authority)| Some(authority) == host)
}

/// 同じ host のほかのポートのページ（作っているアプリのプレビューなど）から守る見出しを付ける。ポートが
/// 違っても同じサイトなので、枠に入れた Deck には Cookie が届き、利用者に押し間違えさせられる。`/v2` の
/// 応答（画像など）も、ほかのページに読み込ませない。もう付いているものは変えない。
async fn isolate(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let api = path == API_PREFIX || path.starts_with(&format!("{API_PREFIX}/"));
    let mut response = next.run(request).await;
    let (name, value) = if api {
        (
            header::HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        )
    } else {
        (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'self'")
    };
    response
        .headers_mut()
        .entry(name)
        .or_insert(HeaderValue::from_static(value));
    response
}

/// すべての応答に版番号を付ける。本文の版番号を持つ応答は、自分で付けた値を残す。
/// トークンを設定したサービスでは、トークンのない要求（Web の配信物、ログイン、断った応答）には
/// 付けない（Tailscale Serve の利用者の見出しで通した要求には付ける）。版番号の進み方から、使われて
/// いる様子が外から分からないようにする。
async fn add_rev(State(service): State<Arc<Service>>, request: Request, next: Next) -> Response {
    let authorized = service.api_token().is_none_or(|token| {
        token.allows(request.headers()) || auth::tailscale_allows(&service, &request)
    });
    let mut response = next.run(request).await;
    if authorized && !response.headers().contains_key(REV_HEADER) {
        let rev = HeaderValue::from(service.rev().0);
        response.headers_mut().insert(REV_HEADER, rev);
    }
    response
}

fn invalid(message: String) -> ApiError {
    ApiError {
        hint: None,
        kind: ApiErrorKind::Invalid,
        message,
        approval_kind: None,
    }
}

fn internal(message: String) -> ApiError {
    ApiError {
        hint: None,
        kind: ApiErrorKind::Internal,
        message,
        approval_kind: None,
    }
}

/// ルートの本文の上限（[`crate::limits`] の表）。
fn body_limit(route: Route) -> usize {
    let own = match route {
        Route::Projects(route) => projects::body_limit(route),
        Route::UiPick(route) => ui_pick::body_limit(route),
        Route::Sessions(route) => sessions::body_limit(route),
        Route::Vault(route) => vault::body_limit(route),
        _ => None,
    };
    own.unwrap_or(JSON_BODY_MAX)
}

/// 上限を超えたときの説明。画像は保存の側と同じ文にする。
fn too_large_message(route: Route, limit: usize) -> String {
    match route {
        Route::Projects(ProjectRoute::SetProjectIcon) => IconError::TooLarge.to_string(),
        Route::Sessions(SessionRoute::UploadAttachment) => AttachmentError::TooLarge.to_string(),
        Route::UiPick(UiPickRoute::UploadPickImage) => PickImageError::TooLarge.to_string(),
        _ => format!("本文は {} までにする", shown_limit(limit)),
    }
}

/// 本文を読む前に断る応答（受けない `Content-Type` の画像など）。
fn refused_before_body(route: Route, headers: &HeaderMap) -> Option<Response> {
    match route {
        Route::Sessions(route) => sessions::refused_before_body(route, headers),
        Route::UiPick(route) => ui_pick::unsupported_pick_content_type(route, headers),
        _ => None,
    }
}

/// 上限を超えた本文の応答（413）。古いアプリが読めるように、本文の `kind` は `invalid` にする
/// （`ApiErrorKind` に値を足さない）。
pub(crate) fn too_large_response(message: String) -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(invalid(message))).into_response()
}

/// 本文を読めなかったときの応答。
pub(crate) fn body_error_response(
    error: BodyError,
    too_large: impl FnOnce() -> String,
) -> Response {
    match error {
        BodyError::TooLarge => too_large_response(too_large()),
        BodyError::Stalled => error_response(invalid("本文が届かないので打ち切った".into())),
        // `receive_thread_media` の全体の期限と同じ応答にする。
        BodyError::TimedOut => error_response(invalid("本文の受け取りに時間がかかりすぎた".into())),
        BodyError::Broken(error) => error_response(invalid(format!("本文を読めない: {error}"))),
    }
}

/// 送る欄の順番待ち（[`deck_api::queue_paths`]）。今は Web 版だけが使い、[`Route`] に入れないので、
/// ここで足す。
fn send_queue_routes() -> Router<Arc<Service>> {
    use axum::extract::Path as UrlPath;
    use axum::routing::get;

    async fn list_session(
        State(service): State<Arc<Service>>,
        UrlPath(id): UrlPath<String>,
    ) -> Response {
        blocking(service, move |s| json(s.session_queue(&SessionId(id))?)).await
    }
    async fn list_coordinator(
        State(service): State<Arc<Service>>,
        UrlPath(id): UrlPath<String>,
    ) -> Response {
        blocking(service, move |s| {
            json(s.coordinator_queue(&CoordinatorId(id))?)
        })
        .await
    }
    async fn update(
        State(service): State<Arc<Service>>,
        UrlPath(id): UrlPath<String>,
        principal: Option<Extension<auth::Authenticated>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let request = body(&headers, &payload)?;
            let principal = principal.as_ref().map(|Extension(principal)| principal);
            let person = person::sessions_person(s, &headers, principal);
            json(s.update_queued_message(&QueuedMessageId(id), request, person)?)
        })
        .await
    }
    async fn cancel(State(service): State<Arc<Service>>, UrlPath(id): UrlPath<String>) -> Response {
        blocking(service, move |s| {
            json(s.cancel_queued_message(&QueuedMessageId(id))?)
        })
        .await
    }
    async fn resend(
        State(service): State<Arc<Service>>,
        UrlPath(id): UrlPath<String>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let request = body(&headers, &payload)?;
            json(s.resend_queued_message(&QueuedMessageId(id), &request)?)
        })
        .await
    }

    Router::new()
        .route(queue_paths::SESSION_TEMPLATE, get(list_session))
        .route(queue_paths::COORDINATOR_TEMPLATE, get(list_coordinator))
        .route(
            queue_paths::MESSAGE_TEMPLATE,
            axum::routing::put(update).delete(cancel),
        )
        .route(queue_paths::RESEND_TEMPLATE, axum::routing::post(resend))
}

/// エージェントの実行の記録（[`deck_api::trace_paths`]、#160）。読み取りだけ。今は Web 版だけが使い、
/// [`Route`] に入れないので、ここで足す。
fn trace_routes() -> Router<Arc<Service>> {
    use axum::extract::Path as UrlPath;
    use axum::routing::get;
    use deck_api::{SessionTraceQuery, SpanQuery, trace_paths};

    async fn session(
        State(service): State<Arc<Service>>,
        UrlPath(id): UrlPath<String>,
        uri: Uri,
    ) -> Response {
        blocking(service, move |s| {
            let query: SessionTraceQuery = query(&uri)?;
            json(s.session_traces(&SessionId(id), &query)?)
        })
        .await
    }
    async fn spans(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: SpanQuery = query(&uri)?;
            json(s.find_trace_spans(&query)?)
        })
        .await
    }

    Router::new()
        .route(trace_paths::SESSION_TEMPLATE, get(session))
        .route(trace_paths::SPANS, get(spans))
}

/// 週ごとの振り返り（[`deck_api::weekly_review_paths`]、#230）と、来週の材料を AI に選ばせる口。
/// 振り返りを読むのは Web 版と CLI（`deck-cli weekly`）、材料を選ばせるのは Web 版だけ。Swift のアプリは
/// 使わず、[`Route`] に入れないので、ここで足す。
fn weekly_review_routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use deck_api::{WeeklyReviewQuery, weekly_review_paths};

    async fn review(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: WeeklyReviewQuery = query(&uri)?;
            json(s.weekly_review(&query)?)
        })
        .await
    }

    // 来週の材料を AI に選ばせる（#230 の残り）。claude を待つので、答えまで時間がかかる。
    async fn picks(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let request: deck_api::WeeklyPicksRequest = body(&headers, &payload)?;
            json(s.weekly_picks(&request)?)
        })
        .await
    }

    Router::new()
        .route(weekly_review_paths::WEEKLY_REVIEW, get(review))
        .route(
            weekly_review_paths::WEEKLY_PICKS,
            axum::routing::post(picks),
        )
}

/// MCP の道具の定義と返却の見積もり（`crate::mcp_usage`）。読み取りだけ。画面は使わないので
/// [`Route`] に入れない。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
fn mcp_usage_routes() -> Router<Arc<Service>> {
    async fn usage(State(service): State<Arc<Service>>) -> Response {
        blocking(service, |s| json(crate::mcp_usage::usage_report(s))).await
    }

    Router::new().route(crate::mcp_usage::MCP_USAGE_PATH, axum::routing::get(usage))
}

/// 判断待ちの答え方の集計（`service/attention_stats.rs`）。読み取りだけ。[`Route`] には入れない
/// （画面は看板の上の注意の予算でだけ読む）。ほかの API と同じく、Host・トークン・Origin の確かめを
/// 通る。`?utc_offset_secs=` で「今日」の時間帯を決める（省けば UTC）。
fn attention_stats_routes() -> Router<Arc<Service>> {
    async fn stats(
        State(service): State<Arc<Service>>,
        Query(query): Query<deck_api::AttentionStatsQuery>,
    ) -> Response {
        let offset = query.utc_offset_secs.unwrap_or(0);
        blocking(service, move |s| json(s.attention_stats(offset)?)).await
    }

    Router::new().route(deck_api::ATTENTION_STATS_PATH, axum::routing::get(stats))
}

/// 答えのない判断の知らせ直しの履歴（#237①）。今は画面がなく、[`Route`] に入れないので、ここで足す。
fn renotify_log_routes() -> Router<Arc<Service>> {
    async fn log(
        State(service): State<Arc<Service>>,
        Query(query): Query<deck_api::RenotifyLogQuery>,
    ) -> Response {
        blocking(service, move |s| json(s.renotify_log(&query)?)).await
    }

    Router::new().route(deck_api::RENOTIFY_LOG_PATH, axum::routing::get(log))
}

/// 画面の表示時間の記録（`crate::perf`、#243）。送るのは Web 版、読むのは Web 版と CLI（`deck-cli perf`）。
/// Swift のアプリは使わず、[`Route`] に入れないので、ここで足す。ほかの API と同じく、Host・トークン・
/// Origin の確かめを通る。
fn perf_routes() -> Router<Arc<Service>> {
    use deck_api::{PERF_PATH, PerfBatch, PerfQuery};

    async fn report(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: PerfQuery = query(&uri)?;
            json(s.perf_report(&query))
        })
        .await
    }
    async fn record(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let batch: PerfBatch = body(&headers, &payload)?;
            s.record_perf(&batch)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
        .await
    }

    Router::new().route(PERF_PATH, axum::routing::get(report).post(record))
}

/// 版の切り替えの前のドレイン（`service/drain.rs`）。`deckctl` が使い、画面は使わないので
/// [`Route`] に入れない。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
fn drain_routes() -> Router<Arc<Service>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DrainRequest {
        secs: u32,
        /// 動いている作業を、操作の切れ目で一時停止する。返事の `can_pause` が真の版だけが受ける。
        #[serde(default)]
        pause: bool,
    }
    async fn status(State(service): State<Arc<Service>>) -> Response {
        blocking(service, |s| json(s.drain_status()?)).await
    }
    async fn start(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let request: DrainRequest = body(&headers, &payload)?;
            json(s.start_drain(request.secs, request.pause)?)
        })
        .await
    }
    async fn stop(State(service): State<Arc<Service>>) -> Response {
        blocking(service, |s| json(s.stop_drain()?)).await
    }

    Router::new().route(
        crate::DRAIN_PATH,
        axum::routing::get(status).post(start).delete(stop),
    )
}

/// 保存と子プロセスの操作は同期の処理なので、実行環境のスレッドを塞がないようにする。
async fn blocking(
    service: Arc<Service>,
    work: impl FnOnce(&Service) -> Result<Response, ApiError> + Send + 'static,
) -> Response {
    spawn_blocking(move || work(&service))
        .await
        .unwrap_or_else(|error| {
            Err(ApiError {
                hint: None,
                kind: ApiErrorKind::Internal,
                message: error.to_string(),
                approval_kind: None,
            })
        })
        .unwrap_or_else(error_response)
}

fn error_response(error: ApiError) -> Response {
    let status =
        StatusCode::from_u16(error.kind.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(error)).into_response()
}

/// 注意予算の設定 API の失敗。既存の包絡（`kind`・`message`）に、機械判定用の `code` を足す。状態は `code` で決まる。
fn pressure_error_response(failure: PressureFailure) -> Response {
    let status = StatusCode::from_u16(failure.code.http_status())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(failure.body())).into_response()
}

fn json<T: Serialize>(value: T) -> Result<Response, ApiError> {
    Ok(axum::Json(value).into_response())
}

fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T, ApiError> {
    Query::<T>::try_from_uri(uri)
        .map(|Query(value)| value)
        .map_err(|error| invalid(error.body_text()))
}

/// `Content-Type` が JSON か。`application/json; charset=utf-8` のような引数つきも、大文字小文字の
/// 違いも JSON として受ける。
pub(super) fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
}

/// 本文の JSON を読む。`Content-Type` を求めるので、ブラウザの別のサイトからは
/// 事前の確認（CORS preflight。応じない）なしに送れない。
fn body<T: DeserializeOwned>(headers: &HeaderMap, body: &[u8]) -> Result<T, ApiError> {
    if !is_json(headers) {
        return Err(invalid("Content-Type は application/json にする".into()));
    }
    serde_json::from_slice(body).map_err(|error| invalid(error.to_string()))
}

/// 認証のないサービスが受け取った画像を配るので、ブラウザが画像のほかのものとして扱わないようにする。
fn guard_image(headers: &mut HeaderMap) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
}

/// 本文の内容から `ETag` を付ける。`If-None-Match` が同じなら、本文なしの 304 を返す。
/// 同じ会話を読み直すクライアント（省データのモード）が、変わらない本文を受け取らないようにする。
fn with_etag<T: Serialize>(headers: &HeaderMap, value: &T) -> Result<Response, ApiError> {
    let body = serde_json::to_vec(value).map_err(|error| internal(error.to_string()))?;
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let tag = format!("\"{:016x}\"", hasher.finish());
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|t| t.trim().trim_start_matches("W/") == tag)
        });
    let mut response = if unchanged {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        response
    } else {
        let json = HeaderValue::from_static("application/json");
        ([(header::CONTENT_TYPE, json)], body).into_response()
    };
    let etag = HeaderValue::from_str(&tag).map_err(|error| internal(error.to_string()))?;
    response.headers_mut().insert(header::ETAG, etag);
    Ok(response)
}

/// 区画の `dispatch` に渡す、要求の中身。
#[derive(Clone, Copy)]
struct Req<'a> {
    /// パスの `{…}` の値（出てくる順）。
    params: &'a [String],
    uri: &'a Uri,
    headers: &'a HeaderMap,
    payload: &'a [u8],
    /// トークンなしで、mod のオリジンだからと通した要求（[`auth::ModOriginOnly`]）。応答で
    /// 内部の文を見せない。
    mod_origin_only: bool,
    /// トークンか Tailscale の利用者の見出しで認証できた要求（[`auth::Authenticated`]）。
    authenticated: Option<&'a auth::Authenticated>,
}

fn dispatch(service: &Arc<Service>, route: Route, req: &Req) -> Result<Response, ApiError> {
    let req = *req;
    match route {
        Route::State(route) => state::dispatch(service, route, &req),
        Route::Sessions(route) => sessions::dispatch(service, route, &req),
        Route::Attention(route) => attention::dispatch(service, route, &req),
        Route::Dot(route) => dot::dispatch(service, route, &req),
        Route::Ideas(route) => ideas::dispatch(service, route, &req),
        Route::Settings(route) => settings::dispatch(service, route, &req),
        Route::Reports(route) => reports::dispatch(service, route, &req),
        Route::Projects(route) => projects::dispatch(service, route, &req),
        Route::Threads(route) => threads::dispatch(service, route, &req),
        Route::Tracks(route) => tracks::dispatch(service, route, &req),
        Route::UiPick(route) => ui_pick::dispatch(service, route, &req),
        Route::Devices(route) => devices::dispatch(service, route, &req),
        Route::MergeQueue(route) => merge_queue::dispatch(service, route, &req),
        Route::Vault(route) => vault::dispatch(service, route, &req),
        Route::BotControl(route) => bot_control::dispatch(service, route, &req),
    }
}

#[allow(clippy::result_large_err)]
async fn receive_thread_media(
    service: Arc<Service>,
    project: ProjectId,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
    thread: Option<ThreadId>,
) -> Result<Response, Response> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(Format::from_content_type)
        .ok_or_else(|| {
            error_response(invalid(format!(
                "Content-Type は {} のどれかにする",
                REPORT_CONTENT_TYPES.join("、")
            )))
        })?;
    let format = ct;
    // 申告が上限を超えていれば、枠を取る前に断る。
    if announced_length(&headers).is_some_and(|length| length > format.max_bytes()) {
        return Err(too_large_response(too_large(format)));
    }
    let failed = |e: tokio::task::JoinError| internal(e.to_string());
    let slot = service
        .upload_slots()
        .acquire_owned()
        .await
        .map_err(|e| error_response(internal(e.to_string())))?;
    let mut upload = {
        let (svc, proj, fmt) = (service.clone(), project.clone(), format);
        let thread_clone = thread.clone();
        spawn_blocking(move || {
            if let Some(ref t) = thread_clone {
                svc.begin_thread_post_media(t, fmt)
            } else {
                svc.begin_thread_media(&proj, fmt)
            }
        })
        .await
        .map_err(|e| error_response(failed(e)))?
        .map_err(error_response)?
    };
    let (sender, mut receiver) = mpsc::channel::<Bytes>(8);
    let writer = spawn_blocking(move || {
        while let Some(chunk) = receiver.blocking_recv() {
            upload.write(&chunk).map_err(media_error)?;
        }
        Ok::<_, ApiError>(upload)
    });
    let mut stream = body.into_data_stream();
    let deadline = Instant::now() + UPLOAD_TOTAL;
    // 申告のない本文（chunked）も、受け取りながら数えて、上限を超えたところで読むのをやめる。
    let mut received: u64 = 0;
    loop {
        let wait = UPLOAD_IDLE.min(deadline.saturating_duration_since(Instant::now()));
        let next = timeout(wait, stream.next())
            .await
            .map_err(|_| error_response(invalid("本文が届かないので打ち切った".into())))?;
        if Instant::now() >= deadline {
            return Err(error_response(invalid(
                "本文の受け取りに時間がかかりすぎた".into(),
            )));
        }
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| error_response(invalid(format!("本文を読めない: {e}"))))?;
        received += chunk.len() as u64;
        if received > format.max_bytes() {
            // 書きかけのファイルは、書き手が終わって upload を手放すときに消える。
            drop(sender);
            let _ = writer.await;
            return Err(too_large_response(too_large(format)));
        }
        if sender.send(chunk).await.is_err() {
            break;
        }
    }
    drop(sender);
    let upload = writer
        .await
        .map_err(|e| error_response(failed(e)))?
        .map_err(error_response)?;
    if let Some(thread_id) = thread {
        let query: AddThreadPostQuery = query(&uri).map_err(error_response)?;
        spawn_blocking(move || {
            let _slot = slot;
            service
                .add_post_with_media(&thread_id, &query, upload)
                .and_then(json)
        })
        .await
        .map_err(|e| error_response(internal(e.to_string())))?
        .map_err(error_response)
    } else {
        let query: CreateThreadQuery = query(&uri).map_err(error_response)?;
        spawn_blocking(move || {
            let _slot = slot;
            service
                .post_thread_with_media(&project, &query, upload)
                .and_then(json)
        })
        .await
        .map_err(|e| error_response(internal(e.to_string())))?
        .map_err(error_response)
    }
}

/// `Range: bytes=` の1つの範囲を、`length` バイトのファイルの `[始め, 終わり]` にする。
/// 読めない指定と複数の範囲は無視して全体を返し（`Ok(None)`）、外れた範囲は断る（`Err`）。
fn byte_range(headers: &HeaderMap, length: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
    else {
        return Ok(None);
    };
    let Some((first, last)) = spec.split_once('-') else {
        return Ok(None);
    };
    let number = |text: &str| match text {
        "" => Ok(None),
        text => text.parse::<u64>().map(Some).map_err(|_| ()),
    };
    let (Ok(first), Ok(last)) = (number(first), number(last)) else {
        return Ok(None);
    };
    let range = match (first, last) {
        (Some(first), Some(last)) if first > last => return Ok(None),
        (Some(first), last) => (
            first,
            last.unwrap_or(u64::MAX).min(length.saturating_sub(1)),
        ),
        // `-n` は末尾の n バイト。
        (None, Some(0)) => return Err(()),
        (None, Some(count)) => (length.saturating_sub(count), length.saturating_sub(1)),
        (None, None) => return Ok(None),
    };
    if range.0 >= length {
        return Err(());
    }
    Ok(Some(range))
}

/// 保存したファイルを少しずつ送る。内容は変わらないので、長く覚えてよいと伝える。
fn file_response(
    path: &Path,
    content_type: &'static str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let file = File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ApiError {
            hint: None,
            kind: ApiErrorKind::NotFound,
            message: "報告のファイルがない".into(),
            approval_kind: None,
        },
        _ => internal(format!("ファイルを読めない: {error}")),
    })?;
    opened_file_response(file, content_type, headers)
}

/// 開いたファイルを少しずつ送る。パスを確かめて開いたハンドル（Vault）を、開き直さずにそのまま使う。
fn opened_file_response(
    mut file: File,
    content_type: &'static str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let read_failed = |error: std::io::Error| internal(format!("ファイルを読めない: {error}"));
    let length = file.metadata().map_err(read_failed)?.len();
    let Ok(range) = byte_range(headers, length) else {
        let content_range = format!("bytes */{length}");
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, content_range)],
        )
            .into_response());
    };
    let (start, count) = match range {
        Some((first, last)) => (first, last - first + 1),
        None => (0, length),
    };
    file.seek(SeekFrom::Start(start)).map_err(read_failed)?;

    let (sender, receiver) = mpsc::channel::<std::io::Result<Vec<u8>>>(4);
    // 受け取りが遅い相手に、読むためのスレッドを持たせ続けないように、1回ごとに借りる。
    tokio::spawn(async move {
        let mut reader = file.take(count);
        loop {
            let read = spawn_blocking(move || {
                let mut chunk = vec![0; CHUNK_BYTES];
                let result = reader.read(&mut chunk).map(|n| {
                    chunk.truncate(n);
                    chunk
                });
                (reader, result)
            })
            .await;
            let Ok((rest, result)) = read else { return };
            reader = rest;
            let end = result.as_ref().map_or(true, Vec::is_empty);
            if result.as_ref().is_ok_and(Vec::is_empty) || sender.send(result).await.is_err() || end
            {
                return;
            }
        }
    });

    let mut response = Response::new(Body::from_stream(ReceiverStream::new(receiver)));
    let headers = response.headers_mut();
    let value = |text: String| HeaderValue::from_str(&text).map_err(|e| internal(e.to_string()));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(count));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some((first, last)) = range {
        headers.insert(
            header::CONTENT_RANGE,
            value(format!("bytes {first}-{last}/{length}"))?,
        );
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    Ok(response)
}

/// 変更を読む枠（`diff_read_slots`）の試験。枠はこの crate の中からしか取れないので、ここに置く。
#[cfg(test)]
mod diff_slot_tests {
    use std::future::Future;
    use std::process::{Command, Stdio};

    use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter};
    use deck_sources::fake::{FakeAgentSource, FakeBoard, FakeWorkSource};
    use deck_sources::{GitHubIssueWriter, SystemRunner, TranscriptReader};
    use deck_store::fake::MemoryStore;
    use deck_store::{DeckStore, IconStore, IdeaStore};
    use tower::ServiceExt as _;

    use super::*;
    use crate::{Clock, DefaultModels, Deps, DiffPlaces, DotSettings, SystemClock};

    const SESSION: &str = "work";

    /// チェックポイントの使える作業セッションを1つ持つサービス。
    struct Deck {
        service: Arc<Service>,
        app: Router,
        _dir: tempfile::TempDir,
    }

    impl Deck {
        async fn with_checkpoint() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let repo = home.join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let status = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                    .args(args)
                    .stderr(Stdio::null())
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "base"]);

            let service = service(home, store_with_work_session(&repo));
            service
                .enable_session_diff(DiffPlaces {
                    roots: vec![home.to_path_buf()],
                    bases: Default::default(),
                })
                .unwrap();
            let deck = Self {
                app: router(service.clone()),
                service,
                _dir: dir,
            };
            let (status, body) = deck.create("first").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            deck
        }

        /// 応答の状態と本文。
        fn ask(&self, request: Request) -> impl Future<Output = (StatusCode, String)> + use<> {
            let app = self.app.clone();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&body).into_owned())
            }
        }

        /// `path` は、セッションのチェックポイントの並びより後ろ。
        fn diff(&self, path: &str) -> impl Future<Output = (StatusCode, String)> + use<> {
            let uri = format!("/v2/sessions/{SESSION}/checkpoints/{path}");
            self.ask(Request::get(uri).body(Body::empty()).unwrap())
        }

        fn post<B: Serialize>(
            &self,
            path: &str,
            body: &B,
        ) -> impl Future<Output = (StatusCode, String)> + use<B> {
            let uri = format!("/v2/sessions/{SESSION}/checkpoints{path}");
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(body).unwrap()));
            self.ask(request.unwrap())
        }

        fn create(&self, key: &str) -> impl Future<Output = (StatusCode, String)> + use<> {
            let request = CreateCheckpointRequest {
                label: None,
                idempotency_key: IdempotencyKey(key.into()),
            };
            self.post("", &request)
        }
    }

    /// 止めた時計の上で待つ。`git` などを動かしている間（`spawn_blocking`）は時計が進まないので、
    /// 時間切れになるのは、要求が何かの空きを待ったまま動かないときだけ（機械の速さに左右されない）。
    async fn unless_stuck<T>(future: impl Future<Output = T>) -> Option<T> {
        timeout(Duration::from_secs(1), future).await.ok()
    }

    fn store_with_work_session(cwd: &Path) -> MemoryStore {
        let session = AgentSession {
            id: SessionId(SESSION.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state: SessionState::Idle,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("h".into()),
            cwd: Some(cwd.display().to_string()),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        };
        let mut store = MemoryStore::default();
        store
            .commit(SystemClock.now(), vec![DeckEvent::SessionUpdated(session)])
            .unwrap();
        store
    }

    fn service(home: &Path, store: MemoryStore) -> Arc<Service> {
        let board = Arc::new(FakeBoard::default());
        let service = Service::new(Deps {
            store: Box::new(store),
            runtime: Box::new(FakeAgentRuntime::default()),
            drafter: Arc::new(FakeIdeaDrafter::default()),
            picker: Arc::new(deck_agent::FakeWeeklyPicker::default()),
            work_source: Arc::new(FakeWorkSource::default()),
            agent_source: Arc::new(FakeAgentSource::default()),
            transcripts: Arc::new(TranscriptReader::for_home(home)),
            clock: Arc::new(SystemClock),
            workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/tmp/ws"))),
            models: DefaultModels::default(),
            host_names: Vec::new(),
            devices: crate::Devices::none(),
            dots: DotSettings {
                dir: home.join("coordinators"),
                ..Default::default()
            },
            ideas: IdeaStore::new(home.join("ideas")),
            issues: GitHubIssueWriter::new(Vec::new()),
            reports_dir: home.join("reports"),
            reports_limit_bytes: 1 << 30,
            media_runner: Arc::new(SystemRunner::default()),
            icons: IconStore::new(home.join("icons")),
            boards: Default::default(),
            board_writer: board.clone(),
            board_reader: board,
            github_projects_write: false,
            vault_exclude_names: Vec::new(),
            gh_accounts: Default::default(),
            host: Arc::new(crate::UnwiredHostObserver),
            standby: false,
        });
        Arc::new(service.unwrap())
    }

    /// 枠がすべて取られている間、差分の要求は待ち、枠が1つ返ると応答が返る。
    #[tokio::test(start_paused = true)]
    async fn checkpoint_diff_waits_for_a_read_slot() {
        let deck = Deck::with_checkpoint().await;
        let slots = deck.service.diff_read_slots();
        let all = u32::try_from(slots.available_permits()).unwrap();
        let mut held = slots.acquire_many_owned(all).await.unwrap();

        let mut diff = std::pin::pin!(deck.diff("1/diff"));
        assert_eq!(unless_stuck(&mut diff).await, None);

        drop(held.split(1).unwrap());
        let (status, body) = unless_stuck(&mut diff)
            .await
            .expect("枠を返したのに待っている");
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// 差分の要求が失敗しても枠は返る。枠の数より多く繰り返しても、次の要求は止まらない。
    #[tokio::test(start_paused = true)]
    async fn failed_checkpoint_diffs_give_their_read_slot_back() {
        let deck = Deck::with_checkpoint().await;
        let slots = deck.service.diff_read_slots();
        let all = slots.available_permits();

        for (path, expected) in [
            ("9/diff", StatusCode::NOT_FOUND),
            ("1/diff?to=9", StatusCode::NOT_FOUND),
            ("x1/diff", StatusCode::BAD_REQUEST),
            ("1/diff?to=x", StatusCode::BAD_REQUEST),
        ] {
            for _ in 0..=all {
                let answer = unless_stuck(deck.diff(path)).await;
                let (status, body) = answer.unwrap_or_else(|| panic!("{path} が枠を待っている"));
                assert_eq!(status, expected, "{path}: {body}");
            }
            assert_eq!(slots.available_permits(), all, "{path}");
        }

        let answer = unless_stuck(deck.diff("1/diff")).await;
        let (status, body) = answer.expect("失敗のあとの要求が枠を待っている");
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// 枠がすべて取られていても、チェックポイントを残す・戻す要求は待たずに終わる。
    #[tokio::test(start_paused = true)]
    async fn keeping_and_restoring_checkpoints_do_not_wait_for_a_read_slot() {
        let deck = Deck::with_checkpoint().await;
        let slots = deck.service.diff_read_slots();
        let all = u32::try_from(slots.available_permits()).unwrap();
        let _held = slots.acquire_many_owned(all).await.unwrap();

        let answer = unless_stuck(deck.create("second")).await;
        let (status, body) = answer.expect("残す要求が枠を待っている");
        assert_eq!(status, StatusCode::OK, "{body}");

        let restore = RestoreCheckpointRequest {
            confirm: true,
            idempotency_key: IdempotencyKey("restore".into()),
        };
        let answer = unless_stuck(deck.post("/1/restore", &restore)).await;
        let (status, body) = answer.expect("戻す要求が枠を待っている");
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}
