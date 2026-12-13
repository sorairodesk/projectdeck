//! 並列の作業が merge でぶつかりそうなことを、作業の途中で見つける（#248）。
//!
//! 区画のロック（`lane_lock.rs`）は、同じ区画を触る作業を同時に1つにする。区画は Track に書く見込み
//! なので、区画の違う作業が同じファイルを変えることは防げない（共有の `mod.rs` や、別の区画の型を直すなど）。
//! そのぶつかりは、先の PR が入ったあとに、もう一方の PR が追いつけなくなって初めて分かっていた。
//!
//! ここでは [`EVERY_SECS`] 秒おきに、作業中と Preview の列の Track の、この PC の worktree を比べる。
//!
//! - 比べる作業：しまっていない、クラウドで動かさない Track に紐づいた、Deck が持つ作業用のセッションで、
//!   終わっていないもの（変更の画面が読める worktree だけ。別の端末のもの、戻している最中のものは見ない）。
//! - 比べ方（`worktree_overlap.rs`）：worktree の今の状態（まだコミットしていない変更を含む）を、利用者の
//!   索引に触らずにコミットにし、同じリポジトリの2つの今の状態を `git merge-tree` で merge してみる。
//!   ぶつかるファイルのうち、両方の作業が起点から変えたものだけを数える（片方が起点を取り込んだことで
//!   入った、ほかの人の変更とのぶつかりは数えない）。同じファイルを変えていても、git がそのまま
//!   合わせられるものは知らせない（知らせが多すぎると読まれなくなるため）。
//! - 知らせ方：ぶつかる組を見つけたら、その Track の企画の dot に1回知らせ、どちらを先に終えるかを決めて
//!   もらう。[`REPORT_SECS`] 秒たってもぶつかったままなら、利用者に判断待ち（`overlap:<企画>:<時刻>`）で
//!   知らせる。dot のいない企画は、すぐに判断待ちにする。ぶつかりがなくなった組は忘れ、企画にぶつかる組が
//!   なくなれば判断待ちを失効させる。
//! - 覚えは保存しない。サービスを起こし直すと、ぶつかったままの組をもう一度 dot に知らせる。開いている
//!   判断待ちは、ぶつかりが残る間はそのまま置く。
//! - 比べるたびに今の状態のコミットと merge の結果のオブジェクトを `.git` に積む（ref には置かないので、
//!   git の掃除で消える）。変わっていないファイルは読み直さない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::dot_workers::WORKER_NOTICE;
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;
use crate::worktree_overlap::{self, Look};

/// 比べる間隔（秒）。
pub(crate) const EVERY_SECS: i64 = 15 * 60;
/// dot に知らせてから、利用者に知らせるまで（秒）。
pub(crate) const REPORT_SECS: i64 = 60 * 60;
/// 1回に比べる作業の数の上限（組の数は、この2乗に比例する）。
const MAX_WORKERS: usize = 24;
/// 知らせに並べるファイルの数。
const MAX_FILES: usize = 5;
/// 判断待ちに並べる組の数。
const MAX_LINES: usize = 10;
/// 判断待ちの ID の頭。
pub(crate) const OVERLAP_PREFIX: &str = "overlap:";

/// 見張りの覚え。見張りだけが取る。
#[derive(Debug, Default)]
pub(crate) struct OverlapWatch {
    last: Option<Timestamp>,
    /// dot に知らせた組（[`Clash::key`]）と、知らせた時刻。
    told: BTreeMap<String, Timestamp>,
    /// この PC の git が古くて比べられないことを、記録に1回だけ書いた。
    warned: bool,
}

impl OverlapWatch {
    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self.last.is_some_and(|at| at.secs_until(now) < EVERY_SECS) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// 比べる作業（1つの worktree）。
#[derive(Debug, Clone)]
struct Worker {
    project: ProjectId,
    track: TrackId,
    title: String,
    dir: PathBuf,
    bases: Vec<String>,
}

/// merge でぶつかりそうな2つの Track。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clash {
    /// 組の名前（Track の ID を並べたもの）。
    pub key: String,
    pub tracks: [(ProjectId, TrackId, String); 2],
    pub files: BTreeSet<String>,
}

impl Clash {
    fn projects(&self) -> BTreeSet<&ProjectId> {
        self.tracks.iter().map(|(project, _, _)| project).collect()
    }

