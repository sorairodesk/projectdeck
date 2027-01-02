//! worktree のフック（`.deck/hooks.json`、#94）の setup を、作業用のセッションを起こすときに動かす。
//! コミットの前後のフック（`pre-commit`・`post-commit`）も、承認を聞くのはここ。承認したら shim を書き
//! （`workspace/hooks.rs` の `sync_commit_shims`）、次に起こす作業用のセッションから `git commit` で動く。
//!
//! 承認済みの中身なら、セッションを起こしたあと別のスレッドで動かす（セッションは待たせない。結果は
//! worktree の git フォルダの `deck-hooks.log` に残る）。承認されていない中身なら、コマンドを見せて
//! 「承認して動かす／動かさない」の判断待ちを出す。承認すると、その clone で同じ中身を承認したと記録して
//! （`workspace/hooks.rs`）、その worktree の setup を動かす。中身が変わったら、もう一度聞く。
//!
//! 判断待ちの ID は `worktree-hook:<セッションの ID>:<中身のハッシュ>` にする。答えたときは、セッションの
//! フォルダで中身をもう一度読み、ハッシュが同じときだけ承認する（聞いたあとに書き換えられた中身を
//! 承認しない）。
//!
//! `preview`（作っているアプリの dev server、#102）も同じ問いで承認を聞き、[`Service::start_preview`] は
//! 承認した中身だけを動かす（`workspace/preview.rs`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::workspace::hooks::{self, Declared, Event};
use crate::workspace::preview;

use super::checkpoints::uses_dir;
use super::*;

const PREFIX: &str = "worktree-hook:";

/// 判断待ちの選択肢。先頭が承認。
pub(super) const OPTIONS: [&str; 2] = ["承認して動かす", "動かさない"];

/// 問いに載せるコマンドの長さの上限（1つずつ）。
const COMMAND_PREVIEW_CHARS: usize = 300;

pub(crate) fn is_hook_ask(id: &AttentionId) -> bool {
    id.0.starts_with(PREFIX)
}

/// 判断待ちの ID から、セッションと中身のハッシュ。
fn parse_id(id: &AttentionId) -> Option<(SessionId, String)> {
    let rest = id.0.strip_prefix(PREFIX)?;
    let (session, digest) = rest.rsplit_once(':')?;
    (!session.is_empty() && digest.len() == 64).then(|| (SessionId(session.into()), digest.into()))
}

