//! 画面の行き先（URL の `#` 以降）と、API のパスの組み立て。ブラウザなしで試験できる。
//!
//! 画面の切り替えは `#/…` で行う。サービスは `/web/` の `index.html` だけを配ればよく、
//! 戻るボタンとホーム画面からの再起動でも、同じ画面に戻れる。

use deck_api::{
    AttentionId, IssueNumber, ProjectId, RepoRef, Route, SessionId, ThreadId, TrackId, WorkRef,
    percent_encode,
};

/// 画面。上のタブ（Deck・Issue と PR・判断待ち）は deck-ui の `/` と同じ分け方にする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// 企画の一覧（Deck の上の層）。
    Home,
    /// 企画の作業を列に並べた看板（Deck の下の層）。
    Works(ProjectId),
    /// 読む作業を選ぶ一覧（Issue と PR）。
    Reading,
    /// 作業1件の Issue と PR。
    Work(WorkRef),
    /// 判断待ち。
    Attention,
    /// 判断待ち1件を開いた判断待ちの画面（通知から開く）。
    AttentionItem(AttentionId),
    /// エージェントのモデルと推論の強さ。
    Models,
    /// 企画のスレッドの一覧。
    Threads(ProjectId),
    /// スレッド1件と、その投稿。
    Thread(ThreadId),
    /// 企画をまたいだ Agent の一覧。
    Agents,
    /// Claude のセッションの会話。
    Session(SessionId),
    /// Idea を残し、Issue にする。企画から開いたときは、その企画を作成先の既定にする。
    Ideas(Option<ProjectId>),
    /// Idea の画面を、一言の入力欄に焦点を置いて開く（#73）。ホーム画面のショートカットと、
    /// ホーム画面に置いたこの URL のアイコンから開く。中身は全体の Idea の画面と同じ。
    NewIdea,
    /// 全体の流れ（企画をまたぐ出来事の時系列）。
    Timeline,
    /// 企画を足す（#419）。ホームの見出しと、左の欄の「企画」の ＋ から開く。
    NewProject,
    /// 企画の設定（アイコンの変更など）。上の帯の歯車から開く。
    ProjectSettings(ProjectId),
    /// 企画の dot との会話。
    Dot(ProjectId),
    /// 企画の「動き」（出来事のマインドマップ）。
    Activity(ProjectId),
    /// 企画の「進捗」（履歴をチャットの形で出す）。
    History(ProjectId),
    /// サービスの PC の稼働状況。
    Load,
    /// 判断待ちの通知（ntfy）の設定（#355）。その他から開く。
    Notifications,
    /// 企画の「書類」（Deck の Vault）。カードから開いたときは、その Track を先に出す。
    Docs(ProjectId, Option<TrackId>),
    /// 探す（Track・Issue・書類の題と番号）。その他から開く。
    Search,
    /// 定型文（入力欄の「挿入」に並べる短い返事）を書き換える。その他と「挿入」から開く。
    QuickReplies,
    /// 表示の速さ（操作ごとの p95 と目標、#243）。その他から開く。
    Perf,
    /// 検索の質（場所ごとの 0件率・開いた率と、その前の期間との比べ、#218）。その他から開く。
    SearchStats,
}

/// 上のタブ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Deck,
    Reading,
    Attention,
    Agents,
    Ideas,
    Timeline,
    Models,
    Load,
    Notifications,
    Search,
    QuickReplies,
    Perf,
    SearchStats,
}

