//! コマンドパレット（Cmd+K / Ctrl+K、#162）のうち、ブラウザなしで試せる部分。
//!
//! どの画面からでも開ける1つの入口で、画面の行き先、企画の看板、開いている判断待ち、Track・Issue・
//! 書類（「探す」と同じ照合、[`crate::search`]）をまとめて探し、Enter で跳ぶ。端末に読み込み済みの
//! 状態だけを使い、API は呼ばない（書き込みはしない。Track の移動や判断待ちの回答は跳んだ先の画面で行う）。
//!
//! 語が空のときは、行き先、判断待ち（上から [`EMPTY_ATTENTION`] 件）、Active の企画を出す。語があると
//! きは、名前に語を含む行き先・企画・判断待ちと、「探す」の結果を出す。まとまりの順は、行き先、企画、
//! 判断待ち、Track・Issue・書類。

use deck_api::{AttentionItem, Column, StateSnapshot};

use crate::route;
use crate::search::{self, HitKind, normalize};

/// 語が空のときに出す判断待ちの数。
pub const EMPTY_ATTENTION: usize = 5;
/// 「探す」の結果から出す数。
pub const SEARCH_LIMIT: usize = 20;

/// まとまりの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Page,
    Project,
    Attention,
    Found(HitKind),
}

impl Kind {
    /// まとまりの見出し。
    pub fn label(self) -> &'static str {
        match self {
            Kind::Page => "行き先",
            Kind::Project => "企画の看板",
            Kind::Attention => "判断待ち",
            Kind::Found(kind) => kind.label(),
        }
    }

    /// 画面の `data-ui-key` に使う名前。
    pub fn key(self) -> &'static str {
        match self {
            Kind::Page => "page",
            Kind::Project => "project",
            Kind::Attention => "attention",
            Kind::Found(kind) => kind.key(),
        }
    }
}

/// 1行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Entry {
    pub title: String,
    /// 番号（Issue・Track）。
    pub number: Option<u32>,
    /// 添える1行（企画の名前など）。
    pub detail: Option<String>,
    /// 列の色（Track・Issue）。
    pub column: Option<Column>,
    /// 選んだときに開く画面。
    pub href: String,
}

/// 種類ごとのまとまり。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Group {
    pub kind: Kind,
    pub entries: Vec<Entry>,
}

/// 画面の行き先：出す名前、照合にも使う別の呼び方、`href`。
const PAGES: &[(&str, &str, &str)] = &[
    ("Deck（企画の一覧）", "home ホーム 企画", route::HOME_HREF),
    ("判断待ち", "attention 回答 質問", route::ATTENTION_HREF),
    ("Idea", "ideas アイデア", route::IDEAS_HREF),
    (
        "Idea を書く",
        "new idea 新しい アイデア",
        route::NEW_IDEA_HREF,
    ),
    ("全体の流れ", "timeline タイムライン", route::TIMELINE_HREF),
    (
        "Agent",
        "agents セッション エージェント",
        route::AGENTS_HREF,
    ),
    ("探す", "search 検索", route::SEARCH_HREF),
    ("Issue と PR", "reading 読む", route::READING_HREF),
    ("モデルと推論", "models", route::MODELS_HREF),
    ("稼働状況", "load 端末", route::LOAD_HREF),
    ("通知", "notifications", route::NOTIFICATIONS_HREF),
    ("定型文", "quick replies", route::QUICK_REPLIES_HREF),
];

/// 語（そろえたもの）がどれかの名前に含まれるか。空の語はすべてに合う。
fn matches(query: &str, names: &[&str]) -> bool {
    query.is_empty()
        || query
            .split(' ')
            .all(|word| names.iter().any(|name| normalize(name).contains(word)))
}

/// パレットに出すまとまり。`attention` は一覧に出す判断待ち（スヌーズ中を除き、並べたもの）。
/// 出すものがない種類は入れない。
pub fn groups(snapshot: &StateSnapshot, attention: &[&AttentionItem], raw: &str) -> Vec<Group> {
    let query = normalize(raw);
    let blank = query.is_empty();
    let project_name = |id: &deck_api::ProjectId| {
        snapshot
            .projects
            .iter()
            .find(|p| &p.id == id)
            .map_or_else(|| id.0.clone(), |p| p.name.clone())
    };
    let mut out = Vec::new();

    let pages: Vec<Entry> = PAGES
        .iter()
        .filter(|(name, alias, _)| matches(&query, &[name, alias]))
        .map(|(name, _, href)| Entry {
            title: (*name).to_owned(),
            number: None,
            detail: None,
            column: None,
            href: (*href).to_owned(),
        })
        .collect();
    out.push(Group {
        kind: Kind::Page,
        entries: pages,
    });

    let projects: Vec<Entry> = snapshot
        .projects
        .iter()
        .filter(|p| {
            if blank {
                p.active
            } else {
                matches(&query, &[&p.name, &p.id.0])
            }
        })
        .map(|p| Entry {
            title: p.name.clone(),
            number: None,
            detail: (!p.active).then(|| "非アクティブ".to_owned()),
            column: None,
            href: route::works_href(&p.id),
        })
        .collect();

    let mut asks: Vec<Entry> = attention
        .iter()
        .filter(|item| blank || matches(&query, &[&item.ask]))
        .map(|item| Entry {
            title: item.ask.clone(),
            number: item.work.as_ref().map(|w| w.issue.0),
            detail: item.work.as_ref().map(|w| project_name(&w.project)),
            column: None,
            href: route::attention_href(&item.id),
        })
        .collect();
    if blank {
        asks.truncate(EMPTY_ATTENTION);
    }

    // 語が空のときは、判断待ちを企画より先に出す（いま答えるものを上に）。
    if blank {
        out.push(Group {
            kind: Kind::Attention,
            entries: asks,
        });
        out.push(Group {
            kind: Kind::Project,
            entries: projects,
        });
    } else {
        out.push(Group {
            kind: Kind::Project,
            entries: projects,
        });
        out.push(Group {
            kind: Kind::Attention,
            entries: asks,
        });
        let found = search::search(snapshot, raw, SEARCH_LIMIT);
        out.extend(found.groups.into_iter().map(|group| {
            Group {
                kind: Kind::Found(group.kind),
                entries: group
                    .hits
                    .into_iter()
                    .map(|hit| Entry {
                        title: hit.title,
                        number: hit.number,
                        detail: Some(match hit.detail {
                            Some(detail) => format!("{}・{detail}", hit.project),
                            None => hit.project,
                        }),
                        column: hit.column,
                        href: hit.href,
                    })
                    .collect(),
            }
        }));
    }
    out.retain(|group| !group.entries.is_empty());
    out
}

