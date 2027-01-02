//! Idea の画面に出す値の計算。入力の確認、送るときの鍵、状態の表示、作成先の選択肢。
//! ブラウザなしで試験できる。

use deck_api::{
    BindingTarget, CreateIdeaRequest, IDEA_TEXT_MAX_CHARS, Idea, IdeaDraft, IdeaState, IdeaTarget,
    IdempotencyKey, ProjectId, ProjectSummary, PromoteIdeaRequest, RepoRef, SessionRole,
    SlowRunThreshold, StartSessionRequest,
};

use crate::base::RetryKey;
use crate::sort::SmallSort;

/// 欄の文を、サービスと同じように改行をそろえて前後の空白を除く。文字数はこの形で数える。
pub fn normalize(raw: &str) -> String {
    raw.replace("\r\n", "\n").trim().to_owned()
}

/// 送れる本文を返す。送れないときは、画面に出す理由を返す。
pub fn input_text(raw: &str) -> Result<String, String> {
    let text = normalize(raw);
    match text.chars().count() {
        0 => Err("一言を入力してください".to_owned()),
        n if n > IDEA_TEXT_MAX_CHARS => Err(format!(
            "{IDEA_TEXT_MAX_CHARS} 文字までにしてください（今は {n} 文字）"
        )),
        _ => Ok(text),
    }
}

/// 送って結果が分からない本文と作成先、その `idempotency_key`。同じ内容を送り直すときは同じ鍵を
/// 使い、サービスが二重に保存しないようにする。本文か作成先を直したら、新しい鍵にする。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendKey(RetryKey<(String, Option<IdeaTarget>)>);

impl SendKey {
    /// 保存の要求を作る。
    pub fn request(
        &mut self,
        text: &str,
        target: Option<IdeaTarget>,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) -> CreateIdeaRequest {
        let key = self.0.key_for(&(text.to_owned(), target.clone()), new_key);
        let (project, repo) = match target {
            Some(target) => (Some(target.project), Some(target.repo)),
            None => (None, None),
        };
        CreateIdeaRequest {
            text: text.to_owned(),
            idempotency_key: key,
            project,
            repo,
        }
    }

    /// 保存できたら呼ぶ。次に同じ文を送れば、別の Idea になる。
    pub fn saved(&mut self) {
        self.0.clear();
    }
}

pub fn state_label(state: IdeaState) -> &'static str {
    match state {
        // 保存は済んでいて、Issue をまだ作っていない。「未作成」だと保存できていないように読める（#318）。
        IdeaState::Saved => "保存済み・Issue はまだ",
        IdeaState::Creating => "Issue の作成が途中",
        IdeaState::ColumnPending => "Idea 列に未追加",
        IdeaState::Promoted => "Issue 作成済み",
    }
}

/// 一覧で先頭だけを出し、「全文を見る」を付ける長さか（#288）。見出しや箇条書きで高さが崩れないようにする。
pub fn long_text(text: &str) -> bool {
    text.lines().count() > 6 || text.chars().count() > 280
}

/// 本文を直せるか（#348）。Issue の作成を始めたあとは、Issue の方を直す。
pub fn can_edit(state: IdeaState) -> bool {
    state == IdeaState::Saved
}

/// 一覧から消せるか（#348）。Issue の作成の途中は、作った Issue と食い違わないように消せない。
pub fn can_delete(state: IdeaState) -> bool {
    !matches!(state, IdeaState::Creating | IdeaState::ColumnPending)
}

/// 直した本文。前と同じなら `None`（送らずに閉じる）。送れないときは、画面に出す理由を返す。
pub fn edited_text(raw: &str, current: &str) -> Result<Option<String>, String> {
    let text = input_text(raw)?;
    Ok((text != normalize(current)).then_some(text))
}

