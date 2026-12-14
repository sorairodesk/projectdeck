//! worktree のフック（`.deck/hooks.json`、#94）の setup を、作業用のセッションを起こすときに動かす。
//!
//! 承認済みの中身なら、セッションを起こしたあと別のスレッドで動かす（セッションは待たせない。結果は
//! worktree の git フォルダの `deck-hooks.log` に残る）。承認されていない中身なら、コマンドを見せて
//! 「承認して動かす／動かさない」の判断待ちを出す。承認すると、その clone で同じ中身を承認したと記録して
//! （`workspace/hooks.rs`）、その worktree の setup を動かす。中身が変わったら、もう一度聞く。
//!
//! 判断待ちの ID は `worktree-hook:<セッションの ID>:<中身のハッシュ>` にする。答えたときは、セッションの
//! フォルダで中身をもう一度読み、ハッシュが同じときだけ承認する（聞いたあとに書き換えられた中身を
//! 承認しない）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::workspace::hooks::{self, Declared, Event};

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

/// 承認を聞く問い。
fn ask_text(worktree: &Path, declared: &Declared) -> String {
    let commands: Vec<String> = declared
        .hooks
        .setup
        .iter()
        .map(|command| {
            let shown: String = command
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(COMMAND_PREVIEW_CHARS)
                .collect();
            format!("・{shown}")
        })
        .collect();
    format!(
        "worktree {} の {} に、作業を始めるときに動かすコマンド（setup）が書いてあります。\n{}\n\
         承認すると、この clone で同じ中身のフックを動かしてよいと記録し、いま動かします（結果は \
         worktree の git フォルダの {} に残ります）。中身が変わったら、もう一度聞きます。",
        worktree.display(),
        hooks::HOOKS_FILE,
        commands.join("\n"),
        hooks::LOG_FILE,
    )
}

impl Service {
    /// 作業用のセッション `session` を `worktree` で起こしたときに呼ぶ。まだ動かしていない setup が
    /// あれば、承認済みなら動かし、そうでなければ判断待ちを出す（同じセッションの同じ中身の問いが
    /// 開いていれば増やさない）。失敗してもセッションの起動は止めない。
    pub(super) fn start_worktree_setup(&self, session: &SessionId, worktree: &Path) {
        let declared = match hooks::pending(worktree, Event::Setup) {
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
        if hooks::is_approved(worktree, &declared.digest) {
            spawn_setup(worktree.to_path_buf(), declared);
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
            by_policy: None,
            reversal: None,
            display: None,
        };
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
    }

    /// 利用者が答えたフックの承認。承認なら、聞いたときと同じ中身のときだけ承認を記録し、setup を動かす。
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
                    }),
                    idempotency_key: IdempotencyKey(key.into()),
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
}
