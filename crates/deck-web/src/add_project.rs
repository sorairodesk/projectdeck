//! 画面から企画を足す・外すところ（#419）の決め事。ブラウザにも通信にも依存しないので、native の試験で確かめる。
//!
//! 足してよいかを決めるのはサービスで、ここは、確かめる前に押せないようにすることと、言葉を持つ。

use deck_api::{
    AddProjectRequest, CheckedRepo, IssueNumber, ProjectCheck, ProjectClone, ProjectCloneState,
    ProjectId, ProjectRegistry, RegisteredProject, SourceKind, StateSnapshot, SuggestedProject,
    Timestamp,
};

use crate::base::ClientError;

/// 手元の clone を用意しない企画に出す文。
pub const BOARD_ONLY: &str =
    "看板・Idea・会話だけを使えます。作業を始めるには、手元の clone が要ります。";

/// 既定と違う起点の枝の注意。
pub const OFF_DEFAULT: &str =
    "既定の枝でない枝に向けた PR は、merge しても Issue が自動で閉じません。";

/// 足したあと、最初の取得を待つ長さ。サービスの定期の処理は90秒ごとで、前の取得から60秒空ける。
const FIRST_ISSUES_SECS: i64 = 210;

/// 足したあとの取得とみなすまでの間。足したときに始まっていた取得が、あとから終わることがある。
const FIRST_FETCH_SECS: i64 = 60;

/// 新しい ID の長さ。サービスの決まり（`project_registry.rs`）と同じ。
const MAX_ID_LEN: usize = 63;
const MAX_NAME_CHARS: usize = 80;

/// 確かめた結果と、そのとき入れてあったリポジトリと起点の枝の文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub asked: String,
    pub base: String,
    pub result: ProjectCheck,
}

/// 足す画面に入れた値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddForm {
    pub repo: String,
    /// 作業を始める起点の枝。空なら GitHub の既定の枝。
    pub base: String,
    /// 作業もできるよう、手元の clone を用意する。
    pub clone: bool,
    pub id: String,
    pub name: String,
    pub checked: Option<Checked>,
    /// 最後に出たおすすめ。間に足せないリポジトリを確かめても忘れず、書き換えたかを見分ける。
    pub offered: Option<SuggestedProject>,
}

impl Default for AddForm {
    fn default() -> Self {
        Self {
            repo: String::new(),
            base: String::new(),
            clone: true,
            id: String::new(),
            name: String::new(),
            checked: None,
            offered: None,
        }
    }
}

impl AddForm {
    /// リポジトリ `asked` と起点の枝 `base` を確かめた結果を入れる。おすすめの ID と名前は、利用者が書き換えていなければ入れ替える。前の企画の続きなら、
    /// ID はいつもその企画のものにする。
    pub fn put_check(&mut self, asked: String, base: String, result: ProjectCheck) {
        if let Some(new) = &result.suggested {
            let before = self.offered.replace(new.clone());
            let untouched = |text: &str, old: Option<&str>| {
                text.trim().is_empty() || old.is_some_and(|old| old == text)
            };
            // 前の続きの ID は選べなかったので、利用者が書いたものではない。
            let locked = before.as_ref().is_some_and(|b| b.resumes);
            let old_id = before.as_ref().map(|b| b.id.0.as_str());
            if new.resumes || locked || untouched(&self.id, old_id) {
                self.id = new.id.0.clone();
            }
            if untouched(&self.name, before.as_ref().map(|b| b.name.as_str())) {
                self.name = new.name.clone();
            }
        }
        self.checked = Some(Checked {
            asked,
            base,
            result,
        });
    }

    /// 今のリポジトリと起点の枝を確かめた結果。どちらかを変えたら、確かめ直すまで `None`。
    pub fn current(&self) -> Option<&ProjectCheck> {
        self.checked
            .as_ref()
            .filter(|c| c.asked == self.repo.trim() && c.base == self.base.trim())
            .map(|checked| &checked.result)
    }

