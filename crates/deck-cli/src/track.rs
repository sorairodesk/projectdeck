//! Track の状態の確認（`track list`・`track show`、#267）。看板を開かずに、どの Track がどの列に
//! あり、判断待ちや PR がどうなっているかをターミナルで見る。`GET /v2/state` の看板のカードを読む
//! だけで、Track は動かさない（動かすのは画面か `board take`）。

use deck_api::{
    BranchPush, Column, LaunchStamp, PR_PROVENANCE_PATH, PrProvenance, PrState, RepoRef,
    SessionProvenance, StateRoute, StateSnapshot, TRACK_PLACES_PATH, TRACK_PROVENANCE_PATH,
    TrackActor, TrackCard, TrackId, TrackPlaces, TrackPlacesList, TrackProvenanceDetail,
    TrackWorktree, WorktreeState, percent_encode,
};

use crate::board::{column_from, column_name, endpoint};
use crate::http::get_json;
use crate::{CliError, Endpoint, args};

pub const TRACK_USAGE: &str =
    "deck-cli track list [--project <企画のID>] [--column <列>] [--json] [--server <URL>]
    列は idea todo in_progress preview done all。--column を省くと done 以外の列。

deck-cli track show --id <Track の ID> [--json] [--server <URL>]
    --json は、一覧なら看板のカードの JSON の配列を、show ならカード1つの JSON を出す。

deck-cli track provenance --id <Track の ID> [--json] [--server <URL>]
deck-cli track provenance --repo <owner/name> --pr <番号> [--json] [--server <URL>]
    Track の出所：だれが作ったか、いつだれが採用した（Idea から上げた）か、作業セッションをどのモデルと
    設定で起動したか。PR で引くと、つながる Track を全部出す。--json は API の型をそのまま出す。

deck-cli track places [--project <企画のID>] [--id <Track の ID>] [--json] [--server <URL>]
    作業の場所：どの端末のどの worktree とブランチにあり、どの PR になっているか。worktree がもうない、
    push していない、別の端末にある、も出す。worktree も PR もない Track は出さない。
    --json は API の型をそのまま出す。

deck-cli track model-suggestion --kind <種類> [--project <企画のID>] [--json] [--server <URL>]
    仕事の種類（implement research review optimize docs）ごとの振り分けの提案：おすすめのモデル、試す候補、
    根拠の件数。--project を省くと全部の企画の実績から。目安で、Deck はこれでモデルを変えない。
    --json は API の型をそのまま出す。";

/// `track list` で見る列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnFilter {
    /// done 以外（既定）。終わった Track は増える一方なので、指定したときだけ出す。
    Open,
    Only(Column),
    All,
}

/// `track list` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackListCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub column: ColumnFilter,
    pub json: bool,
}

/// `track show` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackShowCommand {
    pub server: Endpoint,
    pub id: TrackId,
    pub json: bool,
}

pub enum TrackCommand {
    List(TrackListCommand),
    Show(TrackShowCommand),
    Provenance(TrackProvenanceCommand),
    Places(TrackPlacesCommand),
    ModelSuggestion(ModelSuggestionCommand),
}

/// `track provenance` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackProvenanceCommand {
    pub server: Endpoint,
    pub of: ProvenanceOf,
    pub json: bool,
}

/// 出所を引く手がかり。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvenanceOf {
    Track(TrackId),
    /// リポジトリ（`owner/name`。形は API が確かめる）と PR の番号。
    Pr {
        repo: String,
        number: u32,
    },
}

/// `track places` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackPlacesCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub id: Option<TrackId>,
    pub json: bool,
}

/// `track model-suggestion` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSuggestionCommand {
    pub server: Endpoint,
    /// 仕事の種類。知らない種類は API が断る（種類の一覧はサービスが持つ）。
    pub kind: String,
    pub project: Option<String>,
    pub json: bool,
}