/// 消す前の確かめの文。消したあとどうなるかを、Issue の有無で言い分ける。
pub fn delete_note(state: IdeaState) -> &'static str {
    match state {
        IdeaState::Promoted => {
            "一覧から消します。作った Issue は GitHub に残ります。消した Idea はサービスの保存先に残り、手で戻せます。"
        }
        _ => {
            "一覧から消します。作りかけの下書きも消えます。消した Idea はサービスの保存先に残り、手で戻せます。"
        }
    }
}

/// Idea 1件で次にできること。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextStep {
    /// 作成先を選んで Issue にする。`resume` は、前の作成の結果が分かっていないとき。
    Promote {
        resume: bool,
    },
    /// Issue はできている。同じ作成先で Idea 列に入れ直す。
    PutInColumn(PromoteIdeaRequest),
    Nothing,
}

pub fn next_step(idea: &Idea) -> NextStep {
    match (idea.state, &idea.target) {
        (IdeaState::Saved, _) => NextStep::Promote { resume: false },
        (IdeaState::Creating, _) => NextStep::Promote { resume: true },
        (IdeaState::ColumnPending, Some(target)) => NextStep::PutInColumn(PromoteIdeaRequest {
            project: target.project.clone(),
            repo: Some(target.repo.clone()),
            content: None,
        }),
        // 作成先のない `column_pending` はサービスが作らない。
        (IdeaState::ColumnPending, None) | (IdeaState::Promoted, _) => NextStep::Nothing,
    }
}

/// Issue を作れる企画。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChoice {
    pub id: ProjectId,
    pub name: String,
    pub repos: Vec<RepoRef>,
}

/// サービスが返す企画のうち、リポジトリのあるもの。順はサービスのまま。
pub fn project_choices(projects: &[ProjectSummary]) -> Vec<ProjectChoice> {
    projects
        .iter()
        .filter(|p| !p.repos.is_empty())
        .map(|p| ProjectChoice {
            id: p.id.clone(),
            name: p.name.clone(),
            repos: p.repos.clone(),
        })
        .collect()
}

pub fn repo_label(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name)
}

/// 選んだ値（企画の ID と `owner/name`）から、Issue にする要求を作る。リポジトリが1つの企画は、
/// 企画を選べば足りる。選び終わっていなければ `None`。
pub fn promote_request(
    choices: &[ProjectChoice],
    project: &str,
    repo: &str,
) -> Option<PromoteIdeaRequest> {
    let choice = choices.iter().find(|c| c.id.0 == project)?;
    let repo = match choice.repos.as_slice() {
        [only] => only,
        repos => repos.iter().find(|r| repo_label(r) == repo)?,
    };
    Some(PromoteIdeaRequest {
        project: choice.id.clone(),
        repo: Some(repo.clone()),
        content: None,
    })
}

/// 利用者が作成先を選ぶ前の値。企画から開いた画面ではその企画で、Issue を作れない企画と
/// 全体の画面では作成先なし。
pub fn default_destination(
    choices: &[ProjectChoice],
    page_project: Option<&ProjectId>,
) -> (String, String) {
    page_project
        .filter(|id| choices.iter().any(|c| c.id == **id))
        .map(|id| (id.0.clone(), String::new()))
        .unwrap_or_default()
}

/// 保存するときの作成先。企画を選んでいなければ作成先なし。企画だけ選んでリポジトリが決まらないときは、
/// 画面に出す理由を返す。
pub fn input_target(
    choices: &[ProjectChoice],
    project: &str,
    repo: &str,
) -> Result<Option<IdeaTarget>, String> {
    if project.is_empty() {
        return Ok(None);
    }
    let chosen = promote_request(choices, project, repo)
        .and_then(|request| {
            Some(IdeaTarget {
                project: request.project,
                repo: request.repo?,
            })
        })
        .ok_or_else(|| "作成先のリポジトリを選んでください".to_owned())?;
    Ok(Some(chosen))
}