impl Page {
    /// 画面が属するタブ。スレッドは企画から開くので Deck に入れる。
    pub fn tab(&self) -> Tab {
        match self {
            Page::Home
            | Page::Works(_)
            | Page::Threads(_)
            | Page::Thread(_)
            | Page::Session(_)
            | Page::ProjectSettings(_)
            | Page::Dot(_)
            | Page::Activity(_)
            | Page::History(_)
            | Page::Docs(..)
            | Page::NewProject => Tab::Deck,
            Page::Reading | Page::Work(_) => Tab::Reading,
            Page::Attention | Page::AttentionItem(_) => Tab::Attention,
            Page::Agents => Tab::Agents,
            Page::Ideas(_) | Page::NewIdea => Tab::Ideas,
            Page::Timeline => Tab::Timeline,
            Page::Models => Tab::Models,
            Page::Load => Tab::Load,
            Page::Notifications => Tab::Notifications,
            Page::Search => Tab::Search,
            Page::QuickReplies => Tab::QuickReplies,
            Page::Perf => Tab::Perf,
            Page::SearchStats => Tab::SearchStats,
        }
    }

    /// 画面が属する企画。上の帯で、選んでいる企画の入口を開くのに使う。
    pub fn project(&self) -> Option<&ProjectId> {
        match self {
            Page::Works(project)
            | Page::Threads(project)
            | Page::ProjectSettings(project)
            | Page::Dot(project)
            | Page::Activity(project)
            | Page::History(project)
            | Page::Docs(project, _) => Some(project),
            Page::Ideas(project) => project.as_ref(),
            Page::Work(work) => Some(&work.project),
            Page::Home
            | Page::Reading
            | Page::Attention
            | Page::AttentionItem(_)
            | Page::Agents
            | Page::Models
            | Page::Thread(_)
            | Page::Session(_)
            | Page::Timeline
            | Page::Load
            | Page::Notifications
            | Page::Search
            | Page::NewIdea
            | Page::QuickReplies
            | Page::Perf
            | Page::SearchStats
            | Page::NewProject => None,
        }
    }

    /// チャットの右に、全体の流れと判断待ちの欄を並べる画面。会話を置く画面だけにする。
    pub fn shows_side_rail(&self) -> bool {
        matches!(self, Page::Session(_) | Page::Dot(_) | Page::Thread(_))
    }
}

/// `location.hash`（`#/projects/…/threads` など）を画面にする。読めないものは一覧に戻す。
pub fn parse(hash: &str) -> Page {
    let path = hash.trim_start_matches('#').trim_start_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    let page = match parts.as_slice() {
        ["projects", project] => decode(project).map(|id| Page::Works(ProjectId(id))),
        ["projects", project, "threads"] => decode(project).map(|id| Page::Threads(ProjectId(id))),
        ["projects", project, "settings"] => {
            decode(project).map(|id| Page::ProjectSettings(ProjectId(id)))
        }
        ["projects", project, "dot"] => decode(project).map(|id| Page::Dot(ProjectId(id))),
        ["projects", project, "activity"] => {
            decode(project).map(|id| Page::Activity(ProjectId(id)))
        }
        ["projects", project, "history"] => decode(project).map(|id| Page::History(ProjectId(id))),
        ["projects", project, "docs"] => decode(project).map(|id| Page::Docs(ProjectId(id), None)),
        ["projects", project, "docs", "tracks", track] => (|| {
            Some(Page::Docs(
                ProjectId(decode(project)?),
                Some(TrackId(decode(track)?)),
            ))
        })(),
        ["threads", thread] => decode(thread).map(|id| Page::Thread(ThreadId(id))),
        ["sessions", session] | ["sessions", session, APP_PART | TERMINAL_PART] => {
            decode(session).map(|id| Page::Session(SessionId(id)))
        }
        ["reading"] => Some(Page::Reading),
        ["reading", project, owner, repo, issue] => (|| {
            Some(Page::Work(WorkRef {
                project: ProjectId(decode(project)?),
                repo: RepoRef {
                    owner: decode(owner)?,
                    name: decode(repo)?,
                },
                issue: IssueNumber(issue.parse().ok()?),
            }))
        })(),
        ["attention"] => Some(Page::Attention),
        ["attention", item] => decode(item).map(|id| Page::AttentionItem(AttentionId(id))),
        ["agents"] => Some(Page::Agents),
        ["ideas"] => Some(Page::Ideas(None)),
        ["ideas", "new"] => Some(Page::NewIdea),
        ["projects", project, "ideas"] => {
            decode(project).map(|id| Page::Ideas(Some(ProjectId(id))))
        }
        ["timeline"] => Some(Page::Timeline),
        ["models"] => Some(Page::Models),
        ["load"] => Some(Page::Load),
        ["notifications"] => Some(Page::Notifications),
        ["search"] => Some(Page::Search),
        ["quick-replies"] => Some(Page::QuickReplies),
        ["new-project"] => Some(Page::NewProject),
        ["perf"] => Some(Page::Perf),
        ["search-stats"] => Some(Page::SearchStats),
        _ => None,
    };
    page.unwrap_or(Page::Home)
}

