//! Agent の一覧と、セッションの画面の見出しに出す文字と色。ブラウザなしで試験できる。
//!
//! 区分、並び、状態はサービス（`GET /v2/agents`）が決めた値をそのまま描く。ここでは並べ替えも、
//! 観測の時刻から鮮度を判定することもしない。

use deck_api::{
    AgentList, AgentRow, AgentSectionKind, AgentSession, BindingTarget, Effort, ExternalSource,
    ProjectId, RestartAction, RestartHandling, SessionId, SessionRole, SessionSaid, SessionState,
    StateSnapshot, Timestamp, Track, TrackItem, UsageTotal, WorkRef, WorkSummary,
};

use crate::cards::{ago, clock, session_class};
use crate::chat::state_label;
use crate::route;

/// 区分1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionView {
    pub name: &'static str,
    /// 見出しの色を選ぶクラス。
    pub class: &'static str,
    pub rows: Vec<RowView>,
}

/// 行1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    /// セッションの識別子。画面の部品の印（`data-ui-key`）に使う。
    pub key: String,
    /// 会話の画面への `href`。
    pub href: String,
    /// 行とバッジの色を選ぶクラス。
    pub class: &'static str,
    /// 「企画名：作業名」。
    pub title: String,
    /// 状態のバッジの文字。
    pub badge: &'static str,
    pub preview: Option<String>,
    /// 作業の番号、用途、モデル、出どころ、観測の時刻を「・」でつないだもの。
    pub meta: String,
    /// 再起動のあと、Deck がこのセッションをどう扱ったかの1行（[`restart_label`]、#491）。
    /// 扱いの記録がないとき、1日より前の扱いのとき、扱いのあとセッションが発言したときは `None`
    /// （[`shown_restart`]）。
    pub restart: Option<String>,
}

/// サービスの一覧を、受け取った順のまま表示の値にする。サービスに届かないあいだ（`offline`）は、
/// 手元に残った前回の状態を事実として出さず、すべて未確認にする。
/// `started` は、セッションの開始の時刻（手元のセッションの値）。一覧の応答には入っていないので引く。
/// `restart` は、出す再起動のあとの扱い（手元のセッションから [`shown_restart`] で選んだもの）。
/// これも一覧の応答には入っていないので引く。
pub fn sections(
    list: &AgentList,
    started: &dyn Fn(&SessionId) -> Option<Timestamp>,
    restart: &dyn Fn(&SessionId) -> Option<RestartHandling>,
    offline: bool,
    now: Timestamp,
    offset: i64,
) -> Vec<SectionView> {
    list.sections
        .iter()
        .map(|section| {
            let (name, class) = section_name(section.kind);
            SectionView {
                name,
                class,
                rows: section
                    .rows
                    .iter()
                    .map(|row| {
                        let mut view = row_view(row, started(&row.session), offline, now, offset);
                        view.restart = restart(&row.session)
                            .map(|handling| restart_label(&handling, now, offset));
                        view
                    })
                    .collect(),
            }
        })
        .collect()
}

fn section_name(kind: AgentSectionKind) -> (&'static str, &'static str) {
    match kind {
        AgentSectionKind::NeedsAction => ("対応が必要", "ses-waiting"),
        AgentSectionKind::Active => ("動いている", "ses-working"),
        AgentSectionKind::Others => ("そのほか", "ses-unknown"),
        AgentSectionKind::Outside => ("Deck の外で開いたもの（読むだけ）", "ses-idle"),
        AgentSectionKind::Finished => ("終了", "ses-done"),
    }
}

fn row_view(
    row: &AgentRow,
    started: Option<Timestamp>,
    offline: bool,
    now: Timestamp,
    offset: i64,
) -> RowView {
    let state = if offline {
        SessionState::Unknown
    } else {
        row.state
    };
    RowView {
        key: row.session.0.clone(),
        href: route::session_href(&row.session),
        class: session_class(Some(state)),
        title: match &row.project {
            Some(project) => format!("{project}：{}", row.title),
            None => row.title.clone(),
        },
        badge: state_label(state),
        preview: row.preview.clone(),
        meta: meta(row, started, now, offset),
        restart: None,
    }
}