/// 企画の画面に出す Idea と、出さなかった数。企画の画面では、その企画を作成先にした Idea だけを出す。
/// 全体の画面（`page` が `None`）では全部を出す。
pub fn shown_ideas(ideas: &[Idea], page: Option<&ProjectId>) -> (Vec<Idea>, usize) {
    let Some(page) = page else {
        return (ideas.to_vec(), 0);
    };
    let shown: Vec<Idea> = ideas
        .iter()
        .filter(|idea| idea.target.as_ref().is_some_and(|t| &t.project == page))
        .cloned()
        .collect();
    let hidden = ideas.len() - shown.len();
    (shown, hidden)
}

/// 一覧の絞り込みで「作成先なし」を表す値。企画の ID には使われない（#353）。
pub const NO_PROJECT: &str = "-";

/// 一覧で絞り込む段階。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StageFilter {
    #[default]
    All,
    /// まだ Issue になっていない（作成が途中のものを含む）。
    Open,
    /// Issue 作成済み。
    Done,
}

impl StageFilter {
    pub const ALL: [StageFilter; 3] = [StageFilter::All, StageFilter::Open, StageFilter::Done];

    pub fn value(self) -> &'static str {
        match self {
            StageFilter::All => "",
            StageFilter::Open => "open",
            StageFilter::Done => "done",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StageFilter::All => "すべての状態",
            StageFilter::Open => "Issue にする前",
            StageFilter::Done => "Issue 作成済み",
        }
    }

    pub fn from_value(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|stage| stage.value() == value)
            .unwrap_or_default()
    }

    fn matches(self, idea: &Idea) -> bool {
        match self {
            StageFilter::All => true,
            StageFilter::Open => idea.state != IdeaState::Promoted,
            StageFilter::Done => idea.state == IdeaState::Promoted,
        }
    }
}

/// Idea の一覧の探し方（#353）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdeaFilter {
    /// 空白で区切った語が、すべて含まれる Idea だけを出す。大文字と小文字は区別しない。
    pub query: String,
    /// 作成先の企画の ID。空はすべて、[`NO_PROJECT`] は作成先なし。
    pub project: String,
    pub stage: StageFilter,
    /// 古い順に並べる。既定は新しい順。
    pub oldest_first: bool,
}

impl IdeaFilter {
    /// 何かで絞り込んでいるか（並べ方は含めない）。
    pub fn is_narrowed(&self) -> bool {
        !self.query.trim().is_empty() || !self.project.is_empty() || self.stage != StageFilter::All
    }
}

/// 探す語が当たる文。一言、下書きの題、作成先のリポジトリ、Issue の番号（`#12`）。
fn searchable(idea: &Idea) -> String {
    let mut text = idea.text.clone();
    if let Some(IdeaDraft::Ready(draft)) = &idea.draft {
        text.push('\n');
        text.push_str(&draft.title);
    }
    if let Some(target) = &idea.target {
        text.push('\n');
        text.push_str(&repo_label(&target.repo));
    }
    if let Some(issue) = &idea.issue {
        text.push_str(&format!("\n#{}", issue.number.0));
    }
    text.to_lowercase()
}

/// 絞り込んで並べた Idea。
pub fn filter_ideas(ideas: &[Idea], filter: &IdeaFilter) -> Vec<Idea> {
    let words: Vec<String> = filter
        .query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let mut shown: Vec<Idea> = ideas
        .iter()
        .filter(|idea| filter.stage.matches(idea))
        .filter(|idea| match filter.project.as_str() {
            "" => true,
            NO_PROJECT => idea.target.is_none(),
            project => idea.target.as_ref().is_some_and(|t| t.project.0 == project),
        })
        .filter(|idea| {
            words.is_empty() || {
                let text = searchable(idea);
                words.iter().all(|word| text.contains(word.as_str()))
            }
        })
        .cloned()
        .collect();
    // 同じ時刻は ID で並べ、取り直しても順が揺れないようにする。
    shown.small_sort_by(|a, b| {
        let order = a
            .created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.0.cmp(&b.id.0));
        if filter.oldest_first {
            order
        } else {
            order.reverse()
        }
    });
    shown
}

