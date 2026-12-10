//! Orca の窓のルート（`/v2/orca/*`）。読み取りだけで、保存（deck-store）には何も書かない。
//!
//! 取得は Orca の CLI を呼ぶたびにプロセスが起きて数秒かかるので、一覧と判断待ちを持つ。
//! 持っている値が15秒より古くても、300秒（[`STALE_AFTER_SECS`]）以内ならすぐ返して、裏で取り直す。
//! 持っている値を返すときも除外の決まりを当て直す。会話は15秒以内の一覧で確かめてから読む。
//! CLI の呼び出しは1つずつにして、同時に何個も起こさない。会話の本文はメモリにも残さず、
//! ログにも出さない。
//!
//! HTTP の取り決めは `deck_api` の `orca.rs` に書いてある。

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Query, RawPathParams, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use deck_api::*;
use deck_sources::{OrcaCli, OrcaInventory, OrcaItemQuestion, SourceError};
use serde::Serialize;
use tokio::task::spawn_blocking;

use crate::Clock;

/// 一覧と判断待ちを、取り直さずに使う時間。
const CACHE_FOR: Duration = Duration::from_secs(15);
/// 取り直しを待たずに返してよい古さ。画面が「未確認」にする時間と同じ。
const STALE_FOR: Duration = Duration::from_secs(STALE_AFTER_SECS as u64);
/// これより古い値を返すときは 304 にせず、取得した時刻（`fetched_at`）を本文で知らせる。
const REVALIDATE_LIMIT_SECS: i64 = 60;
/// `summary` で残す文字数。
const TITLE_CHARS: usize = 80;
const PREVIEW_CHARS: usize = 120;
const TEXT_CHARS: usize = 2_000;
const CONTEXT_CHARS: usize = 500;
/// `full` でも一覧に出す直近の発言は短くする（全文は会話で読む）。
const FULL_PREVIEW_CHARS: usize = 500;

const NO_SEND_REASON: &str = "この窓は読み取りだけです。送信と回答は Orca の画面で行います。";

#[derive(Default)]
struct Cache {
    inventory: Option<(Instant, Arc<OrcaInventory>)>,
    questions: Option<(Instant, Timestamp, Arc<Vec<OrcaItemQuestion>>)>,
}

/// Orca の窓の本体（同期）。
pub struct OrcaService {
    cli: OrcaCli,
    clock: Arc<dyn Clock + Send + Sync>,
    cache_for: Duration,
    stale_for: Duration,
    /// 持っている値。短い間だけ持つ。
    cache: Mutex<Cache>,
    /// CLI を呼ぶ間は持つ。持ったまま `cache` を取ってよい（逆の順では取らない）。
    calls: Mutex<()>,
    /// 裏の取り直しが走っている。
    refreshing_inventory: AtomicBool,
    refreshing_questions: AtomicBool,
}

fn api_error(kind: ApiErrorKind, message: impl Into<String>) -> ApiError {
    ApiError {
        kind,
        message: message.into(),
    }
}

