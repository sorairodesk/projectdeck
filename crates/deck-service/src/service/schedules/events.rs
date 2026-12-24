//! 出来事で動く予定（#843）：Issue につないだ PR が開いた、ブランチの CI が緑から赤に変わった。
//!
//! - 見つけた出来事は、予定ごとに [`Watch::pending`] へためる。前の回の Track が終わるのを待つ間も、bot の
//!   停止中とおやすみの間もためて、動けるようになったら1つの Track にまとめる。
//! - 予定を作った・有効にしたときなどは [`Watch`] を消し、次に見たものを「見たこと」にする（そのとき
//!   開いていた PR と、もう赤かった CI では動かさない）。
//! - PR は保存してある作業から見る。CI は `gh` で読む（[`BranchCi`]）。どちらも AI は使わない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::time::{Duration, Instant};

use deck_api::*;
use deck_sources::{BranchCi, BranchRun, RunEnd, RunJobs, SourceError};
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::file::{Entry, Saved};
use super::{Service, clip, data_block, left_out, shown_message};
use crate::service::dot_writes::same_repo;
use crate::service::lock;

/// 見た PR の番号を残す数。
const SEEN_KEPT: usize = 500;
/// ためておく出来事の数。
const PENDING_KEPT: usize = 500;
/// Track に書く PR の数。残りは数だけ書く。
const SHOWN: usize = 20;
/// Track に書く、ワークフローと job の名前の長さと、job の数。
const NAME_CHARS: usize = 100;
const JOBS_SHOWN: usize = 10;
/// ブランチの CI を読む間隔。
const READ_EVERY: Duration = Duration::from_secs(5 * 60);
/// 失敗した回をやり直すまでの秒数。続けて失敗した数で選ぶ。
const RETRY_SECS: [i64; 3] = [10 * 60, 3600, 6 * 3600];
const BRANCH_CHARS: usize = 100;
const IGNORED_JOBS: usize = 20;

/// 1つの出来事。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Event {
    PrOpened {
        number: u32,
    },
    WorkflowRed {
        workflow: u64,
        name: String,
        run: u64,
        number: u64,
        sha: String,
        /// 落ちた job。
        jobs: Vec<String>,
    },
}

impl Event {
    /// 同じものの出来事か。ワークフローの赤は、いちばん新しい1つだけを持つ。
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::PrOpened { number: a }, Self::PrOpened { number: b }) => a == b,
            (Self::WorkflowRed { workflow: a, .. }, Self::WorkflowRed { workflow: b, .. }) => {
                a == b
            }
            _ => false,
        }
    }
}

/// ワークフロー1つの色と、その色を決めた実行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Color {
    pub(super) workflow: u64,
    /// 実行の通し番号と、何回目の実行か。これより新しいものだけで色を決め直す。
    pub(super) number: u64,
    pub(super) attempt: u32,
    pub(super) red: bool,
}

/// 予定が見たものと、まだ Track にしていない出来事。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Watch {
    /// この番号までの PR は、見たことにする（[`SEEN_KEPT`] を超えて捨てた分）。
    #[serde(default)]
    seen_to: u32,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    seen: BTreeSet<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) colors: Vec<Color>,
    /// 古い順。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pending: Vec<Event>,
    /// 失敗したあと、やり直す時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retry_at: Option<Timestamp>,
}

impl Watch {
    /// 今の PR（番号と、開いているか）を見る。`latest` は、リポジトリで知っているいちばん大きい番号（Issue も
    /// 含む）。初めてなら、そこまでを見たことにする。Deck が見せる PR は Issue ごとに1つなので、今の一覧に
    /// ない PR も開いているかもしれない。まだ何も読んでいなければ（`latest` が 0）、読めてから決める。
    fn see_prs(watch: &mut Option<Self>, latest: u32, prs: &[(u32, bool)]) {
        if watch.is_none() && latest == 0 {
            return;
        }
        let watch = watch.get_or_insert_with(|| Self {
            seen_to: latest,
            ..Self::default()
        });
        for (number, open) in prs {
            let event = Event::PrOpened { number: *number };
            if !open {
                watch.pending.retain(|had| *had != event);
            } else if *number > watch.seen_to && watch.seen.insert(*number) {
                watch.pending.push(event);
            }
        }
        while watch.seen.len() > SEEN_KEPT {
            watch.seen_to = watch.seen.pop_first().unwrap_or(watch.seen_to);
        }
        watch.trim();
    }

