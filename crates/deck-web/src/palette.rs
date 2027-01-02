//! コマンドパレット（Cmd+K / Ctrl+K、#162）のうち、ブラウザなしで試せる部分。
//!
//! どの画面からでも開ける1つの入口で、画面の行き先、企画の看板、開いている判断待ち、Track・Issue・
//! 書類（「探す」と同じ照合、[`crate::search`]）をまとめて探し、Enter で跳ぶ。端末に読み込み済みの
//! 状態だけを使う。
//!
//! 跳ばずにその場で済ませる操作（#501、[`Act`]）：判断待ちには → か Tab で選択肢を出して 1〜9 で答え、
//! Track には → か Tab で隣の列を出して移す（看板の左右のボタンと同じ）。定型文は、開く前に書いていた
//! 欄へ差し込む。「判断待ちを順にさばく」では j/k で次・前、1〜9 で答える。答える・移すのは今ある
//! api（判断待ちの答え、Track の列）だけで、答えは判断待ちの画面と同じく少しのあいだ取り消せる。
//!
//! 語が空のときは、行き先、判断待ち（上から [`EMPTY_ATTENTION`] 件）、Active の企画を出す。語があると
//! きは、名前に語を含む行き先・企画・判断待ちと、「探す」の結果を出す。まとまりの順は、行き先、企画、
//! 判断待ち、Track・Issue・書類。

use deck_api::{AttentionId, AttentionItem, Column, StateSnapshot, Timestamp, TrackId};

use crate::answer::{answers_in_one_tap, ask_or_label, needs_second_press, shows_live_question};
use crate::cards::{adjacent_columns, column_label};

use crate::deck::is_active;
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
    Snippet,
    Found(HitKind),
}

impl Kind {
    /// まとまりの見出し。
    pub fn label(self) -> &'static str {
        match self {
            Kind::Page => "行き先",
            Kind::Project => "企画の看板",
            Kind::Attention => "判断待ち",
            Kind::Snippet => "定型文",
            Kind::Found(kind) => kind.label(),
        }
    }

    /// 画面の `data-ui-key` に使う名前。
    pub fn key(self) -> &'static str {
        match self {
            Kind::Page => "page",
            Kind::Project => "project",
            Kind::Attention => "attention",
            Kind::Snippet => "snippet",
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
    /// 跳ばずにその場で済ませる操作。
    pub act: Option<Act>,
}

/// 跳ばずにその場で済ませる操作。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Act {
    /// 判断待ちに答える（→ か Tab で選択肢を出す）。
    Answer(AttentionId),
    /// Track を隣の列へ移す（→ か Tab で移す先を出す）。
    Move(TrackId),
    /// 定型文を、開く前に書いていた欄へ差し込む（Enter）。
    Snippet(String),
    /// 判断待ちを順にさばく（Enter で入る）。
    Triage,
}