fn meta(row: &AgentRow, started: Option<Timestamp>, now: Timestamp, offset: i64) -> String {
    let role = row.role.map(|role| match role {
        SessionRole::Chat => "会話用",
        SessionRole::Work => "作業用",
        SessionRole::Coordinator => "bot",
    });
    let effort = row.effort.map(Effort::as_str);
    let outside = row.outside.map(|source| match source {
        ExternalSource::AgentsCli => "Deck の外（agents の一覧）",
        ExternalSource::Hook => "Deck の外（hooks）",
        ExternalSource::Transcript => "Deck の外（会話の記録）",
    });
    // 企画にも作業にも紐づかないセッションは、どこのものでもないと分かるように書く。
    let unbound =
        (row.project.is_none() && row.work.is_none()).then(|| "企画・作業の紐づけなし".to_owned());
    [
        row.work.as_ref().map(|work| format!("#{}", work.issue.0)),
        unbound,
        role.map(str::to_owned),
        row.model.clone(),
        effort.map(str::to_owned),
        outside.map(str::to_owned),
        started.map(|at| started_label(at, now, offset)),
        Some(observed_label(row.observed_at, row.state, now, offset)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("・")
}

/// セッションの開始。Deck が初めて記録した時刻（見つけたセッションなら見つけた時刻）。
pub fn started_label(at: Timestamp, now: Timestamp, offset: i64) -> String {
    format!("開始 {}", clock(at, now, offset))
}

/// 最後の観測を、時刻と「何分前」で出す。サービスが未確認とした行は、いつから観測がないかを言い、
/// 止まったのか観測できていないだけなのかを読み手が見分けられるようにする。鮮度はここで判定しない。
pub fn observed_label(
    observed_at: Option<Timestamp>,
    state: SessionState,
    now: Timestamp,
    offset: i64,
) -> String {
    let Some(at) = observed_at else {
        return "観測なし".to_owned();
    };
    let time = clock(at, now, offset);
    let since = ago(at, now);
    if state == SessionState::Unknown {
        format!("最後の観測 {time}（{since}から観測なし）")
    } else {
        format!("最後の観測 {time}（{since}）")
    }
}

/// セッションの紐づけ先。セッションの画面の見出しに出し、作業へ1回で行けるようにする。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// 企画の ID と名前。
    pub project: Option<(ProjectId, String)>,
    /// 作業（Issue）と、その題名。作業に紐づくか、紐づいた Track に Issue がつながっているとき。
    pub work: Option<(WorkRef, String)>,
}

/// セッションの紐づけ先を、全体の状態から読む。作業への紐づけを優先し、なければ Track、企画の順。
/// サービスの Agent の一覧（`GET /v2/agents`）と同じ選び方にする。
pub fn place_of(state: &StateSnapshot, session: &SessionId) -> Place {
    let targets: Vec<&BindingTarget> = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .map(|b| &b.target)
        .collect();
    let target = targets
        .iter()
        .find(|t| matches!(t, BindingTarget::Work(_)))
        .or_else(|| {
            targets
                .iter()
                .find(|t| matches!(t, BindingTarget::Track(_)))
        })
        .or_else(|| targets.first());
    let (project, work) = match target {
        Some(BindingTarget::Work(work)) => {
            let title = state
                .works
                .iter()
                .find(|w| &w.work == work)
                .map_or_else(String::new, |w| w.title.clone());
            (Some(work.project.clone()), Some((work.clone(), title)))
        }
        Some(BindingTarget::Track(id)) => {
            match state.tracks.iter().find(|card| &card.track.id == id) {
                Some(card) => (
                    Some(card.track.project.clone()),
                    work_of_track(&card.track, &state.works),
                ),
                None => (None, None),
            }
        }
        Some(BindingTarget::Project(id)) => (Some(id.clone()), None),
        None => (None, None),
    };
    let project = project.map(|id| {
        let name = state
            .projects
            .iter()
            .find(|p| p.id == id)
            .map_or_else(|| id.0.clone(), |p| p.name.clone());
        (id, name)
    });
    Place { project, work }
}

/// Track につながった最初の Issue を作業として読む。題名は作業の一覧にあればそれ、なければ Track の題名。
pub fn work_of_track(track: &Track, works: &[WorkSummary]) -> Option<(WorkRef, String)> {
    let issue = track.links.iter().find_map(|link| match &link.item {
        TrackItem::Issue(item) => Some(item),
        _ => None,
    })?;
    let same_repo = |work: &WorkRef| {
        work.repo.owner.eq_ignore_ascii_case(&issue.repo().owner)
            && work.repo.name.eq_ignore_ascii_case(&issue.repo().name)
    };
    let found = works.iter().find(|w| {
        w.work.project == track.project && w.work.issue == issue.number() && same_repo(&w.work)
    });
    Some(match found {
        Some(w) => (w.work.clone(), w.title.clone()),
        None => (
            WorkRef {
                project: track.project.clone(),
                repo: issue.repo().clone(),
                issue: issue.number(),
            },
            track.title.clone(),
        ),
    })
}

/// セッションの画面の見出しの下に並べる事柄：モデル、推論の強さ、端末、最後の観測、使用量。
/// 分からないものは出さない。開始時刻はサービスが持っていないので出さない。
pub fn session_facts(session: &AgentSession, now: Timestamp, offset: i64) -> Vec<String> {
    let observed = match &session.observed {
        Some(observed) => format!("最後の観測 {}", clock(observed.at, now, offset)),
        None => "観測なし".to_owned(),
    };
    [
        session.model.clone(),
        session.effort.map(|e| format!("推論 {}", e.as_str())),
        Some(format!("端末 {}", session.host.0)),
        session.started_at.map(|at| started_label(at, now, offset)),
        Some(observed),
        session.usage.as_ref().map(usage_label),
        session
            .context_tokens
            .map(|t| format!("コンテキスト {}", tokens(i64::from(t)))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// サービスの再起動や版の切り替えのあと、Deck がこのセッションをどう扱ったかの1行（#491）。
/// 扱い・時刻・理由。扱いの記録がないセッションでは出さない。
pub fn restart_label(handling: &RestartHandling, now: Timestamp, offset: i64) -> String {
    let action = match handling.action {
        RestartAction::Resumed => "続きを頼んだ",
        RestartAction::DotNotified => "bot に知らせた",
        RestartAction::AwaitingPr => "PR の結果を待っている",
        RestartAction::AskedUser => "利用者に聞いた",
        RestartAction::Left => "何もしなかった",
    };
    let time = clock(handling.at, now, offset);
    let reason = handling.reason.trim();
    if reason.is_empty() {
        format!("再起動のあと：{action}（{time}）")
    } else {
        format!("再起動のあと：{action}（{time}）。{reason}")
    }
}

/// 再起動のあとの扱いを一覧と看板に出しておく長さ（秒）。そのあとはセッションの画面にだけ出す。
pub const RESTART_SHOWN_SECS: i64 = 86_400;

/// 一覧と看板に出す再起動のあとの扱い（#491）。扱いを決めてから1日以内で、そのあとセッションが
/// 人に向けて何も言っていない（[`StateSnapshot::said`] にそれより新しい発言がない）ものだけ。
/// 言ったなら、もう再起動のあとの話ではない。そのあとの再起動で扱わなかったセッションには前の扱いが
/// 残るが、時刻を添えて出すので、いつの扱いかは読める。
pub fn shown_restart<'a>(
    session: &'a AgentSession,
    said: &[SessionSaid],
    now: Timestamp,
) -> Option<&'a RestartHandling> {
    let handling = session.restart_handling.as_ref()?;
    let recent = handling.at.secs_until(now) <= RESTART_SHOWN_SECS;
    let spoke = said
        .iter()
        .any(|s| s.session == session.id && s.at > handling.at);
    (recent && !spoke).then_some(handling)
}

/// 使用量の1行。費用と、入力・出力のトークン数。
pub fn usage_label(usage: &UsageTotal) -> String {
    format!(
        "使用量 ${:.2}（入力 {}・出力 {}）",
        usage.cost_usd,
        tokens(usage.input_tokens),
        tokens(usage.output_tokens)
    )
}

/// トークン数を短く書く（1,234 → 1.2k、1,234,567 → 1.2M）。
pub(crate) fn tokens(count: i64) -> String {
    let n = count.max(0) as f64;
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        count.max(0).to_string()
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{AgentSection, IssueNumber, RepoRef, WorkBinding};

    use super::*;

    const NOW: i64 = 1_000_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn row(id: &str, state: SessionState, observed_at: Option<i64>) -> AgentRow {
        AgentRow {
            session: SessionId(id.into()),
            project: None,
            work: None,
            title: id.into(),
            preview: None,
            state,
            observed_at: observed_at.map(at),
            model: None,
            effort: None,
            role: None,
            outside: None,
        }
    }

    /// わざと、サービスが返さない並びと、時刻から見れば古い状態を渡す。画面は直さずにそのまま描く。
    #[test]
    fn draws_the_sections_order_and_state_the_service_returned() {
        let list = AgentList {
            sections: vec![
                AgentSection {
                    kind: AgentSectionKind::Finished,
                    rows: vec![
                        row("old", SessionState::Working, Some(NOW - 86_400)),
                        row("new", SessionState::Done, Some(NOW)),
                    ],
                },
                AgentSection {
                    kind: AgentSectionKind::NeedsAction,
                    rows: vec![row("none", SessionState::Unknown, None)],
                },
            ],
        };
        let shown = sections(&list, &|_| None, &|_| None, false, at(NOW), 0);
        assert_eq!(
            shown.iter().map(|s| s.name).collect::<Vec<_>>(),
            vec!["終了", "対応が必要"]
        );
        assert_eq!(
            shown
                .iter()
                .flat_map(|s| &s.rows)
                .map(|r| (r.title.as_str(), r.badge))
                .collect::<Vec<_>>(),
            vec![("old", "作業中"), ("new", "終了"), ("none", "未確認")]
        );
        assert_eq!(shown[1].rows[0].meta, "企画・作業の紐づけなし・観測なし");
    }

    #[test]
    fn an_offline_list_shows_no_state_as_fact() {
        let list = AgentList {
            sections: vec![AgentSection {
                kind: AgentSectionKind::Finished,
                rows: vec![row("a", SessionState::Done, Some(NOW))],
            }],
        };
        let shown = sections(&list, &|_| None, &|_| None, true, at(NOW), 0);
        assert_eq!(
            (shown[0].rows[0].badge, shown[0].rows[0].class),
            ("未確認", "ses-unknown")
        );
    }

    #[test]
    fn a_row_shows_the_project_work_model_and_source() {
        let mut full = row("s 1", SessionState::WaitingInput, Some(NOW));
        full.project = Some("企画".into());
        full.title = "作業名".into();
        full.work = Some(WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(139),
        });
        full.role = Some(SessionRole::Work);
        full.model = Some("sonnet".into());
        full.effort = Some(Effort::High);
        full.outside = Some(ExternalSource::Hook);
        let view = row_view(&full, None, false, at(NOW), 0);
        assert_eq!(view.title, "企画：作業名");
        assert_eq!(view.href, "#/sessions/s%201");
        assert_eq!(view.key, "s 1");
        assert_eq!(view.class, "ses-waiting");
        assert_eq!(
            view.meta,
            format!(
                "#139・作業用・sonnet・high・Deck の外（hooks）・最後の観測 {}（たった今）",
                clock(at(NOW), at(NOW), 0)
            )
        );
    }

    #[test]
    fn an_unknown_row_says_how_long_it_has_not_been_seen() {
        let stale = row("s", SessionState::Unknown, Some(NOW - 38 * 60));
        assert_eq!(
            row_view(&stale, None, false, at(NOW), 0).meta,
            format!(
                "企画・作業の紐づけなし・最後の観測 {}（38分前から観測なし）",
                clock(at(NOW - 38 * 60), at(NOW), 0)
            )
        );
        let fresh = row("s", SessionState::Working, Some(NOW - 2 * 60));
        assert!(
            row_view(&fresh, None, false, at(NOW), 0)
                .meta
                .ends_with("（2分前）")
        );
        // 紐づけがあれば、紐づけなしとは書かない。
        let mut bound = fresh.clone();
        bound.project = Some("企画".into());
        assert!(
            !row_view(&bound, None, false, at(NOW), 0)
                .meta
                .contains("紐づけなし")
        );
    }

    #[test]
    fn a_row_shows_when_the_session_started_if_known() {
        let r = row("s", SessionState::Working, Some(NOW));
        let started = at(NOW - 7200);
        assert_eq!(
            row_view(&r, Some(started), false, at(NOW), 0).meta,
            format!(
                "企画・作業の紐づけなし・開始 {}・最後の観測 {}（たった今）",
                clock(started, at(NOW), 0),
                clock(at(NOW), at(NOW), 0)
            )
        );
        assert!(!row_view(&r, None, false, at(NOW), 0).meta.contains("開始"));
    }

    fn snapshot() -> StateSnapshot {
        serde_json::from_value(serde_json::json!({
            "rev": 1,
            "generated_at": "2001-09-09T01:46:40Z",
            "projects": [],
            "works": [],
            "sessions": [],
            "bindings": [],
            "attention": [],
            "sources": [],
        }))
        .unwrap()
    }

    fn work(issue: u64, title: &str) -> WorkSummary {
        serde_json::from_value(serde_json::json!({
            "work": {"project": "p", "repo": {"owner": "Org", "name": "Deck"}, "issue": issue},
            "title": title,
            "column": "in_progress",
        }))
        .unwrap()
    }

    fn track(links: serde_json::Value) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": "t1",
            "project": "p",
            "title": "Track の題名",
            "column": "in_progress",
            "links": links,
            "created_at": "2001-09-09T01:46:40Z",
            "updated_at": "2001-09-09T01:46:40Z",
        }))
        .unwrap()
    }

    fn bind(target: BindingTarget) -> WorkBinding {
        WorkBinding {
            target,
            session: SessionId("s".into()),
        }
    }

    #[test]
    fn place_prefers_the_work_and_names_the_project() {
        let mut state = snapshot();
        let w = work(44, "段0 の実装");
        state.works.push(w.clone());
        state.projects = serde_json::from_value(serde_json::json!([{
            "id": "p", "name": "ProjectDeck", "column": "in_progress", "active": true,
        }]))
        .unwrap();
        state.bindings = vec![
            bind(BindingTarget::Project(ProjectId("p".into()))),
            bind(BindingTarget::Work(w.work.clone())),
        ];
        let place = place_of(&state, &SessionId("s".into()));
        assert_eq!(
            place.project,
            Some((ProjectId("p".into()), "ProjectDeck".to_owned()))
        );
        assert_eq!(place.work, Some((w.work, "段0 の実装".to_owned())));
        // 紐づけのないセッションは、どちらもない。
        assert_eq!(
            place_of(&state, &SessionId("other".into())),
            Place::default()
        );
    }

    #[test]
    fn a_track_leads_to_its_first_issue() {
        let links = serde_json::json!([
            {"item": {"kind": "pr", "data": {"repo": {"owner": "org", "name": "deck"}, "number": 9}}, "origin": "auto"},
            {"item": {"kind": "issue", "data": {"repo": {"owner": "org", "name": "deck"}, "number": 44}}, "origin": "auto"},
        ]);
        let t = track(links);
        // 作業の一覧にあれば、その題名（リポジトリ名の大小は問わない）。
        let (found, title) = work_of_track(&t, &[work(44, "段0 の実装")]).unwrap();
        assert_eq!(found.issue, IssueNumber(44));
        assert_eq!(title, "段0 の実装");
        // なければ Track の題名で、Issue へは行ける。
        let (found, title) = work_of_track(&t, &[]).unwrap();
        assert_eq!(found.issue, IssueNumber(44));
        assert_eq!(
            found.repo,
            RepoRef {
                owner: "org".into(),
                name: "deck".into()
            }
        );
        assert_eq!(title, "Track の題名");
        assert_eq!(work_of_track(&track(serde_json::json!([])), &[]), None);
    }

    #[test]
    fn restart_handling_says_what_deck_did_when_and_why() {
        let handling = RestartHandling {
            at: at(NOW - 600),
            action: RestartAction::DotNotified,
            reason: "止まった作業を bot に知らせた".into(),
        };
        assert_eq!(
            restart_label(&handling, at(NOW), 0),
            format!(
                "再起動のあと：bot に知らせた（{}）。止まった作業を bot に知らせた",
                clock(at(NOW - 600), at(NOW), 0)
            )
        );
        let quiet = RestartHandling {
            action: RestartAction::Left,
            reason: "  ".into(),
            ..handling
        };
        assert!(restart_label(&quiet, at(NOW), 0).starts_with("再起動のあと：何もしなかった（"));
        assert!(restart_label(&quiet, at(NOW), 0).ends_with('）'));
    }

    /// 一覧と看板に出すのは、1日以内で、そのあと発言していない扱いだけ（#491）。
    #[test]
    fn a_restart_is_shown_for_a_day_until_the_session_speaks() {
        let mut session: AgentSession = serde_json::from_value(serde_json::json!({
            "id": "a",
            "provider": "claude_code",
            "ownership": { "kind": "external", "data": { "source": "agents_cli" } },
            "state": "idle",
            "freshness": "unobserved",
            "host": "h",
        }))
        .unwrap();
        assert_eq!(shown_restart(&session, &[], at(NOW)), None);
        let handling = RestartHandling {
            at: at(NOW - 300),
            action: RestartAction::Resumed,
            reason: "続きを頼んだ".into(),
        };
        session.restart_handling = Some(handling.clone());
        assert_eq!(shown_restart(&session, &[], at(NOW)), Some(&handling));
        // ちょうど1日はまだ出す。それより前は出さない。
        assert!(shown_restart(&session, &[], at(NOW - 300 + RESTART_SHOWN_SECS)).is_some());
        assert_eq!(
            shown_restart(&session, &[], at(NOW - 300 + RESTART_SHOWN_SECS + 1)),
            None
        );
        // 扱いの前の発言と、ほかのセッションの発言は数えない。扱いのあとに発言したら出さない。
        let said = |id: &str, secs_before: i64| SessionSaid {
            session: SessionId(id.into()),
            seq: 1,
            at: at(NOW - secs_before),
        };
        assert!(shown_restart(&session, &[said("a", 600), said("b", 60)], at(NOW)).is_some());
        assert!(shown_restart(&session, &[said("a", 300)], at(NOW)).is_some());
        assert_eq!(shown_restart(&session, &[said("a", 60)], at(NOW)), None);

        let list = AgentList {
            sections: vec![AgentSection {
                kind: AgentSectionKind::Active,
                rows: vec![
                    row("a", SessionState::Working, Some(NOW)),
                    row("b", SessionState::Idle, Some(NOW)),
                ],
            }],
        };
        let restart_of = |id: &SessionId| (id.0 == "a").then(|| handling.clone());
        let shown = sections(&list, &|_| None, &restart_of, false, at(NOW), 0);
        assert_eq!(
            shown[0].rows[0].restart.as_deref(),
            Some(restart_label(&handling, at(NOW), 0).as_str())
        );
        assert_eq!(shown[0].rows[1].restart, None);
    }

    #[test]
    fn facts_show_what_is_known() {
        let mut session: AgentSession = serde_json::from_value(serde_json::json!({
            "id": "s",
            "provider": "claude_code",
            "ownership": {"kind": "owned", "data": {"pid": 1}},
            "state": "working",
            "freshness": "fresh",
            "host": "thinkpad",
        }))
        .unwrap();
        assert_eq!(
            session_facts(&session, at(NOW), 0),
            ["端末 thinkpad", "観測なし"]
        );
        session.model = Some("claude-opus-5-5".into());
        session.effort = Some(Effort::High);
        session.usage = Some(UsageTotal {
            input_tokens: 1_234_567,
            output_tokens: 4_321,
            cache_read_tokens: 0,
            cost_usd: 1.5,
        });
        session.context_tokens = Some(800);
        session.started_at = Some(at(NOW - 3600));
        assert_eq!(
            session_facts(&session, at(NOW), 0),
            [
                "claude-opus-5-5",
                "推論 high",
                "端末 thinkpad",
                &format!("開始 {}", clock(at(NOW - 3600), at(NOW), 0)),
                "観測なし",
                "使用量 $1.50（入力 1.2M・出力 4.3k）",
                "コンテキスト 800",
            ]
        );
    }
}