/// 企画の作業の看板への `href`。
pub fn works_href(project: &ProjectId) -> String {
    format!("#/projects/{}", percent_encode(&project.0))
}

/// 作業の Issue と PR を読む画面への `href`。
pub fn work_href(work: &WorkRef) -> String {
    format!(
        "#/reading/{}/{}/{}/{}",
        percent_encode(&work.project.0),
        percent_encode(&work.repo.owner),
        percent_encode(&work.repo.name),
        work.issue.0
    )
}

/// 判断待ち1件への `href`。通知（ntfy）の押した先にも使う。
pub fn attention_href(item: &AttentionId) -> String {
    format!("#/attention/{}", percent_encode(&item.0))
}

/// セッションの会話への `href`。
pub fn session_href(session: &SessionId) -> String {
    format!("#/sessions/{}", percent_encode(&session.0))
}

/// セッションの画面を「アプリを見る」（作っているアプリ、#102）で開く `href` の終わり。
const APP_PART: &str = "app";

/// セッションの画面を「アプリを見る」で開く `href`。画面は [`session_href`] と同じ [`Page::Session`] で、
/// 初めに出すものだけが違う（[`opens_app`]）。
pub fn session_app_href(session: &SessionId) -> String {
    format!("{}/{APP_PART}", session_href(session))
}

/// `location.hash` が、`session` の画面を「アプリを見る」で開くものか。
pub fn opens_app(hash: &str, session: &SessionId) -> bool {
    hash == session_app_href(session)
}

/// セッションの画面を「ターミナル」（#170）で開く `href` の終わり。
const TERMINAL_PART: &str = "terminal";

/// セッションの画面を「ターミナル」で開く `href`（[`session_app_href`] と同じ形）。
pub fn session_terminal_href(session: &SessionId) -> String {
    format!("{}/{TERMINAL_PART}", session_href(session))
}

/// `location.hash` が、`session` の画面を「ターミナル」で開くものか。
pub fn opens_terminal(hash: &str, session: &SessionId) -> bool {
    hash == session_terminal_href(session)
}

/// `location.hash` が、`session` の画面のものか（初めに出すものは問わない）。
pub fn is_session(hash: &str, session: &SessionId) -> bool {
    matches!(parse(hash), Page::Session(open) if open == *session)
}

pub const HOME_HREF: &str = "#/";
pub const READING_HREF: &str = "#/reading";
pub const ATTENTION_HREF: &str = "#/attention";
pub const AGENTS_HREF: &str = "#/agents";
pub const IDEAS_HREF: &str = "#/ideas";
/// 一言の入力欄に焦点を置いて開く Idea の画面。manifest.webmanifest の shortcuts と docs/settings.md の
/// ホーム画面の手順にも同じ値を書いている（変えるときは一緒に変える）。
pub const NEW_IDEA_HREF: &str = "#/ideas/new";
pub const TIMELINE_HREF: &str = "#/timeline";
pub const MODELS_HREF: &str = "#/models";
pub const LOAD_HREF: &str = "#/load";
pub const NOTIFICATIONS_HREF: &str = "#/notifications";
pub const SEARCH_HREF: &str = "#/search";
pub const QUICK_REPLIES_HREF: &str = "#/quick-replies";
pub const NEW_PROJECT_HREF: &str = "#/new-project";
pub const PERF_HREF: &str = "#/perf";
pub const SEARCH_STATS_HREF: &str = "#/search-stats";

