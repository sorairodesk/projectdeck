//! 画面から企画を足す・外すところ（#419）の決め事。ブラウザにも通信にも依存しないので、native の試験で確かめる。
//!
//! 足してよいかを決めるのはサービスで、ここは、確かめる前に押せないようにすることと、言葉を持つ。

use deck_api::{
    AddProjectRequest, CheckedRepo, ProjectCheck, ProjectId, ProjectRegistry, RegisteredProject,
    SourceKind, StateSnapshot, SuggestedProject, Timestamp,
};

use crate::base::ClientError;

/// 足す画面の、手元の clone についての注意。`startable` が `false` の企画にも同じ文を出す。
pub const BOARD_ONLY: &str =
    "看板・Idea・会話だけを使えます。作業を始めるには、手元の clone が要ります。";

/// 足したあと、最初の取得を待つ長さ。サービスの定期の処理は90秒ごとで、前の取得から60秒空ける。
const FIRST_ISSUES_SECS: i64 = 210;

/// 足したあとの取得とみなすまでの間。足したときに始まっていた取得が、あとから終わることがある。
const FIRST_FETCH_SECS: i64 = 60;

/// 新しい ID の長さ。サービスの決まり（`project_registry.rs`）と同じ。
const MAX_ID_LEN: usize = 63;
const MAX_NAME_CHARS: usize = 80;

/// 確かめた結果と、そのとき入れてあったリポジトリの文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub asked: String,
    pub result: ProjectCheck,
}

/// 足す画面に入れた値。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddForm {
    pub repo: String,
    pub id: String,
    pub name: String,
    pub checked: Option<Checked>,
    /// 最後に出たおすすめ。間に足せないリポジトリを確かめても忘れず、書き換えたかを見分ける。
    pub offered: Option<SuggestedProject>,
}

impl AddForm {
    /// 確かめた結果を入れる。おすすめの ID と名前は、利用者が書き換えていなければ入れ替える。前の企画の続きなら、
    /// ID はいつもその企画のものにする。
    pub fn put_check(&mut self, asked: String, result: ProjectCheck) {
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
        self.checked = Some(Checked { asked, result });
    }

    /// 今のリポジトリを確かめた結果。リポジトリを変えたら、確かめ直すまで `None`。
    pub fn current(&self) -> Option<&ProjectCheck> {
        self.checked
            .as_ref()
            .filter(|checked| checked.asked == self.repo.trim())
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
            return Err(match self.checked {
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
            // 手元の clone を用意する欄と、起点の枝の欄は、まだ画面にない（#419）。
            clone: false,
            base: None,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedBand {
    /// 足したばかりで、最初の Issue がまだ並んでいない。
    pub loading: bool,
    /// 手元の clone がなく、作業を始められない。
    pub board_only: bool,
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
        board_only: !project.startable,
    };
    (band.loading || band.board_only).then_some(band)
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
    /// どちらでもない企画（設定のファイルから消したもの）。何も出さない。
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
    if let Some(item) = unused {
        return closed(registry)
            .map_or_else(|| Removal::Unused(item.reason.clone()), Removal::Closed);
    }
    match registry.projects.iter().find(|p| &p.id == id) {
        None => Removal::Neither,
        Some(project) if project.removed_at.is_some() => Removal::Removed,
        Some(_) => closed(registry).map_or(Removal::Open, Removal::Closed),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        FetchState, RepoRef, Rev, SourceStatus, SuggestedProject, UnusedProject, WorkSummary,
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
        form.put_check(asked.trim().into(), result);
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
        fresh.put_check("owner/example".into(), check("example", false));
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
        form.put_check("owner/other".into(), check("other", false));
        assert_eq!((form.id.as_str(), form.name.as_str()), ("other", "手引き"));
        form.id = "mine".into();
        form.put_check("owner/other".into(), check("other", false));
        assert_eq!(form.id, "mine");
        // 前の企画の続きは、前の ID でだけ足せる。小文字でない ID もある。
        form.put_check("owner/other".into(), check("Old_One", true));
        assert!(form.id_locked());
        assert_eq!(form.request().unwrap().id.0, "Old_One");
        // 続きでないリポジトリに替えたら、その ID は残さない。
        form.put_check("owner/other".into(), check("other", false));
        assert_eq!(form.id, "other");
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
        form.put_check("owner/none".into(), refused());
        form.repo = "owner/c".into();
        form.put_check("owner/c".into(), check("c", false));
        assert_eq!(form.request().unwrap().id.0, "c");
        // 続きの企画の ID も残さない。書き換えた名前は残す。
        form.put_check("owner/c".into(), check("Old_One", true));
        form.name = "手引き".into();
        form.put_check("owner/none".into(), refused());
        form.put_check("owner/c".into(), check("c", false));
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
            board_only: false,
        };
        assert_eq!(band(&state, true, 0), Some(loading));
        assert_eq!(band(&state, true, 209), Some(loading));
        assert_eq!(band(&state, true, 210), None);
        let source = |last| SourceStatus {
            source: SourceKind::GitHub,
            state: FetchState::Ok,
            last_success_at: Some(at(last)),
            message: None,
            held_writes: None,
        };
        state.sources = vec![source(900)];
        assert_eq!(band(&state, true, 0), Some(loading));
        state.sources = vec![source(1_059)];
        assert_eq!(band(&state, true, 70), Some(loading));
        state.sources = vec![source(1_060)];
        assert_eq!(band(&state, true, 70), None);
        // 作業を始められないことは、いつまでも言う。
        let only = AddedBand {
            loading: false,
            board_only: true,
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
        registry.read_only = Some("トークンがない".into());
        assert_eq!(
            of(&registry, "added"),
            Removal::Closed("トークンがない".into())
        );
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