    fn files_text(&self) -> String {
        let shown: Vec<&str> = self
            .files
            .iter()
            .take(MAX_FILES)
            .map(String::as_str)
            .collect();
        let rest = self.files.len().saturating_sub(MAX_FILES);
        let mut text = shown.join("、");
        if rest > 0 {
            text.push_str(&format!(" ほか {rest} ファイル"));
        }
        text
    }

    fn dot_text(&self) -> String {
        let [(_, a, a_title), (_, b, b_title)] = &self.tracks;
        format!(
            "{WORKER_NOTICE}Track「{a_title}」（{}）と Track「{b_title}」（{}）の作業は同じところを変えていて、このままでは片方が merge されたあと、もう片方の PR がぶつかります（{}）。先に終える方を決め、もう一方の作業セッションには、先の PR が入ってから起点を取り込んで直すよう send_to_session で伝えてください。担当を分け直せるなら、それでもかまいません。どちらを先にするか決められなければ、ask_user で利用者に聞いてください。",
            a.0,
            b.0,
            self.files_text()
        )
    }

    fn line(&self) -> String {
        let [(_, _, a), (_, _, b)] = &self.tracks;
        format!("「{a}」と「{b}」：{}", self.files_text())
    }
}

/// 見張り1回で決めたこと。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// dot に送る知らせ（企画、文）。
    pub dot_notices: Vec<(ProjectId, String)>,
    /// 利用者に知らせる組（企画ごと）。
    pub due: BTreeMap<ProjectId, Vec<String>>,
    /// ぶつかる組のある企画。
    pub current: BTreeSet<ProjectId>,
}

impl OverlapWatch {
    /// 見つけたぶつかりから、知らせることを決める。
    pub(crate) fn plan(
        &mut self,
        clashes: &[Clash],
        now: Timestamp,
        has_dot: &dyn Fn(&ProjectId) -> bool,
    ) -> Plan {
        let mut plan = Plan::default();
        for clash in clashes {
            let projects = clash.projects();
            plan.current.extend(projects.iter().map(|p| (*p).clone()));
            let with_dot: Vec<&ProjectId> = projects
                .iter()
                .copied()
                .filter(|project| has_dot(project))
                .collect();
            for project in projects.iter().filter(|project| !has_dot(project)) {
                plan.due
                    .entry((*project).clone())
                    .or_default()
                    .push(clash.line());
            }
            if with_dot.is_empty() {
                continue;
            }
            match self.told.get(&clash.key) {
                None => {
                    self.told.insert(clash.key.clone(), now);
                    for project in with_dot {
                        plan.dot_notices.push((project.clone(), clash.dot_text()));
                    }
                }
                Some(at) if at.secs_until(now) >= REPORT_SECS => {
                    for project in with_dot {
                        plan.due
                            .entry(project.clone())
                            .or_default()
                            .push(clash.line());
                    }
                }
                Some(_) => {}
            }
        }
        let keys: HashSet<&str> = clashes.iter().map(|c| c.key.as_str()).collect();
        self.told.retain(|key, _| keys.contains(key.as_str()));
        plan
    }
}

/// 比べる作業の Track の列。
fn watched(track: &Track) -> bool {
    track.archived_at.is_none() && matches!(track.column, Column::InProgress | Column::Preview)
}

/// 組の名前。
fn clash_key(a: &TrackId, b: &TrackId) -> String {
    let (a, b) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    format!("{}|{}", a.0, b.0)
}

/// 2つのコミットを `Worker` の worktree で merge してみて、ぶつかるファイルを返す（試せなければ `None`）。
type TryMerge<'a> = dyn Fn(&Worker, &str, &str) -> Option<BTreeSet<String>> + 'a;