    /// 前の企画の続きなので、ID を変えられない。
    pub fn id_locked(&self) -> bool {
        let suggested = self.current().and_then(|c| c.suggested.as_ref());
        suggested.is_some_and(|s| s.resumes)
    }

    /// 足す要求。まだ足せなければ、そのわけ。
    pub fn request(&self) -> Result<AddProjectRequest, &'static str> {
        let Some(check) = self.current() else {
            return Err(match &self.checked {
                Some(checked) if checked.asked == self.repo.trim() => {
                    "起点の枝を変えたので、もう一度確かめてください。"
                }
                Some(_) => "リポジトリを変えたので、もう一度確かめてください。",
                None => "先にリポジトリを確かめてください。",
            });
        };
        if !check.refusals.is_empty() || check.suggested.is_none() {
            return Err("このリポジトリは足せません。わけは上にあります。");
        }
        let id = self.id.trim();
        if !self.id_locked() && !is_new_id(id) {
            return Err(
                "ID は英小文字・数字・- だけで、先頭を - 以外にして書いてください（63文字まで）。",
            );
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
            return Err("名前は1〜80文字で書いてください。");
        }
        Ok(AddProjectRequest {
            id: ProjectId(id.into()),
            name: name.into(),
            // GitHub で名前が変わったかは、入れた名前のほうで見る。
            repo: self.repo.trim().into(),
            expected_login: check.login.clone(),
            clone: self.clone,
            // 確かめた枝だけを送る。既定の枝と同じなら、サービスは応答に入れない。
            base: check.base.clone(),
        })
    }
}

fn is_new_id(id: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=MAX_ID_LEN).contains(&id.len())
        && id.bytes().all(|b| plain(b) || b == b'-')
        && !id.starts_with('-')
}

/// 企画を足すことも外すこともできないわけ。読めなければ `None`（失敗は別に出す）。
pub fn closed(registry: &ProjectRegistry) -> Option<String> {
    if let Some(why) = &registry.read_only {
        return Some(why.clone());
    }
    let why = registry.unreadable.as_ref()?;
    Some(why.clone())
}

/// 足す・外すの失敗の文。サービスの文は、そのまま読める（「登録は済んでいるが」のように、途中まで済んだことも言う）。
/// 応答がなければ、サービスでは済んでいることがある。
pub fn failed(error: &ClientError) -> String {
    match error {
        ClientError::Api(_) => error.to_string(),
        _ => format!("終わったかを確かめられませんでした。同じ内容で、もう一度押せます：{error}"),
    }
}

/// 公開か非公開か。
pub fn visibility(repo: &CheckedRepo) -> &'static str {
    match repo.private {
        true => "非公開",
        false => "公開（だれでも読めます）",
    }
}

/// リポジトリの大きさ。
pub fn size_text(kib: u64) -> String {
    match kib {
        0..1_024 => format!("{kib} KB"),
        1_024..1_048_576 => format!("約 {} MB", kib / 1_024),
        _ => format!("約 {:.1} GB", kib as f64 / 1_048_576.0),
    }
}

/// 確かめ終わったことの読み上げ。
pub fn check_said(check: &ProjectCheck) -> String {
    if !check.refusals.is_empty() || check.suggested.is_none() {
        return "確かめました。このリポジトリは足せません。".into();
    }
    match check.warnings.len() {
        0 => "確かめました。足せます。".into(),
        n => format!("確かめました。足せます。注意が{n}件あります。"),
    }
}

/// 画面から足して、外していない企画。
fn registered<'a>(registry: &'a ProjectRegistry, id: &ProjectId) -> Option<&'a RegisteredProject> {
    let mut found = registry.projects.iter();
    found.find(|p| &p.id == id && p.removed_at.is_none())
}

/// 企画の画面の上に出す帯。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedBand {
    /// 足したばかりで、最初の Issue がまだ並んでいない。
    pub loading: bool,
    /// 手元の clone がまだない企画の様子。作業を始められるなら `None`。
    pub clone: Option<CloneBand>,
    /// 前の作業フォルダが残っていて、始められない Issue。
    pub stuck: Vec<IssueNumber>,
}

