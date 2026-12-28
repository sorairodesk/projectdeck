//! 区画の見込み（#309）。Track の区画を2段階で扱う。
//!
//! 1. 見込み：Idea を見直すときに付ける。つないだ Issue の `area:<区画>` ラベルから読む。ラベルが
//!    なければ、Issue の本文に出てくるファイルの道のりを区画の表（`docs/lanes.md`）で区画に直して
//!    見込みにする（[`Service::watch_lane_plan`]）。カードに出して、採用（Todo に上げる）の判断の
//!    ときに、区画が重なる採用済みの Track が分かるようにする。見込みはロックに使わず、GitHub に
//!    ラベルも書かない。
//! 2. 確定：作業を始めるときに、触るファイルを見て [`Track::lanes`] に書く（今までどおり。
//!    `lane_lock.rs`）。ロックはこの確定した区画だけで行う。
//!
//! `area:` ラベルは GitHub の写しで、判断（ロック・採用・作業の開始）には使わない。見込みを見せるため
//! だけに読む。ラベルを付け外ししても Deck の動きは変わらない。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use deck_api::{
    CardLaneOverlap, Column, GitHubItem, Timestamp, Track, TrackCard, TrackId, TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};

use super::lane_drift::{Lane, LaneTable, exempt};
use super::lane_lock::MAX_LANES;
use super::merge_queue::adopted_column;
use super::{Service, lock};

/// 本文の見張りの間隔（秒）。
const EVERY_SECS: i64 = 15 * 60;
/// 1回の見張りで本文を読む Issue の数の上限（GitHub への呼び出しを増やしすぎない）。
const MAX_READS: usize = 10;
/// 1つの本文から取る道のりの数の上限。
const MAX_PATHS: usize = 200;
/// 区画の表の道のり。
const TABLE: &str = "docs/lanes.md";

/// 見込みの区画を書く Issue のラベルの頭。
pub(super) const AREA_LABEL_PREFIX: &str = "area:";

/// 区画の名前として読める値（`lane_lock::checked_lanes` と同じ形）。
fn lane_name(label: &str) -> Option<String> {
    let lane = label
        .strip_prefix(AREA_LABEL_PREFIX)?
        .trim()
        .to_ascii_lowercase();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    (!lane.is_empty() && lane.chars().count() <= 40 && lane.chars().all(allowed)).then_some(lane)
}

/// Track の見込みの区画。つないだ Issue の `area:` ラベルを、つないだ順・ラベルの順に重ねずに並べる
/// （確定の区画と同じく [`MAX_LANES`] 個まで）。どの Issue にも `area:` ラベルがなければ、Issue の
/// 本文のファイルの道のりから出した見込み（`from_body`。[`lanes_from_body`]）を同じように並べる。
/// ラベルが1つでもあれば、どの Issue の本文も使わない（見張りの [`wanted`] と同じ決まり）。
fn planned(
    track: &Track,
    labels: &HashMap<GitHubItem, &[deck_api::Tag]>,
    from_body: &HashMap<GitHubItem, Vec<String>>,
) -> Vec<String> {
    let issues: Vec<&GitHubItem> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item),
            _ => None,
        })
        .collect();
    let from_labels: Vec<String> = issues
        .iter()
        .flat_map(|item| labels.get(*item).copied().unwrap_or_default())
        .filter_map(|tag| lane_name(&tag.0))
        .collect();
    let chosen: Vec<String> = match from_labels.is_empty() {
        false => from_labels,
        true => issues
            .iter()
            .flat_map(|item| from_body.get(*item).into_iter().flatten().cloned())
            .collect(),
    };
    let mut lanes: Vec<String> = Vec::new();
    for lane in chosen {
        if !lanes.contains(&lane) && lanes.len() < MAX_LANES {
            lanes.push(lane);
        }
    }
    lanes
}