/// 作業どうしを比べて、ぶつかる組を見つける。`look` と `conflicts` は `worktree_overlap` の同じ名前の
/// もの（試験では差し替える）。
fn find_clashes(
    workers: &[Worker],
    look: &dyn Fn(&Worker) -> Option<Look>,
    conflicts: &TryMerge<'_>,
) -> Vec<Clash> {
    let looks: Vec<(&Worker, Look)> = workers
        .iter()
        .filter_map(|worker| look(worker).map(|found| (worker, found)))
        .collect();
    let mut clashes: BTreeMap<String, Clash> = BTreeMap::new();
    for (i, (a, a_look)) in looks.iter().enumerate() {
        for (b, b_look) in &looks[i + 1..] {
            if a.track == b.track || a.dir == b.dir || a_look.common_dir != b_look.common_dir {
                continue;
            }
            let both: BTreeSet<&String> = a_look.changed.intersection(&b_look.changed).collect();
            if both.is_empty() {
                continue;
            }
            let Some(found) = conflicts(a, &a_look.commit, &b_look.commit) else {
                continue;
            };
            let files: BTreeSet<String> = found
                .into_iter()
                .filter(|file| both.contains(file))
                .collect();
            if files.is_empty() {
                continue;
            }
            let key = clash_key(&a.track, &b.track);
            let entry = clashes.entry(key.clone()).or_insert_with(|| {
                let mut pair = [
                    (a.project.clone(), a.track.clone(), a.title.clone()),
                    (b.project.clone(), b.track.clone(), b.title.clone()),
                ];
                pair.sort_by(|x, y| x.1.0.cmp(&y.1.0));
                Clash {
                    key,
                    tracks: pair,
                    files: BTreeSet::new(),
                }
            });
            entry.files.extend(files);
        }
    }
    clashes.into_values().collect()
}

/// 判断待ちの ID から企画を読む（`overlap:<企画>:<時刻>`）。
fn parse_id(id: &AttentionId) -> Option<ProjectId> {
    let rest = id.0.strip_prefix(OVERLAP_PREFIX)?;
    let (project, _) = rest.rsplit_once(':')?;
    Some(ProjectId(project.to_owned()))
}

fn id_head(project: &ProjectId) -> String {
    format!("{OVERLAP_PREFIX}{}:", project.0)
}

fn ask_text(lines: &[String]) -> String {
    let mut out = vec![
        "並列の作業が、merge でぶつかりそうです。どちらを先に終えるか決めてください（もう一方は、先の PR が入ってから追いつかせます）。"
            .to_owned(),
    ];
    for line in lines.iter().take(MAX_LINES) {
        out.push(format!("- {line}"));
    }
    if lines.len() > MAX_LINES {
        out.push(format!("- ほか {} 組", lines.len() - MAX_LINES));
    }
    out.join("\n")
}

impl Service {
    /// 並列の作業のぶつかりを見張る。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    pub fn watch_overlaps(&self) -> Result<(), StoreError> {
        if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        if !lock(&self.overlap_watch).due(now) {
            return Ok(());
        }
        if !worktree_overlap::supported() {
            let mut watch = lock(&self.overlap_watch);
            if !watch.warned {
                watch.warned = true;
                eprintln!(
                    "deck-service: この PC の git は 2.40 より古いので、並列の作業のぶつかりを見張らない"
                );
            }
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let workers = self.overlap_workers(&state);
        let clashes = if workers.len() < 2 {
            Vec::new()
        } else {
            let look = |worker: &Worker| match worktree_overlap::look(&worker.dir, &worker.bases) {
                Ok(found) => Some(found),
                Err(error) => {
                    eprintln!(
                        "deck-service: ぶつかりの見張り: {} の今の状態を読めない: {error}",
                        worker.dir.display()
                    );
                    None
                }
            };
            let conflicts = |worker: &Worker, ours: &str, theirs: &str| {
                worktree_overlap::conflicts(&worker.dir, ours, theirs)
                    .map_err(|error| {
                        eprintln!(
                            "deck-service: ぶつかりの見張り: {} で merge を試せない: {error}",
                            worker.dir.display()
                        );
                    })
                    .ok()
            };
            find_clashes(&workers, &look, &conflicts)
        };
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let has_dot = |project: &ProjectId| dots.contains(&coordinator_id(project));
        let plan = lock(&self.overlap_watch).plan(&clashes, now, &has_dot);
        if !plan.dot_notices.is_empty() {
            let mut runtime = lock(&self.runtime);
            for (project, text) in &plan.dot_notices {
                eprintln!("deck-service: ぶつかりの見張り: {project} の dot にぶつかりを知らせる");
                self.queue_dot_result(runtime.as_mut(), &coordinator_id(project), text.clone());
            }
        }
        self.report_overlaps(&state, &plan, now);
        Ok(())
    }

