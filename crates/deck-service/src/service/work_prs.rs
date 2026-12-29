//! 作業セッションが書いている開いた PR の CI を、PR ごとに短い間隔で読み直す。
//!
//! 全件の取得（`poll_works`）は GitHub の利用枠を使うので間隔が長い（既定30分）。CI の失敗の知らせ
//! （`merge_queue/notices.rs`）は保存の作業の `pr.ci` から作るので、それだけでは作業セッションの直しの
//! 1回りが、次の全件の取得まで待つことになる。ここでは、知らせの届け先になる作業セッション（Deck が
//! 持つ、終わっていない作業セッション）が書いている開いた PR だけを `gh pr view` で1件ずつ読み、
//! head・CI・Draft か Open かが変わっていれば作業を記録して、知らせを送る。
//!
//! - そういう PR がなければ `gh` を呼ばない。
//! - 検査が全部終わった head（成功か失敗）は、head が変わるか、書いているセッションが動く（版が進む）
//!   まで読まない。ただし、同じ head と版で続けて2回そう読めてから決める（push の直後は GitHub の
//!   `headRefOid` が数秒古い head を返すことがあり、1回で決めると新しい head を読まないままになるため）。
//!   検査のない head も、続けて [`NO_CHECKS_POLLS`] 回読んだら同じにする（CI のないリポジトリで
//!   読み続けないため）。
//! - 検査の途中のまま [`PENDING_POLLS`] 回続いた head は、head か版が変わるまで [`PENDING_EVERY`] 回に
//!   1回だけ読む（終わらない検査を毎回読み続けないため）。
//! - GitHub で merge か close された PR は記録しない（Track を Done にするのは、全件の取得が保存との
//!   違いで決めるため）。全件の取得を頼み（[`REFRESH_MIN_SECS`] より詰めない。詰められなければ
//!   `poll_github_changes` が取り直す）、保存が変わるまでその PR は読まない。
//! - `gh` を呼ぶ間は全件の取得のロック（`works_fetched_at`）を持たない。読み終えたとき全件の取得の
//!   最中か、読んでいる間に全件の取得があったなら、読んだ値は記録も覚えもせずに捨てる（その取得が
//!   新しい値を記録している）。
//! - 覚えるのはメモリだけで、保存の形は変えない。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, TryLockError};

use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::merge_queue::notices::{NoticeTarget, writers};
use super::stall_watch::ci_unreadable;
use super::{REFRESH_MIN_SECS, Service, batch, lock};

/// 検査のない head を続けてこの回数読んだら、書いているセッションが動くまで読まない。
pub(crate) const NO_CHECKS_POLLS: u32 = 5;

/// 検査の途中の head を、同じ head と版で続けてこの回数読んだら、間をあけて読む。
pub(crate) const PENDING_POLLS: u32 = 30;

/// 検査の途中が長く続く head は、この回数に1回だけ読む。
pub(crate) const PENDING_EVERY: u64 = 5;

/// 書いているセッションと、その版（最後の `SessionUpdated`）。
type Marks = Vec<(SessionId, Option<Rev>)>;

/// 読み直す候補の PR 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watched {
    /// `owner/name#番号`（小文字）。
    key: String,
    repo: RepoRef,
    number: u32,
    /// 保存の head。
    head: Option<String>,
    /// 保存の値が「CI を読めない」。
    unreadable: bool,
    marks: Marks,
}

/// 前に読んだ結果。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// 検査が全部終わった head を1回読んだ。次の回にも同じ head と版で終わっていれば `Settled` にする。
    Settling { head: Option<String>, marks: Marks },
    /// 検査が全部終わった（か、検査のないまま [`NO_CHECKS_POLLS`] 回たった）head と、そのときの
    /// 書いているセッションの版。
    Settled { head: Option<String>, marks: Marks },
    /// 検査の途中の head と版、同じ head と版で続けてそう読んだ回数、最後に読んだ回。
    Pending {
        head: Option<String>,
        marks: Marks,
        polls: u32,
        round: u64,
    },
    /// 検査のない head と、続けてそう読んだ回数。
    NoChecks { head: Option<String>, polls: u32 },
    /// GitHub では merge か close されていた。保存の head（`head`）のあいだは読まない。
    Ended { head: Option<String> },
}