/// 作成先の選び方から、Issue にするボタンと相談するボタンが押せない理由。押せるなら `None`（#349）。
pub fn blocked_reason(
    choices: &[ProjectChoice],
    project: &str,
    repo: &str,
) -> Option<&'static str> {
    if project.is_empty() {
        return Some("企画を選ぶと、Issue にしたり AI と相談したりできます");
    }
    promote_request(choices, project, repo)
        .is_none()
        .then_some("リポジトリを選ぶと Issue にできます")
}

/// Issue にする欄で、最初に選んでおく作成先。保存のときか前に頼んだときの作成先があればそれを、
/// なければ画面を開いた企画を選ぶ。
pub fn promote_default(
    idea: &Idea,
    choices: &[ProjectChoice],
    page: Option<&ProjectId>,
) -> (String, String) {
    idea.target
        .as_ref()
        .map(|target| (target.project.0.clone(), repo_label(&target.repo)))
        .unwrap_or_else(|| default_destination(choices, page))
}

/// Idea について相談する会話を始める要求。会話用（`chat`）のセッションを企画に紐づけ、最初の発言に
/// Idea の文を入れる。鍵は Idea・企画・Issue の番号から決めるので、同じカードで押し直すと
/// サービスは前に始めた会話を返す（Issue ができたあとに押すと、Issue を書いた新しい会話になる）。
pub fn chat_request(idea: &Idea, project: &ProjectId) -> StartSessionRequest {
    let mut prompt = String::from(
        "次の Idea について相談したい。既存の Issue や Idea と重なっていないかを確かめ、\
         範囲と進め方を一緒に整理してほしい。リポジトリは書き換えない。\n\n",
    );
    prompt.push_str("Idea:\n");
    prompt.push_str(&idea.text);
    let issue = idea.issue.as_ref().map(|issue| issue.number.0);
    if let Some(issue) = &idea.issue {
        prompt.push_str(&format!("\n\nこの Idea から作った Issue: {}", issue.url));
    }
    let key = match issue {
        Some(number) => format!("idea-chat-{}-{}-{number}", idea.id.0, project.0),
        None => format!("idea-chat-{}-{}", idea.id.0, project.0),
    };
    StartSessionRequest {
        role: SessionRole::Chat,
        target: BindingTarget::Project(project.clone()),
        prompt: Some(prompt),
        model: None,
        effort: None,
        provider: None,
        idempotency_key: IdempotencyKey(key),
    }
}

/// 相談の会話を紐づける企画。Issue にした Idea はその企画、まだなら画面で選んでいる企画。
pub fn chat_project(idea: &Idea, selected: Option<&str>) -> Option<ProjectId> {
    idea.target
        .as_ref()
        .map(|target| target.project.clone())
        .or_else(|| {
            selected
                .filter(|id| !id.is_empty())
                .map(|id| ProjectId(id.to_owned()))
        })
}

/// 精査の確度のしきい値の欄（#203）を読む。0〜100 の整数だけを受ける。空欄は保存に使わない
/// （外すときは、専用のボタンを押す）。
pub fn parse_threshold(raw: &str) -> Result<u8, &'static str> {
    raw.trim()
        .parse::<u8>()
        .ok()
        .filter(|threshold| *threshold <= 100)
        .ok_or("しきい値は 0〜100 の整数で入れてください。")
}

/// 今のしきい値の文。
pub fn threshold_text(threshold: Option<u8>) -> String {
    threshold.map_or_else(
        || "今は未設定です。何も自動で進みません。".to_owned(),
        |threshold| format!("今のしきい値は {threshold}% です。"),
    )
}

/// 「遅い」にするまでの分の欄（#1769）を読む。1 以上の整数だけを受ける。
pub fn parse_slow_minutes(raw: &str) -> Result<u32, &'static str> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|minutes| *minutes >= 1)
        .ok_or("分は 1 以上の整数で入れてください。")
}