/// `SourceError` の文は CLI の出力を含まない。
fn upstream(error: SourceError) -> ApiError {
    api_error(ApiErrorKind::Upstream, error.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 先頭の `limit` 文字。切ったら `true`。
fn cut(text: &mut String, limit: usize) -> bool {
    match text.char_indices().nth(limit) {
        Some((end, _)) => {
            text.truncate(end);
            true
        }
        None => false,
    }
}

/// workspace の場所を、ホームフォルダから見た形（`~/…`）にする（#19）。ホームの外は
/// そのまま返す。画面は名前と repo だけを使い、ホームの絶対パスは利用者の名前を含むので出さない。
fn shown_workspace_path(path: &str, home: &Path) -> String {
    match Path::new(path).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.to_owned(),
    }
}

fn shorten_agent(agent: &mut OrcaAgent, detail: Detail, home: &Path) {
    agent.workspace.path = shown_workspace_path(&agent.workspace.path, home);
    cut(&mut agent.title, TITLE_CHARS);
    if let Some(preview) = &mut agent.last_message_preview {
        let limit = match detail {
            Detail::Summary => PREVIEW_CHARS,
            Detail::Full => FULL_PREVIEW_CHARS,
        };
        cut(preview, limit);
    }
}

fn shorten_entry(entry: &mut OrcaEntry) {
    match entry {
        OrcaEntry::Message(message) => {
            message.shortened |= cut(&mut message.text, TEXT_CHARS);
        }
        OrcaEntry::Mail(mail) => {
            mail.shortened |= cut(&mut mail.text, TEXT_CHARS);
        }
        OrcaEntry::Failure(failure) => {
            cut(&mut failure.text, TEXT_CHARS);
        }
        OrcaEntry::Tool(_) => {}
    }
}

impl OrcaService {
    pub fn new(cli: OrcaCli, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            cli,
            clock,
            cache_for: CACHE_FOR,
            stale_for: STALE_FOR,
            cache: Mutex::default(),
            calls: Mutex::default(),
            refreshing_inventory: AtomicBool::new(false),
            refreshing_questions: AtomicBool::new(false),
        }
    }

    /// 取得を持つ時間を変える（テストで使う）。古い値は返さなくなる。
    pub fn with_cache_for(mut self, cache_for: Duration) -> Self {
        self.cache_for = cache_for;
        self.stale_for = cache_for;
        self
    }

    /// 取り直しを待たずに返してよい古さを変える（テストで使う）。
    pub fn with_stale_for(mut self, stale_for: Duration) -> Self {
        self.stale_for = stale_for;
        self
    }

    /// 起動したときに裏で1回取り、最初の画面を待たせない。
    pub fn prefetch(self: &Arc<Self>) {
        self.refresh_questions_later();
    }

    fn held_inventory(&self, max_age: Duration) -> Option<(Duration, Arc<OrcaInventory>)> {
        let cache = lock(&self.cache);
        let (at, inventory) = cache.inventory.as_ref()?;
        let age = at.elapsed();
        (age < max_age).then(|| (age, inventory.clone()))
    }

    fn held_questions(
        &self,
        max_age: Duration,
    ) -> Option<(Duration, Timestamp, Arc<Vec<OrcaItemQuestion>>)> {
        let cache = lock(&self.cache);
        let (at, fetched_at, questions) = cache.questions.as_ref()?;
        let age = at.elapsed();
        (age < max_age).then(|| (age, *fetched_at, questions.clone()))
    }

    /// `cache_for` 以内の一覧。なければ CLI で取る。失敗したら持っている一覧を捨てる。
    fn fresh_inventory(&self) -> Result<Arc<OrcaInventory>, ApiError> {
        if let Some((_, inventory)) = self.held_inventory(self.cache_for) {
            return Ok(inventory);
        }
        let _calls = lock(&self.calls);
        // 待つ間に、ほかの要求が取っていれば使う。
        if let Some((_, inventory)) = self.held_inventory(self.cache_for) {
            return Ok(inventory);
        }
        let started = Instant::now();
        match self.cli.inventory(self.clock.now()) {
            Ok(inventory) => {
                let inventory = Arc::new(inventory);
                lock(&self.cache).inventory = Some((started, inventory.clone()));
                Ok(inventory)
            }
            Err(error) => {
                lock(&self.cache).inventory = None;
                Err(upstream(error))
            }
        }
    }

    /// 返す一覧。持っているものが `stale_for` 以内なら、古くても返して裏で取り直す。
    fn inventory(self: &Arc<Self>) -> Result<OrcaInventory, ApiError> {
        let inventory = match self.held_inventory(self.stale_for) {
            Some((age, inventory)) => {
                if age >= self.cache_for {
                    self.refresh_inventory_later();
                }
                inventory
            }
            None => self.fresh_inventory()?,
        };
        Ok(self.cli.revalidate(&inventory))
    }

    fn fetch_questions(&self) -> Result<(Timestamp, Arc<Vec<OrcaItemQuestion>>), ApiError> {
        let inventory = self.fresh_inventory()?;
        let _calls = lock(&self.calls);
        if let Some((_, fetched_at, questions)) = self.held_questions(self.cache_for) {
            return Ok((fetched_at, questions));
        }
        let started = Instant::now();
        match self.cli.questions(&inventory) {
            Ok(found) => {
                let fetched_at = self.clock.now();
                let found = Arc::new(found);
                lock(&self.cache).questions = Some((started, fetched_at, found.clone()));
                Ok((fetched_at, found))
            }
            Err(error) => {
                lock(&self.cache).questions = None;
                Err(upstream(error))
            }
        }
    }

    /// 失敗は持っている値を捨てるので、次の要求が取り直して失敗を返す。
    fn refresh_inventory_later(self: &Arc<Self>) {
        if self.refreshing_inventory.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        std::thread::spawn(move || {
            let _ = service.fresh_inventory();
            service.refreshing_inventory.store(false, Ordering::SeqCst);
        });
    }

    /// 裏の取り直しがすべて終わるまで待つ。テストで、裏の取り直しの時機に結果が左右されないために使う。
    pub fn wait_for_refreshes(&self) {
        while self.refreshing_inventory.load(Ordering::SeqCst)
            || self.refreshing_questions.load(Ordering::SeqCst)
        {
            std::thread::yield_now();
        }
    }

    fn refresh_questions_later(self: &Arc<Self>) {
        if self.refreshing_questions.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        std::thread::spawn(move || {
            let _ = service.fetch_questions();
            service.refreshing_questions.store(false, Ordering::SeqCst);
        });
    }

    pub fn overview(self: &Arc<Self>, detail: Detail) -> Result<OrcaOverview, ApiError> {
        let inventory = self.inventory()?;
        let mut agents = inventory.agents.clone();
        for agent in &mut agents {
            shorten_agent(agent, detail, self.cli.home());
        }
        Ok(OrcaOverview {
            generated_at: self.clock.now(),
            fetched_at: inventory.fetched_at,
            bots: inventory.bots.clone(),
            agents,
        })
    }

    /// 会話は本文を返すので、古い一覧では確かめない。
    pub fn conversation(
        &self,
        id: &OrcaSessionId,
        detail: Detail,
    ) -> Result<OrcaConversation, ApiError> {
        // 15秒以内の一覧でも、いまの決まりを当て直してから確かめる。
        let held = self.fresh_inventory()?;
        let inventory = self.cli.revalidate(&held);
        let not_found = || api_error(ApiErrorKind::NotFound, "そのエージェントは見つからない");
        let mut agent = inventory.agent(id).cloned().ok_or_else(not_found)?;
        let mut transcript = {
            let _calls = lock(&self.calls);
            self.cli
                .conversation(&inventory, id)
                .map_err(upstream)?
                .ok_or_else(not_found)?
        };
        shorten_agent(&mut agent, detail, self.cli.home());
        if detail == Detail::Summary {
            transcript.entries.iter_mut().for_each(shorten_entry);
        }
        let now = self.clock.now();
        Ok(OrcaConversation {
            generated_at: now,
            fetched_at: now,
            agent,
            entries: transcript.entries,
            limited: transcript.limited,
        })
    }

    pub fn questions(self: &Arc<Self>, detail: Detail) -> Result<OrcaQuestionList, ApiError> {
        let (fetched_at, found) = match self.held_questions(self.stale_for) {
            Some((age, fetched_at, found)) => {
                if age >= self.cache_for {
                    self.refresh_questions_later();
                }
                (fetched_at, found)
            }
            None => self.fetch_questions()?,
        };
        // 問いを返すときも、いまの決まりで出せる bot とチャットに絞る。
        let inventory = self.inventory()?;
        let questions = self
            .cli
            .revalidate_questions(&inventory, &found)
            .into_iter()
            .map(|item| {
                let mut question = item.question;
                if detail == Detail::Summary {
                    question.context = item.gist.or(question.context);
                    if let Some(context) = &mut question.context {
                        cut(context, CONTEXT_CHARS);
                    }
                }
                question
            })
            .collect();
        Ok(OrcaQuestionList {
            generated_at: self.clock.now(),
            fetched_at,
            questions,
        })
    }

    pub fn capabilities(&self) -> OrcaCapabilities {
        OrcaCapabilities {
            can_send: false,
            can_answer: false,
            reason: NO_SEND_REASON.into(),
        }
    }
}