/// 手元の clone がまだない企画の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloneBand {
    /// 用意していない。`base` は、もう決めてある起点の枝。
    BoardOnly { base: Option<String> },
    /// 用意している（順番待ちも）。
    Preparing,
    /// 用意できなかったわけ。
    Failed(String),
    /// 開いている間にできた。初めからできていた企画では出さない（[`CloneBand::follow`]）。
    Made,
}

impl CloneBand {
    pub fn text(&self) -> String {
        match self {
            Self::BoardOnly { .. } => BOARD_ONLY.into(),
            Self::Preparing => {
                "手元の clone を用意しています。できると、作業を始められます。".into()
            }
            Self::Failed(why) => format!("手元の clone を用意できませんでした：{why}"),
            Self::Made => "手元の clone を用意できました。作業を始められます。".into(),
        }
    }

    /// 今の様子 `now` から出すもの。`before` は前に出していたもの、`asked` はこの画面で用意を頼んだか。待っていたものが
    /// できたら、欄を消さずに「できた」に替える（消すと、欄の中の焦点が失われる）。
    pub fn follow(
        now: Option<Self>,
        startable: bool,
        before: Option<&Self>,
        asked: bool,
    ) -> Option<Self> {
        let waited = asked || matches!(before, Some(Self::Preparing | Self::Made));
        now.or_else(|| (startable && waited).then_some(Self::Made))
    }
}

fn clone_band(project: &RegisteredProject) -> Option<CloneBand> {
    let Some(clone) = &project.clone else {
        // 設定のファイルに clone の場所があれば、Deck は用意しないが始められる。
        let base = project.base.clone();
        return (!project.startable).then_some(CloneBand::BoardOnly { base });
    };
    match clone.state {
        ProjectCloneState::Missing | ProjectCloneState::Queued | ProjectCloneState::Cloning => {
            Some(CloneBand::Preparing)
        }
        ProjectCloneState::Ready => None,
        ProjectCloneState::Failed => {
            let why = clone.reason.clone();
            Some(CloneBand::Failed(
                why.unwrap_or_else(|| "わけが分からない".into()),
            ))
        }
    }
}

/// `id` が画面から足した企画で、作業を始められるか。
pub fn startable(registry: &ProjectRegistry, id: &ProjectId) -> bool {
    registered(registry, id).is_some_and(|project| {
        // サービスは2つを別々に見るので、ちょうどできたときの返事では `startable` だけが古いことがある。
        let ready = |clone: &ProjectClone| clone.state == ProjectCloneState::Ready;
        project.startable || project.clone.as_ref().is_some_and(ready)
    })
}

/// 「始められない Issue」の番号の並び。
pub fn stuck_text(issues: &[IssueNumber]) -> String {
    let numbers: Vec<_> = issues.iter().map(|n| format!("#{}", n.0)).collect();
    format!(
        "前の作業フォルダが残っているので始められない Issue：{}",
        numbers.join("、")
    )
}

/// 「企画の設定」に出す、起点の枝と clone の場所。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub base: Option<String>,
    pub path: Option<String>,
}

/// `id` が画面から足した企画で、決めた枝か clone があれば、その場所。
pub fn place(registry: &ProjectRegistry, id: &ProjectId) -> Option<Place> {
    let project = registered(registry, id)?;
    let place = Place {
        base: project.base.clone(),
        path: project.clone.as_ref().and_then(|clone| clone.path.clone()),
    };
    (place.base.is_some() || place.path.is_some()).then_some(place)
}

