//! 独立レビューを通した PR を、今マージキューに入れてよいかを、AI でなく決まりで決める。
//!
//! 前は統括 bot と同じモデルの使い捨ての `claude -p` が、題・本文・キューのようすを読んで決めていた。
//! 見ていた3つの点は、どれも Deck が持つデータか決まった書き方で分かるので、ここで決める。迷う程度の
//! ものは入れる（前の判断と同じ考え）。中身が似ているだけの重なりは、区画のロックが同じ区画の
//! 作業を順番にしているので見ない。
//!
//! 1. **順番**：PR の Track に、まだ終わっていない前の Track（[`Track::after`]）がある。本文の行頭の
//!    `前: #123`（`前：` も同じ）が指す PR が、まだ開いている。
//! 2. **待ち**：PR に `hold` ラベルが付いているか、題が `WIP:` などで始まる（#93）。
//! 3. **二重**：同じ Issue を閉じるか同じ Track の PR が、キューにあるか、先に（小さい番号で）開いている。
//!    開いている PR どうしで互いに見送らないように、先に開いた方を入れる。fork から出た PR は数えない
//!    （公開のリポジトリでは誰でも `Closes #N` の PR を先に出せるので、数えると Deck の作業の PR を
//!    いつまでも見送らせられる。#319）。
//!
//! 入力は開いている PR の一覧（本文とラベルを含む）と保存の状態だけで、GitHub を読み直さない。定期の
//! 処理のたびに決め直し、理由が変わったときだけ記録を書く。

use std::collections::HashSet;

use deck_api::*;
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::super::quoted::quoted;
use super::super::track_order;
use super::notices::{track_of, works_of_pr};

/// 付いていると見送るラベル。作業セッションと bot は「まだ入れない」をこのラベル（か Draft）で表す。
pub(crate) const HOLD_LABEL: &str = "hold";

/// 付いていると、自動マージを待つ PR の中で先に追いつかせ、独立レビューも先に読むラベル（#93）。
pub(crate) const PRIORITY_LABEL: &str = "merge:priority";

/// 題の頭がこれなら、まだ入れない PR とみなす（大文字小文字は区別しない）。`.github/workflows/auto-merge.yml`
/// も同じ頭を見て自動マージを止める。
pub(crate) const WIP_PREFIXES: [&str; 5] = ["wip:", "wip：", "wip ", "[wip]", "【wip】"];

/// 題が `WIP:` などで始まるか。題が `WIP` だけのものも含める。
pub(crate) fn is_wip_title(title: &str) -> bool {
    let title = title.trim_start().to_lowercase();
    title == "wip" || WIP_PREFIXES.iter().any(|prefix| title.starts_with(prefix))
}

fn has_label(pr: &QueuePr, name: &str) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(name))
}

/// 作者が「まだ入れない」と宣言している理由（`hold` ラベルか、`WIP:` の題）。なければ `None`。
/// 自動のキュー入れと、自動マージ待ちの追いつかせ（[`super::catch_up`]）の両方で見る。
pub(crate) fn declared_hold(pr: &QueuePr) -> Option<String> {
    if has_label(pr, HOLD_LABEL) {
        return Some(format!(
            "`{HOLD_LABEL}` ラベルが付いているので見送った。外せば入れる"
        ));
    }
    if is_wip_title(&pr.title) {
        return Some("題が `WIP` で始まるので見送った。題から外せば入れる".into());
    }
    None
}

/// 先に扱う PR か（`merge:priority` ラベル）。
pub(crate) fn is_priority(pr: &QueuePr) -> bool {
    has_label(pr, PRIORITY_LABEL)
}

/// 扱う順の鍵：優先の PR を先に、その中は古い番号から。
pub(crate) fn queue_order(pr: &QueuePr) -> (bool, u32) {
    (!is_priority(pr), pr.number)
}

/// 本文で順番を書くときの行頭の印。
const AFTER_MARKS: [&str; 2] = ["前:", "前："];