/// 今の「遅い」のしきい値の文。保存していなければ、サービスの既定の分を出す。
pub fn slow_run_text(threshold: Option<SlowRunThreshold>, default_minutes: u32) -> String {
    match threshold {
        None => format!("今は既定で、{default_minutes}分を超えると「遅い」と出します。"),
        Some(SlowRunThreshold::Minutes(minutes)) => {
            format!("今は、{minutes}分を超えると「遅い」と出します。")
        }
        Some(SlowRunThreshold::Off) => "今は警告しません。".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_slow_run_threshold_is_a_whole_number_of_minutes_from_1() {
        assert_eq!(super::parse_slow_minutes("1"), Ok(1));
        assert_eq!(super::parse_slow_minutes(" 45 "), Ok(45));
        for raw in ["", "0", "-1", "1.5", "三十"] {
            assert!(super::parse_slow_minutes(raw).is_err(), "{raw}");
        }
        assert!(super::slow_run_text(None, 30).contains("既定で、30分"));
        assert!(super::slow_run_text(Some(SlowRunThreshold::Off), 30).contains("警告しません"));
    }

    #[test]
    fn a_confidence_threshold_is_a_whole_number_from_0_to_100() {
        assert_eq!(super::parse_threshold("0"), Ok(0));
        assert_eq!(super::parse_threshold(" 100 "), Ok(100));
        for raw in ["", "101", "-1", "80.5", "八十"] {
            assert!(super::parse_threshold(raw).is_err(), "{raw}");
        }
        assert!(super::threshold_text(None).contains("未設定"));
    }

    use deck_api::{IdeaId, IdeaIssue, IssueNumber, Timestamp};

    use super::*;

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: name.into(),
        }
    }

    fn choice(id: &str, repos: &[&str]) -> ProjectChoice {
        ProjectChoice {
            id: ProjectId(id.into()),
            name: id.into(),
            repos: repos.iter().map(|name| repo(name)).collect(),
        }
    }

    fn idea(state: IdeaState, target: Option<IdeaTarget>) -> Idea {
        Idea {
            id: IdeaId("20261203-000000-1".into()),
            text: "一言".into(),
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            state,
            target,
            issue: None,
            error: None,
            draft: None,
        }
    }

    #[test]
    fn input_is_trimmed_and_limited_by_characters() {
        assert_eq!(input_text("  一言\r\n続き \n"), Ok("一言\n続き".to_owned()));
        assert!(input_text(" \n ").is_err());
        let max = "あ".repeat(IDEA_TEXT_MAX_CHARS);
        assert_eq!(input_text(&format!(" {max} ")), Ok(max.clone()));
        assert!(
            input_text(&format!("{max}あ"))
                .unwrap_err()
                .contains("2001")
        );
    }

    #[test]
    fn the_same_text_and_target_are_resent_with_the_same_key() {
        let mut count = 0;
        let mut next = || {
            count += 1;
            IdempotencyKey(format!("k{count}"))
        };
        let mut key = SendKey::default();
        let to = Some(IdeaTarget {
            project: ProjectId("p".into()),
            repo: repo("r"),
        });
        let mut send = |key: &mut SendKey, text, target: &Option<IdeaTarget>| {
            key.request(text, target.clone(), &mut next)
        };
        assert_eq!(send(&mut key, "a", &None).idempotency_key.0, "k1");
        assert_eq!(send(&mut key, "a", &None).idempotency_key.0, "k1");
        assert_eq!(send(&mut key, "b", &None).idempotency_key.0, "k2");
        let with_target = send(&mut key, "b", &to);
        assert_eq!(with_target.idempotency_key.0, "k3");
        assert_eq!(with_target.project, Some(ProjectId("p".into())));
        assert_eq!(with_target.repo, Some(repo("r")));
        key.saved();
        assert_eq!(send(&mut key, "b", &to).idempotency_key.0, "k4");
    }

    #[test]
    fn next_step_follows_the_state() {
        let target = IdeaTarget {
            project: ProjectId("p".into()),
            repo: repo("r"),
        };
        assert_eq!(
            next_step(&idea(IdeaState::Saved, None)),
            NextStep::Promote { resume: false }
        );
        assert_eq!(
            next_step(&idea(IdeaState::Creating, Some(target.clone()))),
            NextStep::Promote { resume: true }
        );
        assert_eq!(
            next_step(&idea(IdeaState::ColumnPending, Some(target.clone()))),
            NextStep::PutInColumn(PromoteIdeaRequest {
                project: target.project.clone(),
                repo: Some(target.repo.clone()),
                content: None,
            })
        );
        assert_eq!(
            next_step(&idea(IdeaState::Promoted, Some(target))),
            NextStep::Nothing
        );
    }

    #[test]
    fn the_project_of_the_page_is_the_default_destination() {
        let choices = [choice("one", &["a"])];
        let default = |id: &str| default_destination(&choices, Some(&ProjectId(id.into())));
        assert_eq!(default("one"), ("one".to_owned(), String::new()));
        assert_eq!(default("no-repo"), (String::new(), String::new()));
        assert_eq!(
            default_destination(&choices, None),
            (String::new(), String::new())
        );
    }

    #[test]
    fn a_repo_must_be_chosen_only_when_there_are_several() {
        let choices = [choice("one", &["a"]), choice("two", &["b", "c"])];
        let one = promote_request(&choices, "one", "").unwrap();
        assert_eq!(one.repo, Some(repo("a")));
        assert_eq!(promote_request(&choices, "two", ""), None);
        let two = promote_request(&choices, "two", "o/c").unwrap();
        assert_eq!(two.project, ProjectId("two".into()));
        assert_eq!(two.repo, Some(repo("c")));
        assert_eq!(promote_request(&choices, "", "o/a"), None);
        assert_eq!(input_target(&choices, "", ""), Ok(None));
        assert!(input_target(&choices, "two", "").is_err());
        assert_eq!(
            input_target(&choices, "one", "").unwrap().unwrap().repo,
            repo("a")
        );
    }

    #[test]
    fn a_chat_is_a_chat_session_on_the_project_with_the_idea_text() {
        let project = ProjectId("p".into());
        let request = chat_request(&idea(IdeaState::Saved, None), &project);
        assert_eq!(request.role, SessionRole::Chat);
        assert_eq!(request.target, BindingTarget::Project(project.clone()));
        assert!(request.prompt.as_deref().unwrap().ends_with("Idea:\n一言"));
        // 押し直しても同じ会話に戻るよう、鍵は毎回同じにする。
        let again = chat_request(&idea(IdeaState::Saved, None), &project);
        assert_eq!(request.idempotency_key, again.idempotency_key);
        assert_eq!(request.prompt, again.prompt);
    }

    #[test]
    fn a_chat_after_the_issue_names_the_issue_and_uses_another_key() {
        let project = ProjectId("p".into());
        let before = chat_request(&idea(IdeaState::Saved, None), &project);
        let mut promoted = idea(IdeaState::Promoted, None);
        promoted.issue = Some(IdeaIssue {
            number: IssueNumber(197),
            url: "https://github.com/o/r/issues/197".into(),
        });
        let after = chat_request(&promoted, &project);
        assert!(after.prompt.unwrap().contains("issues/197"));
        assert_ne!(before.idempotency_key, after.idempotency_key);
        let other = chat_request(&idea(IdeaState::Saved, None), &ProjectId("q".into()));
        assert_ne!(before.idempotency_key, other.idempotency_key);
    }

    #[test]
    fn the_chat_goes_to_the_issue_project_first() {
        let target = IdeaTarget {
            project: ProjectId("issue".into()),
            repo: repo("r"),
        };
        let promoted = idea(IdeaState::Promoted, Some(target));
        assert_eq!(
            chat_project(&promoted, Some("chosen")),
            Some(ProjectId("issue".into()))
        );
        let saved = idea(IdeaState::Saved, None);
        assert_eq!(
            chat_project(&saved, Some("chosen")),
            Some(ProjectId("chosen".into()))
        );
        assert_eq!(chat_project(&saved, Some("")), None);
        assert_eq!(chat_project(&saved, None), None);
    }

    #[test]
    fn a_project_page_shows_only_the_ideas_for_that_project() {
        let target = |project: &str| IdeaTarget {
            project: ProjectId(project.into()),
            repo: repo("r"),
        };
        let mut ideas = vec![
            idea(IdeaState::Saved, Some(target("p"))),
            idea(IdeaState::Saved, Some(target("q"))),
            idea(IdeaState::Saved, None),
        ];
        for (n, idea) in ideas.iter_mut().enumerate() {
            idea.id = IdeaId(format!("i{n}"));
        }
        let page = ProjectId("p".into());
        let (shown, hidden) = shown_ideas(&ideas, Some(&page));
        assert_eq!(
            shown.iter().map(|i| i.id.0.as_str()).collect::<Vec<_>>(),
            ["i0"]
        );
        assert_eq!(hidden, 2);
        let (all, hidden) = shown_ideas(&ideas, None);
        assert_eq!(all.len(), 3);
        assert_eq!(hidden, 0);
    }

    #[test]
    fn promote_defaults_to_the_saved_target_then_the_page_project() {
        let choices = [choice("p", &["a"]), choice("q", &["b"])];
        let page = ProjectId("p".into());
        let saved = idea(IdeaState::Saved, None);
        assert_eq!(
            promote_default(&saved, &choices, Some(&page)),
            ("p".into(), String::new())
        );
        assert_eq!(
            promote_default(&saved, &choices, None),
            (String::new(), String::new())
        );
        let targeted = idea(
            IdeaState::Creating,
            Some(IdeaTarget {
                project: ProjectId("q".into()),
                repo: repo("b"),
            }),
        );
        assert_eq!(
            promote_default(&targeted, &choices, Some(&page)),
            ("q".into(), "o/b".into())
        );
    }

    fn at(id: &str, secs: i64, text: &str, state: IdeaState, project: Option<&str>) -> Idea {
        Idea {
            id: IdeaId(id.into()),
            text: text.into(),
            created_at: Timestamp::from_unix_secs(secs).unwrap(),
            state,
            target: project.map(|p| IdeaTarget {
                project: ProjectId(p.into()),
                repo: repo("deck"),
            }),
            issue: None,
            error: None,
            draft: None,
        }
    }

    fn ids(ideas: &[Idea]) -> Vec<&str> {
        ideas.iter().map(|idea| idea.id.0.as_str()).collect()
    }

    #[test]
    fn the_list_is_newest_first_unless_asked_otherwise() {
        let ideas = [
            at("a", 10, "古い", IdeaState::Saved, None),
            at("b", 30, "新しい", IdeaState::Saved, None),
            at("c", 20, "中", IdeaState::Saved, None),
        ];
        let filter = IdeaFilter::default();
        assert_eq!(ids(&filter_ideas(&ideas, &filter)), ["b", "c", "a"]);
        let oldest = IdeaFilter {
            oldest_first: true,
            ..IdeaFilter::default()
        };
        assert_eq!(ids(&filter_ideas(&ideas, &oldest)), ["a", "c", "b"]);
    }

    #[test]
    fn every_word_of_the_query_must_match_ignoring_case() {
        let mut drafted = at("a", 1, "通知を まとめる", IdeaState::Saved, None);
        drafted.draft = Some(IdeaDraft::Ready(deck_api::IssueText {
            title: "Push Notice".into(),
            body: "本文には当てない".into(),
        }));
        let mut done = at("b", 2, "看板を広く", IdeaState::Promoted, Some("p"));
        done.issue = Some(IdeaIssue {
            number: IssueNumber(42),
            url: "https://github.com/o/deck/issues/42".into(),
        });
        let ideas = [drafted, done];
        let find = |query: &str| {
            let filter = IdeaFilter {
                query: query.into(),
                ..IdeaFilter::default()
            };
            ids(&filter_ideas(&ideas, &filter))
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(find("通知 notice"), ["a"]);
        assert_eq!(find("通知 看板"), Vec::<String>::new());
        assert_eq!(find("#42"), ["b"]);
        assert_eq!(find("o/deck"), ["b"]);
        assert_eq!(find("本文"), Vec::<String>::new());
        assert_eq!(find("  "), ["b", "a"]);
    }

    #[test]
    fn the_project_and_stage_narrow_the_list() {
        let ideas = [
            at("a", 1, "x", IdeaState::Saved, None),
            at("b", 2, "x", IdeaState::Creating, Some("p")),
            at("c", 3, "x", IdeaState::Promoted, Some("p")),
            at("d", 4, "x", IdeaState::Saved, Some("q")),
        ];
        let by = |project: &str, stage: StageFilter| {
            let filter = IdeaFilter {
                project: project.into(),
                stage,
                ..IdeaFilter::default()
            };
            assert_eq!(
                filter.is_narrowed(),
                !project.is_empty() || stage != StageFilter::All
            );
            ids(&filter_ideas(&ideas, &filter))
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(by("p", StageFilter::All), ["c", "b"]);
        assert_eq!(by(NO_PROJECT, StageFilter::All), ["a"]);
        assert_eq!(by("", StageFilter::Open), ["d", "b", "a"]);
        assert_eq!(by("p", StageFilter::Done), ["c"]);
        assert_eq!(StageFilter::from_value("done"), StageFilter::Done);
        assert_eq!(StageFilter::from_value("?"), StageFilter::All);
    }

    #[test]
    fn the_reason_names_what_is_left_to_choose() {
        let choices = [choice("one", &["a"]), choice("two", &["a", "b"])];
        assert_eq!(
            blocked_reason(&choices, "", ""),
            Some("企画を選ぶと、Issue にしたり AI と相談したりできます")
        );
        assert_eq!(
            blocked_reason(&choices, "two", ""),
            Some("リポジトリを選ぶと Issue にできます")
        );
        assert_eq!(blocked_reason(&choices, "one", ""), None);
        assert_eq!(blocked_reason(&choices, "two", "o/b"), None);
    }

    #[test]
    fn edit_and_delete_follow_the_state() {
        assert!(can_edit(IdeaState::Saved));
        assert!(!can_edit(IdeaState::Creating));
        assert!(!can_edit(IdeaState::Promoted));
        assert!(can_delete(IdeaState::Saved));
        assert!(can_delete(IdeaState::Promoted));
        assert!(!can_delete(IdeaState::Creating));
        assert!(!can_delete(IdeaState::ColumnPending));
        assert!(delete_note(IdeaState::Promoted).contains("GitHub に残ります"));
        assert!(delete_note(IdeaState::Saved).contains("下書き"));
    }

    #[test]
    fn edited_text_skips_unchanged_and_checks_the_input() {
        assert_eq!(edited_text("  同じ\r\n", "同じ"), Ok(None));
        assert_eq!(edited_text("新しい", "古い"), Ok(Some("新しい".to_owned())));
        assert!(edited_text("   ", "古い").is_err());
        let long = "あ".repeat(IDEA_TEXT_MAX_CHARS + 1);
        assert!(edited_text(&long, "古い").is_err());
    }

    #[test]
    fn long_text_folds_many_lines_or_many_chars() {
        assert!(!long_text("一言だけ"));
        assert!(long_text("## 見出し\n- 1\n- 2\n- 3\n- 4\n- 5\n- 6"));
        assert!(long_text(&"あ".repeat(281)));
    }
}