/// 作業の PR を読み直した覚え。
#[derive(Debug, Default)]
pub(crate) struct WorkPrWatch {
    seen: HashMap<String, Seen>,
    /// 読み直しの回（[`WorkPrWatch::start_round`] のたびに進む）。
    round: u64,
}

impl WorkPrWatch {
    /// 回を1つ進め、候補でなくなった PR を忘れる。
    fn start_round(&mut self, watched: &[Watched]) {
        self.round += 1;
        let keys: HashSet<&str> = watched.iter().map(|w| w.key.as_str()).collect();
        self.seen.retain(|key, _| keys.contains(key.as_str()));
    }

    /// 今回読むか。
    fn due(&self, watched: &Watched) -> bool {
        match self.seen.get(&watched.key) {
            None | Some(Seen::Settling { .. } | Seen::NoChecks { .. }) => true,
            // 全件の取得で CI だけ読めなかった PR は、head も版も同じでも読み直す。
            Some(Seen::Settled { head, marks }) => {
                watched.unreadable || head != &watched.head || marks != &watched.marks
            }
            Some(Seen::Pending {
                head,
                marks,
                polls,
                round,
            }) => {
                head != &watched.head
                    || marks != &watched.marks
                    || *polls < PENDING_POLLS
                    || self.round >= round + PENDING_EVERY
            }
            Some(Seen::Ended { head }) => head != &watched.head,
        }
    }

    /// 読んだ結果を覚える。
    fn read(&mut self, watched: &Watched, pr: &PrRef) {
        let previous = self.seen.get(&watched.key);
        let same =
            |head: &Option<String>, marks: &Marks| head == &pr.head_sha && marks == &watched.marks;
        let next = match (pr.state, pr.ci) {
            (PrState::Merged | PrState::Closed, _) => Seen::Ended {
                head: watched.head.clone(),
            },
            // 1回目は決めない（push の直後に古い head を読んだだけかもしれない）。
            (_, Some(CiState::Passed | CiState::Failed)) => match previous {
                Some(Seen::Settling { head, marks }) if same(head, marks) => Seen::Settled {
                    head: pr.head_sha.clone(),
                    marks: watched.marks.clone(),
                },
                _ => Seen::Settling {
                    head: pr.head_sha.clone(),
                    marks: watched.marks.clone(),
                },
            },
            (_, Some(CiState::Pending)) => {
                let polls = match previous {
                    Some(Seen::Pending {
                        head, marks, polls, ..
                    }) if same(head, marks) => polls + 1,
                    _ => 1,
                };
                Seen::Pending {
                    head: pr.head_sha.clone(),
                    marks: watched.marks.clone(),
                    polls,
                    round: self.round,
                }
            }
            (_, None) => {
                let polls = match previous {
                    Some(Seen::NoChecks { head, polls }) if head == &pr.head_sha => polls + 1,
                    _ => 1,
                };
                if polls >= NO_CHECKS_POLLS {
                    Seen::Settled {
                        head: pr.head_sha.clone(),
                        marks: watched.marks.clone(),
                    }
                } else {
                    Seen::NoChecks {
                        head: pr.head_sha.clone(),
                        polls,
                    }
                }
            }
        };
        self.seen.insert(watched.key.clone(), next);
    }
}

fn is_open(state: PrState) -> bool {
    matches!(state, PrState::Open | PrState::Draft)
}

fn pr_key(repo: &RepoRef, number: u32) -> String {
    format!(
        "{}/{}#{number}",
        repo.owner.to_lowercase(),
        repo.name.to_lowercase()
    )
}

/// 全件の取得の最中でなければ、前回の取得を終えた時刻を返す。ロックはすぐ放す。
fn fetched_at_now(fetched_at: &Mutex<Option<Timestamp>>) -> Option<Option<Timestamp>> {
    match fetched_at.try_lock() {
        Ok(guard) => Some(*guard),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Poisoned(poisoned)) => Some(*poisoned.into_inner()),
    }
}