/// 本文で閉じる Issue を書くときの語（GitHub と同じ）。
const CLOSING_WORDS: [&str; 9] = [
    "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
];

/// `#123` の形の番号をすべて拾う。
fn numbers(text: &str) -> Vec<u32> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('#') {
        rest = &rest[at + 1..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(number) = digits.parse() {
            found.push(number);
        }
    }
    found
}

/// 本文の行頭の `前: #123` が指す番号。
pub(crate) fn after_refs(body: &str) -> Vec<u32> {
    body.lines()
        .filter_map(|line| {
            let line = line.trim_start().trim_start_matches(['-', '*', ' ']);
            AFTER_MARKS.iter().find_map(|mark| line.strip_prefix(mark))
        })
        .flat_map(numbers)
        .collect()
}

/// 本文の `Closes #12` などが指す Issue の番号。
pub(crate) fn closing_refs(body: &str) -> Vec<u32> {
    let mut found = Vec::new();
    let words: Vec<&str> = body.split_whitespace().collect();
    for pair in words.windows(2) {
        let word = pair[0]
            .trim_end_matches(':')
            .trim_start_matches(['(', '（'])
            .to_ascii_lowercase();
        if CLOSING_WORDS.contains(&word.as_str()) {
            found.extend(numbers(pair[1]).into_iter().take(1));
        }
    }
    found
}

/// PR が受け持つもの：閉じる Issue と Track。
struct Scope<'a> {
    issues: HashSet<u32>,
    track: Option<&'a TrackId>,
}

fn scope<'a>(state: &'a StoredState, item: &GitHubItem, body: Option<&str>) -> Scope<'a> {
    let mut issues: HashSet<u32> = works_of_pr(state, item).map(|w| w.issue.0).collect();
    if let Some(body) = body {
        issues.extend(closing_refs(body));
    }
    Scope {
        issues,
        track: track_of(state, item).map(|t| &t.id),
    }
}

/// まだ merge してはいけない理由（待ちと順番）。なければ `None`。入れる前に見るほか、入れたあとも
/// 定期の処理のたびに見て、当たれば引き戻す（[`super::withdraw`]）。二重は、入れたあとに外す理由には
/// しない（先に入れた方を外してしまう）。
pub(crate) fn wait_reason(
    state: &StoredState,
    repo: &RepoRef,
    pr: &QueuePr,
    open: &[QueuePr],
) -> Option<String> {
    let item = GitHubItem::new(repo.clone(), IssueNumber(pr.number));
    // 2. 待ち
    if let Some(reason) = declared_hold(pr) {
        return Some(reason);
    }
    // 1. 順番：Track の前の Track
    if let Some(track) = track_of(state, &item) {
        let pending: Vec<String> = track_order::open_after(track, state)
            .into_iter()
            .filter(|t| !track_order::is_done(t, &state.works))
            .map(|t| quoted(&t.title))
            .collect();
        if !pending.is_empty() {
            return Some(format!(
                "前の Track「{}」がまだ終わっていないので見送った。merge されたら入れる",
                pending.join("」「")
            ));
        }
    }
    // 1. 順番：本文の `前: #123`
    let before: Vec<u32> = after_refs(&pr.body)
        .into_iter()
        .filter(|n| *n != pr.number && open.iter().any(|o| o.number == *n))
        .collect();
    if let Some(number) = before.first() {
        return Some(format!(
            "本文で前に入れると決めた #{number} がまだ merge されていないので見送った。merge されたら入れる"
        ));
    }
    None
}