/// 本文に出てくるファイルの道のり（リポジトリの直下から）。出てきた順に、重ねずに並べる。
///
/// 道のりの文字（英数字と `_` `.` `-` `/`）の続きを1つと見て、`/` を含み、最後の区切りの後ろに拡張子
/// のあるものだけを取る（フォルダ・URL・`/` で始まるもの・`..` を含むもの・`/` のない直下のファイルは
/// 取らない）。GitHub のファイルへのリンクは `/blob/<ブランチ>/` の後ろを道のりとして取る。前の `./`
/// と、後ろの `.`（文の終わり）は外す。1つの本文から [`MAX_PATHS`] 本まで。
fn body_paths(body: &str) -> Vec<String> {
    let is_path_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/');
    let mut paths: Vec<String> = Vec::new();
    for token in body.split(|c: char| !is_path_char(c)) {
        // GitHub のファイルへのリンク（`…/blob/<ブランチ>/<道のり>`、`…/tree/…`）は道のりの部分を取る。
        let token = ["/blob/", "/tree/"]
            .iter()
            .find_map(|mark| token.split_once(mark))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or(token, |(_, path)| path);
        let token = token
            .strip_prefix("./")
            .unwrap_or(token)
            .trim_end_matches('.');
        let Some((dir, file)) = token.rsplit_once('/') else {
            continue;
        };
        let has_extension = file
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
        if dir.is_empty()
            || token.starts_with('/')
            || token.contains("//")
            || token.contains("..")
            || !has_extension
            || paths.iter().any(|p| p == token)
        {
            continue;
        }
        paths.push(token.to_string());
        if paths.len() >= MAX_PATHS {
            break;
        }
    }
    paths
}

/// 本文に出てくるファイルの道のりを区画の表で区画に直した見込み（#309）。出てきた順に、重ねずに
/// [`MAX_LANES`] 個まで。表に載っていない道のりと、区画を持たなくてよいファイル（[`exempt`]）は
/// 数えない。道のりが1つもなければ空（見込みなし）。
#[cfg(test)]
fn lanes_from_body(table: &LaneTable, body: &str) -> Vec<String> {
    lanes_from_paths(table, &body_paths(body))
}

/// [`lanes_from_body`] の、道のりを集めたあとの半分。
fn lanes_from_paths(table: &LaneTable, paths: &[String]) -> Vec<String> {
    let mut lanes: Vec<String> = Vec::new();
    for path in paths {
        if lanes.len() >= MAX_LANES {
            break;
        }
        if exempt(path) {
            continue;
        }
        if let Lane::Named(lane) = table.lane_of(path)
            && !lanes.contains(&lane)
        {
            lanes.push(lane);
        }
    }
    lanes
}

/// カードの `planned_lanes` と `lane_overlaps` を埋める。カードは `state.tracks` と同じ順。`area:`
/// ラベルのない Issue には、本文から出した見込み（`from_body`。[`Service::planned_from_body`]）を使う。
pub(super) fn fill_cards(
    state: &StoredState,
    cards: &mut [TrackCard],
    from_body: &HashMap<GitHubItem, Vec<String>>,
) {
    let labels: HashMap<GitHubItem, &[deck_api::Tag]> = state
        .works
        .iter()
        .map(|w| {
            (
                GitHubItem::new(w.work.repo.clone(), w.work.issue),
                w.tags.as_slice(),
            )
        })
        .collect();
    // Track ごとの見込みと、比べる区画（確定があれば確定、なければ見込み）。
    let plans: HashMap<&TrackId, (Vec<String>, Vec<String>)> = state
        .tracks
        .iter()
        .map(|track| {
            let planned = planned(track, &labels, from_body);
            let compared = match track.lanes.is_empty() {
                true => planned.clone(),
                false => track.lanes.clone(),
            };
            (&track.id, (planned, compared))
        })
        .collect();
    let adopted: Vec<&Track> = state
        .tracks
        .iter()
        .filter(|t| t.archived_at.is_none() && adopted_column(t.column))
        .collect();
    for card in cards {
        let track = &card.track;
        let Some((planned, compared)) = plans.get(&track.id) else {
            continue;
        };
        card.display.planned_lanes = planned.clone();
        if track.column == Column::Done || track.archived_at.is_some() || compared.is_empty() {
            continue;
        }
        card.display.lane_overlaps = adopted
            .iter()
            .filter(|other| other.id != track.id && other.project == track.project)
            .filter_map(|other| {
                let theirs = &plans.get(&other.id)?.1;
                let lanes: Vec<String> = compared
                    .iter()
                    .filter(|lane| theirs.contains(lane))
                    .cloned()
                    .collect();
                (!lanes.is_empty()).then(|| CardLaneOverlap {
                    track: other.id.clone(),
                    title: other.title.clone(),
                    lanes,
                })
            })
            .collect();
    }
}