pub fn parse_track(args: &[String], server: Option<String>) -> Result<TrackCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{TRACK_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "track" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let mut server = server;
    match action.as_str() {
        "list" => {
            let (mut project, mut column, mut bad_column) = (None, ColumnFilter::Open, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--project" => project = Some(value),
                    "--column" if value == "all" => column = ColumnFilter::All,
                    "--column" => match column_from(&value) {
                        Some(c) => column = ColumnFilter::Only(c),
                        None => bad_column = Some(value),
                    },
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            if let Some(value) = bad_column {
                return Err(usage(&format!("知らない列 {value}")));
            }
            Ok(TrackCommand::List(TrackListCommand {
                server: endpoint(server),
                project,
                column,
                json,
            }))
        }
        "show" => {
            let mut id = None;
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--id" => id = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            let id = id.ok_or_else(|| usage("--id がない"))?;
            Ok(TrackCommand::Show(TrackShowCommand {
                server: endpoint(server),
                id: TrackId(id),
                json,
            }))
        }
        "provenance" => {
            let (mut id, mut repo, mut pr) = (None, None, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--id" => id = Some(value),
                    "--repo" => repo = Some(value),
                    "--pr" => pr = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            let of = match (id, repo, pr) {
                (Some(id), None, None) => ProvenanceOf::Track(TrackId(id)),
                (None, Some(repo), Some(pr)) => ProvenanceOf::Pr {
                    repo,
                    number: pr
                        .parse()
                        .map_err(|_| usage(&format!("PR の番号ではない {pr}")))?,
                },
                _ => return Err(usage("--id か、--repo と --pr の組のどちらかで指定する")),
            };
            Ok(TrackCommand::Provenance(TrackProvenanceCommand {
                server: endpoint(server),
                of,
                json,
            }))
        }
        "places" => {
            let (mut project, mut id) = (None, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--project" => project = Some(value),
                    "--id" => id = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            Ok(TrackCommand::Places(TrackPlacesCommand {
                server: endpoint(server),
                project: project.filter(|p| !p.trim().is_empty()),
                id: id.filter(|i| !i.trim().is_empty()).map(TrackId),
                json,
            }))
        }
        "model-suggestion" => {
            let (mut kind, mut project) = (None, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--kind" => kind = Some(value),
                    "--project" => project = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            let kind = kind
                .filter(|k| !k.trim().is_empty())
                .ok_or_else(|| usage("--kind がない"))?;
            Ok(TrackCommand::ModelSuggestion(ModelSuggestionCommand {
                server: endpoint(server),
                kind,
                project: project.filter(|p| !p.trim().is_empty()),
                json,
            }))
        }
        _ => Err(usage("知らないコマンド")),
    }
}

/// 全体の状態（`GET /v2/state`）。判断待ちと看板のカードはここから読む。
pub fn fetch_state(server: &Endpoint) -> Result<StateSnapshot, CliError> {
    get_json(server, StateRoute::GetState.path())
}

fn column_order(column: Column) -> u8 {
    match column {
        Column::Idea => 0,
        Column::Todo => 1,
        Column::InProgress => 2,
        Column::Preview => 3,
        Column::Done => 4,
    }
}

/// 一覧に出すカード。片付けた Track は出さない。看板と同じく列の順、列の中は `sort_key` の順。
pub fn listed_tracks<'a>(
    state: &'a StateSnapshot,
    project: Option<&str>,
    column: ColumnFilter,
) -> Vec<&'a TrackCard> {
    let mut cards: Vec<&TrackCard> = state
        .tracks
        .iter()
        .filter(|card| card.track.archived_at.is_none())
        .filter(|card| project.is_none_or(|p| card.track.project.0 == p))
        .filter(|card| match column {
            ColumnFilter::Open => card.track.column != Column::Done,
            ColumnFilter::Only(c) => card.track.column == c,
            ColumnFilter::All => true,
        })
        .collect();
    cards.sort_by(|a, b| {
        (column_order(a.track.column), &a.sort_key)
            .cmp(&(column_order(b.track.column), &b.sort_key))
    });
    cards
}

/// カード1枚を1行にする。
fn track_line(card: &TrackCard) -> String {
    let track = &card.track;
    let mut parts = vec![format!(
        "{} {} [{}]",
        track.project.0,
        track.id.0,
        column_name(track.column)
    )];
    if let Some(priority) = track.priority {
        parts.push(priority.label().to_owned());
    }
    parts.push(format!("「{}」", track.title));
    parts.push(card.display.agent.label.clone());
    if card.open_attention > 0 {
        parts.push(format!("判断待ち {}", card.open_attention));
    }
    if let Some(pr) = &card.display.pr {
        parts.push(match &pr.ci {
            Some(ci) => format!("{}（{}）", pr.label, ci.label),
            None => pr.label.clone(),
        });
    }
    parts.join(" ")
}

pub fn track_lines(cards: &[&TrackCard]) -> Vec<String> {
    if cards.is_empty() {
        return vec!["Track はない".into()];
    }
    cards.iter().map(|card| track_line(card)).collect()
}

/// Track 1つを詳しく出す行。
pub fn track_detail(card: &TrackCard) -> Vec<String> {
    let track = &card.track;
    let display = &card.display;
    let mut lines = vec![format!("「{}」", track.title)];
    let mut head = vec![
        format!("ID {}", track.id.0),
        format!("企画 {}", track.project.0),
        format!("列 {}", column_name(track.column)),
    ];
    if let Some(priority) = track.priority {
        head.push(format!("優先度 {}", priority.label()));
    }
    if let Some(model) = &track.model {
        head.push(format!("モデル {model}"));
    }
    lines.push(format!("  {}", head.join("  ")));
    let mut agent = format!("  状態: {}", display.agent.label);
    if let Some(moved) = card.moved_at {
        agent.push_str(&format!("（最後に動いた時刻 {moved}）"));
    }
    lines.push(agent);
    if card.open_attention > 0 {
        lines.push(format!(
            "  判断待ち: {}（deck-cli attention list で見て答える）",
            card.open_attention
        ));
    }
    for issue in &display.issues {
        lines.push(format!("  Issue #{}: {}", issue.number.0, issue.url));
    }
    if let Some(pr) = &display.pr {
        let ci = pr
            .ci
            .as_ref()
            .map(|ci| format!("（{}）", ci.label))
            .unwrap_or_default();
        lines.push(format!("  PR: {}{ci} {}", pr.label, pr.url));
    }
    if let Some(queue) = &display.queue {
        lines.push(format!("  マージキュー: {}", queue.label));
    }
    if !track.lanes.is_empty() {
        lines.push(format!("  区画: {}", track.lanes.join("・")));
    }
    if let Some(lock) = &card.lane_lock {
        if !lock.held.is_empty() {
            lines.push(format!("  区画を持っている: {}", lock.held.join("・")));
        }
        for waiting in &lock.waiting {
            lines.push(format!(
                "  区画 {} を待っている（{}「{}」が持っている）",
                waiting.lane, waiting.track.0, waiting.title
            ));
        }
    }
    if !display.tags.is_empty() {
        lines.push(format!("  タグ: {}", display.tags.join("・")));
    }
    for session in &card.sessions {
        let name = session.name.as_deref().unwrap_or("名前なし");
        let started = session
            .started_at
            .map(|at| format!("  開始 {at}"))
            .unwrap_or_default();
        lines.push(format!(
            "  セッション {}（{name}）: {}{started}",
            session.session.0,
            enum_name(session.state)
        ));
    }
    lines
}

/// `id` の Track のカード。片付けた Track も出す（ID で指したときは見せる）。
pub fn find_track<'a>(state: &'a StateSnapshot, id: &TrackId) -> Result<&'a TrackCard, CliError> {
    state
        .tracks
        .iter()
        .find(|card| &card.track.id == id)
        .ok_or_else(|| CliError::Rejected(format!("Track {} がない（ID が違うか、消えた）", id.0)))
}