/// 見送る理由。入れてよければ `None`。
///
/// `open` はリポジトリの開いている PR（`pr` を含む）、`waiting` はキューで待っている件の PR。
pub(crate) fn hold_reason(
    state: &StoredState,
    repo: &RepoRef,
    pr: &QueuePr,
    open: &[QueuePr],
    waiting: &[GitHubItem],
) -> Option<String> {
    let item = GitHubItem::new(repo.clone(), IssueNumber(pr.number));
    if let Some(reason) = wait_reason(state, repo, pr, open) {
        return Some(reason);
    }
    // 3. 二重
    let mine = scope(state, &item, Some(&pr.body));
    if mine.issues.is_empty() && mine.track.is_none() {
        return None;
    }
    let others = waiting
        .iter()
        .filter(|w| w.number().0 != pr.number)
        .map(|w| (w.number().0, scope(state, w, None)))
        .chain(
            open.iter()
                .filter(|o| {
                    !o.from_fork
                        && o.number < pr.number
                        && !waiting.iter().any(|w| w.number().0 == o.number)
                })
                .map(|o| {
                    let other = GitHubItem::new(repo.clone(), IssueNumber(o.number));
                    (o.number, scope(state, &other, Some(&o.body)))
                }),
        );
    for (number, theirs) in others {
        let same_issue = mine.issues.iter().find(|i| theirs.issues.contains(i));
        let same_track = mine.track.is_some() && mine.track == theirs.track;
        let queued = waiting.iter().any(|w| w.number().0 == number);
        let place = if queued {
            "キューにある"
        } else {
            "開いている"
        };
        if let Some(issue) = same_issue {
            return Some(format!(
                "同じ Issue #{issue} を閉じる #{number} が{place}ので、二重を避けて見送った。どちらかを閉じれば入れる"
            ));
        }
        if same_track {
            return Some(format!(
                "同じ Track の #{number} が{place}ので、二重を避けて見送った。どちらかを閉じれば入れる"
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn pr(number: u32, body: &str, labels: &[&str]) -> QueuePr {
        QueuePr {
            number,
            title: format!("PR {number}"),
            url: String::new(),
            state: PrState::Open,
            base: "develop".into(),
            head_sha: format!("h{number}"),
            labels: labels.iter().map(|l| (*l).to_string()).collect(),
            merge_sha: None,
            body: body.into(),
            from_fork: false,
            head_branch: format!("feature/pr-{number}"),
            author: "sorairodesk".into(),
            auto_merge: false,
        }
    }

    fn work(issue: u32, pr: Option<(u32, PrState)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("作業{issue}"),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state)| PrRef {
                number,
                url: String::new(),
                state,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn track(id: &str, issue: u32, after: &[&str], column: Column) -> Track {
        let at = Timestamp::from_unix_secs(1_796_117_400).unwrap();
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: format!("Track {id}"),
            column,
            priority: None,
            tags: vec![],
            // Issue と、その作業の PR（番号は Issue の10倍）を結ぶ。
            links: vec![
                TrackLink {
                    item: TrackItem::Issue(item(issue)),
                    origin: LinkOrigin::Auto,
                },
                TrackLink {
                    item: TrackItem::Pr(item(issue * 10)),
                    origin: LinkOrigin::Auto,
                },
            ],
            created_at: at,
            updated_at: at,
            archived_at: None,
            after: after.iter().map(|a| TrackId((*a).into())).collect(),
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn item(number: u32) -> GitHubItem {
        GitHubItem::new(repo(), IssueNumber(number))
    }

    #[test]
    fn reads_the_after_and_closing_marks() {
        assert_eq!(
            after_refs("説明\n前: #12\n- 前：#13 と #14\n本文の 前: #99"),
            [12, 13, 14]
        );
        assert_eq!(
            closing_refs("Closes #5. fixes #6, (Resolves: #7) close #x 関係 #8"),
            [5, 6, 7]
        );
    }

    /// 前の Track の題のかっこと改行は、見送りのわけの囲みを先に閉じない。
    #[test]
    fn a_title_cannot_close_the_quotes_of_the_wait_reason() {
        let (title, shown) = crate::service::quoted::TRICKY;
        let mut before = track("a", 1, &[], Column::InProgress);
        before.title = title.into();
        let state = StoredState {
            tracks: vec![before, track("b", 2, &["a"], Column::InProgress)],
            works: vec![
                work(1, Some((10, PrState::Open))),
                work(2, Some((20, PrState::Open))),
            ],
            ..StoredState::default()
        };
        let own = pr(20, "", &[]);
        let why = wait_reason(&state, &repo(), &own, std::slice::from_ref(&own));
        assert_eq!(
            why.as_deref(),
            Some(
                format!(
                    "前の Track「{shown}」がまだ終わっていないので見送った。merge されたら入れる"
                )
                .as_str()
            )
        );
    }

    /// 同じ区画のまだ始めていない前の Track は、先に始めた作業の PR では待たない。待つと、前の Track は区画を待つので
    /// 両方が止まる。リファクタの予約（#845）も、利用者が前に置いたふつうの Track も同じ（#1808。置いた順番より先に
    /// merge される）。「作業中」か Preview の列で自動の開始を待つものも、始めていないので待たない（#2205）。外で進めているもの、
    /// もう始めたもの、区画の違うものは待つ。
    #[test]
    fn a_pr_does_not_wait_for_an_unstarted_track_that_waits_for_its_lane() {
        let mut refactor = track("r", 1, &[], Column::Idea);
        refactor.tags = vec![Tag("refactor".into())];
        refactor.lanes = vec!["api".into()];
        refactor.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let mut started = track("b", 2, &["r"], Column::InProgress);
        started.lanes = vec!["api".into()];
        let mut state = StoredState {
            tracks: vec![refactor, started],
            works: vec![work(1, None), work(2, Some((20, PrState::Open)))],
            bindings: vec![WorkBinding {
                target: BindingTarget::Track(TrackId("b".into())),
                session: SessionId("s".into()),
            }],
            ..StoredState::default()
        };
        let own = pr(20, "", &[]);
        let wait = |s: &StoredState| wait_reason(s, &repo(), &own, std::slice::from_ref(&own));
        let waits = |s: &StoredState| wait(s).is_some_and(|why| why.contains("Track r"));
        for refactor in [true, false] {
            if !refactor {
                state.tracks[0].tags.clear();
            }
            for column in [Column::Idea, Column::Todo] {
                state.tracks[0].column = column;
                assert_eq!(wait(&state), None, "{refactor} {column:?}");
            }
            for column in [Column::InProgress, Column::Preview] {
                state.tracks[0].column = column;
                assert_eq!(wait(&state), None, "自動の開始待ち: {refactor} {column:?}");
                let auto = state.tracks[0].auto_start.take();
                assert!(waits(&state), "外で進めている: {refactor} {column:?}");
                state.tracks[0].auto_start = auto;
            }
        }
        state.tracks[0].column = Column::Todo;
        state.tracks[0].lanes = vec!["web".into()];
        assert!(waits(&state), "区画が違う");
        state.tracks[0].lanes = vec!["api".into()];
        state.bindings.push(WorkBinding {
            target: BindingTarget::Track(TrackId("r".into())),
            session: SessionId("r1".into()),
        });
        assert!(waits(&state), "もう始めた");
    }

    #[test]
    fn a_hold_label_holds_and_nothing_else_lets_it_in() {
        let state = StoredState::default();
        let one = pr(1, "本文", &["queue"]);
        assert_eq!(
            hold_reason(&state, &repo(), &one, std::slice::from_ref(&one), &[]),
            None
        );
        let held = pr(1, "本文", &["Hold"]);
        let reason = hold_reason(&state, &repo(), &held, std::slice::from_ref(&held), &[]).unwrap();
        assert!(reason.contains("hold"), "{reason}");
    }

    #[test]
    fn a_wip_title_holds_and_a_priority_label_comes_first() {
        for title in [
            "WIP: 途中",
            "wip：途中",
            "[WIP] 途中",
            "【WIP】途中",
            " WIP",
            "Wip 途中",
        ] {
            assert!(is_wip_title(title), "{title}");
        }
        for title in ["Wipe the cache", "直す WIP:", "WIPの表示を直す", ""] {
            assert!(!is_wip_title(title), "{title}");
        }
        let state = StoredState::default();
        let mut wip = pr(1, "本文", &[]);
        wip.title = "WIP: 途中".into();
        let reason = hold_reason(&state, &repo(), &wip, std::slice::from_ref(&wip), &[]).unwrap();
        assert!(reason.contains("WIP"), "{reason}");

        let mut prs = [
            pr(3, "", &[]),
            pr(9, "", &["Merge:Priority"]),
            pr(1, "", &[]),
            pr(5, "", &["merge:priority"]),
        ];
        prs.sort_by_key(queue_order);
        let order: Vec<u32> = prs.iter().map(|p| p.number).collect();
        assert_eq!(order, [5, 9, 1, 3]);
    }

    #[test]
    fn waits_for_an_unfinished_earlier_track_or_an_open_pr_named_in_the_body() {
        let mut state = StoredState {
            works: vec![
                work(1, Some((10, PrState::Open))),
                work(2, Some((20, PrState::Open))),
            ],
            tracks: vec![
                track("a", 1, &[], Column::InProgress),
                track("b", 2, &["a"], Column::InProgress),
            ],
            ..StoredState::default()
        };
        let (ten, twenty) = (pr(10, "", &[]), pr(20, "", &[]));
        let open = [ten.clone(), twenty.clone()];
        let reason = hold_reason(&state, &repo(), &twenty, &open, &[]).unwrap();
        assert!(reason.contains("Track a"), "{reason}");
        // 前の Track の PR が merge されたら入れる。
        state.works[0].pr.as_mut().unwrap().state = PrState::Merged;
        assert_eq!(
            hold_reason(&state, &repo(), &twenty, std::slice::from_ref(&twenty), &[]),
            None
        );

        // 本文の `前: #30` は、#30 が開いているあいだ見送る。
        let after = pr(40, "やること\n前: #30", &[]);
        let thirty = pr(30, "", &[]);
        let reason = hold_reason(&state, &repo(), &after, &[after.clone(), thirty], &[]).unwrap();
        assert!(reason.contains("#30"), "{reason}");
        assert_eq!(
            hold_reason(&state, &repo(), &after, std::slice::from_ref(&after), &[]),
            None
        );
    }

    #[test]
    fn holds_a_second_pr_for_the_same_issue_or_track() {
        let state = StoredState {
            works: vec![work(1, Some((10, PrState::Open)))],
            tracks: vec![track("a", 1, &[], Column::InProgress)],
            ..StoredState::default()
        };
        // #11 は本文で同じ Issue #1 を閉じる。#10 が開いている。
        let (ten, eleven) = (pr(10, "", &[]), pr(11, "Closes #1", &[]));
        let reason = hold_reason(
            &state,
            &repo(),
            &eleven,
            &[ten.clone(), eleven.clone()],
            &[],
        )
        .unwrap();
        assert!(
            reason.contains("Issue #1") && reason.contains("#10 が開いている"),
            "{reason}"
        );
        // キューにあれば、そう書く。
        let reason = hold_reason(
            &state,
            &repo(),
            &eleven,
            std::slice::from_ref(&eleven),
            &[item(10)],
        )
        .unwrap();
        assert!(reason.contains("キューにある"), "{reason}");
        // 先に開いた #10 は、あとの #11 があっても入れる（互いに見送らない）。
        assert_eq!(
            hold_reason(&state, &repo(), &ten, &[ten.clone(), eleven.clone()], &[]),
            None
        );
        // 先に開いた fork の PR が同じ Issue を閉じると書いても、見送らない。
        let fork = QueuePr {
            from_fork: true,
            ..pr(9, "Fixes #1", &[])
        };
        assert_eq!(
            hold_reason(&state, &repo(), &ten, &[fork, ten.clone()], &[]),
            None
        );
        // 違う Issue なら入れる。
        let other = pr(12, "Closes #2", &[]);
        assert_eq!(
            hold_reason(&state, &repo(), &other, &[ten, other.clone()], &[]),
            None
        );
    }
}