    /// 読み直した色と、新しく赤くなったものを入れる。緑に戻った赤は外す。
    fn see_colors(watch: &mut Option<Self>, colors: Vec<Color>, reds: Vec<Event>) {
        let watch = watch.get_or_insert_default();
        watch.colors = colors;
        let Self {
            colors, pending, ..
        } = watch;
        pending.retain(|had| {
            let red = |workflow| colors.iter().any(|c| c.workflow == workflow && c.red);
            let still = match had {
                Event::PrOpened { .. } => true,
                Event::WorkflowRed { workflow, .. } => red(*workflow),
            };
            still && !reds.iter().any(|new| new.same(had))
        });
        pending.extend(reds);
        watch.trim();
    }

    fn trim(&mut self) {
        let over = self.pending.len().saturating_sub(PENDING_KEPT);
        self.pending.drain(..over);
    }

    /// 回で渡した出来事を外す。
    pub(super) fn done(&mut self, events: &[Event]) {
        self.pending.retain(|had| !events.contains(had));
        self.retry_at = None;
    }

    /// 回が渡すはずの出来事のうち、まだ当てはまるもの。同じワークフローがまた赤くなっていれば、新しい方にする。
    pub(super) fn still(&self, events: &[Event]) -> Vec<Event> {
        let still = |had: &&Event| events.iter().any(|event| event.same(had));
        self.pending.iter().filter(still).cloned().collect()
    }

    /// 失敗した回の出来事を戻し、あとでやり直す。`failures` は続けて失敗した数。
    pub(super) fn failed(&mut self, events: Vec<Event>, failures: u32, now: Timestamp) {
        if events.is_empty() {
            return;
        }
        let mut pending: Vec<Event> = events
            .into_iter()
            .filter(|event| !self.pending.iter().any(|had| had.same(event)))
            .collect();
        pending.append(&mut self.pending);
        self.pending = pending;
        self.trim();
        let at = (failures.max(1) as usize - 1).min(RETRY_SECS.len() - 1);
        self.retry_at = Timestamp::from_unix_secs(now.unix_secs() + RETRY_SECS[at]);
    }

    /// 今、Track にしてよい出来事があるか。やり直す時刻が遠すぎるのは、時計が狂っていた跡なので待たない。
    pub(super) fn ready(&self, now: Timestamp) -> bool {
        let waits = self.retry_at.is_some_and(|at| {
            let left = now.secs_until(at);
            left > 0 && left <= RETRY_SECS[RETRY_SECS.len() - 1]
        });
        !self.pending.is_empty() && !waits
    }
}

/// 見たものとためた出来事を捨て、次に見たものを「見たこと」にする。作り始めた回が失敗しても、捨てた出来事を
/// 戻さない。
pub(super) fn start_over(entry: &mut Entry) {
    entry.watch = None;
    if let Some(current) = &mut entry.current {
        current.events.clear();
    }
}

/// 確かめのコマンドに渡す環境変数。外の人が書ける文（題やブランチの名前）は渡さない。
pub(super) fn env(trigger: &ScheduleTrigger, events: &[Event]) -> Vec<(&'static str, OsString)> {
    let name = match trigger {
        ScheduleTrigger::PrOpened => "pr_opened",
        ScheduleTrigger::BranchRed { .. } => "branch_red",
        _ => return Vec::new(),
    };
    let prs: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            Event::PrOpened { number } => Some(number.to_string()),
            Event::WorkflowRed { .. } => None,
        })
        .collect();
    vec![
        ("DECK_EVENT", name.into()),
        ("DECK_EVENT_PRS", prs.join(" ").into()),
    ]
}