impl Act {
    /// → か Tab で選ぶ先を出す操作か（定型文とさばくは Enter で済ませる）。
    pub fn opens_choices(&self) -> bool {
        matches!(self, Act::Answer(_) | Act::Move(_))
    }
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

/// 「判断待ちを順にさばく」の名前と、照合に使う別の呼び方。
const TRIAGE: (&str, &str) = ("判断待ちを順にさばく", "triage j k 答える 回答");

/// パレットに出すまとまり。`attention` は一覧に出す判断待ち（スヌーズ中を除き、並べたもの）。
/// `snippets` は差し込める定型文（開く前に書いていた欄がなければ空）。語が空のときは出さない。
/// 出すものがない種類は入れない。
pub fn groups(
    snapshot: &StateSnapshot,
    attention: &[&AttentionItem],
    snippets: &[String],
    raw: &str,
) -> Vec<Group> {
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
            act: None,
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
                is_active(snapshot, p)
            } else {
                matches(&query, &[&p.name, &p.id.0])
            }
        })
        .map(|p| Entry {
            title: p.name.clone(),
            number: None,
            detail: (!is_active(snapshot, p)).then(|| "非アクティブ".to_owned()),
            column: None,
            href: route::works_href(&p.id),
            act: None,
        })
        .collect();

    let mut asks: Vec<Entry> = attention
        .iter()
        // 出す文で探す。正式パックの対象（`display.explained`、#246）は、今の問いを出さず種類の名前だけに
        // するので、問いの文では見つからない（問いは、開いたカードが見せた版から描く）。
        .map(|item| (item, ask_or_label(item, "")))
        .filter(|(_, title)| blank || matches(&query, &[title]))
        .map(|(item, title)| Entry {
            title,
            number: item.work.as_ref().map(|w| w.issue.0),
            detail: item.work.as_ref().map(|w| project_name(&w.project)),
            column: None,
            href: route::attention_href(&item.id),
            act: Some(Act::Answer(item.id.clone())),
        })
        .collect();
    if blank {
        asks.truncate(EMPTY_ATTENTION);
    }
    // 2件以上あれば、順にさばく入口を判断待ちの頭に置く。
    if attention.len() > 1 && matches(&query, &[TRIAGE.0, TRIAGE.1]) {
        asks.insert(
            0,
            Entry {
                title: TRIAGE.0.to_owned(),
                number: None,
                detail: Some(format!("{} 件", attention.len())),
                column: None,
                href: route::ATTENTION_HREF.to_owned(),
                act: Some(Act::Triage),
            },
        );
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
        out.push(Group {
            kind: Kind::Snippet,
            entries: snippets
                .iter()
                .filter(|item| matches(&query, &[item, "定型文 snippet"]))
                .map(|item| Entry {
                    title: item.clone(),
                    number: None,
                    detail: Some("差し込む".to_owned()),
                    column: None,
                    href: route::QUICK_REPLIES_HREF.to_owned(),
                    act: Some(Act::Snippet(item.clone())),
                })
                .collect(),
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
                        act: hit.track.map(Act::Move),
                    })
                    .collect(),
            }
        }));
    }
    out.retain(|group| !group.entries.is_empty());
    out
}

/// → か Tab で出す、選ぶ先の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// 番号のキー（1〜9）で選ぶときの番号。10 番目からは矢印で選ぶ。
    pub key: Option<u32>,
    pub label: String,
    /// 推奨の案か。
    pub recommended: bool,
    pub pick: Pick,
}

/// 選んだときにすること。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// 判断待ちに `index` 番目の肢で答える。
    Answer {
        id: AttentionId,
        index: u32,
        label: String,
        ask: String,
    },
    /// Track を `to` の列へ移す。
    Move { track: TrackId, to: Column },
    /// 画面を開く（1タップで答えない判断待ちは、その画面で答える）。
    Open(String),
}

/// 選ぶ先の一覧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    /// 何について選ぶか（判断待ちの問い、Track の名前）。
    pub title: String,
    /// 添える1行（今の列など）。
    pub note: Option<String>,
    pub items: Vec<Choice>,
}

/// `act` の選ぶ先。判断待ちや Track がもう無ければ `None`（閉じた・消えた）。
///
/// 判断待ちは、判断待ちの画面で1タップで答えるもの（[`answers_in_one_tap`]）だけをここで答え、ほか
/// （複数選択、文章、権限の確認）は「開いて答える」だけにする。Track は看板の左右のボタンと同じく
/// 隣の列だけに移す。
pub fn choices(snapshot: &StateSnapshot, act: &Act, now: Timestamp) -> Option<Choices> {
    match act {
        Act::Answer(id) => {
            let item = snapshot.attention.iter().find(|a| &a.id == id)?;
            Some(answer_choices(item, now))
        }
        Act::Move(track) => {
            let card = snapshot.tracks.iter().find(|c| &c.track.id == track)?;
            let from = card.track.column;
            let (left, right) = adjacent_columns(from);
            let items: Vec<Choice> = [
                left.map(|to| (to, format!("← {} に戻す", column_label(to)))),
                right.map(|to| (to, format!("{} に進める →", column_label(to)))),
            ]
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(at, (to, label))| Choice {
                key: Some(at as u32 + 1),
                label,
                recommended: false,
                pick: Pick::Move {
                    track: track.clone(),
                    to,
                },
            })
            .collect();
            Some(Choices {
                title: card.track.title.clone(),
                note: Some(format!("いまは {}", column_label(from))),
                items,
            })
        }
        Act::Snippet(_) | Act::Triage => None,
    }
}