/// 本文から作る `ETag`。取得と応答の時刻だけが違う応答は同じ値になる。
fn etag(value: &serde_json::Value) -> String {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("generated_at");
        object.remove("fetched_at");
    }
    let mut hasher = DefaultHasher::new();
    value.to_string().hash(&mut hasher);
    format!("\"orca-{:016x}\"", hasher.finish())
}

/// `may_304` が `false` なら、`If-None-Match` が同じでも本文を返す。
fn reply<T: Serialize>(headers: &HeaderMap, body: T, may_304: bool) -> Result<Response, ApiError> {
    let value = serde_json::to_value(body)
        .map_err(|_| api_error(ApiErrorKind::Internal, "応答を JSON にできない"))?;
    let tag = etag(&value);
    let unchanged = may_304
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .map(|tag| tag.trim().trim_start_matches("W/"))
                    .any(|known| known == tag)
            });
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        axum::Json(value).into_response()
    };
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        response.headers_mut().insert(header::ETAG, tag);
    }
    // 会話の本文を、途中のキャッシュやブラウザの保存先に残さない。
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn failure(error: ApiError) -> Response {
    let status =
        StatusCode::from_u16(error.kind.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(error)).into_response()
}

fn dispatch(
    orca: &Arc<OrcaService>,
    route: OrcaRoute,
    params: &[String],
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let Query(query) = Query::<OrcaQuery>::try_from_uri(uri)
        .map_err(|error| api_error(ApiErrorKind::Invalid, error.body_text()))?;
    let recent = |fetched_at: Timestamp, generated_at: Timestamp| {
        fetched_at.secs_until(generated_at) < REVALIDATE_LIMIT_SECS
    };
    match route {
        OrcaRoute::Overview => {
            let overview = orca.overview(query.detail)?;
            let may_304 = recent(overview.fetched_at, overview.generated_at);
            reply(headers, overview, may_304)
        }
        OrcaRoute::Conversation => {
            let id = params
                .first()
                .and_then(|text| OrcaSessionId::parse(text))
                .ok_or_else(|| api_error(ApiErrorKind::Invalid, "ID の形が正しくない"))?;
            reply(headers, orca.conversation(&id, query.detail)?, true)
        }
        OrcaRoute::Questions => {
            let questions = orca.questions(query.detail)?;
            let may_304 = recent(questions.fetched_at, questions.generated_at);
            reply(headers, questions, may_304)
        }
        OrcaRoute::Capabilities => reply(headers, orca.capabilities(), true),
    }
}