/// 出来事の予定として使えるか。だめなら理由。時刻の予定はここでは見ない。
pub(super) fn check(trigger: &ScheduleTrigger, repo: Option<&RepoRef>) -> Result<(), String> {
    let (branch, ignore) = match trigger {
        ScheduleTrigger::PrOpened => (None, &[][..]),
        ScheduleTrigger::BranchRed { branch, ignore } => (Some(branch), &ignore[..]),
        _ => return Ok(()),
    };
    if repo.is_none() {
        return Err("出来事で動く予定は、見るリポジトリを選ぶ".into());
    }
    if let Some(branch) = branch {
        let plain = |c: char| c.is_ascii_alphanumeric() || ".-_/".contains(c);
        if branch.is_empty() || branch.len() > BRANCH_CHARS || !branch.chars().all(plain) {
            return Err(format!(
                "ブランチの名前は、英数字と . _ - / だけで {BRANCH_CHARS} 字までにする"
            ));
        }
    }
    let named = |name: &String| {
        !name.trim().is_empty()
            && name.chars().count() <= NAME_CHARS
            && !name.chars().any(char::is_control)
    };
    if ignore.len() > IGNORED_JOBS || !ignore.iter().all(named) {
        return Err(format!(
            "赤と数えない job の名前は、1つ {NAME_CHARS} 字まで、{IGNORED_JOBS} 個までにする"
        ));
    }
    Ok(())
}

/// 実行の色。`None` は、何も確かめていないので飛ばす。
fn color_of(
    run: &BranchRun,
    ignore: &[String],
    jobs: &mut dyn FnMut(&BranchRun) -> Result<RunJobs, SourceError>,
) -> Result<Option<(bool, Vec<String>)>, SourceError> {
    match run.end {
        RunEnd::Green => Ok(Some((false, Vec::new()))),
        RunEnd::Broken => Ok(Some((true, Vec::new()))),
        RunEnd::Unknown => Ok(None),
        RunEnd::Failed => {
            let RunJobs { failed, unclear } = jobs(run)?;
            let count = failed.len();
            let red: Vec<String> = failed
                .into_iter()
                .filter(|name| !ignore.contains(name))
                .collect();
            Ok(match (count, red.is_empty(), unclear) {
                // 落ちたものは、どれも赤と数えない job。ほかは分からない job があれば、緑とも言えない。
                (1.., true, true) => None,
                (1.., true, false) => Some((false, red)),
                _ => Some((true, red)),
            })
        }
    }
}

/// 実行の並びから、ワークフローごとの色を決め直す。緑から赤に変わったものを出来事として返す。
///
/// 初めて見るワークフローは、いちばん新しい色を「見たこと」にする。前の色があれば、それより新しい実行を
/// 古い順に全部当てる（読まなかった間の「赤→緑→赤」を拾うため）。job を読めなければ、そのワークフローは
/// そこで止めて、次に読むときにやり直す。
fn repaint(
    before: &[Color],
    runs: &[BranchRun],
    ignore: &[String],
    jobs: &mut dyn FnMut(&BranchRun) -> Result<RunJobs, SourceError>,
) -> (Vec<Color>, Vec<Event>, Option<SourceError>) {
    let mut colors = before.to_vec();
    let (mut reds, mut problem) = (Vec::new(), None);
    let mut by_workflow: BTreeMap<u64, Vec<&BranchRun>> = BTreeMap::new();
    for run in runs {
        by_workflow.entry(run.workflow).or_default().push(run);
    }
    for (workflow, mut runs) in by_workflow {
        runs.sort_by_key(|run| (run.number, run.attempt));
        let mut paint = |run: &BranchRun| match color_of(run, ignore, jobs) {
            Ok(color) => Some(color),
            Err(error) => {
                problem = Some(error);
                None
            }
        };
        let Some(color) = colors.iter_mut().find(|color| color.workflow == workflow) else {
            for run in runs.iter().rev() {
                match paint(run) {
                    Some(None) => {}
                    Some(Some((red, _))) => {
                        colors.push(Color {
                            workflow,
                            number: run.number,
                            attempt: run.attempt,
                            red,
                        });
                        break;
                    }
                    None => break,
                }
            }
            continue;
        };
        let mut turned = None;
        for run in runs {
            if (run.number, run.attempt) <= (color.number, color.attempt) {
                continue;
            }
            let (red, names) = match paint(run) {
                Some(None) => continue,
                Some(Some(painted)) => painted,
                None => break,
            };
            if !red {
                turned = None;
            } else if !color.red {
                turned = Some(Event::WorkflowRed {
                    workflow,
                    name: run.workflow_name.clone(),
                    run: run.id,
                    number: run.number,
                    sha: run.sha.clone(),
                    jobs: names,
                });
            }
            (color.number, color.attempt, color.red) = (run.number, run.attempt, red);
        }
        reds.extend(turned);
    }
    (colors, reds, problem)
}

