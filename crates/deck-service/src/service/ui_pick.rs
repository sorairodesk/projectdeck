//! UI pick の指示メモ、貼った画像、企画ごとの mod の設定。型と決まりは `deck_api` の `ui_pick`。
//!
//! 指示メモはエージェントを動かすので、保存と再送の鍵の記録を済ませてから送る。送信の途中で
//! サービスが止まっても、同じ鍵の再送で2回届くことはない。指示メモは「失敗」として残り、
//! 送り直せる。

use std::collections::HashSet;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::sync::{Mutex, PoisonError};

use axum::http::Uri;
use deck_agent::{AgentRuntime, ImageInput};
use deck_api::*;
use deck_store::{PickImage, StoredState};

use super::executor_guard::is_leaving;
use super::tracks::track_session_ids;
use super::{Service, agent_error, api_error, conflict, held_sessions, stored_project, upstream};
use crate::coordinator::{coordinator_id, dot_name};
use crate::service::{internal, invalid, lock, not_found};

/// `PageMatch::DeckWeb` が当てはまるパスの先頭。
const DECK_WEB_PREFIX: &str = "/web/";
/// 送信を始める前に残す理由。送った結果を書けないままサービスが止まると、これが残る。
const UNRECORDED: &str = "送信の結果が記録されていない（サービスが途中で止まった可能性がある）";
/// Track に送れる作業セッションがないときの理由。新しくは起動しない。
const NO_WORK_SESSION: &str = "この Track で動いている作業セッションがない";
/// 送り先の Track を送る前に失ったときの理由。
const TRACK_GONE: &str = "送り先の Track がしまわれたか、なくなった";
/// 送り先が Codex で、画像を添えてあるときの理由。
const NO_IMAGES: &str = "Codex の会話には画像を渡せない。画像を外して送り直す";
/// 送れなかった理由のうち、トークンなしで通した要求（mod の画面）にもそのまま見せる、決まった文。
/// ほかの理由（エージェントの起動や入出力の失敗の文）は、パスなどを含みうるので伏せる（#108）。
const SHOWN_DELIVERY_ERRORS: [&str; 4] = [UNRECORDED, NO_WORK_SESSION, TRACK_GONE, NO_IMAGES];
/// トークンなしで通した要求に、伏せた理由の代わりに見せる文。
const HIDDEN_DELIVERY_ERROR: &str = "送れなかった（理由は Deck の画面で確かめる）";
/// 指示メモの Issue の作る先が決まらないときの文の始め。トークンなしで通した要求には、ここまでを
/// 見せる（あとに続く理由は企画とリポジトリの設定を含む。#108）。
pub(crate) const NOTE_ISSUE_NO_TARGET: &str = "Issue を作る先のリポジトリが決まらない";
/// 指示メモから作る Issue の題の長さ（文字の数。前置きの「UI pick：」を含まない）。
const ISSUE_TITLE_CHARS: usize = 80;
/// 作った Issue を探すとき、指示メモの時刻より前にさかのぼる幅（秒）。時計のずれを見込む。
const ISSUE_SEARCH_MARGIN_SECS: i64 = 3600;

/// 指示メモから Issue を作る処理を1つずつにする。同時に押されても Issue は1つにする。
static NOTE_ISSUES: Mutex<()> = Mutex::new(());

/// 比べられる形にしたオリジンと、パス。
struct PageUrl {
    origin: String,
    path: String,
}

/// 持ち主のない画面の文脈。画面は選ぶボタンを出さない。
fn no_owner() -> PickContext {
    PickContext {
        project: None,
        project_name: None,
        destinations: Vec::new(),
    }
}

/// `http`・`https` の URL を読む。オリジンは、ブラウザの `Origin` と同じ形（小文字、既定の
/// ポートは省く）にする。
fn parse_url(url: &str) -> Option<PageUrl> {
    let without_fragment = url.split('#').next().unwrap_or_default();
    let uri: Uri = without_fragment.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let host = uri.host()?.to_ascii_lowercase();
    let origin = match uri.port_u16() {
        Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
        _ => format!("{scheme}://{host}"),
    };
    Some(PageUrl {
        origin,
        path: uri.path().to_owned(),
    })
}