    /// 比べる作業。変更を読む場所が設定されていなければ、ない。
    fn overlap_workers(&self, state: &StoredState) -> Vec<Worker> {
        let Some(places) = self.diff_places.get() else {
            return Vec::new();
        };
        let mut workers = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let sessions: HashMap<&SessionId, &AgentSession> =
            state.sessions.iter().map(|s| (&s.id, s)).collect();
        for track in state.tracks.iter().filter(|t| watched(t)) {
            if self.cloud_thread(&track.id).is_some() {
                continue;
            }
            for id in tracks::track_session_ids(track, &state.bindings) {
                let Some(session) = sessions.get(id) else {
                    continue;
                };
                let working = session.role == Some(SessionRole::Work)
                    && matches!(session.ownership, Ownership::Owned(_))
                    && !is_ended(session.state);
                if !working || self.ensure_not_restoring(id).is_err() {
                    continue;
                }
                let Ok((dir, _)) = self.work_dir(id, "ぶつかりを確かめられる") else {
                    continue;
                };
                if !seen.insert(dir.clone()) {
                    continue;
                }
                workers.push(Worker {
                    project: track.project.clone(),
                    track: track.id.clone(),
                    title: track.title.clone(),
                    dir,
                    bases: self.diff_bases(id, places),
                });
            }
        }
        if workers.len() > MAX_WORKERS {
            eprintln!(
                "deck-service: ぶつかりの見張り: 作業が {} あるので、先の {MAX_WORKERS} だけを比べる",
                workers.len()
            );
            workers.truncate(MAX_WORKERS);
        }
        workers
    }