fn approved_chosen(answer: Option<&AttentionAnswer>) -> bool {
    matches!(answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

/// setup を動かしている worktree。同じ worktree で2つ同時に動かさない。
fn running() -> &'static Mutex<HashSet<PathBuf>> {
    static RUNNING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    RUNNING.get_or_init(Mutex::default)
}

/// `dir`（worktree の一番上の実体のパス）で setup が動いているか。
pub(super) fn setup_running(dir: &Path) -> bool {
    let running: Vec<PathBuf> = lock(running()).iter().cloned().collect();
    running
        .iter()
        .any(|place| uses_dir(&place.to_string_lossy(), dir))
}

/// 試験のために、setup が動いていることにする。
#[cfg(test)]
pub(super) fn pretend_setup(worktree: &Path, runs: bool) {
    match runs {
        true => lock(running()).insert(worktree.to_path_buf()),
        false => lock(running()).remove(worktree),
    };
}

/// 承認済みの setup を別のスレッドで動かす。もう動かしている worktree では動かさない。
fn spawn_setup(worktree: PathBuf, declared: Declared) {
    if !lock(running()).insert(worktree.clone()) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("deck-worktree-hook".into())
        .spawn({
            let worktree = worktree.clone();
            move || {
                let outcome = hooks::run(&worktree, &declared, Event::Setup, hooks::SETUP_TIMEOUT);
                if !matches!(outcome, hooks::Outcome::Done | hooks::Outcome::Nothing) {
                    eprintln!(
                        "deck-service: {} の setup フック: {outcome}",
                        worktree.display()
                    );
                }
                lock(running()).remove(&worktree);
            }
        });
    if let Err(error) = spawned {
        eprintln!("deck-service: setup フックのスレッドを起こせない: {error}");
        lock(running()).remove(&worktree);
    }
}

/// 承認を聞く問い。書いてある時機ごとにコマンドを並べる。
fn ask_text(worktree: &Path, declared: &Declared) -> String {
    let mut lines = Vec::new();
    for event in Event::ALL {
        let commands = declared.hooks.commands(event);
        if commands.is_empty() {
            continue;
        }
        let when = match event {
            Event::Setup => "作業を始めるとき",
            Event::Remove => "片付けで worktree を外す前",
            Event::PreCommit => {
                "作業用のセッションの git commit の前（失敗したらコミットを止める）"
            }
            Event::PostCommit => "作業用のセッションの git commit の後",
            Event::Preview => "プレビューを開いたとき（止めるまで動かす。PORT を渡す）",
        };
        lines.push(format!("{}（{when}）:", event.name()));
        for command in commands {
            let mut shown: String = command
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(COMMAND_PREVIEW_CHARS)
                .collect();
            let rest = command
                .chars()
                .count()
                .saturating_sub(COMMAND_PREVIEW_CHARS);
            if rest > 0 {
                // 見せていない部分も承認すると動くので、省いたことを必ず書く。
                shown.push_str(&format!(
                    "…（あと {rest} 文字。全文は {}）",
                    hooks::HOOKS_FILE
                ));
            }
            lines.push(format!("・{shown}"));
        }
    }
    let now = if declared.hooks.setup.is_empty() {
        ""
    } else {
        "setup はいま動かします。"
    };
    let commit = if declared.hooks.has_commit_hooks() {
        "コミットの前後のフックは、次に起こす作業用のセッションから動きます。"
    } else {
        ""
    };
    let preview = if declared.hooks.preview.is_some() {
        "preview は、プレビューを開いたときに動かし、だれも見なくなったら止めます。\
         作業の bot も、自分でこれを始め、画面を開いて押します（ボタンの先が本物の外のサービスなら、本当に送られます）。"
    } else {
        ""
    };
    format!(
        "worktree {} の {} に、Deck が動かすコマンドが書いてあります。\n{}\n\
         承認すると、この clone で同じ中身のフックを動かしてよいと記録します。{now}{commit}{preview}\
         結果は worktree の git フォルダの {} に残ります。中身が変わったら、もう一度聞きます。",
        worktree.display(),
        hooks::HOOKS_FILE,
        lines.join("\n"),
        hooks::LOG_FILE,
    )
}

impl Service {
    /// 作業用のセッション `session` を `worktree` で起こしたときに呼ぶ。承認済みの中身なら、まだ動かして
    /// いない setup を動かし、コミットのフックの shim を合わせる。承認されていない中身で、まだ動かして
    /// いない setup かコミットのフックがあれば、判断待ちを出す（同じセッションの同じ中身の問いが開いて
    /// いれば増やさない）。知らない名前はログに残す。失敗してもセッションの起動は止めない。
    pub(super) fn start_worktree_setup(&self, session: &SessionId, worktree: &Path) {
        let declared = match hooks::declared(worktree) {
            Ok(Some(declared)) => declared,
            Ok(None) => return,
            Err(error) => {
                eprintln!(
                    "deck-service: {} の {} を読めない: {error}",
                    worktree.display(),
                    hooks::HOOKS_FILE
                );
                return;
            }
        };
        for line in hooks::unknown_lines(&declared.hooks) {
            eprintln!("deck-service: {}: {line}", worktree.display());
        }
        let setup = hooks::pending(worktree, Event::Setup).ok().flatten();
        if hooks::is_approved(worktree, &declared.digest) {
            if let Err(error) = hooks::sync_commit_shims(worktree) {
                eprintln!(
                    "deck-service: {} のコミットのフックを用意できない: {error}",
                    worktree.display()
                );
            }
            if let Some(setup) = setup {
                spawn_setup(worktree.to_path_buf(), setup);
            }
            return;
        }
        if setup.is_none() && !declared.hooks.has_commit_hooks() && declared.hooks.preview.is_none()
        {
            return;
        }
        if let Err(error) = self.ask_hook_approval(session, worktree, &declared) {
            eprintln!("deck-service: フックの承認の判断待ちを出せない: {error}");
        }
    }

    fn ask_hook_approval(
        &self,
        session: &SessionId,
        worktree: &Path,
        declared: &Declared,
    ) -> Result<(), StoreError> {
        let id = AttentionId(format!("{PREFIX}{}:{}", session.0, declared.digest));
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        if inner
            .store
            .state()?
            .open_attention
            .iter()
            .any(|a| a.id == id)
        {
            return Ok(());
        }
        let item = AttentionItem {
            id,
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: ask_text(worktree, declared),
            options: OPTIONS.iter().map(|o| (*o).to_owned()).collect(),
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(session.clone()),
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            // コマンドを動かすかは利用者だけが決めるので、期限で進めない。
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
        };
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
    }

    /// 利用者が答えたフックの承認。`runtime` を持ったまま呼ぶ。承認なら、聞いたときと同じ中身のときだけ承認を記録し、コミットの
    /// フックの shim を書き、setup を動かす。
    pub(super) fn deliver_hook_answer(&self, item: &AttentionItem) {
        if !approved_chosen(item.answer.as_ref()) {
            return;
        }
        let Some((session, digest)) = parse_id(&item.id) else {
            return;
        };
        let Some(cwd) = self
            .find_session(&lock(&self.inner), &session)
            .ok()
            .and_then(|s| s.cwd)
            .filter(|cwd| !cwd.is_empty())
        else {
            eprintln!(
                "deck-service: フックの承認：セッション {} のフォルダが分からない",
                session.0
            );
            return;
        };
        let worktree = PathBuf::from(cwd);
        match hooks::declared(&worktree) {
            Ok(Some(declared)) if declared.digest == digest => {
                if let Err(error) = hooks::approve(&worktree, &digest) {
                    eprintln!("deck-service: フックの承認を記録できない: {error}");
                    return;
                }
                // 前の Codex が残っているかもしれないか、ファイルを書き換えている途中なら触らない。次にこのフォルダで
                // 起こすときに用意する（#90）。呼ぶ側が `runtime` を持っているので、setup を起こすまでに書き換えは
                // 始まらない。
                if self.is_off_limits(&worktree) {
                    return;
                }
                if let Err(error) = hooks::sync_commit_shims(&worktree) {
                    eprintln!(
                        "deck-service: {} のコミットのフックを用意できない: {error}",
                        worktree.display()
                    );
                }
                if let Ok(Some(declared)) = hooks::pending(&worktree, Event::Setup) {
                    spawn_setup(worktree, declared);
                }
            }
            _ => eprintln!(
                "deck-service: {} のフックの中身が聞いたときと変わったので、承認しない",
                worktree.display()
            ),
        }
    }
}

impl Service {
    /// 作業用の worktree `worktree` で、承認された `preview` の dev server を始める（[`preview`]。もう
    /// 動いていれば今のもの）。出力は Deck のデータのフォルダに残す。
    pub(crate) fn start_preview(&self, worktree: &Path) -> Result<preview::Status, String> {
        preview::start(
            worktree,
            self.mcp_calls.data_dir(),
            preview::Limits::default(),
        )
    }

    /// `worktree` のプレビューを止める（終わるまで待つ）。止めたものがあれば `true`。
    pub(crate) fn stop_preview(&self, worktree: &Path) -> bool {
        preview::stop(worktree)
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::super::checkpoints::tests::{service, work_session};
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    fn write_hooks(repo: &Path, setup: &str) {
        std::fs::create_dir_all(repo.join(".deck")).unwrap();
        let json = serde_json::json!({ "setup": [setup] }).to_string();
        std::fs::write(repo.join(hooks::HOOKS_FILE), json).unwrap();
    }

    fn hook_asks(service: &Service) -> Vec<AttentionItem> {
        let mut items = lock(&service.inner).store.state().unwrap().open_attention;
        items.retain(|a| is_hook_ask(&a.id));
        items
    }

    fn approve_answer(service: &Service, id: &AttentionId, key: &str) {
        service
            .answer_attention(
                id,
                AnswerRequest {
                    answer: AttentionAnswer::Choice(ChoiceAnswer {
                        indexes: vec![0],
                        edits: None,
                        reason: None,
                    }),
                    idempotency_key: IdempotencyKey(key.into()),
                    approval: None,
                },
            )
            .unwrap();
    }

    /// `path` ができるまで待つ（setup は別のスレッドで動く）。
    fn wait_for(path: &Path) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if path.exists() && running_is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn running_is_empty() -> bool {
        lock(running()).is_empty()
    }

    #[test]
    fn ids_carry_the_session_and_the_digest() {
        let digest = "a".repeat(64);
        let id = AttentionId(format!("{PREFIX}sess-1:{digest}"));
        assert!(is_hook_ask(&id));
        assert_eq!(parse_id(&id), Some((SessionId("sess-1".into()), digest)));
        assert_eq!(parse_id(&AttentionId(format!("{PREFIX}sess-1:abc"))), None);
        assert!(!is_hook_ask(&AttentionId("dot-go:x".into())));
    }

    /// 承認されていない setup は動かさずに聞き、承認したら動かす。中身を変えたら聞き直し、聞いたあとに
    /// 変えた中身は承認しない。
    #[test]
    fn setup_runs_only_after_its_content_is_approved() {
        let home = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let repo = places.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        write_hooks(&repo, "echo one >> marks");
        let service = service(home.path());
        let session = work_session(&service, &repo);

        service.start_worktree_setup(&session, &repo);
        service.start_worktree_setup(&session, &repo);
        let asks = hook_asks(&service);
        assert_eq!(asks.len(), 1, "同じセッションの同じ中身は1つだけ聞く");
        assert_eq!(asks[0].session.as_ref(), Some(&session));
        assert!(asks[0].ask.contains("echo one >> marks"));
        assert!(!repo.join("marks").exists());

        approve_answer(&service, &asks[0].id, "k1");
        assert!(wait_for(&repo.join("marks")));
        assert_eq!(
            std::fs::read_to_string(repo.join("marks")).unwrap(),
            "one\n"
        );
        // 動かした中身は、次のセッションで動かし直さない。
        let next = work_session(&service, &repo);
        service.start_worktree_setup(&next, &repo);
        assert!(hook_asks(&service).is_empty());

        // 中身が変わったら聞き直す。聞いたあとにまた変えると、承認しても動かさない。
        write_hooks(&repo, "echo two >> marks");
        service.start_worktree_setup(&next, &repo);
        let asks = hook_asks(&service);
        assert_eq!(asks.len(), 1);
        write_hooks(&repo, "echo three >> marks");
        approve_answer(&service, &asks[0].id, "k2");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            std::fs::read_to_string(repo.join("marks")).unwrap(),
            "one\n"
        );
        let digest = hooks::declared(&repo).unwrap().unwrap().digest;
        assert!(!hooks::is_approved(&repo, &digest));
    }

    /// 前の Codex が残っているかもしれないフォルダと、ファイルを書き換えている途中のフォルダでは、承認だけを残して何も
    /// 動かさない。済んだ後に起こすと、動かす（#90）。
    #[test]
    fn an_approval_over_a_guarded_folder_waits_for_the_next_start() {
        approval_waits(false);
        approval_waits(true);
    }

    fn approval_waits(rewriting: bool) {
        let home = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let repo = places.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(".deck")).unwrap();
        let json = r#"{"setup": ["echo one >> marks"], "pre-commit": ["true"]}"#;
        std::fs::write(repo.join(hooks::HOOKS_FILE), json).unwrap();
        let service = service(home.path());
        let session = work_session(&service, &repo);
        service.start_worktree_setup(&session, &repo);
        let asks = hook_asks(&service);
        let mark = match rewriting {
            true => {
                let real = repo.canonicalize().unwrap();
                Some(service.mark_rewriting(&real, super::super::checkpoints::Rewrite::Import))
            }
            false => {
                super::super::executor_guard::tests::guard(&service, &repo);
                None
            }
        };
        approve_answer(&service, &asks[0].id, "k1");
        let digest = hooks::declared(&repo).unwrap().unwrap().digest;
        assert!(hooks::is_approved(&repo, &digest));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!repo.join("marks").exists());
        assert!(!repo.join(".git").join(hooks::SHIM_DIR).exists());

        lock(&service.executor_guards).clear();
        drop(mark);
        service.start_worktree_setup(&session, &repo);
        assert!(wait_for(&repo.join("marks")));
        assert!(repo.join(".git").join(hooks::SHIM_DIR).exists());
    }

    /// コミットのフックだけの中身も承認を聞き、承認したら shim を書く。中身が変わったら聞き直し、
    /// 承認し直すまで shim は前に承認した中身のまま。
    #[test]
    fn commit_hooks_are_asked_and_their_shims_follow_the_approval() {
        let home = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let repo = places.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let write = |command: &str| {
            std::fs::create_dir_all(repo.join(".deck")).unwrap();
            let json = serde_json::json!({ "pre-commit": [command], "pre-merge": ["x"] });
            std::fs::write(repo.join(hooks::HOOKS_FILE), json.to_string()).unwrap();
        };
        write("echo one");
        let service = service(home.path());
        let session = work_session(&service, &repo);
        let shim = repo.join(".git").join(hooks::SHIM_DIR).join("pre-commit");

        service.start_worktree_setup(&session, &repo);
        let asks = hook_asks(&service);
        assert_eq!(asks.len(), 1);
        assert!(asks[0].ask.contains("pre-commit"), "{}", asks[0].ask);
        assert!(asks[0].ask.contains("echo one"));
        assert!(
            !asks[0].ask.contains("pre-merge"),
            "知らない名前は承認の問いに載せない"
        );
        assert!(!shim.exists(), "承認の前は書かない");

        approve_answer(&service, &asks[0].id, "k1");
        assert!(std::fs::read_to_string(&shim).unwrap().contains("echo one"));

        write("echo two");
        service.start_worktree_setup(&session, &repo);
        let asks = hook_asks(&service);
        assert_eq!(asks.len(), 1, "変わった中身を聞き直す");
        assert!(asks[0].ask.contains("echo two"));
        let text = std::fs::read_to_string(&shim).unwrap();
        assert!(text.contains("echo one") && !text.contains("echo two"));
    }

    /// preview だけの中身も承認を聞き、承認するまでプレビューは始めない。承認したら始められる。
    #[test]
    fn preview_waits_for_the_approval() {
        use crate::workspace::preview::tests::{FAKE_SERVER, free_port, set_slot, wait_until};
        let home = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let repo = places.path().join("repo");
        std::fs::create_dir_all(repo.join(".deck")).unwrap();
        git(&repo, &["init", "-q"]);
        set_slot(&repo, free_port());
        std::fs::write(repo.join(hooks::HOOKS_FILE), FAKE_SERVER).unwrap();
        let service = service(home.path());
        let session = work_session(&service, &repo);

        service.start_worktree_setup(&session, &repo);
        let asks = hook_asks(&service);
        assert_eq!(asks.len(), 1);
        assert!(
            asks[0].ask.contains("preview（プレビューを開いたとき"),
            "{}",
            asks[0].ask
        );
        assert!(asks[0].ask.contains("http.server"));
        let error = service.start_preview(&repo).unwrap_err();
        assert!(error.contains("承認されていない"), "{error}");

        approve_answer(&service, &asks[0].id, "k1");
        let started = service.start_preview(&repo).unwrap();
        assert!(wait_until(
            || preview::status(&repo).is_some_and(|status| status.state == preview::State::Ready)
        ));
        assert!(started.log.exists());
        assert!(service.stop_preview(&repo));
        assert!(!service.stop_preview(&repo));
    }
}