/// URL のオリジン（`Origin` ヘッダーと同じ形）。`http`・`https` でなければ `None`。
pub(crate) fn url_origin(url: &str) -> Option<String> {
    parse_url(url).map(|url| url.origin)
}

/// パスの先頭が当てはまるか。区切りの単位で比べる（`/app` は `/application` に当てはまらない）。
fn path_matches(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || prefix.ends_with('/') || rest.starts_with('/'))
}

/// 当てはまれば、当てはめ方の細かさ（大きいほうを選ぶ）。オリジンも指定した `Url` は、パスの長さに
/// よらず `DeckWeb` より先にする。
fn specificity(page: &PageMatch, url: &PageUrl) -> Option<(bool, usize)> {
    match page {
        PageMatch::DeckWeb => url
            .path
            .starts_with(DECK_WEB_PREFIX)
            .then_some((false, DECK_WEB_PREFIX.len())),
        PageMatch::Url(page) => (page.origin == url.origin
            && path_matches(&url.path, &page.path_prefix))
        .then_some((true, page.path_prefix.len())),
    }
}

fn pages(config: &ModConfig) -> &[PageMatch] {
    match config {
        ModConfig::UiPick(config) => &config.pages,
    }
}

/// 保存する形にする。オリジンは [`parse_url`] の形にそろえ、同じ条件を見つけられるようにする。
fn checked_config(config: ModConfig) -> Result<ModConfig, ApiError> {
    let ModConfig::UiPick(config) = config;
    let mut seen = HashSet::new();
    let mut pages = Vec::with_capacity(config.pages.len());
    for page in config.pages {
        let page = match page {
            PageMatch::DeckWeb => PageMatch::DeckWeb,
            PageMatch::Url(page) => {
                let after_scheme = page.origin.split_once("://").map_or("", |(_, rest)| rest);
                let origin = parse_url(&page.origin)
                    .filter(|_| !after_scheme.contains(['/', '?', '#', '@']))
                    .ok_or_else(|| {
                        invalid(format!(
                            "オリジンは http://host:port の形にする（末尾の / は付けない）：{}",
                            page.origin
                        ))
                    })?
                    .origin;
                if !page.path_prefix.starts_with('/') || page.path_prefix.contains(['?', '#']) {
                    return Err(invalid(format!(
                        "パスの先頭は / で始め、? と # を含めない：{}",
                        page.path_prefix
                    )));
                }
                PageMatch::Url(UrlPageMatch {
                    origin,
                    path_prefix: page.path_prefix,
                })
            }
        };
        if !seen.insert(page.clone()) {
            return Err(conflict("同じ画面の指定が2つある"));
        }
        pages.push(page);
    }
    Ok(ModConfig::UiPick(UiPickConfig { pages }))
}

/// 送り先（dot か Track の作業セッション）に届ける文。クライアントは整形しない（Duet に貼る写しも
/// 同じ文を使う）。
/// 指示メモから作った Issue の本文に入れる印。作成の応答が失われても、これで見つける。
fn issue_marker(id: &UiNoteId) -> String {
    format!("<!-- project-deck-ui-note: {} -->", id.0)
}

/// 指示メモから作る Issue の題と本文。本文は dot に送る文と同じで、画像は Deck に残る。
/// トークンなしで通した要求（mod の画面）に返す指示メモ。送れなかった理由は、決まった文の
/// ほかは伏せる。保存した指示メモはそのままで、トークンのある一覧では元の理由が読める。
pub(crate) fn hide_delivery_error(mut note: UiNote) -> UiNote {
    if let NoteDelivery::Failed(failed) = &mut note.delivery
        && !SHOWN_DELIVERY_ERRORS.contains(&failed.error.as_str())
    {
        eprintln!(
            "deck-service: 指示メモ {} を送れなかった理由を、トークンのない応答では伏せた: {}",
            note.id.0, failed.error
        );
        failed.error = HIDDEN_DELIVERY_ERROR.into();
    }
    note
}

