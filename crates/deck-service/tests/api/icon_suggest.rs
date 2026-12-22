//! 企画のアイコンの提案（#169）：README と概要だけを渡し、企画のアイコンは変えない。README がない・
//! 読めない・AI が失敗したときも、理由が分かる形で返す。

use deck_agent::fake::FakeCliLauncher;
use deck_agent::{AgentError, ClaudeIconSuggester, FakeIconSuggester, IconSubject, IconSuggester};
use deck_service::{IconSuggest, RepoAbout};

use crate::common::*;

/// 決めた README を返す偽の GitHub。`Err` は読めなかったとき。
struct About {
    readme: Result<Option<&'static str>, ()>,
}

impl RepoAbout for About {
    fn description(&self, repo: &RepoRef) -> Result<Option<String>, SourceError> {
        Ok(Some(format!("{} の説明", repo.name)))
    }

    fn readme(&self, _: &RepoRef) -> Result<Option<String>, SourceError> {
        self.readme
            .map(|text| text.map(str::to_string))
            .map_err(|()| SourceError::Failed("HTTP 500".into()))
    }
}

fn candidates() -> Vec<IconSuggestion> {
    [
        (IconGlyph::Board, IconColor::Indigo),
        (IconGlyph::Terminal, IconColor::Slate),
        (IconGlyph::Links, IconColor::Teal),
    ]
    .map(|(glyph, color)| IconSuggestion {
        glyph,
        color,
        reason: format!("{}が合う", glyph.label()),
    })
    .to_vec()
}

fn enabled(readme: Result<Option<&'static str>, ()>) -> (Harness, FakeIconSuggester) {
    let suggester = FakeIconSuggester::default();
    suggester.answer(candidates());
    (enabled_with(readme, suggester.clone()), suggester)
}

fn enabled_with(
    readme: Result<Option<&'static str>, ()>,
    suggester: impl IconSuggester + 'static,
) -> Harness {
    let h = harness();
    // 見本の企画にはリポジトリがないので、1つ持たせる。
    h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
    h.service.poll_works().unwrap();
    let icons = IconSuggest::new(Arc::new(suggester), Box::new(About { readme }));
    h.service.enable_icon_suggest(icons).unwrap();
    h
}

fn request(project: &str) -> SuggestIconsRequest {
    SuggestIconsRequest {
        project: ProjectId(project.into()),
    }
}

#[tokio::test]
async fn suggestions_come_from_the_readme_and_leave_the_icon_alone() {
    // 鍵の形は、渡す前に伏せる。見本は形だけのもので、ソースに続けて書かない。
    let secret: &'static str =
        Box::leak(format!("# Deck\n看板で進める\nghp{}{}", "_", "a1B2".repeat(9)).into_boxed_str());
    let (h, suggester) = enabled(Ok(Some(secret)));
    // 前からあるアイコンは、提案を受けただけでは変わらない。
    h.service
        .set_project_icon(&ProjectId("p".into()), "image/png", &small_png(1))
        .unwrap();
    let before = h.state().await;
    assert!(before.projects[0].icon_version.is_some());

    let got: IconSuggestions = read(h.post(ICON_SUGGESTIONS_PATH, &request("p")).await).await;

    assert_eq!(got.items, candidates());
    assert_eq!(got.items.len(), ICON_SUGGESTIONS);
    assert!(got.readme);
    let after = h.state().await;
    assert_eq!(after.rev, before.rev);
    assert_eq!(after.projects, before.projects);

    let calls = suggester.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, before.projects[0].name);
    let repo = &before.projects[0].repos[0].name;
    assert!(
        calls[0]
            .overview
            .contains(&format!("リポジトリ: {repo}（{repo} の説明）")),
        "{:?}",
        calls[0].overview
    );
    let readme = calls[0].readme.as_deref().unwrap();
    assert!(readme.contains("看板で進める"));
    assert!(!readme.contains("a1B2a1B2"), "{readme}");
}

#[tokio::test]
async fn a_project_without_a_readme_still_gets_suggestions() {
    for readme in [Ok(None), Err(())] {
        let (h, suggester) = enabled(readme);
        let got: IconSuggestions = read(h.post(ICON_SUGGESTIONS_PATH, &request("p")).await).await;
        assert_eq!(got.items.len(), ICON_SUGGESTIONS);
        assert!(!got.readme);
        assert_eq!(suggester.calls()[0].readme, None);
        assert!(!suggester.calls()[0].overview.is_empty());
    }
}

/// 偽の `claude` の出力から応答まで通す。README はなく、一覧にない図柄が混ざっていても、3つ返る。
#[tokio::test]
async fn a_fake_claude_answers_three_candidates_without_a_readme() {
    let icons = ["rocket", "board", "terminal", "links", "code"]
        .map(|glyph| serde_json::json!({ "glyph": glyph, "color": "teal", "reason": "合う" }));
    let line = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": serde_json::json!({ "icons": icons }).to_string(),
    });
    let claude = FakeCliLauncher::with_scripts(vec![vec![line.to_string()]]);
    let dir = tempfile::tempdir().unwrap();
    let suggester = ClaudeIconSuggester::new(claude, dir.path().join("icons"), "sonnet");
    let h = enabled_with(Ok(None), suggester);

    let got: IconSuggestions = read(h.post(ICON_SUGGESTIONS_PATH, &request("p")).await).await;

    let glyphs: Vec<_> = got.items.iter().map(|item| item.glyph).collect();
    assert_eq!(
        glyphs,
        [IconGlyph::Board, IconGlyph::Terminal, IconGlyph::Links]
    );
    assert!(!got.readme);
    assert_eq!(h.state().await.projects[0].icon_version, None);
}

