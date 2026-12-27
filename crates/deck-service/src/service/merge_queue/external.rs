//! 外部 PR の一覧（`GET /v2/external-prs`、#319）：開いている PR のうち [`super::gate`] が通さないものを、
//! 理由と一緒に利用者に見せる。取り込む操作はここには置かない（利用者のキュー投入と Track の API を使う）。
//!
//! - **読むのは画面が聞いたときだけ。** 定期の処理が読む一覧（`open_prs`）は、merge 先がキューのものだけで、
//!   fork の PR を読んだ所で捨てている。自動の流れに fork の PR を混ぜないために、それは変えず、別に読む。
//!   merge 先を問わないのは、fork の PR はふつうリポジトリの既定のブランチに向けて来るから。
//! - 読んだ一覧は [`KEEP_SECS`] 覚え、失敗も同じだけ覚える。リポジトリごとのロックで、同時に聞かれても
//!   読むのは1回にする。読むあいだ `inner`・`queue_lock`・`runtime` は持たない。
//! - 判定は覚えず、聞かれるたびに今の状態でする（Track につないだ・採用した、がすぐ効く）。
//! - 題・作者・ブランチは外の人が書ける文字なので、保存にも出来事にもログにも入れず、エージェントには
//!   渡さない（`docs/security.md`）。

use std::cmp::Reverse;

use super::*;

/// 読んだ一覧を使い続ける長さ（秒）。
const KEEP_SECS: i64 = 60;

/// リポジトリ（`owner/name`、小文字）ごとの、開いている PR の一覧の覚え。
pub(super) type OpenLists = Mutex<HashMap<String, Arc<Mutex<OpenList>>>>;

/// 開いている PR の一覧の覚え1つ。
#[derive(Debug, Clone, Default)]
pub(super) struct OpenList {
    /// 最後に読み終えた（失敗も含む）時刻。
    tried_at: Option<Timestamp>,
    /// `prs` を読めた時刻。
    fetched_at: Option<Timestamp>,
    /// 本文は覚えない（空にする）。
    prs: Vec<QueuePr>,
    /// 最後の読み取りの失敗。
    error: Option<String>,
}

impl OpenList {
    fn is_recent(&self, now: Timestamp) -> bool {
        // 時計が戻ったときは読み直す。
        self.tried_at
            .is_some_and(|at| (0..KEEP_SECS).contains(&(now.unix_secs() - at.unix_secs())))
    }
}

/// 覚えが古ければ `read` で読み直して、その写しを返す。読むあいだ `slot` を持つので、同時に聞いた要求は
/// 待って同じ結果を使う。
fn read_through(
    slot: &Mutex<OpenList>,
    clock: &dyn Clock,
    read: impl FnOnce() -> Result<Vec<QueuePr>, SourceError>,
) -> OpenList {
    let mut list = lock(slot);
    // 待っているあいだに、ほかの要求が読み終えていることがある。
    if !list.is_recent(clock.now()) {
        let result = read();
        // 読み終えた時刻から数える。時間切れ（`gh` は1分待つ）の失敗が、覚えたときにもう古くならないように。
        let now = clock.now();
        list.tried_at = Some(now);
        match result {
            Ok(mut prs) => {
                for pr in &mut prs {
                    pr.body = String::new();
                }
                list.prs = prs;
                list.fetched_at = Some(now);
                list.error = None;
            }
            Err(error) => list.error = Some(error.to_string()),
        }
    }
    list.clone()
}

impl MergeQueue {
    /// 開いている PR の一覧（fork も含む）。
    fn open_list(&self, repo: &RepoRef, clock: &dyn Clock) -> OpenList {
        let key = format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase();
        let slot = lock(&self.open_lists).entry(key).or_default().clone();
        read_through(&slot, clock, || self.github.all_open_prs(repo))
    }
}

/// 画面に出す写し。制御文字と、見えない文字・向きを変える文字を除く（取り込むかを決める人に、見た目で
/// 別の題や理由に見せないため）。
fn shown(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(
                c as u32,
                0xad | 0x34f
                    | 0x61c
                    | 0x115f..=0x1160
                    | 0x17b4..=0x17b5
                    | 0x180b..=0x180f
                    | 0x200b..=0x200f
                    | 0x2028..=0x202e
                    | 0x2060..=0x206f
                    | 0x2800
                    | 0x3164
                    | 0xfe00..=0xfe0e
                    | 0xfeff
                    | 0xffa0
                    | 0xfff0..=0xfffb
                    | 0x1bca0..=0x1bca3
                    | 0x1d173..=0x1d17a
                    | 0xe0000..=0xe0fff
            )
    };
    text.chars().filter(|c| !hidden(*c)).collect()
}

fn external_pr(pr: &QueuePr, reason: &str) -> ExternalPr {
    ExternalPr {
        number: IssueNumber(pr.number),
        title: shown(&pr.title),
        author: shown(&pr.author),
        url: pr.url.clone(),
        state: pr.state,
        base: shown(&pr.base),
        head_branch: shown(&pr.head_branch),
        head_sha: pr.head_sha.clone(),
        from_fork: pr.from_fork,
        auto_merge: pr.auto_merge,
        reason: shown(reason),
    }
}