/// 企画から開く Idea の画面への `href`。
pub fn project_ideas_href(project: &ProjectId) -> String {
    format!("#/projects/{}/ideas", percent_encode(&project.0))
}

/// 企画のスレッドの一覧への `href`。
pub fn threads_href(project: &ProjectId) -> String {
    format!("#/projects/{}/threads", percent_encode(&project.0))
}

/// 企画の設定への `href`。
pub fn settings_href(project: &ProjectId) -> String {
    format!("#/projects/{}/settings", percent_encode(&project.0))
}

/// 企画の dot への `href`。
pub fn dot_href(project: &ProjectId) -> String {
    format!("#/projects/{}/dot", percent_encode(&project.0))
}

/// 企画の「動き」への `href`。
pub fn activity_href(project: &ProjectId) -> String {
    format!("#/projects/{}/activity", percent_encode(&project.0))
}

/// 企画の「進捗」（履歴）への `href`。
pub fn history_href(project: &ProjectId) -> String {
    format!("#/projects/{}/history", percent_encode(&project.0))
}

/// 企画の「書類」への `href`。`track` を渡すと、その Track の書類を先に出す。
pub fn docs_href(project: &ProjectId, track: Option<&TrackId>) -> String {
    match track {
        Some(track) => format!(
            "#/projects/{}/docs/tracks/{}",
            percent_encode(&project.0),
            percent_encode(&track.0)
        ),
        None => format!("#/projects/{}/docs", percent_encode(&project.0)),
    }
}

/// スレッドへの `href`。
pub fn thread_href(thread: &ThreadId) -> String {
    format!("#/threads/{}", percent_encode(&thread.0))
}