#[tokio::test]
async fn a_failed_suggestion_is_explained_and_changes_nothing() {
    let (h, suggester) = enabled(Ok(None));
    suggester.fail(Some("答えが決めた形の JSON でなかった"));
    let before = h.state().await.rev;
    let failed = error(
        h.post(ICON_SUGGESTIONS_PATH, &request("p")).await,
        ApiErrorKind::Upstream,
    )
    .await;
    assert!(
        failed.message.contains("決めた形の JSON でなかった"),
        "{}",
        failed.message
    );
    assert_eq!(h.state().await.rev, before);
    // 失敗のあとも、もう一度頼める。
    suggester.fail(None);
    read::<IconSuggestions>(h.post(ICON_SUGGESTIONS_PATH, &request("p")).await).await;
}

#[tokio::test]
async fn unknown_projects_and_a_deck_without_the_suggester_are_refused() {
    let (h, suggester) = enabled(Ok(None));
    error(
        h.post(ICON_SUGGESTIONS_PATH, &request("none")).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert!(suggester.calls().is_empty());

    let h = harness();
    error(
        h.post(ICON_SUGGESTIONS_PATH, &request("p")).await,
        ApiErrorKind::Conflict,
    )
    .await;
}

/// 合図があるまで返さない選ぶ役。始まったことも知らせる。
struct Waiting {
    started: std::sync::mpsc::SyncSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl IconSuggester for Waiting {
    fn suggest(&self, _: &IconSubject) -> Result<Vec<IconSuggestion>, AgentError> {
        self.started.send(()).unwrap();
        self.release.lock().unwrap().recv().unwrap();
        Ok(candidates())
    }
}

#[tokio::test]
async fn only_one_suggestion_runs_at_a_time() {
    let (started, wait_started) = std::sync::mpsc::sync_channel(8);
    let (release, wait_release) = std::sync::mpsc::sync_channel(8);
    let waiting = Waiting {
        started,
        release: Mutex::new(wait_release),
    };
    let h = enabled_with(Ok(None), waiting);
    let service = h.service.clone();
    let first = std::thread::spawn(move || service.suggest_icons(&request("p")));
    wait_started.recv().unwrap();

    let refused = h.service.suggest_icons(&request("p")).unwrap_err();
    assert_eq!(refused.kind, ApiErrorKind::Conflict);

    release.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap().items, candidates());
    // 終わったあとは、また頼める。
    release.send(()).unwrap();
    assert!(h.service.suggest_icons(&request("p")).is_ok());
}

#[tokio::test]
async fn a_draining_deck_does_not_start_a_suggestion() {
    let (h, suggester) = enabled(Ok(None));
    let drain = serde_json::json!({ "secs": 600 });
    read::<serde_json::Value>(h.post(deck_service::DRAIN_PATH, &drain).await).await;
    error(
        h.post(ICON_SUGGESTIONS_PATH, &request("p")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(suggester.calls().is_empty());
}

/// README を読んでいる間に止まり始めたら、読み終えても `claude` を起動しない。
#[tokio::test]
async fn a_deck_that_stops_while_reading_does_not_start_claude() {
    struct Stopping(std::sync::OnceLock<Arc<deck_service::Service>>);
    struct Shared(Arc<Stopping>);
    impl RepoAbout for Shared {
        fn description(&self, _: &RepoRef) -> Result<Option<String>, SourceError> {
            Ok(None)
        }

        fn readme(&self, _: &RepoRef) -> Result<Option<String>, SourceError> {
            self.0.0.get().unwrap().shutdown();
            Ok(Some("# 題".into()))
        }
    }
    let h = harness();
    h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
    h.service.poll_works().unwrap();
    let stopping = Arc::new(Stopping(std::sync::OnceLock::new()));
    let suggester = FakeIconSuggester::default();
    suggester.answer(candidates());
    let icons = IconSuggest::new(
        Arc::new(suggester.clone()),
        Box::new(Shared(stopping.clone())),
    );
    h.service.enable_icon_suggest(icons).unwrap();
    assert!(stopping.0.set(h.service.clone()).is_ok());

    let refused = h.service.suggest_icons(&request("p")).unwrap_err();

    assert_eq!(refused.kind, ApiErrorKind::Conflict);
    assert!(suggester.calls().is_empty());
}

/// README は最初に見つかったものだけを、頭だけ渡す。リポジトリの名前は全部渡す。
#[tokio::test]
async fn the_first_readme_found_is_cut_and_every_repository_is_named() {
    struct Second;
    impl RepoAbout for Second {
        fn description(&self, _: &RepoRef) -> Result<Option<String>, SourceError> {
            Ok(None)
        }

        fn readme(&self, repo: &RepoRef) -> Result<Option<String>, SourceError> {
            match repo.name.as_str() {
                "second" => Ok(Some("あ".repeat(20_000))),
                "third" => panic!("見つかったあとは読まない"),
                _ => Ok(None),
            }
        }
    }
    let h = harness();
    h.works.lock().unwrap().projects[0].repos = ["first", "second", "third"]
        .map(|name| RepoRef {
            owner: "o".into(),
            name: name.into(),
        })
        .to_vec();
    h.service.poll_works().unwrap();
    let suggester = FakeIconSuggester::default();
    suggester.answer(candidates());
    let icons = IconSuggest::new(Arc::new(suggester.clone()), Box::new(Second));
    h.service.enable_icon_suggest(icons).unwrap();

    assert!(h.service.suggest_icons(&request("p")).unwrap().readme);

    let call = suggester.calls().remove(0);
    assert_eq!(call.readme.unwrap().chars().count(), 8_000);
    assert_eq!(
        call.overview,
        [
            "リポジトリ: first",
            "リポジトリ: second",
            "リポジトリ: third"
        ]
    );
}