impl Service {
    /// 外部 PR（自動の流れに入れない、開いている PR）を、リポジトリごとに返す。マージキューの設定が
    /// なければ、判定も自動の流れもないので空。
    pub fn external_prs(&self, query: &ExternalPrQuery) -> Result<ExternalPrList, ApiError> {
        let Some(queue) = self.merge_queue.get() else {
            return Ok(ExternalPrList { repos: Vec::new() });
        };
        let mut configs: Vec<&QueueRepo> = Vec::new();
        for config in &queue.repos {
            let wanted = query.project.as_ref().is_none_or(|p| p == &config.project);
            // 同じ企画に、merge 先だけが違う設定が並ぶことがある。キューに入れるときに使う設定（[`Service::queue_config`]）
            // と同じく、先のものを使う。
            let seen = configs
                .iter()
                .any(|c| c.project == config.project && same_repo(&c.repo, &config.repo));
            if wanted && !seen {
                configs.push(config);
            }
        }
        let lists: Vec<OpenList> = configs
            .iter()
            .map(|config| queue.open_list(&config.repo, &*self.clock))
            .collect();
        // 判定は作業フォルダの git を読むので、状態を写してから、ロックを持たずにする。
        let state = lock(&self.inner).store.state()?;
        let adopted = super::adoption::all_adopted(&state);
        let repos = configs
            .into_iter()
            .zip(lists)
            .map(|(config, list)| {
                let mut prs: Vec<ExternalPr> = list
                    .prs
                    .iter()
                    .filter_map(|pr| {
                        let mut reason = (queue.pr_gate)(&state, &config.repo, pr).err()?;
                        // 上げれば読み始める PR には、次の一手を添える（#2209）。merge 先だけが違う設定のどれかで始まる。
                        let mut same = queue.repos.iter().filter(|c| {
                            c.project == config.project && same_repo(&c.repo, &config.repo)
                        });
                        let gate = &*queue.pr_gate;
                        if let Some(waits) = same.find_map(|c| {
                            super::adoption::starts_once_adopted(gate, &state, &adopted, c, pr)
                        }) {
                            reason.push_str("。独立レビューやキューは、");
                            reason.push_str(waits.next_step());
                        }
                        Some(external_pr(pr, &reason))
                    })
                    .collect();
                prs.sort_by_key(|pr| (Reverse(pr.from_fork), Reverse(pr.number.0)));
                ExternalPrRepo {
                    project: config.project.clone(),
                    repo: config.repo.clone(),
                    queue_base: config.base.clone(),
                    fetched_at: list.fetched_at,
                    prs,
                    more: list.prs.len() >= deck_sources::OPEN_PRS_MAX,
                    error: list.error,
                }
            })
            .collect();
        Ok(ExternalPrList { repos })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    const T0: i64 = 1_796_117_400;

    struct TestClock(AtomicI64);

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_unix_secs(self.0.load(Ordering::SeqCst)).unwrap()
        }
    }

    /// 時間切れまで待った失敗も、読み終えたときから覚える（すぐにまた待たない）。
    #[test]
    fn a_read_that_timed_out_is_remembered_from_when_it_ended() {
        let clock = TestClock(AtomicI64::new(T0));
        let slot = Mutex::default();
        let failed = read_through(&slot, &clock, || {
            clock.0.fetch_add(KEEP_SECS, Ordering::SeqCst);
            Err(SourceError::Failed("時間切れ".into()))
        });
        assert!(failed.error.unwrap().contains("時間切れ"));
        clock.0.fetch_add(KEEP_SECS - 1, Ordering::SeqCst);
        let kept = read_through(&slot, &clock, || panic!("まだ読み直さない"));
        assert_eq!(kept.fetched_at, None);
        clock.0.fetch_add(1, Ordering::SeqCst);
        let read = read_through(&slot, &clock, || Ok(Vec::new()));
        assert_eq!((read.fetched_at, read.error), (Some(clock.now()), None));
    }

    /// 読んでいる最中に聞いた要求は、待って同じ結果を使う。
    #[test]
    fn requests_during_a_read_wait_for_it() {
        let clock = TestClock(AtomicI64::new(T0));
        let slot = Mutex::default();
        let reads = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let list = read_through(&slot, &clock, || {
                        reads.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(100));
                        Ok(Vec::new())
                    });
                    assert!(list.fetched_at.is_some());
                });
            }
        });
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn hidden_characters_are_not_shown() {
        assert_eq!(
            shown("fix\u{202e}\u{200b} a\nb\u{e0041}\u{0}\u{1d173}"),
            "fix ab",
            "向きを変える文字・幅のない文字・改行・タグの文字"
        );
        assert_eq!(shown("日本語の題 🎉 #1"), "日本語の題 🎉 #1");
    }
}