fn enum_name(value: impl serde::Serialize + std::fmt::Debug) -> String {
    match serde_json::to_value(&value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{value:?}"),
    }
}

/// Track の出所（`GET /v2/track-provenance?track=…`）。知らない Track は API が 404 を返す。
pub fn fetch_provenance(
    server: &Endpoint,
    id: &TrackId,
) -> Result<TrackProvenanceDetail, CliError> {
    get_json(
        server,
        &format!("{TRACK_PROVENANCE_PATH}?track={}", percent_encode(&id.0)),
    )
}

/// PR につながる Track の出所（`GET /v2/pr-provenance?repo=…&number=…`）。
pub fn fetch_pr_provenance(
    server: &Endpoint,
    repo: &str,
    number: u32,
) -> Result<PrProvenance, CliError> {
    get_json(
        server,
        &format!(
            "{PR_PROVENANCE_PATH}?repo={}&number={number}",
            percent_encode(repo)
        ),
    )
}

/// 作った人・採用した人の呼び名。
fn actor_label(actor: &TrackActor) -> String {
    match actor {
        TrackActor::User => "利用者".into(),
        TrackActor::Dot(id) => format!("統括 bot（{}）", id.0),
        TrackActor::Duet => "Duet".into(),
        TrackActor::Gateway(name) => format!("窓口（{name}）"),
        TrackActor::Imported => "Issue から取り込み".into(),
    }
}