/// 本文の見張りの覚え。見張りが書き、看板のカードを作るときに読む。ほかのロックを持ったまま取ってよく、
/// これを持ったまま別のロックは取らない。再起動で消え、また少しずつ読み直す。
#[derive(Debug, Default)]
pub(crate) struct BodyPlans {
    last: Option<Timestamp>,
    /// Issue ごとの、読んだときの Issue の更新時刻と、本文に出てきたファイルの道のり。
    paths: HashMap<GitHubItem, (Option<Timestamp>, Vec<String>)>,
    /// リポジトリ（`owner/name` の小文字）ごとの区画の表（merge 先のブランチのもの）。
    tables: HashMap<String, LaneTable>,
    /// Issue ごとの、本文から出した見込み（[`BodyPlans::apply`] で出し直す。カードはこれを写すだけ）。
    lanes: HashMap<GitHubItem, Vec<String>>,
    /// 前の回に本文を読めなかった Issue。次の回は後ろに回す（読めないものが詰まらないように）。
    failed: HashSet<GitHubItem>,
}

/// 本文を読んだ結果（Issue、読んだときの更新時刻、道のり。読めなかったら `None`）。
type Read = (GitHubItem, Option<Timestamp>, Option<Vec<String>>);

fn repo_key(repo: &deck_api::RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
}

impl BodyPlans {
    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self.last.is_some_and(|at| at.secs_until(now) < EVERY_SECS) {
            return false;
        }
        self.last = Some(now);
        true
    }

    /// 本文を読む Issue（`wanted` のうち、まだ読んでいないか、読んだあとに更新されたもの）。
    /// 前の回に読めなかった Issue は後ろに回し、[`MAX_READS`] 件まで。
    fn to_read(
        &self,
        wanted: &[(WorkRef, Option<Timestamp>)],
    ) -> Vec<(WorkRef, Option<Timestamp>)> {
        let mut stale: Vec<(bool, &(WorkRef, Option<Timestamp>))> = wanted
            .iter()
            .filter_map(|entry| {
                let item = GitHubItem::new(entry.0.repo.clone(), entry.0.issue);
                let stale = self
                    .paths
                    .get(&item)
                    .is_none_or(|(read, _)| *read != entry.1);
                stale.then(|| (self.failed.contains(&item), entry))
            })
            .collect();
        // 並べ替えは安定なので、読めなかったもの同士・それ以外同士は元の順のまま。
        stale.sort_by_key(|(failed, _)| *failed);
        stale
            .into_iter()
            .take(MAX_READS)
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    /// 見張りの結果を覚える。`tables` はリポジトリごとの読んだ表（`None` は読めなかったので前のまま、
    /// 空の表は表がないので忘れる）。`wanted` にない Issue は忘れる。`read` は読んだ本文の道のりで、
    /// `None` は読めなかったもの（前の値のまま、次の回は後ろに回す）。最後に見込みを出し直す。
    fn apply(
        &mut self,
        tables: HashMap<String, Option<LaneTable>>,
        wanted: &[(WorkRef, Option<Timestamp>)],
        read: Vec<Read>,
    ) {
        for (key, table) in tables {
            match table {
                Some(table) if table.is_empty() => {
                    self.tables.remove(&key);
                }
                Some(table) => {
                    self.tables.insert(key, table);
                }
                None => {}
            }
        }
        let keep: HashSet<GitHubItem> = wanted
            .iter()
            .map(|(work, _)| GitHubItem::new(work.repo.clone(), work.issue))
            .collect();
        self.paths.retain(|item, _| keep.contains(item));
        self.failed.retain(|item| keep.contains(item));
        for (item, updated, paths) in read {
            match paths {
                Some(paths) => {
                    self.failed.remove(&item);
                    self.paths.insert(item, (updated, paths));
                }
                None => {
                    self.failed.insert(item);
                }
            }
        }
        // 表のないリポジトリの Issue と、見込みのない Issue は入れない。
        self.lanes = self
            .paths
            .iter()
            .filter_map(|(item, (_, paths))| {
                let table = self.tables.get(&repo_key(item.repo()))?;
                let lanes = lanes_from_paths(table, paths);
                (!lanes.is_empty()).then(|| (item.clone(), lanes))
            })
            .collect()
    }
}