/// 読み終えたあとに全件の取得のロックを取る。全件の取得の最中か、読む前（`before`）から取得の
/// 時刻が変わった（読んでいる間に全件の取得があった）なら `None`。取得は [`REFRESH_MIN_SECS`] より
/// 詰めないので、続けて2回の取得が同じ時刻になることはない。
fn claim(
    fetched_at: &Mutex<Option<Timestamp>>,
    before: Option<Timestamp>,
) -> Option<MutexGuard<'_, Option<Timestamp>>> {
    let guard = match fetched_at.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    (*guard == before).then_some(guard)
}

/// 書いている作業セッション（知らせの届け先と同じ）がいる、保存で開いている PR。1つの PR が複数の
/// 作業に対応していても1つにする。`removed` は使っていない企画（外したものなど）で、その作業は見ない（#419）。
fn watched_prs(
    state: &StoredState,
    removed: &HashSet<ProjectId>,
    rev: impl Fn(&SessionId) -> Result<Option<Rev>, StoreError>,
) -> Result<Vec<Watched>, StoreError> {
    let mut watched: Vec<Watched> = Vec::new();
    let works = state.works.iter();
    for work in works.filter(|work| !removed.contains(&work.work.project)) {
        let Some(pr) = work.pr.as_ref().filter(|pr| is_open(pr.state)) else {
            continue;
        };
        let key = pr_key(&work.work.repo, pr.number);
        if watched.iter().any(|w| w.key == key) {
            continue;
        }
        let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
        let sessions = writers(state, &NoticeTarget::Pr(item));
        if sessions.is_empty() {
            continue;
        }
        let marks = sessions
            .iter()
            .map(|s| Ok((s.id.clone(), rev(&s.id)?)))
            .collect::<Result<Marks, StoreError>>()?;
        watched.push(Watched {
            key,
            repo: work.work.repo.clone(),
            number: pr.number,
            head: pr.head_sha.clone(),
            unreadable: ci_unreadable(pr),
            marks,
        });
    }
    Ok(watched)
}