    /// 長く続くぶつかりを企画ごとの判断待ちで知らせ、ぶつかりがなくなった企画の判断待ちを失効させる。
    fn report_overlaps(&self, state: &StoredState, plan: &Plan, now: Timestamp) {
        for open in state
            .open_attention
            .iter()
            .filter(|a| a.id.0.starts_with(OVERLAP_PREFIX))
        {
            let still = parse_id(&open.id).is_some_and(|project| plan.current.contains(&project));
            if !still {
                self.close_stall(&open.id, now);
            }
        }
        for (project, lines) in &plan.due {
            let head = id_head(project);
            if state
                .open_attention
                .iter()
                .any(|a| a.id.0.starts_with(&head))
            {
                continue;
            }
            let item = AttentionItem {
                id: AttentionId(format!("{head}{:x}", now.unix_secs())),
                kind: AttentionKind::Blocked,
                status: AttentionStatus::Open,
                ask: ask_text(lines),
                options: Vec::new(),
                multi_select: false,
                recommended: None,
                work: None,
                session: None,
                permission: None,
                answer: None,
                created_at: now,
                resolved_at: None,
                // 知らせるだけなので期限なしで待ち、ぶつかりがなくなれば Deck が失効させる。
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces: None,
                resolution: None,
                risk: None,
                by_policy: None,
                display: None,
            };
            let mut inner = lock(&self.inner);
            match self.record(&mut inner, now, DeckEvent::AttentionOpened(item)) {
                Ok(()) => eprintln!(
                    "deck-service: ぶつかりの見張り: {project} のぶつかりを {} 組知らせた",
                    lines.len()
                ),
                Err(error) => eprintln!(
                    "deck-service: ぶつかりの判断待ちを開けない（次の回に開き直す）: {error}"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn worker(track: &str, dir: &str) -> Worker {
        Worker {
            project: ProjectId("p".into()),
            track: TrackId(track.into()),
            title: format!("題 {track}"),
            dir: PathBuf::from(dir),
            bases: Vec::new(),
        }
    }

    fn looked(common: &str, commit: &str, files: &[&str]) -> Look {
        Look {
            common_dir: PathBuf::from(common),
            commit: commit.into(),
            changed: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn clash(a: &str, b: &str, project: &str) -> Clash {
        Clash {
            key: clash_key(&TrackId(a.into()), &TrackId(b.into())),
            tracks: [
                (ProjectId(project.into()), TrackId(a.into()), a.into()),
                (ProjectId(project.into()), TrackId(b.into()), b.into()),
            ],
            files: BTreeSet::from(["x.rs".to_string()]),
        }
    }

    #[test]
    fn only_files_both_changed_and_git_cannot_merge_make_a_clash() {
        let workers = vec![
            worker("a", "/w/a"),
            worker("b", "/w/b"),
            worker("c", "/w/c"),
            worker("d", "/w/d"),
            // 同じ Track の2つ目の worktree とは比べない。
            worker("a", "/w/a2"),
        ];
        let look = |w: &Worker| {
            Some(match w.dir.to_str().unwrap() {
                "/w/a" => looked("/r", "1", &["x.rs", "y.rs", "base.rs"]),
                "/w/a2" => looked("/r", "5", &["x.rs"]),
                "/w/b" => looked("/r", "2", &["x.rs", "y.rs"]),
                // 別のリポジトリとは比べない。
                "/w/c" => looked("/other", "3", &["x.rs"]),
                // 重なるファイルがなければ merge を試さない。
                _ => looked("/r", "4", &["z.rs"]),
            })
        };
        let tried = std::cell::RefCell::new(Vec::new());
        let conflicts = |_: &Worker, ours: &str, theirs: &str| {
            tried.borrow_mut().push(format!("{ours}-{theirs}"));
            // base.rs は片方しか変えていない（起点を取り込んだことで入ったぶつかり）。y.rs は git が合わせる。
            Some(BTreeSet::from(["x.rs".to_string(), "base.rs".to_string()]))
        };
        let found = find_clashes(&workers, &look, &conflicts);
        // a と b、a2 と b は同じ組（a|b）にまとめる。
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].key, "a|b");
        assert_eq!(found[0].files, BTreeSet::from(["x.rs".to_string()]));
        assert_eq!(*tried.borrow(), vec!["1-2", "2-5"]);
    }

    #[test]
    fn a_clash_is_told_to_the_dot_once_and_reported_after_an_hour() {
        let mut watch = OverlapWatch::default();
        let clashes = vec![clash("a", "b", "p")];
        let has_dot = |_: &ProjectId| true;

        let plan = watch.plan(&clashes, at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(
            plan.dot_notices[0]
                .1
                .contains("Track「a」（a）と Track「b」（b）")
        );
        assert!(plan.dot_notices[0].1.contains("x.rs"));
        assert!(plan.due.is_empty());
        assert!(plan.current.contains(&ProjectId("p".into())));

        let plan = watch.plan(&clashes, at(REPORT_SECS - 1), &has_dot);
        assert!(plan.dot_notices.is_empty() && plan.due.is_empty());

        let plan = watch.plan(&clashes, at(REPORT_SECS), &has_dot);
        assert!(plan.dot_notices.is_empty());
        assert_eq!(plan.due[&ProjectId("p".into())], vec!["「a」と「b」：x.rs"]);

        // ぶつかりがなくなれば忘れ、また起きれば dot に知らせ直す。
        let plan = watch.plan(&[], at(REPORT_SECS + 1), &has_dot);
        assert!(plan.current.is_empty());
        let plan = watch.plan(&clashes, at(REPORT_SECS + 2), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
    }

    #[test]
    fn a_project_without_a_dot_is_reported_at_once() {
        let mut watch = OverlapWatch::default();
        let mut mixed = clash("a", "b", "p");
        mixed.tracks[1].0 = ProjectId("q".into());
        let has_dot = |project: &ProjectId| project.0 == "p";
        let plan = watch.plan(&[mixed], at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert_eq!(plan.dot_notices[0].0, ProjectId("p".into()));
        assert_eq!(
            plan.due.keys().collect::<Vec<_>>(),
            vec![&ProjectId("q".into())]
        );
    }

    #[test]
    fn many_files_and_pairs_are_cut_short() {
        let mut big = clash("a", "b", "p");
        big.files = (0..8).map(|n| format!("f{n}.rs")).collect();
        assert_eq!(
            big.files_text(),
            "f0.rs、f1.rs、f2.rs、f3.rs、f4.rs ほか 3 ファイル"
        );
        let lines: Vec<String> = (0..12).map(|n| format!("組 {n}")).collect();
        let ask = ask_text(&lines);
        assert!(ask.ends_with("- ほか 2 組"));
    }

    #[test]
    fn an_attention_id_names_its_project() {
        let id = AttentionId(format!("{}{:x}", id_head(&ProjectId("deck".into())), 99));
        assert_eq!(parse_id(&id), Some(ProjectId("deck".into())));
        assert_eq!(parse_id(&AttentionId("stall:todo:deck:1".into())), None);
    }

    #[test]
    fn only_wip_and_preview_tracks_are_watched() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "t".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        assert!(!watched(&track));
        track.column = Column::InProgress;
        assert!(watched(&track));
        track.column = Column::Preview;
        assert!(watched(&track));
        track.archived_at = Some(at(0));
        assert!(!watched(&track));
    }
}