/// `id` が画面から足した企画なら、出すもの。何もなければ `None`。
pub fn added_band(
    registry: &ProjectRegistry,
    snapshot: &StateSnapshot,
    id: &ProjectId,
    now: Timestamp,
) -> Option<AddedBand> {
    let project = registered(registry, id)?;
    let listed = snapshot.works.iter().any(|w| &w.work.project == id);
    let waited = project.added_at.secs_until(now);
    // 取得の時刻は、画面が全体を取り直したときに届く（成功が続く間は出来事にならない）。
    // 足したあとに取得が済んでいれば、開いた Issue のないリポジトリ。
    let fetched = snapshot.sources.iter().any(|source| {
        source.source == SourceKind::GitHub
            && (source.last_success_at)
                .is_some_and(|at| project.added_at.secs_until(at) >= FIRST_FETCH_SECS)
    });
    let band = AddedBand {
        loading: !listed && !fetched && waited < FIRST_ISSUES_SECS,
        clone: clone_band(project),
        stuck: (project.clone.as_ref()).map_or_else(Vec::new, |clone| clone.stuck_issues.clone()),
    };
    (band.loading || band.clone.is_some() || !band.stuck.is_empty()).then_some(band)
}

/// 「企画の設定」の、外すところに出すもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// 押せる。
    Open,
    /// 画面から足したが、設定のファイルの企画に負けるなどで使っていない。わけを添えて、押せる。
    Unused(String),
    /// 画面から足した企画だが、いまは外せないわけがある。
    Closed(String),
    /// もう外してある。
    Removed,
    /// 設定のファイルの企画。`also_added` は、画面から足した件も残っているか。
    Config { also_added: bool },
    /// どちらにも見つからない企画（設定のファイルから消したものなど）。外すものがない。
    Neither,
}

pub fn removal(registry: &ProjectRegistry, id: &ProjectId) -> Removal {
    let same = |other: &str| other.eq_ignore_ascii_case(&id.0);
    let mut unused = registry.unused.iter();
    let unused = unused.find(|item| same(&item.id));
    if registry.config_projects.iter().any(|own| same(&own.0)) {
        return Removal::Config {
            also_added: unused.is_some_and(|item| item.config_wins),
        };
    }
    // 記録を読めなければ、足した企画かも分からない。
    if registry.unreadable.is_some() {
        return closed(registry).map_or(Removal::Neither, Removal::Closed);
    }
    // 手で直して同じ ID の件が2つあれば、サービスが見るのは `projects` に出る件だけ。使っていない件は外せないので言わない。
    let open = match unused {
        _ if registered(registry, id).is_some() => Removal::Open,
        _ if registry.projects.iter().any(|p| &p.id == id) => return Removal::Removed,
        Some(item) => Removal::Unused(item.reason.clone()),
        None => return Removal::Neither,
    };
    closed(registry).map_or(open, Removal::Closed)
}