/// 本文を読む Issue と、その今の更新時刻。しまっていない・Done でない・確定の区画のない Track の
/// Issue で、つないだどの Issue にも `area:` ラベルがないもの（ラベルがあればラベルを使うので読まない）。
fn wanted(state: &StoredState) -> Vec<(WorkRef, Option<Timestamp>)> {
    let mut out: Vec<(WorkRef, Option<Timestamp>)> = Vec::new();
    for track in &state.tracks {
        if track.archived_at.is_some() || track.column == Column::Done || !track.lanes.is_empty() {
            continue;
        }
        let works: Vec<_> = track
            .links
            .iter()
            .filter_map(|link| match &link.item {
                TrackItem::Issue(item) => state
                    .works
                    .iter()
                    .find(|w| &GitHubItem::new(w.work.repo.clone(), w.work.issue) == item),
                _ => None,
            })
            .collect();
        let labeled = works
            .iter()
            .any(|w| w.tags.iter().any(|tag| lane_name(&tag.0).is_some()));
        if labeled {
            continue;
        }
        for w in works {
            if !out.iter().any(|(work, _)| work == &w.work) {
                out.push((w.work.clone(), w.updated_at));
            }
        }
    }
    out
}

impl Service {
    /// Issue の本文から区画の見込みを出す（#309）。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    ///
    /// 区画の表は、マージキューを設定したリポジトリの merge 先のブランチの `docs/lanes.md` を読む
    /// （リポジトリごとに1回）。本文は、前に読んだときから更新された Issue だけを、1回に
    /// [`MAX_READS`] 件まで読む。読めなかったものは前の値のまま、次の回に読み直す。
    pub fn watch_lane_plan(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        if self.draining() || self.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !lock(&self.lane_plan).due(self.clock.now()) {
            return Ok(());
        }
        let Some(queue) = self.merge_queue.get() else {
            return Ok(());
        };
        let state = lock(&self.inner).store.state()?;
        let mut tables: HashMap<String, Option<LaneTable>> = HashMap::new();
        for repo in &queue.repos {
            let key = repo_key(&repo.repo);
            if tables.contains_key(&key) {
                continue;
            }
            let read = match queue.github.file_text(&repo.repo, TABLE, &repo.base) {
                Ok(Some(text)) => Some(LaneTable::parse(&text)),
                // 表のないリポジトリは見込みを出さない。
                Ok(None) => Some(LaneTable::default()),
                Err(error) => {
                    eprintln!("deck-service: 区画の見込み: {key} の {TABLE} を読めない: {error}");
                    None
                }
            };
            tables.insert(key, read);
        }
        // 表のあるリポジトリ（今回読めなかったときは前の表があるもの）の Issue だけを見る。
        let (wanted, reads) = {
            let plans = lock(&self.lane_plan);
            let has_table = |key: &str| match tables.get(key) {
                Some(Some(table)) => !table.is_empty(),
                Some(None) => plans.tables.contains_key(key),
                None => false,
            };
            let wanted: Vec<(WorkRef, Option<Timestamp>)> = wanted(&state)
                .into_iter()
                .filter(|(work, _)| has_table(&repo_key(&work.repo)))
                .collect();
            let reads = plans.to_read(&wanted);
            (wanted, reads)
        };
        // 取得には時間がかかるので、ロックを持たずに呼ぶ（Issue 1件に REST の呼び出し1回）。
        let mut read: Vec<Read> = Vec::new();
        for (work, updated) in reads {
            let item = GitHubItem::new(work.repo.clone(), work.issue);
            match queue.github.issue_body(&work.repo, work.issue.0) {
                Ok(body) => read.push((item, updated, Some(body_paths(&body)))),
                Err(error) => {
                    eprintln!(
                        "deck-service: 区画の見込み: {}/{}#{} の本文を読めない: {error}",
                        work.repo.owner, work.repo.name, work.issue.0
                    );
                    read.push((item, updated, None));
                }
            }
        }
        lock(&self.lane_plan).apply(tables, &wanted, read);
        Ok(())
    }

    /// 看板のカードに渡す、Issue ごとの本文から出した見込み。
    pub(super) fn planned_from_body(&self) -> HashMap<GitHubItem, Vec<String>> {
        lock(&self.lane_plan).lanes.clone()
    }
}

#[cfg(test)]
mod tests;