/// Track のスレッドと bot への1通に書く、出来事の中身。
pub(super) fn text(events: &[Event], repo: Option<&RepoRef>) -> Option<String> {
    let repo = repo.map(|repo| format!("https://github.com/{}/{}", repo.owner, repo.name))?;
    let mut parts = Vec::new();
    let prs: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            Event::PrOpened { number } => Some(format!("- #{number} {repo}/pull/{number}")),
            Event::WorkflowRed { .. } => None,
        })
        .collect();
    if !prs.is_empty() {
        let mut list = prs[..prs.len().min(SHOWN)].join("\n");
        if prs.len() > SHOWN {
            list.push_str(&format!("\n- ほか {} 件", prs.len() - SHOWN));
        }
        parts.push(format!("開いた PR です。\n{list}"));
    }
    for event in events {
        let Event::WorkflowRed {
            name,
            run,
            number,
            sha,
            jobs,
            ..
        } = event
        else {
            continue;
        };
        let mut names: Vec<String> = jobs
            .iter()
            .take(JOBS_SHOWN)
            .map(|job| clip(job, NAME_CHARS))
            .collect();
        if jobs.len() > JOBS_SHOWN {
            names.push(format!("ほか {} 件", jobs.len() - JOBS_SHOWN));
        }
        let data = data_block(&[
            ("workflow", &clip(name, NAME_CHARS)),
            ("failed_jobs", &names.join("\n")),
            ("commit", sha),
        ]);
        parts.push(format!(
            "緑から赤に変わった CI の実行 #{number} です：{repo}/actions/runs/{run}\n{data}"
        ));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// CI を読むブランチ。リポジトリの大文字と小文字は区別しない。
pub(super) type Branch = (String, String);

fn branch_key(repo: &RepoRef, branch: &str) -> Branch {
    let repo = format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase();
    (repo, branch.to_owned())
}

/// 最後にブランチの CI を読んだ結果。
pub(super) struct Read {
    pub(super) at: Instant,
    problem: Option<String>,
}

/// 見る予定なら、そのリポジトリとブランチ。
fn watched_branch(entry: &Entry) -> Option<(&RepoRef, &str)> {
    match (&entry.trigger, &entry.repo) {
        (ScheduleTrigger::BranchRed { branch, .. }, Some(repo)) => Some((repo, branch)),
        _ => None,
    }
}

impl Service {
    /// ブランチの CI を読む相手を決める。決めなければ、CI の予定は動かない。
    pub fn enable_branch_ci(&self, ci: std::sync::Arc<dyn BranchCi>) -> Result<(), String> {
        let set = self.schedules.ci.set(ci);
        set.map_err(|_| "ブランチの CI を読む相手はもう決めてある".into())
    }

    /// 開いた PR を、PR の予定にためる。保存してある作業を見るだけで、GitHub は呼ばない。fork から出た PR は、
    /// 外の人が AI を動かせないように、見ない（出どころが読めない PR は、読めてから見る）。
    pub(super) fn see_opened_prs(&self, state: &StoredState, projects: &[ProjectSummary]) {
        let _ = self.schedules.update(|saved| {
            let stopped = saved.stopped_projects.clone();
            for entry in saved.entries_mut() {
                if entry.trigger != ScheduleTrigger::PrOpened
                    || !entry.enabled
                    || stopped.contains(&entry.project)
                    || left_out(entry, projects).is_some()
                {
                    continue;
                }
                let Some(repo) = &entry.repo else {
                    continue;
                };
                let works = || {
                    (state.works.iter()).filter(|work| {
                        work.work.project == entry.project && same_repo(&work.work.repo, repo)
                    })
                };
                let latest = works()
                    .map(|work| {
                        let pr = work.pr.as_ref().map_or(0, |pr| pr.number);
                        pr.max(work.work.issue.0)
                    })
                    .max();
                let prs: Vec<(u32, bool)> = works()
                    .filter_map(|work| work.pr.as_ref())
                    .filter_map(|pr| match pr.state {
                        PrState::Merged | PrState::Closed => Some((pr.number, false)),
                        PrState::Open | PrState::Draft => (pr.origin.as_ref())
                            .is_some_and(|origin| !origin.cross_repository)
                            .then_some((pr.number, true)),
                    })
                    .collect();
                Watch::see_prs(&mut entry.watch, latest.unwrap_or(0), &prs);
            }
            Ok(())
        });
    }

    /// CI の予定が見ているブランチを読み、赤くなったものをためる。bot の停止中とおやすみの間も読む（読まないと、
    /// その間に赤くなったことを失う）。`gh` を待つので、ほかの予定とは別の繰り返しで呼ぶ。
    pub(crate) fn read_branch_ci(&self) -> Result<(), StoreError> {
        let saved = self.schedules.saved();
        let Some(ci) = self.schedules.ci.get() else {
            return Ok(());
        };
        let watching = |saved: &Saved, entry: &Entry| {
            entry.enabled && !saved.stopped(&entry.project) && watched_branch(entry).is_some()
        };
        if !saved.entries().any(|entry| watching(&saved, entry))
            || self.schedules.moved(&saved)
            || self.api_token().is_none()
        {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let projects = self.schedule_projects(&state);
        let mut branches: HashMap<Branch, Vec<&Entry>> = HashMap::new();
        for entry in saved.entries().filter(|entry| watching(&saved, entry)) {
            if left_out(entry, &projects).is_none()
                && let Some((repo, branch)) = watched_branch(entry)
            {
                let key = branch_key(repo, branch);
                branches.entry(key).or_default().push(entry);
            }
        }
        for (key, entries) in branches {
            if self.schedules_halted() {
                return Ok(());
            }
            if !self.branch_is_due(&key, &entries) {
                continue;
            }
            let problem = self.read_branch(&**ci, &entries);
            if let Some(why) = &problem {
                eprintln!(
                    "deck-service: 予定のために {} の CI を読めない: {why}",
                    key.1
                );
            }
            let at = Instant::now();
            lock(&self.schedules.state)
                .branches
                .insert(key, Read { at, problem });
        }
        Ok(())
    }

    /// 前に読んでから間があいたか。まだ色を知らない予定があれば、前に読めたならすぐに読む。
    pub(super) fn branch_is_due(&self, key: &Branch, entries: &[&Entry]) -> bool {
        let state = lock(&self.schedules.state);
        state.branches.get(key).is_none_or(|read| {
            let new = entries.iter().any(|entry| entry.watch.is_none());
            read.at.elapsed() >= READ_EVERY || (new && read.problem.is_none())
        })
    }

    /// 1つのブランチを読んで、見ている予定の色を決め直す。読めなかったわけを返す。
    fn read_branch(&self, ci: &dyn BranchCi, entries: &[&Entry]) -> Option<String> {
        let (repo, branch) = watched_branch(entries.first()?)?;
        let runs = match ci.runs(repo, branch) {
            Ok(runs) => runs,
            Err(error) => return Some(error.to_string()),
        };
        let mut read: HashMap<u64, RunJobs> = HashMap::new();
        let mut jobs = |run: &BranchRun| {
            if let Some(jobs) = read.get(&run.id) {
                return Ok(jobs.clone());
            }
            let jobs = ci.jobs(repo, run.id, run.attempt)?;
            read.insert(run.id, jobs.clone());
            Ok(jobs)
        };
        let mut why = None;
        for entry in entries {
            let ScheduleTrigger::BranchRed { ignore, .. } = &entry.trigger else {
                continue;
            };
            let colors = |entry: &Entry| entry.watch.as_ref().map(|watch| watch.colors.clone());
            let before = colors(entry);
            let (after, reds, problem) = repaint(
                before.as_deref().unwrap_or_default(),
                &runs,
                ignore,
                &mut jobs,
            );
            why = why.or(problem.map(|error| error.to_string()));
            let kept = self.schedules.update(|saved| {
                let stopped = saved.stopped(&entry.project);
                let now = saved.entry_mut(&entry.id).filter(|now| {
                    // 読んでいる間に、利用者が予定を変えたかもしれない。
                    !stopped && now.generation == entry.generation && colors(now) == before
                });
                if let Some(now) = now {
                    Watch::see_colors(&mut now.watch, after, reds);
                }
                Ok(())
            });
            // 残せなければ、読めなかったときと同じに間をあける。
            why = why.or(kept.err().map(|error| error.message));
        }
        why
    }

    /// もう見ていないブランチの、読んだ結果を忘れる。
    pub(super) fn forget_branches(&self, saved: &Saved) {
        let watched: HashSet<Branch> = saved
            .entries()
            .filter_map(watched_branch)
            .map(|(repo, branch)| branch_key(repo, branch))
            .collect();
        let mut state = lock(&self.schedules.state);
        state.branches.retain(|key, _| watched.contains(key));
    }

    /// 一覧に出す、CI を読めないわけ。
    pub(super) fn branch_problem(&self, entry: &Entry) -> Option<String> {
        let (repo, branch) = watched_branch(entry)?;
        if self.schedules.ci.get().is_none() {
            return Some("この Deck では、CI を読めない".into());
        }
        let state = lock(&self.schedules.state);
        let read = state.branches.get(&branch_key(repo, branch))?;
        let why = shown_message(read.problem.as_ref()?);
        Some(format!(
            "{branch} の CI を読めないので、赤くなっても動かない: {why}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(number: u64, end: RunEnd) -> BranchRun {
        BranchRun {
            id: 100 + number,
            workflow: 7,
            workflow_name: "CI".into(),
            number,
            attempt: 1,
            sha: format!("sha{number}"),
            end,
        }
    }

    fn color(number: u64, red: bool) -> Vec<Color> {
        vec![Color {
            workflow: 7,
            number,
            attempt: 1,
            red,
        }]
    }

    /// 前の色に実行を当てて、（色を決めた実行、赤か）と、赤くなった実行の番号を返す。
    fn paint(before: &[Color], runs: &[BranchRun]) -> (Vec<(u64, bool)>, Vec<u64>) {
        paint_with(before, runs, &mut |_| {
            Ok(RunJobs {
                failed: vec!["test".into()],
                unclear: false,
            })
        })
    }

    fn paint_with(
        before: &[Color],
        runs: &[BranchRun],
        jobs: &mut dyn FnMut(&BranchRun) -> Result<RunJobs, SourceError>,
    ) -> (Vec<(u64, bool)>, Vec<u64>) {
        let ignore = ["audit".to_owned(), "coverage".to_owned()];
        let (colors, reds, _) = repaint(before, runs, &ignore, jobs);
        let reds = reds.iter().map(|red| match red {
            Event::WorkflowRed { number, .. } => *number,
            Event::PrOpened { .. } => unreachable!(),
        });
        let colors = colors.iter().map(|color| (color.number, color.red));
        (colors.collect(), reds.collect())
    }

    #[test]
    fn only_a_turn_from_green_to_red_counts() {
        use RunEnd::*;
        // 初めて見た色は、赤でも見たことにする。途中と止められた実行は飛ばす。
        let first = [run(5, Unknown), run(4, Failed), run(3, Green)];
        assert_eq!(paint(&[], &first), (vec![(4, true)], vec![]));
        // 赤のまま進んでも起こさない。
        assert_eq!(
            paint(&color(4, true), &[run(6, Failed), run(5, Failed)]),
            (vec![(6, true)], vec![])
        );
        // 先頭がずっと途中でも、1つ前の赤で起こす。
        assert_eq!(
            paint(&color(4, false), &[run(6, Unknown), run(5, Failed)]),
            (vec![(5, true)], vec![5])
        );
        // 読まなかった間に、赤 → 緑 → 赤。
        assert_eq!(
            paint(&color(4, true), &[run(6, Broken), run(5, Green)]),
            (vec![(6, true)], vec![6])
        );
        // 赤くなって、もう直っていれば起こさない。
        assert_eq!(
            paint(&color(4, false), &[run(6, Green), run(5, Failed)]),
            (vec![(6, false)], vec![])
        );
        // 前より古い実行があとから終わっても、色は戻らない。
        assert_eq!(
            paint(&color(4, false), &[run(3, Failed)]),
            (vec![(4, false)], vec![])
        );
    }

    #[test]
    fn running_a_red_run_again_does_not_count_twice() {
        let again = |end| BranchRun {
            attempt: 2,
            ..run(5, end)
        };
        let green = run(4, RunEnd::Green);
        for (end, after) in [
            (RunEnd::Unknown, (5, true)),
            (RunEnd::Failed, (5, true)),
            (RunEnd::Green, (5, false)),
        ] {
            assert_eq!(
                paint(&color(5, true), &[again(end), green.clone()]),
                (vec![after], vec![])
            );
        }
    }

    #[test]
    fn each_workflow_has_its_own_color() {
        let other = BranchRun {
            workflow: 8,
            ..run(9, RunEnd::Failed)
        };
        let mut before = color(4, false);
        before.extend(color(8, true).into_iter().map(|color| Color {
            workflow: 8,
            ..color
        }));
        assert_eq!(
            paint(&before, &[other, run(5, RunEnd::Failed)]),
            (vec![(5, true), (9, true)], vec![5])
        );
    }

    #[test]
    fn jobs_that_do_not_matter_do_not_make_it_red() {
        let runs = [run(5, RunEnd::Failed)];
        let green = color(4, false);
        let with = |failed: &[&str], unclear| {
            let jobs = RunJobs {
                failed: failed.iter().map(|name| (*name).into()).collect(),
                unclear,
            };
            paint_with(&green, &runs, &mut |_| Ok(jobs.clone()))
        };
        assert_eq!(with(&["audit"], false), (vec![(5, false)], vec![]));
        // 止められた job が何だったかは分からないので、色を変えない。
        assert_eq!(with(&["audit"], true), (vec![(4, false)], vec![]));
        assert_eq!(with(&["audit", "test"], true), (vec![(5, true)], vec![5]));
        // job の一覧に落ちたものがなくても、実行は落ちている。
        assert_eq!(with(&[], false), (vec![(5, true)], vec![5]));
        // 読めなければ、次に読むときにやり直す。
        let failed = &mut |_: &BranchRun| Err(SourceError::Failed("x".into()));
        assert_eq!(
            paint_with(&green, &runs, failed),
            (vec![(4, false)], vec![])
        );
    }

    #[test]
    fn old_prs_stay_seen_after_their_numbers_are_dropped() {
        let mut watch = None;
        let last = SEEN_KEPT as u32 + 10;
        let prs: Vec<_> = (1..=last).map(|number| (number, true)).collect();
        Watch::see_prs(&mut watch, 1, &prs);
        watch.as_mut().unwrap().pending.clear();
        let now = [(1, true), (2, true), (last, true), (last + 1, true)];
        Watch::see_prs(&mut watch, last + 1, &now);
        let watch = watch.unwrap();
        assert_eq!(watch.seen.len(), SEEN_KEPT);
        assert_eq!(watch.pending, [Event::PrOpened { number: last + 1 }]);
    }

    #[test]
    fn a_failed_turn_waits_longer_each_time_and_a_wild_clock_does_not_block_it() {
        let now = Timestamp::from_unix_secs(1_000_000).unwrap();
        let after = |secs| Timestamp::from_unix_secs(now.unix_secs() + secs).unwrap();
        let event = Event::PrOpened { number: 1 };
        for (failures, secs) in [(1, 600), (2, 3600), (3, 21600), (9, 21600)] {
            let mut watch = Watch::default();
            watch.failed(vec![event.clone()], failures, now);
            assert!(!watch.ready(now) && !watch.ready(after(secs - 1)));
            assert!(watch.ready(after(secs)));
            assert!(watch.ready(after(-86400)), "時計が1日戻った");
            assert_eq!(watch.pending, std::slice::from_ref(&event));
        }
    }

    #[test]
    fn what_can_be_watched() {
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        let red = |branch: &str, ignore: &[&str]| ScheduleTrigger::BranchRed {
            branch: branch.into(),
            ignore: ignore.iter().map(|name| (*name).into()).collect(),
        };
        assert!(check(&red("release/1.0", &["unit tests"]), Some(&repo)).is_ok());
        assert!(check(&ScheduleTrigger::PrOpened, Some(&repo)).is_ok());
        assert!(check(&ScheduleTrigger::PrOpened, None).is_err());
        for bad in ["", "a b", "a&event=push", "a%20", "枝", "a?b", "a#b"] {
            assert!(check(&red(bad, &[]), Some(&repo)).is_err(), "{bad}");
        }
        assert!(check(&red("main", &[" "]), Some(&repo)).is_err());
        assert!(check(&red("main", &["a\nb"]), Some(&repo)).is_err());
    }
}