fn issue_text(note: &UiNote) -> (String, String) {
    let first = note
        .text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty());
    let first = first.unwrap_or_default();
    let title = if first.chars().count() <= ISSUE_TITLE_CHARS {
        first.to_owned()
    } else {
        let head: String = first.chars().take(ISSUE_TITLE_CHARS - 1).collect();
        format!("{head}…")
    };
    let mut body = ui_note_prompt(&note.text, &note.pick, Some(&note.id));
    if note.pick.image.is_some() {
        body += "\n\n画像は Deck の指示メモに残っています（Issue には添えていません）。";
    }
    (format!("UI pick：{title}"), body)
}

fn message(note: &UiNote) -> String {
    ui_note_prompt(&note.text, &note.pick, Some(&note.id))
}

fn image_ref(id: PickImageId, image: &PickImage) -> Result<PickImageRef, ApiError> {
    Ok(PickImageRef {
        id,
        media: ReportMedia {
            kind: ReportMediaKind::Image,
            content_type: image.content_type().to_owned(),
            size_bytes: u32::try_from(image.bytes().len()).map_err(internal)?,
            width: image.width(),
            height: image.height(),
        },
    })
}

/// Track の作業セッションのうち、指示メモを送る相手。Deck が持っている（プロセスが動いているか、
/// 止めてあって次の送信で起こせる）作業用のセッションのうち、最後の観測が新しいものを選ぶ。
/// なければ `None` で、新しいセッションは起動しない。もう終わる Codex の会話は選ばない。
fn track_work_session(
    state: &StoredState,
    track: &Track,
    held: &HashSet<SessionId>,
) -> Option<SessionId> {
    let bound = track_session_ids(track, &state.bindings);
    state
        .sessions
        .iter()
        .filter(|s| bound.contains(&s.id) && held.contains(&s.id))
        .filter(|s| s.role == Some(SessionRole::Work) && s.ownership.accepts_send())
        .filter(|s| !is_leaving(s))
        .max_by(|a, b| {
            let seen = |s: &AgentSession| s.observed.as_ref().map(|o| o.at);
            seen(a).cmp(&seen(b)).then_with(|| a.id.cmp(&b.id))
        })
        .map(|s| s.id.clone())
}

/// 企画のしまっていない Track。
fn open_track<'a>(state: &'a StoredState, project: &ProjectId, id: &TrackId) -> Option<&'a Track> {
    state
        .tracks
        .iter()
        .find(|t| &t.id == id && &t.project == project && t.archived_at.is_none())
}

impl Service {
    // ---- mod の設定と画面の持ち主 ----

    /// 有効な mod。今使っている企画のものだけを返す。外した企画の mod の設定は残るので、ここで除かないと、その画面から
    /// トークンなしで bot を起こせる。足し直せば、そのまま戻る（#2166）。
    fn enabled_mods(&self) -> Result<Vec<ProjectMod>, ApiError> {
        let inner = lock(&self.inner);
        let projects = inner.store.state()?.projects;
        let mut mods = inner.store.project_mods()?;
        mods.retain(|m| {
            m.enabled
                && projects.iter().any(|p| p.id == m.project)
                && self.is_project_in_use(&m.project)
        });
        Ok(mods)
    }

    /// URL の画面の持ち主。
    fn pick_owner(&self, url: &str) -> Result<Option<ProjectId>, ApiError> {
        let Some(url) = parse_url(url) else {
            return Ok(None);
        };
        Ok(self
            .enabled_mods()?
            .into_iter()
            .filter_map(|m| {
                let best = pages(&m.config)
                    .iter()
                    .filter_map(|page| specificity(page, &url))
                    .max()?;
                Some((best, m.project))
            })
            // 同じ条件は保存のときに断るので、最も細かいものは1つに決まる。
            .max_by_key(|(best, _)| *best)
            .map(|(_, project)| project))
    }