/// Track の出所の行。時刻はこの機械の時間帯。
pub fn provenance_lines(detail: &TrackProvenanceDetail, offset_secs: i32) -> Vec<String> {
    let provenance = &detail.provenance;
    let created_at = provenance
        .created_at
        .map(|at| format!("{} ", crate::weekly::short(at, offset_secs)))
        .unwrap_or_default();
    let mut lines = vec![
        format!("Track {} の出所", provenance.track.0),
        format!(
            "作った：{created_at}{}",
            actor_label(&provenance.created_by)
        ),
    ];
    if provenance.adoptions.is_empty() {
        lines.push("採用：まだない".into());
    }
    for adoption in &provenance.adoptions {
        let mut line = format!(
            "採用：{} {}",
            crate::weekly::short(adoption.at, offset_secs),
            actor_label(&adoption.by)
        );
        if let Some(approval) = &adoption.approval {
            line.push_str(&format!("（承認：{approval}）"));
        }
        lines.push(line);
    }
    if detail.sessions.is_empty() {
        lines.push("作業セッション：なし".into());
    }
    for session in &detail.sessions {
        lines.extend(session_lines(session, offset_secs));
    }
    lines
}

/// PR につながる Track の出所の行。
pub fn pr_provenance_lines(found: &PrProvenance, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![format!("PR {}", found.pr)];
    if found.tracks.is_empty() {
        lines.push("つながる Track はない（しまった Track は出ない）".into());
    }
    for track in &found.tracks {
        lines.push(String::new());
        lines.extend(provenance_lines(track, offset_secs));
    }
    lines
}

/// 作業セッション1つの、起動の記録の行。
fn session_lines(session: &SessionProvenance, offset_secs: i32) -> Vec<String> {
    let mut head = format!("作業セッション {}", session.session.0);
    if let Some(at) = session.started_at {
        head.push_str(&format!(" {}", crate::weekly::short(at, offset_secs)));
    }
    if let Some(model) = &session.last_model {
        head.push_str(&format!("（最後のモデル {model}）"));
    }
    let mut lines = vec![head];
    if session.launches.is_empty() {
        lines.push("  起動：記録なし".into());
    }
    lines.extend(
        session
            .launches
            .iter()
            .map(|launch| launch_line(launch, offset_secs)),
    );
    lines
}

/// 起動の記録1つ。持たない欄は出さない。
fn launch_line(launch: &LaunchStamp, offset_secs: i32) -> String {
    let mut parts = vec![
        crate::weekly::short(launch.at, offset_secs),
        launch.executor.clone(),
    ];
    parts.push(match &launch.model {
        Some(model) => format!("モデル {model}"),
        None => "モデルの指定なし".into(),
    });
    if let Some(source) = launch.model_source {
        let saved = if launch.role_model_saved {
            "（画面で保存）"
        } else {
            ""
        };
        parts.push(format!("決めた層 {}{saved}", enum_name(source)));
    }
    if let Some(from) = &launch.budget_downgraded_from {
        parts.push(format!("予算で {from} から下げた"));
    }
    if let Some(effort) = launch.effort {
        parts.push(format!("推論 {}", enum_name(effort)));
    }
    if let Some(mode) = &launch.permission_mode {
        parts.push(format!("権限 {mode}"));
    }
    parts.push(format!("設定 {}", launch.settings_hash));
    if let Some(version) = &launch.cli_version {
        parts.push(format!("CLI {version}"));
    }
    if let Some(account) = &launch.claude_account {
        parts.push(format!("アカウント {account}"));
    } else if launch.claude_default_login {
        parts.push("アカウント 既定のログイン".into());
    }
    format!("  起動：{}", parts.join(" "))
}