impl Service {
    /// 作業セッションが書いている開いた PR の head・CI を読み直し、変わっていれば記録して、PR の
    /// 知らせ（CI の失敗など）を送る。全件の取得の最中か、読んでいる間に全件の取得があったなら、
    /// 読んだ値は捨てる（その取得が新しい値を記録する）。
    pub fn poll_work_prs(&self) -> Result<(), StoreError> {
        let watched = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            watched_prs(&state, &self.unused_projects(&state), |id| {
                inner.store.session_rev(id)
            })?
        };
        let due: Vec<Watched> = {
            let mut watch = lock(&self.work_prs);
            watch.start_round(&watched);
            watched.into_iter().filter(|w| watch.due(w)).collect()
        };
        if due.is_empty() {
            return Ok(());
        }
        // `gh` を呼ぶ間はロックを持たない（全件の取得と要求の取り直しを、PR の数だけ待たせないため）。
        let Some(before) = fetched_at_now(&self.works_fetched_at) else {
            return Ok(());
        };
        let mut read: Vec<(Watched, PrRef)> = Vec::new();
        for watched in due {
            match self.work_source.fetch_pr(&watched.repo, watched.number) {
                Ok(pr) => read.push((watched, pr)),
                // 全件の取得が残るので、取得元の状態にはしない。
                Err(error) => eprintln!(
                    "deck-service: 作業の PR {} を読み直せない: {error}",
                    watched.key
                ),
            }
        }
        let Some(mut fetched_at) = claim(&self.works_fetched_at, before) else {
            return Ok(());
        };
        let wrote = self.record_work_prs(&read)?;
        {
            let mut watch = lock(&self.work_prs);
            for (watched, pr) in &read {
                watch.read(watched, pr);
            }
        }
        let mut refetched = Ok(());
        if read.iter().any(|(_, pr)| !is_open(pr.state)) {
            self.works_changed.store(true, Ordering::SeqCst);
            if fetched_at.is_none_or(|at| at.secs_until(self.clock.now()) >= REFRESH_MIN_SECS) {
                self.works_changed.store(false, Ordering::SeqCst);
                refetched = self.fetch_works_locked(&mut fetched_at);
            }
        }
        drop(fetched_at);
        // 全件の取得に失敗しても、記録した分の知らせは送る。
        if wrote {
            self.send_pr_notices();
        }
        refetched
    }

    /// 読んだ PR のうち、保存と GitHub の両方で開いていて、状態（Draft か Open）・head・CI のどれかが
    /// 変わった作業を記録する。記録したら `true`。
    fn record_work_prs(&self, read: &[(Watched, PrRef)]) -> Result<bool, StoreError> {
        if read.is_empty() {
            return Ok(false);
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let mut events = Vec::new();
        for work in &state.works {
            let Some(stored) = work.pr.as_ref().filter(|pr| is_open(pr.state)) else {
                continue;
            };
            let key = pr_key(&work.work.repo, stored.number);
            let Some((_, pr)) = read
                .iter()
                .find(|(watched, pr)| watched.key == key && is_open(pr.state))
            else {
                continue;
            };
            let mut next = stored.clone();
            next.state = pr.state;
            next.head_sha = pr.head_sha.clone();
            next.ci = pr.ci;
            next.ci_note = pr.ci_note.clone();
            if &next != stored {
                let mut work = work.clone();
                work.pr = Some(next);
                events.push(DeckEvent::WorkUpdated(work));
            }
        }
        if events.is_empty() {
            return Ok(false);
        }
        let events = batch(&inner, now, events)?;
        let count = events.len();
        let rev = inner.store.commit(now, events)?;
        self.publish(&inner, rev, count)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(head: &str, rev: i64) -> Watched {
        Watched {
            key: "o/r#7".into(),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            number: 7,
            head: Some(head.into()),
            unreadable: false,
            marks: vec![(SessionId("s".into()), Some(Rev(rev)))],
        }
    }

    fn read(state: PrState, head: &str, ci: Option<CiState>) -> PrRef {
        PrRef {
            number: 7,
            url: String::new(),
            state,
            head_sha: Some(head.into()),
            ci,
            ci_note: None,
            origin: None,
        }
    }

    /// 1回 `start_round` してから、読むなら読んで覚える。読んだら `true`。
    fn round(watch: &mut WorkPrWatch, w: &Watched, pr: &PrRef) -> bool {
        watch.start_round(std::slice::from_ref(w));
        let due = watch.due(w);
        if due {
            watch.read(w, pr);
        }
        due
    }

    #[test]
    fn finished_checks_are_not_read_again_until_the_head_or_the_writer_moves() {
        let mut watch = WorkPrWatch::default();
        let w = watched("a", 1);
        assert!(watch.due(&w));
        watch.read(&w, &read(PrState::Open, "a", Some(CiState::Pending)));
        assert!(watch.due(&w), "検査の途中は次の回も読む");
        watch.read(&w, &read(PrState::Open, "a", Some(CiState::Failed)));
        assert!(watch.due(&w), "終わったと1回読んだだけでは決めない");
        watch.read(&w, &read(PrState::Open, "a", Some(CiState::Failed)));
        assert!(!watch.due(&w));
        // 保存の値が「CI を読めない」なら読む。
        assert!(watch.due(&Watched {
            unreadable: true,
            ..w.clone()
        }));
        // 書いているセッションが動いたか、head が変わったら読む。
        assert!(watch.due(&watched("a", 2)));
        assert!(watch.due(&watched("b", 1)));
        // 候補でなくなった PR は忘れる。
        watch.start_round(&[]);
        assert!(watch.due(&w));
    }

    /// push の直後は GitHub が古い head を返すことがある。版が進んだあとの最初の読みで古い head の
    /// 終わった検査を見ても決めず、次の回に新しい head を読む。
    #[test]
    fn the_old_head_read_right_after_a_push_does_not_settle_the_pr() {
        let mut watch = WorkPrWatch::default();
        let w = watched("a", 1);
        watch.read(&w, &read(PrState::Open, "a", Some(CiState::Failed)));
        watch.read(&w, &read(PrState::Open, "a", Some(CiState::Failed)));
        assert!(!watch.due(&w));
        // セッションが直して push した（版が進んだ）。GitHub はまだ古い head を返す。
        let pushed = watched("a", 2);
        assert!(watch.due(&pushed));
        watch.read(&pushed, &read(PrState::Open, "a", Some(CiState::Failed)));
        assert!(
            watch.due(&pushed),
            "古い head を1回読んだだけでは読むのをやめない"
        );
        // 次の回には新しい head が見える。
        watch.read(&pushed, &read(PrState::Open, "b", Some(CiState::Pending)));
        assert!(watch.due(&watched("b", 2)));
        // 同じ head と版で続けて2回終わっていれば決める。途中で版が変わったら数え直す。
        let moved = watched("b", 3);
        watch.read(&moved, &read(PrState::Open, "b", Some(CiState::Passed)));
        watch.read(
            &watched("b", 4),
            &read(PrState::Open, "b", Some(CiState::Passed)),
        );
        assert!(watch.due(&watched("b", 4)));
        watch.read(
            &watched("b", 4),
            &read(PrState::Open, "b", Some(CiState::Passed)),
        );
        assert!(!watch.due(&watched("b", 4)));
    }

    /// 終わらない検査の head は、[`PENDING_POLLS`] 回読んだら [`PENDING_EVERY`] 回に1回だけ読む。
    /// head か版が変わったら毎回に戻る。
    #[test]
    fn checks_pending_for_long_are_read_less_often() {
        let mut watch = WorkPrWatch::default();
        let w = watched("a", 1);
        let pending = read(PrState::Open, "a", Some(CiState::Pending));
        for _ in 0..PENDING_POLLS {
            assert!(round(&mut watch, &w, &pending));
        }
        let reads: Vec<bool> = (0..PENDING_EVERY * 2)
            .map(|_| round(&mut watch, &w, &pending))
            .collect();
        let mut every = vec![false; PENDING_EVERY as usize];
        *every.last_mut().unwrap() = true;
        assert_eq!(reads, [every.clone(), every].concat());
        // 版か head が変わったら、また毎回読む。
        watch.start_round(std::slice::from_ref(&w));
        assert!(watch.due(&watched("a", 2)));
        assert!(watch.due(&watched("b", 1)));
        assert!(round(
            &mut watch,
            &watched("a", 2),
            &read(PrState::Open, "a", Some(CiState::Pending))
        ));
        assert!(round(
            &mut watch,
            &watched("a", 2),
            &read(PrState::Open, "a", Some(CiState::Pending))
        ));
    }

    /// `gh` を呼ぶ間はロックを持たない。読み終えたとき全件の取得の最中か、読んでいる間に全件の
    /// 取得があった（時刻が変わった）なら、読んだ値を捨てる。
    #[test]
    fn reads_are_dropped_when_a_full_fetch_runs_or_ran_meanwhile() {
        let t0 = Timestamp::from_unix_secs(1_000).unwrap();
        let fetched_at = Mutex::new(Some(t0));
        let before = fetched_at_now(&fetched_at).unwrap();
        assert_eq!(before, Some(t0));
        {
            let _full_fetch = fetched_at.lock().unwrap();
            assert_eq!(fetched_at_now(&fetched_at), None, "取得の最中は読まない");
            assert!(claim(&fetched_at, before).is_none(), "取得の最中は捨てる");
        }
        assert!(claim(&fetched_at, before).is_some());
        *fetched_at.lock().unwrap() = Some(Timestamp::from_unix_secs(1_060).unwrap());
        assert!(
            claim(&fetched_at, before).is_none(),
            "読んでいる間に取得があった"
        );
        // 取得が1回もなかったところに取得があった。
        let never = Mutex::new(None);
        let before = fetched_at_now(&never).unwrap();
        *never.lock().unwrap() = Some(t0);
        assert!(claim(&never, before).is_none());
    }

    #[test]
    fn a_head_without_checks_is_read_a_few_times_then_left() {
        let mut watch = WorkPrWatch::default();
        let w = watched("a", 1);
        for _ in 1..NO_CHECKS_POLLS {
            watch.read(&w, &read(PrState::Draft, "a", None));
            assert!(watch.due(&w));
        }
        watch.read(&w, &read(PrState::Draft, "a", None));
        assert!(!watch.due(&w));
    }

    #[test]
    fn a_pr_merged_on_github_is_left_until_the_store_changes() {
        let mut watch = WorkPrWatch::default();
        let w = watched("a", 1);
        watch.read(&w, &read(PrState::Merged, "z", None));
        assert!(!watch.due(&w));
        assert!(!watch.due(&watched("a", 2)), "セッションが動いても読まない");
        assert!(watch.due(&watched("b", 2)));
    }
}