/// 判断待ち1件の選ぶ先。正式パックの対象は、見せた版を付けて答えるので、ここでは答えず「開いて答える」
/// だけにする（選択肢の文も出さない）。戻せない判断（#268）は、戻し方を読んでもう一度押して決めるので、ここでは
/// 答えず「開いて答える」だけにする。
pub fn answer_choices(item: &AttentionItem, now: Timestamp) -> Choices {
    let open = Choice {
        key: None,
        label: "開いて答える".to_owned(),
        recommended: false,
        pick: Pick::Open(route::attention_href(&item.id)),
    };
    if !shows_live_question(item) {
        // 「順にさばく」では番号の欄が出ないので、題で見分けられるように付ける。
        let origin = item
            .work
            .as_ref()
            .map(|w| format!("・#{}", w.issue.0))
            .unwrap_or_default();
        return Choices {
            title: ask_or_label(item, &origin),
            note: Some(
                "見せた内容と答えを残す質問です。開いて、内容を確かめてから答えます。".to_owned(),
            ),
            items: vec![open],
        };
    }
    if needs_second_press(item, now) {
        return Choices {
            title: item.ask.clone(),
            note: Some("戻せない判断です。開いて、戻せないことを確かめてから答えます。".to_owned()),
            items: vec![open],
        };
    }
    if !answers_in_one_tap(item) {
        return Choices {
            title: item.ask.clone(),
            note: Some("ここでは答えられない判断待ちです。開いて答えます。".to_owned()),
            items: vec![open],
        };
    }
    let mut items: Vec<Choice> = item
        .options
        .iter()
        .enumerate()
        .map(|(at, label)| {
            let index = at as u32;
            Choice {
                key: (index < 9).then_some(index + 1),
                label: label.clone(),
                recommended: item.recommended == Some(index),
                pick: Pick::Answer {
                    id: item.id.clone(),
                    index,
                    label: label.clone(),
                    ask: item.ask.clone(),
                },
            }
        })
        .collect();
    items.push(open);
    Choices {
        title: item.ask.clone(),
        note: None,
        items,
    }
}

/// 番号のキー（1〜9）なら、その番号。
pub fn digit(key: &str) -> Option<u32> {
    match key.as_bytes() {
        [d @ b'1'..=b'9'] => Some(u32::from(d - b'0')),
        _ => None,
    }
}

/// 番号のキーで選ぶ先。
pub fn by_digit<'a>(choices: &'a Choices, key: &str) -> Option<&'a Choice> {
    let number = digit(key)?;
    choices.items.iter().find(|c| c.key == Some(number))
}