#[cfg(test)]
mod tests {
    use deck_api::{
        FetchState, ProjectClone, RepoRef, Rev, SourceStatus, SuggestedProject, UnusedProject,
        WorkSummary,
    };

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "owner".into(),
            name: "Example".into(),
        }
    }

    fn check(id: &str, resumes: bool) -> ProjectCheck {
        ProjectCheck {
            login: "me".into(),
            found: Some(CheckedRepo {
                repo: repo(),
                private: true,
                default_branch: Some("main".into()),
                size_kib: Some(12),
            }),
            suggested: Some(SuggestedProject {
                id: ProjectId(id.into()),
                name: "Example".into(),
                resumes,
            }),
            base: None,
            refusals: vec![],
            warnings: vec![],
        }
    }

    fn form(asked: &str, result: ProjectCheck) -> AddForm {
        let mut form = AddForm {
            repo: asked.into(),
            ..AddForm::default()
        };
        form.put_check(asked.trim().into(), String::new(), result);
        form
    }

    #[test]
    fn nothing_is_added_before_the_repository_is_checked() {
        let mut fresh = AddForm {
            repo: "owner/example".into(),
            id: "example".into(),
            name: "Example".into(),
            ..AddForm::default()
        };
        assert!(fresh.request().unwrap_err().contains("先にリポジトリ"));
        fresh.put_check(
            "owner/example".into(),
            String::new(),
            check("example", false),
        );
        let request = fresh.request().unwrap();
        assert_eq!(request.id.0, "example");
        assert_eq!(request.repo, "owner/example");
        assert_eq!(request.expected_login, "me");
        // リポジトリを変えたら、確かめ直すまで足せない。入れた値は残り、元に戻せばまた足せる。
        fresh.name = "手引き".into();
        fresh.repo = "owner/other".into();
        assert!(fresh.current().is_none());
        assert!(fresh.request().unwrap_err().contains("もう一度確かめて"));
        assert_eq!(fresh.name, "手引き");
        fresh.repo = " owner/example ".into();
        assert_eq!(fresh.request().unwrap().name, "手引き");
    }

    #[test]
    fn a_refused_repository_cannot_be_added() {
        let refused = ProjectCheck {
            refusals: vec!["読めない".into()],
            ..check("example", false)
        };
        assert!(check_said(&refused).contains("足せません"));
        assert!(form("owner/example", refused).request().is_err());
        let taken = ProjectCheck {
            suggested: None,
            ..check("example", false)
        };
        assert!(check_said(&taken).contains("足せません"));
        assert!(form("owner/example", taken).request().is_err());
    }

    #[test]
    fn a_new_check_keeps_what_the_user_wrote() {
        let mut form = form("owner/example", check("example", false));
        assert_eq!(
            (form.id.as_str(), form.name.as_str()),
            ("example", "Example")
        );
        form.name = "手引き".into();
        form.repo = "owner/other".into();
        form.put_check("owner/other".into(), String::new(), check("other", false));
        assert_eq!((form.id.as_str(), form.name.as_str()), ("other", "手引き"));
        form.id = "mine".into();
        form.put_check("owner/other".into(), String::new(), check("other", false));
        assert_eq!(form.id, "mine");
        // 前の企画の続きは、前の ID でだけ足せる。小文字でない ID もある。
        form.put_check("owner/other".into(), String::new(), check("Old_One", true));
        assert!(form.id_locked());
        assert_eq!(form.request().unwrap().id.0, "Old_One");
        // 続きでないリポジトリに替えたら、その ID は残さない。
        form.put_check("owner/other".into(), String::new(), check("other", false));
        assert_eq!(form.id, "other");
    }

    #[test]
    fn the_branch_that_was_checked_is_the_one_sent() {
        // 初めの形のままなら、clone を用意し、枝は送らない。
        let mut form = form("owner/example", check("example", false));
        let request = form.request().unwrap();
        assert!(request.clone);
        assert_eq!(request.base, None);
        let sent = serde_json::to_value(&request).unwrap();
        assert_eq!((&sent["clone"], sent.get("base")), (&true.into(), None));
        form.clone = false;
        let sent = serde_json::to_value(form.request().unwrap()).unwrap();
        assert_eq!(sent.get("clone"), None);
        // 枝を変えたら、確かめ直すまで足せない。元に戻せば足せる。
        form.base = "develop".into();
        assert!(form.request().unwrap_err().starts_with("起点の枝を変えた"));
        form.base = "  ".into();
        assert!(form.request().is_ok());
        form.base = " develop ".into();
        let on = |base: Option<&str>| ProjectCheck {
            base: base.map(String::from),
            ..check("example", false)
        };
        form.put_check(
            "owner/example".into(),
            "develop".into(),
            on(Some("develop")),
        );
        assert_eq!(form.request().unwrap().base.as_deref(), Some("develop"));
        // 既定の枝を書いたときは、応答に枝がない。既定に従う。
        form.base = "main".into();
        assert!(form.request().is_err());
        form.put_check("owner/example".into(), "main".into(), on(None));
        assert_eq!(form.request().unwrap().base, None);
        // リポジトリも変えたら、そちらを言う。
        form.repo = "owner/other".into();
        assert!(
            form.request()
                .unwrap_err()
                .starts_with("リポジトリを変えた")
        );
    }

    /// 後から変えられない ID なので、間に打ち間違いを挟んでも、前のリポジトリの ID を残さない。
    #[test]
    fn a_refused_check_in_between_does_not_leave_the_former_id() {
        let refused = || ProjectCheck {
            suggested: None,
            refusals: vec!["読めない".into()],
            ..check("none", false)
        };
        let mut form = form("owner/a", check("a", false));
        form.put_check("owner/none".into(), String::new(), refused());
        form.repo = "owner/c".into();
        form.put_check("owner/c".into(), String::new(), check("c", false));
        assert_eq!(form.request().unwrap().id.0, "c");
        // 続きの企画の ID も残さない。書き換えた名前は残す。
        form.put_check("owner/c".into(), String::new(), check("Old_One", true));
        form.name = "手引き".into();
        form.put_check("owner/none".into(), String::new(), refused());
        form.put_check("owner/c".into(), String::new(), check("c", false));
        let request = form.request().unwrap();
        assert_eq!(
            (request.id.0.as_str(), request.name.as_str()),
            ("c", "手引き")
        );
    }

    #[test]
    fn a_failure_without_an_answer_does_not_say_it_was_not_done() {
        let api = ClientError::Api(deck_api::ApiError {
            kind: deck_api::ApiErrorKind::Conflict,
            message: "登録は済んでいるが、残りがある".into(),
            hint: None,
            approval_kind: None,
        });
        assert_eq!(failed(&api), "登録は済んでいるが、残りがある");
        let lost = failed(&ClientError::Offline("時間切れ".into()));
        assert!(lost.contains("もう一度押せます") && lost.contains("時間切れ"));
    }

    #[test]
    fn the_id_and_the_name_are_checked_before_sending() {
        let mut form = form("owner/example", check("example", false));
        for bad in ["", "-a", "A", "a_b", "企画", &"a".repeat(64)] {
            form.id = bad.into();
            assert!(form.request().unwrap_err().starts_with("ID は"), "{bad}");
        }
        for good in ["a", "0-a", &"a".repeat(63)] {
            form.id = good.into();
            assert!(form.request().is_ok(), "{good}");
        }
        for bad in ["", "  ", &"あ".repeat(81)] {
            form.name = bad.into();
            assert!(form.request().unwrap_err().starts_with("名前は"));
        }
        form.name = format!(" {} ", "あ".repeat(80));
        assert_eq!(form.request().unwrap().name, "あ".repeat(80));
    }

    fn registry(startable: bool) -> ProjectRegistry {
        let project = |id: &str, removed_at| RegisteredProject {
            id: ProjectId(id.into()),
            name: id.into(),
            repos: vec![repo()],
            base: None,
            added_at: at(1_000),
            removed_at,
            startable,
            clone: None,
        };
        ProjectRegistry {
            projects: vec![project("added", None), project("gone", Some(at(2_000)))],
            config_projects: vec![ProjectId("config".into())],
            unused: vec![UnusedProject {
                id: "config".into(),
                reason: "設定のファイルが勝つ".into(),
                config_wins: true,
                clone_path: None,
            }],
            unreadable: None,
            read_only: None,
        }
    }

    fn snapshot() -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(1_000),
            projects: vec![],
            works: vec![],
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            dot_approvals: vec![],
            tracks: vec![],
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

    #[test]
    fn a_new_project_says_it_is_loading_until_the_first_issues() {
        let id = ProjectId("added".into());
        let mut state = snapshot();
        let band = |state: &StateSnapshot, startable, secs: i64| {
            added_band(&registry(startable), state, &id, at(1_000 + secs))
        };
        let loading = AddedBand {
            loading: true,
            clone: None,
            stuck: vec![],
        };
        assert_eq!(band(&state, true, 0), Some(loading.clone()));
        assert_eq!(band(&state, true, 209), Some(loading.clone()));
        assert_eq!(band(&state, true, 210), None);
        let source = |last| SourceStatus {
            source: SourceKind::GitHub,
            state: FetchState::Ok,
            last_success_at: Some(at(last)),
            message: None,
            held_writes: None,
        };
        state.sources = vec![source(900)];
        assert_eq!(band(&state, true, 0), Some(loading.clone()));
        state.sources = vec![source(1_059)];
        assert_eq!(band(&state, true, 70), Some(loading.clone()));
        state.sources = vec![source(1_060)];
        assert_eq!(band(&state, true, 70), None);
        // 作業を始められないことは、いつまでも言う。
        let only = AddedBand {
            loading: false,
            clone: Some(CloneBand::BoardOnly { base: None }),
            stuck: vec![],
        };
        assert_eq!(band(&state, false, 90_000), Some(only));
        state.sources = vec![];
        state.works = vec![work(&id)];
        assert_eq!(band(&state, true, 0), None);
        for other in ["config", "gone", "none"] {
            let other = ProjectId(other.into());
            assert_eq!(
                added_band(&registry(false), &state, &other, at(1_000)),
                None
            );
        }
    }

    #[test]
    fn the_band_follows_the_clone_until_it_is_ready() {
        let id = ProjectId("added".into());
        let of = |state, startable| {
            let mut registry = registry(startable);
            registry.projects[0].base = Some("develop".into());
            registry.projects[0].clone = state;
            added_band(&registry, &snapshot(), &id, at(90_000))
        };
        let clone = |state, reason: Option<&str>, stuck: &[u32]| {
            let path = (state == ProjectCloneState::Ready).then(|| "/work/.clones/a".into());
            Some(ProjectClone {
                state,
                reason: reason.map(String::from),
                path,
                stuck_issues: stuck.iter().map(|n| IssueNumber(*n)).collect(),
            })
        };
        let shown = |band: Option<AddedBand>| band.and_then(|band| band.clone);
        for state in [
            ProjectCloneState::Missing,
            ProjectCloneState::Queued,
            ProjectCloneState::Cloning,
        ] {
            let band = shown(of(clone(state, None, &[]), false));
            assert_eq!(band, Some(CloneBand::Preparing));
        }
        assert_eq!(of(clone(ProjectCloneState::Ready, None, &[]), true), None);
        let failed = shown(of(
            clone(ProjectCloneState::Failed, Some("空きがない"), &[]),
            false,
        ));
        assert!(failed.unwrap().text().ends_with("：空きがない"));
        // 看板だけの企画は、決めてある枝を言う。設定のファイルに clone の場所があれば、何も出さない。
        let base = Some("develop".into());
        assert_eq!(shown(of(None, false)), Some(CloneBand::BoardOnly { base }));
        assert_eq!(of(None, true), None);
        // できていても、始められない Issue は言う。
        let stuck = of(clone(ProjectCloneState::Ready, None, &[3, 12]), true).unwrap();
        assert_eq!(stuck.clone, None);
        assert!(stuck_text(&stuck.stuck).ends_with("：#3、#12"));
    }

    /// サービスは「始められるか」と clone の様子を別々に見る。その間にできると、前だけが古い。
    #[test]
    fn a_ready_clone_is_startable_even_when_the_answer_is_mixed() {
        let id = ProjectId("added".into());
        let mut registry = registry(false);
        for (state, expected) in [
            (ProjectCloneState::Cloning, false),
            (ProjectCloneState::Failed, false),
            (ProjectCloneState::Ready, true),
        ] {
            registry.projects[0].clone = Some(ProjectClone {
                state,
                reason: None,
                path: None,
                stuck_issues: vec![],
            });
            assert_eq!(startable(&registry, &id), expected);
        }
    }

    #[test]
    fn a_clone_made_while_waiting_is_told_in_the_same_place() {
        let follow = CloneBand::follow;
        let (made, preparing) = (Some(CloneBand::Made), Some(CloneBand::Preparing));
        // 初めからできていた企画では、何も出さない。
        assert_eq!(follow(None, true, None, false), None);
        assert_eq!(follow(preparing.clone(), false, None, false), preparing);
        assert_eq!(follow(None, true, preparing.as_ref(), false), made);
        assert_eq!(follow(None, true, made.as_ref(), false), made);
        // 前に作った clone があれば、頼んだ応答でもうできている。
        let board = Some(CloneBand::BoardOnly { base: None });
        assert_eq!(follow(None, true, board.as_ref(), true), made);
        // 待っている間に、ほかの画面で外した。
        assert_eq!(follow(None, false, preparing.as_ref(), true), None);
    }

    #[test]
    fn the_settings_show_the_branch_and_the_place_of_the_clone() {
        let mut registry = registry(true);
        let of = |registry: &ProjectRegistry, id: &str| place(registry, &ProjectId(id.into()));
        assert_eq!(of(&registry, "added"), None);
        registry.projects[0].base = Some("develop".into());
        registry.projects[1].base = Some("develop".into());
        let place = of(&registry, "added").unwrap();
        assert_eq!((place.base.as_deref(), place.path), (Some("develop"), None));
        assert!(startable(&registry, &ProjectId("added".into())));
        assert!(!startable(&registry, &ProjectId("gone".into())));
        // 外した企画と、設定のファイルの企画には出さない。
        assert_eq!(of(&registry, "gone"), None);
        assert_eq!(of(&registry, "config"), None);
    }

    fn work(project: &ProjectId) -> WorkSummary {
        serde_json::from_value(serde_json::json!({
            "work": { "project": project, "repo": repo(), "issue": 1 },
            "title": "最初の Issue",
            "column": "idea",
        }))
        .unwrap()
    }

    #[test]
    fn only_projects_added_from_the_screen_can_be_removed() {
        let of = |registry: &ProjectRegistry, id: &str| removal(registry, &ProjectId(id.into()));
        let mut registry = registry(true);
        assert_eq!(of(&registry, "added"), Removal::Open);
        assert_eq!(of(&registry, "gone"), Removal::Removed);
        assert_eq!(
            of(&registry, "config"),
            Removal::Config { also_added: true }
        );
        assert_eq!(of(&registry, "none"), Removal::Neither);
        assert_eq!(closed(&registry), None);
        // 使っていない件も、設定のファイルの企画に負けたものでなくても外せる。同じ ID の件がほかにあれば、そちらを言う。
        for id in ["added", "gone", "lost"] {
            registry.unused.push(UnusedProject {
                id: id.into(),
                reason: "同じ ID の件が前にある".into(),
                config_wins: false,
                clone_path: None,
            });
        }
        assert_eq!(of(&registry, "added"), Removal::Open);
        assert_eq!(of(&registry, "gone"), Removal::Removed);
        assert_eq!(
            of(&registry, "lost"),
            Removal::Unused("同じ ID の件が前にある".into())
        );
        registry.read_only = Some("トークンがない".into());
        for id in ["added", "lost"] {
            let why = Removal::Closed("トークンがない".into());
            assert_eq!(of(&registry, id), why);
        }
        registry.read_only = None;
        registry.unreadable = Some("JSON でない".into());
        registry.projects.clear();
        let Removal::Closed(why) = of(&registry, "added") else {
            panic!("外せない");
        };
        assert!(why.contains("JSON でない"));
        registry.unused.clear();
        assert_eq!(
            of(&registry, "config"),
            Removal::Config { also_added: false }
        );
    }

    /// 同じリポジトリを別の ID で設定のファイルに書くと、足した件は使わなくなるが、画面から外せる。
    #[test]
    fn a_project_that_lost_to_the_config_can_still_be_removed() {
        let mut registry = registry(true);
        registry.unused[0].id = "lost".into();
        let of = |registry: &ProjectRegistry| removal(registry, &ProjectId("lost".into()));
        assert_eq!(
            of(&registry),
            Removal::Unused("設定のファイルが勝つ".into())
        );
        registry.unused.clear();
        assert_eq!(of(&registry), Removal::Neither);
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size_text(12), "12 KB");
        assert_eq!(size_text(3 * 1_024), "約 3 MB");
        assert_eq!(size_text(1_572_864), "約 1.5 GB");
    }
}