    /// 企画の有効な mod の画面の指定にあるオリジンか。
    pub(crate) fn pick_origin_allowed(
        &self,
        project: &ProjectId,
        origin: &str,
    ) -> Result<bool, ApiError> {
        if self.is_preview_origin(origin) {
            return Ok(false);
        }
        Ok(self.enabled_mods()?.iter().any(|m| {
            &m.project == project
                && pages(&m.config)
                    .iter()
                    .any(|page| matches!(page, PageMatch::Url(page) if page.origin == origin))
        }))
    }

    /// 別のオリジンの画面に CORS を開けるオリジンか。どれかの企画の有効な mod の画面の
    /// 指定にあるもの。書き込みを通すかは、ルートごとに [`Self::pick_origin_allowed`] などで決める。
    pub(crate) fn pick_cors_origin(&self, origin: &str) -> Result<bool, ApiError> {
        if self.is_preview_origin(origin) {
            return Ok(false);
        }
        Ok(self.enabled_mods()?.iter().any(|m| {
            pages(&m.config)
                .iter()
                .any(|page| matches!(page, PageMatch::Url(page) if page.origin == origin))
        }))
    }

    /// 送り直しを許すオリジンか。指示を出した画面と同じで、指示メモの企画の mod にあるもの。
    pub(crate) fn pick_resend_origin_allowed(
        &self,
        id: &UiNoteId,
        origin: &str,
    ) -> Result<bool, ApiError> {
        let Some(note) = lock(&self.inner).store.ui_note(id)? else {
            return Ok(false);
        };
        Ok(url_origin(&note.pick.page.url).as_deref() == Some(origin)
            && self.pick_origin_allowed(&note.project, origin)?)
    }

    /// 企画の mod の画面から来た要求のオリジン `origin` を、今も許すか。通したのは本文を待つ前なので、その間に企画を外したか
    /// mod を無効にしていれば断る（#2394）。Deck の画面からの要求は `None` で、何も見ない。
    fn recheck_pick_origin(
        &self,
        origin: Option<&str>,
        allowed: impl FnOnce(&str) -> Result<bool, ApiError>,
    ) -> Result<(), ApiError> {
        match origin {
            Some(origin) if !allowed(origin)? => Err(api_error(
                ApiErrorKind::Forbidden,
                "この画面の企画は、今は使っていないか、画面の指定が変わっている",
            )),
            _ => Ok(()),
        }
    }

    /// `GET /v2/ui-pick/context`。
    pub fn pick_context(&self, url: &str) -> Result<PickContext, ApiError> {
        match self.pick_owner(url)? {
            Some(owner) => self.owner_context(owner),
            None => Ok(no_owner()),
        }
    }

    /// トークンなしで mod の画面から聞かれた `GET /v2/ui-pick/context`（#108）。持ち主の企画の
    /// 有効な mod が `origin` を画面の指定に持つときだけ答え、ほかは持ち主なしにする（Deck の Web の
    /// 指定だけで当てはまった別の企画の名前を見せない）。返すのは、もとから画面が使う企画、その名前、
    /// 送り先だけ。
    pub(crate) fn pick_context_for_origin(
        &self,
        url: &str,
        origin: &str,
    ) -> Result<PickContext, ApiError> {
        match self.pick_owner(url)? {
            Some(owner) if self.pick_origin_allowed(&owner, origin)? => self.owner_context(owner),
            _ => Ok(no_owner()),
        }
    }