/// 「順にさばく」で、今の位置から `forward` なら次、でなければ前へ動いた位置（端で止まる）。
pub fn triage_step(at: usize, len: usize, forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let at = at.min(len - 1);
    if forward {
        (at + 1).min(len - 1)
    } else {
        at.saturating_sub(1)
    }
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
        AttentionDisplay, AttentionKind, AttentionStatus, IssueNumber, ProjectId, ProjectSummary,
        RepoRef, Rev, TimeoutDefault, Timestamp, Track, TrackCard, WorkRef,
    };

    use super::*;

    fn now() -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000).unwrap()
    }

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
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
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
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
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
        let groups = groups(&state, &shown, &[], "  ");
        assert_eq!(kinds(&groups), [Kind::Page, Kind::Attention, Kind::Project]);
        assert_eq!(groups[0].entries.len(), PAGES.len());
        // 頭に「順にさばく」、続けて判断待ちを上から決まった数だけ。
        assert_eq!(groups[1].entries.len(), EMPTY_ATTENTION + 1);
        assert_eq!(groups[1].entries[0].act, Some(Act::Triage));
        assert_eq!(groups[1].entries[0].detail.as_deref(), Some("7 件"));
        assert_eq!(groups[1].entries[1].number, Some(7));
        assert_eq!(groups[1].entries[1].detail.as_deref(), Some("ProjectDeck"));
        assert_eq!(groups[1].entries[1].href, "#/attention/a0");
        assert_eq!(
            groups[1].entries[1].act,
            Some(Act::Answer(AttentionId("a0".into())))
        );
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
        let found = groups(&state, &shown, &[], "attention");
        assert_eq!(found[0].kind, Kind::Page);
        assert_eq!(found[0].entries[0].href, route::ATTENTION_HREF);
        // 全角と半角、大文字と小文字をそろえる。
        let found = groups(&state, &shown, &[], "ci");
        assert_eq!(kinds(&found), [Kind::Attention]);
        // 非アクティブの企画も、名前で探せば出す。
        let found = groups(&state, &shown, &[], "古い");
        assert_eq!(kinds(&found), [Kind::Project]);
        assert_eq!(found[0].entries[0].detail.as_deref(), Some("非アクティブ"));
        assert_eq!(
            found[0].entries[0].href,
            route::works_href(&ProjectId("q".into()))
        );
        // 語がすべて含まれるものだけ。
        assert!(groups(&state, &shown, &[], "判断 なし").is_empty());
    }

    fn one_tap(
        mut item: AttentionItem,
        options: &[&str],
        recommended: Option<u32>,
    ) -> AttentionItem {
        item.options = options.iter().map(|o| (*o).to_owned()).collect();
        item.recommended = recommended;
        item.display = Some(AttentionDisplay {
            kind_label: "質問".into(),
            title: item.ask.clone(),
            recommendation: None,
            permission_input: None,
            answer_summary: None,
            can_remember: false,
            one_tap: true,
            can_edit: false,
            impact: None,
            missing: Vec::new(),
            explained: None,
        });
        item
    }

    fn track(id: &str, title: &str, column: Column) -> TrackCard {
        TrackCard::unobserved(Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: title.into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        })
    }

    #[test]
    fn snippets_show_only_for_a_query_and_tracks_carry_a_move() {
        let mut state = snapshot();
        state.tracks = vec![track("t1", "検索の画面", Column::Todo)];
        let snippets = vec!["了解です".to_owned(), "あとで見ます".to_owned()];
        // 語が空のときは定型文を出さない（行き先と判断待ちを先に）。
        assert!(!kinds(&groups(&state, &[], &snippets, "")).contains(&Kind::Snippet));
        let found = groups(&state, &[], &snippets, "了解");
        assert_eq!(kinds(&found), [Kind::Snippet]);
        assert_eq!(
            found[0].entries[0].act,
            Some(Act::Snippet("了解です".into()))
        );
        let found = groups(&state, &[], &snippets, "検索の");
        let track_entry = ordered(&found).find(|e| e.title == "検索の画面").unwrap();
        assert_eq!(track_entry.act, Some(Act::Move(TrackId("t1".into()))));
    }

    #[test]
    fn choices_answer_in_one_tap_or_move_to_a_neighbour_column() {
        let mut state = snapshot();
        state.attention = vec![
            one_tap(ask("a", "どれにしますか"), &["A 案", "B 案"], Some(1)),
            ask("b", "文章で答える問い"),
        ];
        state.tracks = vec![track("t1", "検索の画面", Column::Todo)];

        let answer = choices(&state, &Act::Answer(AttentionId("a".into())), now()).unwrap();
        let labels: Vec<&str> = answer.items.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["A 案", "B 案", "開いて答える"]);
        assert!(answer.items[1].recommended);
        assert_eq!(
            by_digit(&answer, "2").map(|c| &c.pick),
            Some(&Pick::Answer {
                id: AttentionId("a".into()),
                index: 1,
                label: "B 案".into(),
                ask: "どれにしますか".into(),
            })
        );
        assert!(by_digit(&answer, "3").is_none());
        assert!(by_digit(&answer, "x").is_none());

        // 1タップで答えない判断待ちは、開いて答えるだけ。
        let text = choices(&state, &Act::Answer(AttentionId("b".into())), now()).unwrap();
        assert_eq!(text.items.len(), 1);
        assert_eq!(text.items[0].pick, Pick::Open("#/attention/b".into()));

        // Track は隣の列だけ。
        let moves = choices(&state, &Act::Move(TrackId("t1".into())), now()).unwrap();
        let picks: Vec<&Pick> = moves.items.iter().map(|c| &c.pick).collect();
        assert_eq!(
            picks,
            [
                &Pick::Move {
                    track: TrackId("t1".into()),
                    to: Column::Idea
                },
                &Pick::Move {
                    track: TrackId("t1".into()),
                    to: Column::InProgress
                },
            ]
        );

        // 閉じた判断待ち、消えた Track は出さない。
        assert!(choices(&state, &Act::Answer(AttentionId("z".into())), now()).is_none());
        assert!(choices(&state, &Act::Move(TrackId("z".into())), now()).is_none());
    }

    #[test]
    fn irreversible_choices_open_instead_of_answering() {
        let mut item = one_tap(ask("a", "送りますか"), &["送る", "やめる"], Some(0));
        item.reversal = Some(deck_api::ReversalPlan {
            reversibility: deck_api::Reversibility::Irreversible,
            how: Some("相手に訂正を送る".into()),
            until: None,
        });
        let picked = answer_choices(&item, now());
        assert_eq!(picked.items.len(), 1);
        assert_eq!(picked.items[0].pick, Pick::Open("#/attention/a".into()));
        // すぐ戻せる判断は今までどおり1タップで答える
        item.reversal.as_mut().unwrap().reversibility = deck_api::Reversibility::Instant;
        assert_eq!(answer_choices(&item, now()).items.len(), 3);
    }

    /// 判断待ちに、正式パックの印（`display.explained`）を付ける。
    fn marked(mut item: AttentionItem, explained: Option<bool>) -> AttentionItem {
        item.display.as_mut().unwrap().explained = explained;
        item
    }

    /// 対象外：印が `false`、印がない、`display` ごとない前の版の応答。
    fn not_explained(item: &AttentionItem) -> [AttentionItem; 3] {
        let mut old = item.clone();
        old.display = None;
        [
            marked(item.clone(), Some(false)),
            marked(item.clone(), None),
            old,
        ]
    }

    #[test]
    fn an_explained_question_is_listed_by_its_kind_and_is_not_found_by_its_live_text() {
        let state = snapshot();
        let item = one_tap(ask("a", "どれにしますか"), &["A 案", "B 案"], Some(1));
        let titles = |item: &AttentionItem, query: &str| -> Vec<String> {
            groups(&state, &[item], &[], query)
                .iter()
                .filter(|g| g.kind == Kind::Attention)
                .flat_map(|g| g.entries.iter().map(|e| e.title.clone()))
                .collect()
        };
        let explained = marked(item.clone(), Some(true));
        assert_eq!(titles(&explained, ""), ["質問"]);
        assert_eq!(titles(&explained, "質問"), ["質問"]);
        assert!(titles(&explained, "どれに").is_empty());
        for ordinary in not_explained(&item) {
            assert_eq!(titles(&ordinary, ""), ["どれにしますか"]);
            assert_eq!(titles(&ordinary, "どれに"), ["どれにしますか"]);
        }
    }

    #[test]
    fn an_explained_question_is_opened_instead_of_answered_and_shows_no_live_text() {
        let item = one_tap(ask("a", "どれにしますか"), &["A 案", "B 案"], Some(1));
        let mut explained = marked(item.clone(), Some(true));
        let picked = answer_choices(&explained, now());
        assert_eq!(picked.title, "質問・#7");
        assert_eq!(picked.items.len(), 1);
        assert_eq!(picked.items[0].pick, Pick::Open("#/attention/a".into()));
        assert!(!format!("{picked:?}").contains("どれにしますか"));
        assert!(!format!("{picked:?}").contains("A 案"));
        // 戻せない判断でも、対象の質問なら問いを出さない。
        explained.reversal = Some(deck_api::ReversalPlan {
            reversibility: deck_api::Reversibility::Irreversible,
            how: Some("相手に訂正を送る".into()),
            until: None,
        });
        assert_eq!(answer_choices(&explained, now()).title, "質問・#7");
        // 対象の質問どうしは、作業の番号で見分けられる。
        explained.work.as_mut().unwrap().issue = IssueNumber(8);
        assert_eq!(answer_choices(&explained, now()).title, "質問・#8");

        // 対象外は従来どおり、その場で答える。`display` のない前の版は、開いて答える。
        let [off, unmarked, old] = not_explained(&item);
        for ordinary in [&off, &unmarked] {
            let picked = answer_choices(ordinary, now());
            assert_eq!(picked.title, "どれにしますか");
            assert_eq!(picked.items.len(), 3);
        }
        let picked = answer_choices(&old, now());
        assert_eq!(picked.title, "どれにしますか");
        assert_eq!(picked.items.len(), 1);
    }

    #[test]
    fn triage_steps_stop_at_the_ends() {
        assert_eq!(triage_step(0, 3, true), 1);
        assert_eq!(triage_step(2, 3, true), 2);
        assert_eq!(triage_step(0, 3, false), 0);
        // 答えて一覧が縮んだら、端に寄せる。
        assert_eq!(triage_step(5, 3, false), 1);
        assert_eq!(triage_step(0, 0, true), 0);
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