/// パレットを開くキーか（Cmd+K / Ctrl+K）。Shift や Alt と一緒のときは開かない。
pub fn opens(key: &str, meta: bool, ctrl: bool, shift: bool, alt: bool) -> bool {
    (meta || ctrl) && !shift && !alt && key.eq_ignore_ascii_case("k")
}

/// 上から順に並べた1行ずつ（矢印のキーで選ぶ順）。
pub fn ordered(groups: &[Group]) -> impl Iterator<Item = &Entry> {
    groups.iter().flat_map(|g| g.entries.iter())
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, AttentionKind, AttentionStatus, IssueNumber, ProjectId, ProjectSummary,
        RepoRef, Rev, TimeoutDefault, Timestamp, WorkRef,
    };

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_000).unwrap()
    }

    fn project(id: &str, name: &str, active: bool) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId(id.into()),
            name: name.into(),
            column: Column::InProgress,
            active,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }
    }

    fn ask(id: &str, text: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Question,
            status: AttentionStatus::Open,
            ask: text.into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: Some(WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(7),
            }),
            session: None,
            permission: None,
            answer: None,
            created_at: at(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            display: None,
        }
    }

    fn snapshot() -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(),
            projects: vec![
                project("p", "ProjectDeck", true),
                project("q", "古い企画", false),
            ],
            works: vec![],
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            tracks: vec![],
            dot_approvals: vec![],
            idea_issue_settings: vec![],
            merge_queue: vec![],
            pr_reviews: vec![],
            said: vec![],
        }
    }

    fn kinds(groups: &[Group]) -> Vec<Kind> {
        groups.iter().map(|g| g.kind).collect()
    }

    #[test]
    fn a_blank_query_lists_pages_then_asks_then_active_projects() {
        let state = snapshot();
        let items: Vec<AttentionItem> = (0..7)
            .map(|n| ask(&format!("a{n}"), "どれにしますか"))
            .collect();
        let shown: Vec<&AttentionItem> = items.iter().collect();
        let groups = groups(&state, &shown, "  ");
        assert_eq!(kinds(&groups), [Kind::Page, Kind::Attention, Kind::Project]);
        assert_eq!(groups[0].entries.len(), PAGES.len());
        assert_eq!(groups[1].entries.len(), EMPTY_ATTENTION);
        assert_eq!(groups[1].entries[0].number, Some(7));
        assert_eq!(groups[1].entries[0].detail.as_deref(), Some("ProjectDeck"));
        assert_eq!(groups[1].entries[0].href, "#/attention/a0");
        // 非アクティブの企画は、語が空のときは出さない。
        let names: Vec<&str> = groups[2].entries.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(names, ["ProjectDeck"]);
    }

    #[test]
    fn a_query_matches_names_aliases_and_width() {
        let state = snapshot();
        let item = ask("a", "ＣＩを直しますか");
        let shown = vec![&item];
        // 別の呼び方（英語）でも行き先に合う。
        let found = groups(&state, &shown, "attention");
        assert_eq!(found[0].kind, Kind::Page);
        assert_eq!(found[0].entries[0].href, route::ATTENTION_HREF);
        // 全角と半角、大文字と小文字をそろえる。
        let found = groups(&state, &shown, "ci");
        assert_eq!(kinds(&found), [Kind::Attention]);
        // 非アクティブの企画も、名前で探せば出す。
        let found = groups(&state, &shown, "古い");
        assert_eq!(kinds(&found), [Kind::Project]);
        assert_eq!(found[0].entries[0].detail.as_deref(), Some("非アクティブ"));
        assert_eq!(
            found[0].entries[0].href,
            route::works_href(&ProjectId("q".into()))
        );
        // 語がすべて含まれるものだけ。
        assert!(groups(&state, &shown, "判断 なし").is_empty());
    }

    #[test]
    fn cmd_or_ctrl_k_opens_the_palette() {
        assert!(opens("k", true, false, false, false));
        assert!(opens("K", false, true, false, false));
        assert!(!opens("k", false, false, false, false));
        assert!(!opens("k", true, false, true, false));
        assert!(!opens("j", true, false, false, false));
    }
}