    /// 持ち主の企画の名前と送り先。
    fn owner_context(&self, owner: ProjectId) -> Result<PickContext, ApiError> {
        let held = self.held_session_set();
        let inner = lock(&self.inner);
        let summary = stored_project(&inner, &owner)?;
        let project_name = summary.name.clone();
        let handing_off = inner.handing_off.contains(&coordinator_id(&owner));
        let mut destinations = vec![DestinationOption {
            channel: ChannelRef::Project(owner.clone()),
            label: dot_name(Some(&owner), Some(&summary)),
            unavailable: handing_off
                .then(|| "引き継ぎの途中です。終わってから送り直してください".into()),
        }];
        // dot の次に、送れる Track を最近更新した順に、送れない Track をその後に並べる。
        let state = inner.store.state()?;
        let mut tracks: Vec<(&Track, bool)> = state
            .tracks
            .iter()
            .filter(|t| t.project == owner && t.archived_at.is_none())
            .map(|t| (t, track_work_session(&state, t, &held).is_some()))
            .collect();
        tracks.sort_by(|(a, a_ok), (b, b_ok)| {
            b_ok.cmp(a_ok)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
        destinations.extend(tracks.into_iter().map(|(track, ok)| DestinationOption {
            channel: ChannelRef::Track(track.id.clone()),
            label: format!("Track「{}」の作業セッション", track.title),
            unavailable: (!ok).then(|| NO_WORK_SESSION.into()),
        }));
        Ok(PickContext {
            destinations,
            project: Some(owner),
            project_name: Some(project_name),
        })
    }

    /// `GET /v2/projects/{project}/mods`。
    pub fn project_mods(&self, project: &ProjectId) -> Result<ProjectModList, ApiError> {
        let inner = lock(&self.inner);
        stored_project(&inner, project)?;
        let mut mods = inner.store.project_mods()?;
        mods.retain(|m| &m.project == project);
        Ok(ProjectModList {
            project: project.clone(),
            mods,
        })
    }

    /// `POST /v2/projects/{project}/mods`。ほかの有効な mod と同じ画面の指定は断る。
    pub fn set_project_mod(
        &self,
        project: &ProjectId,
        request: SetProjectModRequest,
    ) -> Result<ProjectMod, ApiError> {
        let config = checked_config(request.config)?;
        let mut inner = lock(&self.inner);
        stored_project(&inner, project)?;
        if request.enabled {
            let projects = inner.store.state()?.projects;
            let taken = inner.store.project_mods()?.into_iter().find(|other| {
                other.enabled
                    && &other.project != project
                    && projects.iter().any(|p| p.id == other.project)
                    && pages(&other.config)
                        .iter()
                        .any(|page| pages(&config).contains(page))
            });
            if let Some(other) = taken {
                return Err(conflict(format!(
                    "同じ画面の指定を企画 {} が使っている",
                    other.project
                )));
            }
        }
        let saved = ProjectMod {
            project: project.clone(),
            enabled: request.enabled,
            config,
            updated_at: self.clock.now(),
        };
        inner.store.put_project_mod(&saved)?;
        Ok(saved)
    }

    // ---- 画像 ----

    /// `POST /v2/projects/{project}/ui-pick-images`。
    pub fn upload_pick_image(
        &self,
        project: &ProjectId,
        query: PickImageUploadQuery,
        content_type: &str,
        bytes: &[u8],
        origin: Option<&str>,
    ) -> Result<PickImageRef, ApiError> {
        // 画像の展開は時間がかかるので、ロックを取る前に確かめる。
        let image = PickImage::check(content_type, bytes.to_vec())
            .map_err(|error| invalid(error.to_string()))?;
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let content = (content_type, bytes.len(), hasher.finish());
        let print = Self::fingerprint(UiPickRoute::UploadPickImage, &project.0, &content);
        let _writes = lock(&self.runtime);
        self.recheck_pick_origin(origin, |origin| self.pick_origin_allowed(project, origin))?;
        stored_project(&lock(&self.inner), project)?;
        let (uploaded, _) = self.once(&query.idempotency_key, print, || {
            let id = PickImageId(self.new_pick_id("pi", &query.idempotency_key));
            self.pick_images.put(&id.0, &image).map_err(internal)?;
            Ok((image_ref(id, &image)?, Vec::new()))
        })?;
        Ok(uploaded)
    }

    /// `GET /v2/ui-pick-images/{image}`。
    pub fn pick_image(&self, id: &PickImageId) -> Result<PickImage, ApiError> {
        self.pick_images
            .get(&id.0)
            .map_err(internal)?
            .ok_or_else(|| not_found(format!("画像 {}", id.0)))
    }

    // ---- 指示メモ ----

    /// `GET /v2/projects/{project}/ui-notes`。
    pub fn ui_notes(&self, project: &ProjectId) -> Result<UiNotePage, ApiError> {
        let inner = lock(&self.inner);
        stored_project(&inner, project)?;
        Ok(UiNotePage {
            project: project.clone(),
            notes: inner.store.ui_notes(project)?,
        })
    }

    /// `POST /v2/projects/{project}/ui-notes`。保存して送り先へ送る。送れなくても指示メモは残り、
    /// 理由を [`UiNote::delivery`] に入れて返す。
    pub fn create_ui_note(
        &self,
        project: &ProjectId,
        request: CreateUiNoteRequest,
    ) -> Result<UiNote, ApiError> {
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(UiPickRoute::CreateUiNote, &project.0, &request);
        let (id, duplicate) = self.once(&request.idempotency_key, print, || {
            let note = self.new_ui_note(project, &request)?;
            lock(&self.inner).store.put_ui_note(&note)?;
            Ok((note.id, Vec::new()))
        })?;
        // 鍵を記録してから送るので、再送では送らない。
        if !duplicate {
            self.deliver_ui_note(runtime.as_mut(), &id)?;
        }
        self.stored_ui_note(&id)
    }

    /// `POST /v2/ui-notes/{note}/resend`。
    pub fn resend_ui_note(
        &self,
        id: &UiNoteId,
        request: ResendUiNoteRequest,
        origin: Option<&str>,
    ) -> Result<UiNote, ApiError> {
        let mut runtime = lock(&self.runtime);
        self.recheck_pick_origin(origin, |origin| self.pick_resend_origin_allowed(id, origin))?;
        let print = Self::fingerprint(UiPickRoute::ResendUiNote, &id.0, &request);
        let (_, duplicate) = self.once(&request.idempotency_key, print, || {
            let note = self.stored_ui_note(id)?;
            if !matches!(note.delivery, NoteDelivery::Failed(_)) {
                return Err(conflict("送れた指示メモは送り直さない"));
            }
            Ok((note.id, Vec::new()))
        })?;
        if !duplicate {
            self.deliver_ui_note(runtime.as_mut(), id)?;
        }
        self.stored_ui_note(id)
    }

    /// `POST /v2/ui-notes/{note}/issue`。指示メモから企画のリポジトリに Issue を作り、指示メモに
    /// 残す。作ってあればそれを返す。前の作成の応答が失われていても、本文の印で見つけて引き取る。
    pub fn create_ui_note_issue(
        &self,
        id: &UiNoteId,
        request: CreateUiNoteIssueRequest,
        origin: Option<&str>,
    ) -> Result<UiNote, ApiError> {
        let print = Self::fingerprint(UiPickRoute::CreateUiNoteIssue, &id.0, &request);
        self.once(&request.idempotency_key, print, || {
            let note = self.stored_ui_note(id)?;
            Ok((note.id, Vec::new()))
        })?;
        let _one_at_a_time = NOTE_ISSUES.lock().unwrap_or_else(PoisonError::into_inner);
        self.recheck_pick_origin(origin, |origin| self.pick_resend_origin_allowed(id, origin))?;
        let mut note = self.stored_ui_note(id)?;
        if note.issue.is_some() {
            return Ok(note);
        }
        let target = self
            .issues
            .target(&note.project, None)
            .map_err(|reason| invalid(format!("{NOTE_ISSUE_NO_TARGET}: {reason}")))?;
        let marker = issue_marker(&note.id);
        let since =
            Timestamp::from_unix_secs(note.created_at.unix_secs() - ISSUE_SEARCH_MARGIN_SECS)
                .ok_or_else(|| internal("Issue を探す起点の時刻が範囲外"))?;
        let found = self
            .issues
            .find_issue(&target.repo, &marker, since)
            .map_err(upstream)?;
        let issue = match found {
            Some(issue) => issue,
            None => {
                let (title, body) = issue_text(&note);
                self.issues
                    .create_issue(&target.repo, &title, &format!("{body}\n\n{marker}\n"))
                    .map_err(upstream)?
            }
        };
        note.issue = Some(issue);
        lock(&self.inner).store.put_ui_note(&note)?;
        Ok(note)
    }

    fn stored_ui_note(&self, id: &UiNoteId) -> Result<UiNote, ApiError> {
        lock(&self.inner)
            .store
            .ui_note(id)?
            .ok_or_else(|| not_found(format!("指示メモ {}", id.0)))
    }

    fn new_pick_id(&self, prefix: &str, key: &IdempotencyKey) -> String {
        let random = RandomState::new().hash_one(&key.0 as &str);
        format!("{prefix}{:x}-{random:016x}", self.clock.now().unix_secs())
    }

    /// 要求を確かめて、送る前の指示メモを作る。
    fn new_ui_note(
        &self,
        project: &ProjectId,
        request: &CreateUiNoteRequest,
    ) -> Result<UiNote, ApiError> {
        stored_project(&lock(&self.inner), project)?;
        let mut pick = request.pick.clone();
        if pick.elements.is_empty() || pick.elements.len() > MAX_PICK_ELEMENTS {
            return Err(invalid(format!(
                "要素は 1 から {MAX_PICK_ELEMENTS} 個にする"
            )));
        }
        let longer = |text: &str, max: usize| text.chars().count() > max;
        for element in &pick.elements {
            if longer(&element.text, MAX_PICK_TEXT_CHARS) {
                return Err(invalid(format!(
                    "要素の文字は {MAX_PICK_TEXT_CHARS} 文字までにする"
                )));
            }
            if longer(&element.selector, MAX_PICK_SELECTOR_CHARS) {
                return Err(invalid(format!(
                    "セレクタは {MAX_PICK_SELECTOR_CHARS} 文字までにする"
                )));
            }
        }
        if request.text.trim().is_empty() {
            return Err(invalid("指示が空"));
        }
        if longer(&request.text, MAX_UI_NOTE_TEXT_CHARS) {
            return Err(invalid(format!(
                "指示は {MAX_UI_NOTE_TEXT_CHARS} 文字までにする"
            )));
        }
        match &request.destination {
            ChannelRef::Project(id) if id == project => {}
            ChannelRef::Project(_) => {
                return Err(invalid("送り先は画面の持ち主の企画の bot か Track にする"));
            }
            ChannelRef::Track(id) => {
                let state = lock(&self.inner).store.state()?;
                if open_track(&state, project, id).is_none() {
                    return Err(invalid(
                        "送り先の Track が、画面の持ち主の企画のしまっていない Track ではない",
                    ));
                }
            }
        }
        if self.pick_owner(&pick.page.url)?.as_ref() != Some(project) {
            return Err(invalid("この画面の持ち主は、指定した企画ではない"));
        }
        if let Some(image) = &pick.image {
            let stored = self
                .pick_images
                .get(&image.id.0)
                .map_err(internal)?
                .ok_or_else(|| invalid("添える画像が見つからない"))?;
            // 種類と大きさは、要求の値ではなく保存した画像から入れる。
            pick.image = Some(image_ref(image.id.clone(), &stored)?);
        }
        Ok(UiNote {
            id: UiNoteId(self.new_pick_id("un", &request.idempotency_key)),
            project: project.clone(),
            text: request.text.clone(),
            pick,
            destination: request.destination.clone(),
            created_at: self.clock.now(),
            delivery: NoteDelivery::Failed(NoteFailed {
                error: UNRECORDED.into(),
            }),
            issue: None,
        })
    }

    /// 保存した指示メモを送り、結果を書く。`runtime` のロックを持ったまま呼ぶ。
    fn deliver_ui_note(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &UiNoteId,
    ) -> Result<(), ApiError> {
        let mut note = self.stored_ui_note(id)?;
        note.delivery = match self.send_ui_note(runtime, &note) {
            Ok(sent) => NoteDelivery::Sent(sent),
            Err(error) => NoteDelivery::Failed(NoteFailed {
                error: error.message,
            }),
        };
        lock(&self.inner).store.put_ui_note(&note)?;
        Ok(())
    }

    fn send_ui_note(
        &self,
        runtime: &mut dyn AgentRuntime,
        note: &UiNote,
    ) -> Result<NoteSent, ApiError> {
        let images = match &note.pick.image {
            None => Vec::new(),
            Some(image) => {
                let stored = self.pick_image(&image.id)?;
                vec![ImageInput {
                    media_type: stored.content_type().to_owned(),
                    bytes: stored.bytes().to_vec(),
                }]
            }
        };
        match &note.destination {
            ChannelRef::Project(_) => {
                let coordinator = self.ensure_project_coordinator(&note.project)?;
                let sent = self.send_to_dot(runtime, &coordinator, &message(note), &images)?;
                Ok(NoteSent {
                    session: sent.session,
                    turn_id: sent.outcome.turn_id,
                    queued: sent.outcome.queued,
                })
            }
            ChannelRef::Track(id) => {
                // 送るたびに選び直す（送り直しでは、そのときに動いているセッションへ送る）。
                self.pump_locked(runtime);
                let held: HashSet<SessionId> = held_sessions(runtime).into_iter().collect();
                let session = {
                    let state = lock(&self.inner).store.state()?;
                    let track = open_track(&state, &note.project, id)
                        .ok_or_else(|| conflict(TRACK_GONE))?;
                    track_work_session(&state, track, &held)
                        .ok_or_else(|| conflict(NO_WORK_SESSION))?
                };
                if self.owned_session(&session)?.provider == Provider::Codex {
                    if !images.is_empty() {
                        return Err(conflict(NO_IMAGES));
                    }
                    let text = message(note);
                    let outcome = self.send_note_to_codex(runtime, &session, &text)?;
                    return Ok(NoteSent {
                        session,
                        turn_id: outcome.turn_id,
                        queued: outcome.queued,
                    });
                }
                // 作業フォルダの worktree をチェックポイントへ戻している間は送らない。
                self.ensure_not_restoring(&session)?;
                // ドレインの間は渡さずにためる。画像は順番待ちに入らないので断る。
                if self.draining() {
                    if !images.is_empty() {
                        return Err(super::draining_refusal());
                    }
                    let target = deck_store::QueueTarget::Session(session.clone());
                    let outcome = self.hold_while_draining(target, &message(note))?;
                    return Ok(NoteSent {
                        session,
                        turn_id: outcome.turn_id,
                        queued: outcome.queued,
                    });
                }
                let sent = self.send_noting(runtime, &session, &message(note), &images);
                // 失敗しても、起こした分の出来事と状態を保存する。
                self.pump_locked(runtime);
                let outcome = sent.map_err(agent_error)?;
                Ok(NoteSent {
                    session,
                    turn_id: outcome.turn_id,
                    queued: outcome.queued,
                })
            }
        }
    }

    /// Deck が持っているセッション（止めてあるものも含む）。
    fn held_session_set(&self) -> HashSet<SessionId> {
        held_sessions(lock(&self.runtime).as_ref())
            .into_iter()
            .collect()
    }
}