/// ルートのパスの `{…}` を、出てくる順に `params` で置き換える。値はパーセント符号にする。
pub fn api_path(route: impl Into<Route>, params: &[&str]) -> String {
    let template = route.into().path();
    let mut out = String::with_capacity(template.len());
    let mut values = params.iter();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find('}')
            .map_or(rest.len(), |offset| start + offset + 1);
        out.push_str(&percent_encode(values.next().copied().unwrap_or_default()));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// [`percent_encode`] の逆。壊れた符号や UTF-8 でない並びは `None`。
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use deck_api::{StateRoute, ThreadRoute};

    use super::*;

    #[test]
    fn parses_pages_and_falls_back_to_home() {
        assert_eq!(parse(""), Page::Home);
        assert_eq!(parse("#/"), Page::Home);
        assert_eq!(
            parse("#/projects/PD-1/threads"),
            Page::Threads(ProjectId("PD-1".into()))
        );
        assert_eq!(
            parse("#/threads/th1-ab"),
            Page::Thread(ThreadId("th1-ab".into()))
        );
        assert_eq!(
            parse("#/projects/PD-1"),
            Page::Works(ProjectId("PD-1".into()))
        );
        assert_eq!(parse("#/reading"), Page::Reading);
        assert_eq!(parse("#/attention"), Page::Attention);
        assert_eq!(parse("#/agents"), Page::Agents);
        assert_eq!(parse(LOAD_HREF), Page::Load);
        assert_eq!(Page::Load.tab(), Tab::Load);
        assert_eq!(parse(NOTIFICATIONS_HREF), Page::Notifications);
        assert_eq!(Page::Notifications.tab(), Tab::Notifications);
        assert_eq!(Page::Notifications.project(), None);
        assert_eq!(parse(SEARCH_HREF), Page::Search);
        assert_eq!(Page::Search.tab(), Tab::Search);
        assert_eq!(parse(QUICK_REPLIES_HREF), Page::QuickReplies);
        assert_eq!(Page::QuickReplies.tab(), Tab::QuickReplies);
        assert_eq!(Page::QuickReplies.project(), None);
        assert_eq!(parse(PERF_HREF), Page::Perf);
        assert_eq!(Page::Perf.tab(), Tab::Perf);
        assert_eq!(Page::Perf.project(), None);
        assert_eq!(parse(SEARCH_STATS_HREF), Page::SearchStats);
        assert_eq!(parse(NEW_PROJECT_HREF), Page::NewProject);
        assert_eq!(Page::NewProject.tab(), Tab::Deck);
        assert_eq!(Page::SearchStats.tab(), Tab::SearchStats);
        assert_eq!(Page::SearchStats.project(), None);
        assert_eq!(Page::Search.project(), None);
        assert_eq!(parse("#/reading/PD-1/o/r/x"), Page::Home);
        assert_eq!(parse("#/threads/%ZZ"), Page::Home);
        assert_eq!(parse("#/unknown/x"), Page::Home);
    }

    #[test]
    fn only_the_app_link_of_the_same_session_opens_the_app() {
        let session = SessionId("app".into());
        assert!(opens_app(&session_app_href(&session), &session));
        assert!(!opens_app(&session_href(&session), &session));
        assert!(!opens_app(
            &session_app_href(&session),
            &SessionId("s".into())
        ));
        assert!(!opens_app("#/projects/app", &session));
        let terminal = session_terminal_href(&session);
        assert!(opens_terminal(&terminal, &session) && is_session(&terminal, &session));
        assert!(!opens_app(&terminal, &session));
        assert!(!opens_terminal(&session_app_href(&session), &session));
        assert!(is_session(&session_app_href(&session), &session));
        assert!(!is_session("", &session));
    }

    #[test]
    fn hrefs_round_trip_through_parse() {
        let project = ProjectId("企画 1/2".into());
        assert_eq!(
            parse(&threads_href(&project)),
            Page::Threads(project.clone())
        );
        let thread = ThreadId("th1".into());
        assert_eq!(thread_href(&thread), "#/threads/th1");
        assert_eq!(parse(&thread_href(&thread)), Page::Thread(thread));
        assert_eq!(parse(&works_href(&project)), Page::Works(project.clone()));
        let session = SessionId("a b".into());
        assert_eq!(
            parse(&session_href(&session)),
            Page::Session(session.clone())
        );
        assert_eq!(session_app_href(&session), "#/sessions/a%20b/app");
        assert_eq!(
            parse(&session_app_href(&session)),
            Page::Session(session.clone())
        );
        assert_eq!(parse("#/sessions/a/other"), Page::Home);
        let work = WorkRef {
            project: project.clone(),
            repo: RepoRef {
                owner: "o w".into(),
                name: "r".into(),
            },
            issue: IssueNumber(12),
        };
        assert_eq!(parse(&work_href(&work)), Page::Work(work.clone()));
        assert_eq!(Page::Work(work).tab(), Tab::Reading);
        assert_eq!(parse(ATTENTION_HREF).tab(), Tab::Attention);
        let item = AttentionId("perm:s 1/2".into());
        assert_eq!(
            parse(&attention_href(&item)),
            Page::AttentionItem(item.clone())
        );
        assert_eq!(Page::AttentionItem(item).tab(), Tab::Attention);
        assert_eq!(parse(READING_HREF), Page::Reading);
        assert_eq!(parse(IDEAS_HREF), Page::Ideas(None));
        assert_eq!(parse(NEW_IDEA_HREF), Page::NewIdea);
        assert_eq!(Page::NewIdea.tab(), Tab::Ideas);
        assert_eq!(Page::NewIdea.project(), None);
        let project = ProjectId("a/b".into());
        let page = parse(&project_ideas_href(&project));
        assert_eq!(page, Page::Ideas(Some(project.clone())));
        assert_eq!(page.project(), Some(&project));
        assert_eq!(parse(IDEAS_HREF).tab(), Tab::Ideas);
        assert_eq!(parse(HOME_HREF), Page::Home);
        assert_eq!(parse(AGENTS_HREF), Page::Agents);
        assert_eq!(Page::Agents.tab(), Tab::Agents);
        assert_eq!(parse(TIMELINE_HREF), Page::Timeline);
        assert_eq!(Page::Timeline.tab(), Tab::Timeline);
        assert_eq!(parse(MODELS_HREF), Page::Models);
        let settings = parse(&settings_href(&project));
        assert_eq!(settings, Page::ProjectSettings(project.clone()));
        assert_eq!(settings.project(), Some(&project));
        let dot = parse(&dot_href(&project));
        assert_eq!(dot, Page::Dot(project.clone()));
        assert_eq!(dot.tab(), Tab::Deck);
        let activity = parse(&activity_href(&project));
        assert_eq!(activity, Page::Activity(project.clone()));
        assert_eq!(activity.tab(), Tab::Deck);
        assert_eq!(activity.project(), Some(&project));
        let history = parse(&history_href(&project));
        assert_eq!(history, Page::History(project.clone()));
        assert_eq!(history.tab(), Tab::Deck);
        assert_eq!(history.project(), Some(&project));
        assert_eq!(Page::Home.project(), None);
        let docs = parse(&docs_href(&project, None));
        assert_eq!(docs, Page::Docs(project.clone(), None));
        assert_eq!(docs.tab(), Tab::Deck);
        assert_eq!(docs.project(), Some(&project));
        let track = TrackId("t 1/2".into());
        assert_eq!(
            parse(&docs_href(&project, Some(&track))),
            Page::Docs(project.clone(), Some(track))
        );
    }

    #[test]
    fn the_home_screen_shortcut_opens_the_idea_input() {
        // manifest の URL は manifest（`/web/manifest.webmanifest`）からの相対で、`/web/` の下を指す。
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../manifest.webmanifest")).unwrap();
        assert_eq!(manifest["scope"], "./");
        let shortcut = &manifest["shortcuts"][0];
        assert_eq!(shortcut["url"], format!("./{NEW_IDEA_HREF}"));
        assert_eq!(shortcut["name"], "Idea を残す");
        assert_eq!(parse(NEW_IDEA_HREF), Page::NewIdea);
    }

    #[test]
    fn old_orca_links_open_home() {
        assert_eq!(parse("#/orca"), Page::Home);
        assert_eq!(
            parse("#/orca/agents/00000000-0000-4000-8000-00000000abcd"),
            Page::Home
        );
    }

    #[test]
    fn side_rail_is_only_beside_chats() {
        let project = ProjectId("PD-1".into());
        assert!(Page::Session(SessionId("s".into())).shows_side_rail());
        assert!(Page::Dot(project.clone()).shows_side_rail());
        assert!(Page::Thread(ThreadId("th1".into())).shows_side_rail());
        assert!(!Page::Home.shows_side_rail());
        assert!(!Page::Works(project).shows_side_rail());
        assert!(!Page::Attention.shows_side_rail());
        assert!(!Page::Timeline.shows_side_rail());
    }

    #[test]
    fn fills_placeholders_in_order_and_encodes() {
        assert_eq!(
            api_path(ThreadRoute::ListThreads, &["PD-1"]),
            "/v2/projects/PD-1/threads"
        );
        assert_eq!(
            api_path(ThreadRoute::ConfirmThreadPostDraft, &["tp1-a/b"]),
            "/v2/thread-posts/tp1-a%2Fb/draft/confirm"
        );
        assert_eq!(api_path(StateRoute::GetState, &[]), "/v2/state");
    }
}