/// `OrcaRoute::ALL` を持つ router。`orca` が `None`（設定していない）なら、どれも `not_found` を返す。
pub(crate) fn routes<S>(orca: Option<Arc<OrcaService>>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let mut router: Router<Option<Arc<OrcaService>>> = Router::new();
    for route in OrcaRoute::ALL {
        let handler = move |State(orca): State<Option<Arc<OrcaService>>>,
                            params: RawPathParams,
                            uri: Uri,
                            headers: HeaderMap| async move {
            let Some(orca) = orca else {
                return failure(api_error(
                    ApiErrorKind::NotFound,
                    "このサービスでは Orca の窓を有効にしていない",
                ));
            };
            let params: Vec<String> = params.iter().map(|(_, v)| v.to_string()).collect();
            spawn_blocking(move || dispatch(&orca, route, &params, &uri, &headers))
                .await
                .unwrap_or_else(|_| Err(api_error(ApiErrorKind::Internal, "処理が異常終了した")))
                .unwrap_or_else(failure)
        };
        router = router.route(route.path(), get(handler));
    }
    router.with_state(orca)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_paths_under_home_are_shown_from_home() {
        let home = Path::new("/home/u");
        assert_eq!(shown_workspace_path("/home/u", home), "~");
        assert_eq!(shown_workspace_path("/home/u/src/a", home), "~/src/a");
        // 名前の前方だけが同じフォルダは、ホームの下ではない。
        assert_eq!(shown_workspace_path("/home/user2/a", home), "/home/user2/a");
        assert_eq!(shown_workspace_path("/srv/a", home), "/srv/a");
    }
}