/// 作業の場所の道のり（`GET /v2/track-places`、#488）。
fn track_places_path(project: Option<&str>, id: Option<&TrackId>) -> String {
    let query: Vec<String> = [
        project.map(|p| format!("project={}", percent_encode(p))),
        id.map(|id| format!("track={}", percent_encode(&id.0))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if query.is_empty() {
        TRACK_PLACES_PATH.to_owned()
    } else {
        format!("{TRACK_PLACES_PATH}?{}", query.join("&"))
    }
}

pub fn fetch_track_places(cmd: &TrackPlacesCommand) -> Result<TrackPlacesList, CliError> {
    get_json(
        &cmd.server,
        &track_places_path(cmd.project.as_deref(), cmd.id.as_ref()),
    )
}

/// 作業の場所の行。Track ごとに見出しの行と、worktree・ブランチ・PR を1行ずつ。
pub fn track_places_lines(list: &TrackPlacesList) -> Vec<String> {
    if list.items.is_empty() {
        return vec!["worktree か PR のある Track はない".into()];
    }
    list.items.iter().flat_map(places_lines).collect()
}

fn places_lines(places: &TrackPlaces) -> Vec<String> {
    let mut lines = vec![format!(
        "{} {} 「{}」",
        places.project.0, places.track.0, places.title
    )];
    lines.extend(places.worktrees.iter().map(worktree_line));
    for branch in &places.branches {
        let push = match branch.push {
            BranchPush::Pushed => "push 済み",
            BranchPush::NotPushed => "push していない",
            BranchPush::Unknown => "push したかは分からない",
        };
        let mut line = format!(
            "  ブランチ：{}{}（{push}）",
            repo_prefix(branch.repo.as_ref()),
            branch.name
        );
        if let Some(url) = &branch.url {
            line.push_str(&format!(" {url}"));
        }
        lines.push(line);
    }
    for pr in &places.prs {
        let state = match pr.state {
            Some(PrState::Draft) => "Draft",
            Some(PrState::Open) => "開いている",
            Some(PrState::Merged) => "マージ済み",
            Some(PrState::Closed) => "クローズ",
            None => "状態は未取得",
        };
        let fork = if pr.from_fork { "・fork から" } else { "" };
        lines.push(format!(
            "  PR：#{}（{state}{fork}） {}",
            pr.number.0, pr.url
        ));
    }
    lines
}

fn worktree_line(worktree: &TrackWorktree) -> String {
    let host = worktree.host_name.as_deref().unwrap_or(&worktree.host.0);
    let state = match worktree.state {
        WorktreeState::Present => "",
        WorktreeState::Removed => "・もう片付いている",
        WorktreeState::Remote => "・別の端末",
        WorktreeState::Unread => "・worktree として読めない",
    };
    let branch = match (&worktree.branch, worktree.state) {
        (Some(branch), _) => format!(" {branch}"),
        (None, WorktreeState::Present) => " ブランチの上にいない".into(),
        (None, _) => String::new(),
    };
    let main = if worktree.main {
        "・clone の本体"
    } else {
        ""
    };
    format!(
        "  worktree：{}（{host}{state}{main}）{branch}",
        worktree.path
    )
}

fn repo_prefix(repo: Option<&RepoRef>) -> String {
    repo.map_or_else(String::new, |repo| format!("{}/{} ", repo.owner, repo.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = include_str!("../../../tests/fixtures/api/state_snapshot.json");

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    fn state() -> StateSnapshot {
        serde_json::from_str(STATE).expect("見本の状態を読める")
    }

    #[test]
    fn arguments_are_read() {
        let Ok(TrackCommand::List(cmd)) = parse_track(
            &args(&["track", "list", "--column", "preview", "--json"]),
            None,
        ) else {
            panic!("list のはず");
        };
        assert_eq!(cmd.column, ColumnFilter::Only(Column::Preview));
        assert!(cmd.json);
        let Ok(TrackCommand::List(cmd)) = parse_track(&args(&["track", "list"]), None) else {
            panic!("list のはず");
        };
        assert_eq!(cmd.column, ColumnFilter::Open);
        let Ok(TrackCommand::Show(cmd)) =
            parse_track(&args(&["track", "show", "--id", "tr1"]), None)
        else {
            panic!("show のはず");
        };
        assert_eq!(cmd.id, TrackId("tr1".into()));
        assert!(matches!(
            parse_track(&args(&["track", "list", "--column", "doing"]), None),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse_track(&args(&["track", "show"]), None),
            Err(CliError::Usage(_))
        ));
    }

    #[test]
    fn list_follows_the_board_and_hides_done_by_default() {
        let mut state = state();
        let card = &state.tracks[0];
        let line = &track_lines(&listed_tracks(&state, None, ColumnFilter::Open))[0];
        assert_eq!(
            line,
            &format!(
                "project-deck tr6a1f0000-0123456789abcdef [in_progress] 急ぎ 「{}」 Agent・許可待ち 判断待ち 1 Draft #134（CI 成功）",
                card.track.title
            )
        );
        assert!(listed_tracks(&state, Some("other"), ColumnFilter::All).is_empty());
        state.tracks[0].track.column = Column::Done;
        assert!(listed_tracks(&state, None, ColumnFilter::Open).is_empty());
        assert_eq!(
            listed_tracks(&state, None, ColumnFilter::Only(Column::Done)).len(),
            1
        );
        assert_eq!(
            track_lines(&listed_tracks(&state, None, ColumnFilter::Open)),
            vec!["Track はない"]
        );
    }

    #[test]
    fn detail_shows_what_the_track_waits_on() {
        let state = state();
        let card = find_track(&state, &TrackId("tr6a1f0000-0123456789abcdef".into()))
            .expect("見本の Track がある");
        let lines = track_detail(card);
        assert!(lines.iter().any(|l| l.starts_with("  判断待ち: 1")));
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("  PR: Draft #134（CI 成功） "))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("  区画 api を待っている（tr6a1d0000-0011223344556677"))
        );
        assert!(lines.iter().any(|l| l.contains("waiting_permission")));
        assert!(matches!(
            find_track(&state, &TrackId("nope".into())),
            Err(CliError::Rejected(_))
        ));
    }

    #[test]
    fn provenance_takes_a_track_or_a_pr() {
        let parse = |rest: &[&str]| {
            let all: Vec<&str> = ["track", "provenance"]
                .iter()
                .chain(rest)
                .copied()
                .collect();
            parse_track(&args(&all), None).map(|command| match command {
                TrackCommand::Provenance(cmd) => (cmd.of, cmd.json),
                _ => panic!("provenance ではない"),
            })
        };
        assert_eq!(
            parse(&["--id", "t1", "--json"]).unwrap(),
            (ProvenanceOf::Track(TrackId("t1".into())), true)
        );
        assert_eq!(
            parse(&["--repo", "o/r", "--pr", "7"]).unwrap(),
            (
                ProvenanceOf::Pr {
                    repo: "o/r".into(),
                    number: 7
                },
                false
            )
        );
        for bad in [
            &[][..],
            &["--repo", "o/r"],
            &["--pr", "7"],
            &["--repo", "o/r", "--pr", "x"],
            &["--id", "t1", "--repo", "o/r", "--pr", "7"],
            &["--id", "t1", "--pr", "7"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn model_suggestion_needs_a_kind() {
        let TrackCommand::ModelSuggestion(cmd) = parse_track(
            &args(&[
                "track",
                "model-suggestion",
                "--kind",
                "implement",
                "--project",
                "deck",
                "--json",
            ]),
            None,
        )
        .unwrap() else {
            panic!("model-suggestion ではない");
        };
        assert_eq!(cmd.kind, "implement");
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert!(cmd.json);
        let TrackCommand::ModelSuggestion(cmd) = parse_track(
            &args(&[
                "track",
                "model-suggestion",
                "--kind",
                "docs",
                "--project",
                "",
            ]),
            None,
        )
        .unwrap() else {
            panic!("model-suggestion ではない");
        };
        assert_eq!((cmd.project, cmd.json), (None, false));
        assert!(parse_track(&args(&["track", "model-suggestion"]), None).is_err());
        assert!(parse_track(&args(&["track", "model-suggestion", "--kind", " "]), None).is_err());
        assert!(
            parse_track(
                &args(&["track", "model-suggestion", "--kind", "docs", "--id", "t"]),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn provenance_lines_name_who_made_and_adopted() {
        let at = |secs| deck_api::Timestamp::from_unix_secs(secs).unwrap();
        let detail = |provenance| TrackProvenanceDetail {
            provenance,
            sessions: vec![],
        };
        let provenance = deck_api::TrackProvenance {
            track: TrackId("t1".into()),
            created_by: TrackActor::Dot(deck_api::CoordinatorId("main".into())),
            created_at: Some(at(3_600)),
            adoptions: vec![
                deck_api::TrackAdoption {
                    at: at(7_200),
                    by: TrackActor::Gateway("duet-thread".into()),
                    approval: Some("チャットで 12/14 11:38".into()),
                },
                deck_api::TrackAdoption {
                    at: at(9_000),
                    by: TrackActor::User,
                    approval: None,
                },
            ],
        };
        assert_eq!(
            provenance_lines(&detail(provenance.clone()), 9 * 3_600),
            [
                "Track t1 の出所",
                "作った：01/01 10:00 統括 bot（main）",
                "採用：01/01 11:00 窓口（duet-thread）（承認：チャットで 12/14 11:38）",
                "採用：01/01 11:30 利用者",
                "作業セッション：なし",
            ]
        );
        let imported = deck_api::TrackProvenance {
            created_by: TrackActor::Imported,
            created_at: None,
            adoptions: Vec::new(),
            ..provenance
        };
        assert_eq!(
            provenance_lines(&detail(imported), 0)[1..],
            [
                "作った：Issue から取り込み",
                "採用：まだない",
                "作業セッション：なし"
            ]
        );
        assert_eq!(actor_label(&TrackActor::Duet), "Duet");
    }
    #[test]
    fn provenance_lines_show_each_launch() {
        let at = |secs| deck_api::Timestamp::from_unix_secs(secs).unwrap();
        let bare = LaunchStamp {
            executor: "claude_code".into(),
            model: None,
            effort: None,
            permission_mode: None,
            settings_hash: "aaaa".into(),
            at: at(60),
            model_source: None,
            role_model_saved: false,
            budget_downgraded_from: None,
            cli_version: None,
            claude_account: None,
            claude_default_login: true,
        };
        let full = LaunchStamp {
            model: Some("opus".into()),
            effort: Some(deck_api::Effort::High),
            permission_mode: Some("bypassPermissions".into()),
            settings_hash: "bbbb".into(),
            model_source: Some(deck_api::ModelSource::Track),
            role_model_saved: false,
            budget_downgraded_from: Some("fable".into()),
            at: at(120),
            cli_version: Some("2.1.354".into()),
            claude_account: Some("lab".into()),
            claude_default_login: false,
            ..bare.clone()
        };
        let session = |id: &str, launches| SessionProvenance {
            session: deck_api::SessionId(id.into()),
            started_at: None,
            last_model: None,
            launches,
        };
        let item = deck_api::GitHubItem::new(
            deck_api::RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            deck_api::IssueNumber(7),
        );
        let found = PrProvenance {
            pr: item.clone(),
            tracks: vec![TrackProvenanceDetail {
                provenance: deck_api::TrackProvenance {
                    track: TrackId("t1".into()),
                    created_by: TrackActor::User,
                    created_at: None,
                    adoptions: vec![],
                },
                sessions: vec![
                    SessionProvenance {
                        started_at: Some(at(60)),
                        last_model: Some("claude-x".into()),
                        ..session("s1", vec![bare, full])
                    },
                    session("s2", vec![]),
                ],
            }],
        };
        assert_eq!(
            pr_provenance_lines(&found, 0),
            [
                "PR o/r#7",
                "",
                "Track t1 の出所",
                "作った：利用者",
                "採用：まだない",
                "作業セッション s1 01/01 00:01（最後のモデル claude-x）",
                "  起動：01/01 00:01 claude_code モデルの指定なし 設定 aaaa アカウント 既定のログイン",
                "  起動：01/01 00:02 claude_code モデル opus 決めた層 track 予算で fable から下げた 推論 high 権限 bypassPermissions 設定 bbbb CLI 2.1.354 アカウント lab",
                "作業セッション s2",
                "  起動：記録なし",
            ]
        );
        let none = PrProvenance {
            pr: item,
            tracks: vec![],
        };
        assert_eq!(
            pr_provenance_lines(&none, 0)[1],
            "つながる Track はない（しまった Track は出ない）"
        );
    }

    #[test]
    fn places_take_a_project_or_a_track() {
        let TrackCommand::Places(cmd) = parse_track(
            &args(&["track", "places", "--project", "a b", "--json"]),
            None,
        )
        .unwrap() else {
            panic!("places ではない");
        };
        assert_eq!(
            (cmd.project.as_deref(), &cmd.id, cmd.json),
            (Some("a b"), &None, true)
        );
        assert_eq!(
            track_places_path(cmd.project.as_deref(), Some(&TrackId("t1".into()))),
            "/v2/track-places?project=a%20b&track=t1"
        );
        assert_eq!(track_places_path(None, None), "/v2/track-places");
        assert!(parse_track(&args(&["track", "places", "--column", "todo"]), None).is_err());
    }

    #[test]
    fn places_show_every_worktree_branch_and_pr() {
        let list: TrackPlacesList = serde_json::from_value(serde_json::json!({
            "generated_at": "2026-12-22T00:00:00Z",
            "items": [{
                "track": "t1",
                "project": "deck",
                "title": "題",
                "worktrees": [
                    { "host": "server", "path": "/w/one", "state": "present",
                      "branch": "feature/a", "sessions": ["s2"] },
                    { "host": "server", "path": "/w/two", "state": "present", "main": true,
                      "sessions": ["s1"] },
                    { "host": "server", "path": "/w/old", "state": "removed", "sessions": ["s0"] },
                    { "host": "mac", "host_name": "MacBook", "path": "/u/w", "state": "remote",
                      "sessions": ["s3"] },
                ],
                "branches": [
                    { "repo": { "owner": "o", "name": "r" }, "name": "feature/a", "push": "not_pushed" },
                    { "repo": { "owner": "o", "name": "r" }, "name": "feature/b", "push": "pushed",
                      "url": "https://github.com/o/r/tree/feature/b" },
                ],
                "prs": [
                    { "repo": { "owner": "o", "name": "r" }, "number": 7, "state": "draft",
                      "url": "https://github.com/o/r/pull/7", "branch": "feature/b" },
                    { "repo": { "owner": "o", "name": "r" }, "number": 6,
                      "url": "https://github.com/o/r/pull/6", "from_fork": true },
                ],
            }],
        }))
        .unwrap();
        assert_eq!(
            track_places_lines(&list),
            [
                "deck t1 「題」",
                "  worktree：/w/one（server） feature/a",
                "  worktree：/w/two（server・clone の本体） ブランチの上にいない",
                "  worktree：/w/old（server・もう片付いている）",
                "  worktree：/u/w（MacBook・別の端末）",
                "  ブランチ：o/r feature/a（push していない）",
                "  ブランチ：o/r feature/b（push 済み） https://github.com/o/r/tree/feature/b",
                "  PR：#7（Draft） https://github.com/o/r/pull/7",
                "  PR：#6（状態は未取得・fork から） https://github.com/o/r/pull/6",
            ]
        );
        assert_eq!(
            track_places_lines(&TrackPlacesList {
                items: Vec::new(),
                ..list
            }),
            ["worktree か PR のある Track はない"]
        );
    }
}
