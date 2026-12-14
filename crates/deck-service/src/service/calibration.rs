//! 判断の答え合わせ（#216 の最初の段）。
//!
//! 採用と見送りの判断が当たっていたかを、週に1回まとめて利用者に聞く。判断の質は、結果と突き合わせて
//! 初めて上がるため。ここでは聞いて答えを判断待ちの記録に残すまでで、的中率の集計は次の段で足す。
//!
//! - 聞く間隔：前に見てから [`EVERY_SECS`]（7日）たったら見る。初めて見るときは直近7日を見る。
//! - 聞くもの：前に見てから今までに Done に入った Track（採用して終えたもの）と、見送った Idea（「見送り」
//!   のラベルがついた Issue。しまった Track は状態に残らないので、Issue のほうで見る。見送った時刻は
//!   Issue の最後の更新を目安にする）。前に聞いたものは聞き直さない。合わせて [`MAX_ITEMS`] 件まで。
//!   片方が多くても、もう片方を半分まで残す。
//! - 聞き方：1つの判断待ち（`calibration:<時刻>`、複数選べる選択肢）で、「当たりだったもの」を選んで
//!   もらう。採用は「やってよかった」、見送りは「見送ってよかった」を当たりとする。どれも当たりでなければ
//!   最後の「どれも当たりではなかった」を選ぶ（ほかと一緒には選べない）。
//! - リスクの段階は低い（`read`。答えても何も変わらない）。期限は [`DEADLINE_SECS`]（7日）で、答えが
//!   なければ取り下げる（`cancel`。答え合わせの結果は残さない）。期限の前の知らせ（#268）は送らない。
//! - 判断待ちが多いときの止め（#272②）の数には入れない（答えなくても困らない問いで、作業を止めないため）。
//! - 聞くものがなければ何も開かない。前の答え合わせがまだ開いていれば、閉じるまで次を開かない。
//! - 覚え（前に見た時刻と、聞いた判断待ちごとの選択肢と Track・Issue の対応）は dot の記憶のフォルダの
//!   `calibration.json` に残す。次の段の集計は、この対応で答えの添字を Track・Issue に戻す。
//! - ドレインの間は開かない（切り替えたあとの版が開く）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::{Service, invalid, lock, tracks};

/// 聞いたものの見分け（聞き直さないため）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Track(TrackId),
    Work(WorkRef),
}

/// 答え合わせを見る間隔（秒、7日）。
pub(crate) const EVERY_SECS: i64 = 7 * 24 * 60 * 60;
/// 答えの期限（秒、7日）。過ぎたら取り下げる。
pub(crate) const DEADLINE_SECS: i64 = 7 * 24 * 60 * 60;
/// 1回に聞く数の上限。
pub(crate) const MAX_ITEMS: usize = 10;
/// 判断待ちの ID の頭。
pub(crate) const CALIBRATION_PREFIX: &str = "calibration:";
/// どれも当たりではなかったときの選択肢（いつも最後に置く）。
pub(crate) const NONE_OPTION: &str = "どれも当たりではなかった";
/// 選択肢に出す題の長さの上限（文字数）。
const TITLE_CHARS: usize = 60;
/// 覚えておく答え合わせの数（古いものから消す）。
const KEEP_ASKS: usize = 104;

/// 答え合わせの判断待ちか。
pub(crate) fn is_calibration(id: &AttentionId) -> bool {
    id.0.starts_with(CALIBRATION_PREFIX)
}

/// 答え合わせへの答えを確かめる。「どれも当たりではなかった」はほかと一緒に選べない。
pub(crate) fn check_calibration_answer(
    item: &AttentionItem,
    answer: &AttentionAnswer,
) -> Result<(), ApiError> {
    if !is_calibration(&item.id) {
        return Ok(());
    }
    if let AttentionAnswer::Choice(choice) = answer
        && choice.indexes.len() > 1
        && let Some(last) = item.options.len().checked_sub(1)
        && choice.indexes.iter().any(|&i| i as usize == last)
    {
        return Err(invalid(
            "「どれも当たりではなかった」は、ほかの選択肢と一緒には選べない",
        ));
    }
    Ok(())
}

/// 判断の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Judged {
    /// 採用して Done まで進めた。
    Adopted,
    /// Idea で見送った。
    Declined,
}

/// 聞いた1件（選択肢の添字の順）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Asked {
    /// 採用して終えた Track。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) track: Option<TrackId>,
    /// 見送った Idea の Issue。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) work: Option<WorkRef>,
    pub(crate) project: ProjectId,
    pub(crate) judged: Judged,
    /// 判断した時刻の目安（Track の最後の更新か、Issue の最後の更新）。
    pub(crate) at: Timestamp,
}

impl Asked {
    fn key(&self) -> Option<Key> {
        match (&self.track, &self.work) {
            (Some(track), _) => Some(Key::Track(track.clone())),
            (None, Some(work)) => Some(Key::Work(work.clone())),
            (None, None) => None,
        }
    }
}

/// 覚えのファイル（`calibration.json`）の中身。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CalibrationFile {
    version: u32,
    /// 前に見た時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    looked_at: Option<Timestamp>,
    /// 開いた答え合わせごとの、選択肢と Track・Issue の対応（「どれも当たりではなかった」は入れない）。
    #[serde(default)]
    asks: BTreeMap<AttentionId, Vec<Asked>>,
}

/// 答え合わせの覚え。
#[derive(Debug, Default)]
pub(crate) struct Calibration {
    /// 覚えのファイル。空なら保存しない。
    path: Option<PathBuf>,
    file: CalibrationFile,
}

impl Calibration {
    /// `dir`（dot の記憶を置くフォルダ）の `calibration.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("calibration.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                CalibrationFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => CalibrationFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                CalibrationFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = CalibrationFile {
            version: 1,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 見る時刻になっていれば、見る期間の始まり。
    fn due(&self, now: Timestamp) -> Option<Timestamp> {
        match self.file.looked_at {
            Some(at) if at.secs_until(now) < EVERY_SECS => None,
            Some(at) => Some(at),
            None => Timestamp::from_unix_secs(now.unix_secs() - EVERY_SECS),
        }
    }

    /// 前に聞いたもの。
    fn asked_keys(&self) -> BTreeSet<Key> {
        self.file
            .asks
            .values()
            .flatten()
            .filter_map(Asked::key)
            .collect()
    }

    /// 見た（開いたかどうかによらず）。開いたなら、その対応を残す。
    fn looked(&mut self, now: Timestamp, opened: Option<(AttentionId, Vec<Asked>)>) {
        self.file.looked_at = Some(now);
        if let Some((id, asked)) = opened {
            self.file.asks.insert(id, asked);
            while self.file.asks.len() > KEEP_ASKS {
                // 判断した時刻のいちばん古いものから消す。
                let oldest = self
                    .file
                    .asks
                    .iter()
                    .min_by_key(|(_, asked)| asked.first().map(|a| a.at))
                    .map(|(id, _)| id.clone());
                match oldest {
                    Some(id) => {
                        self.file.asks.remove(&id);
                    }
                    None => break,
                }
            }
        }
        self.save();
    }

    /// 答え合わせの判断待ちの選択肢と Track の対応（次の段の集計で使う）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn asked(&self, id: &AttentionId) -> Option<&[Asked]> {
        self.file.asks.get(id).map(Vec::as_slice)
    }
}

/// 聞くもの。`since` から `now` までに Done に入った Track と見送った Idea（「見送り」のラベルの Issue）
/// のうち、まだ聞いていないもの。新しい順に、合わせて [`MAX_ITEMS`] 件まで（片方を半分まで残す）。
pub(crate) fn candidates(
    state: &StoredState,
    asked: &BTreeSet<Key>,
    since: Timestamp,
    now: Timestamp,
) -> Vec<(Asked, String)> {
    // 前に見た時刻ちょうどのものも入れる（聞き直しは覚えで防ぐ）。
    let within = |at: Timestamp| at >= since && at <= now;
    let mut adopted: Vec<(Asked, &str)> = state
        .tracks
        .iter()
        .filter(|t| t.column == Column::Done && within(t.updated_at))
        .filter(|t| !asked.contains(&Key::Track(t.id.clone())))
        .map(|t| {
            let asked = Asked {
                track: Some(t.id.clone()),
                work: None,
                project: t.project.clone(),
                judged: Judged::Adopted,
                at: t.updated_at,
            };
            (asked, t.title.as_str())
        })
        .collect();
    let mut declined: Vec<(Asked, &str)> = state
        .works
        .iter()
        .filter(|w| tracks::declined(w) && !adopted_elsewhere(state, &w.work))
        .filter(|w| !asked.contains(&Key::Work(w.work.clone())))
        .filter_map(|w| {
            let at = w.updated_at.filter(|at| within(*at))?;
            let asked = Asked {
                track: None,
                work: Some(w.work.clone()),
                project: w.work.project.clone(),
                judged: Judged::Declined,
                at,
            };
            Some((asked, w.title.as_str()))
        })
        .collect();
    for list in [&mut adopted, &mut declined] {
        list.sort_by(|a, b| b.0.at.cmp(&a.0.at).then_with(|| a.0.key().cmp(&b.0.key())));
    }
    // 片方が多くても、もう片方を半分まで残す。
    let half = MAX_ITEMS / 2;
    let take_declined = declined.len().min(MAX_ITEMS - adopted.len().min(half));
    let take_adopted = adopted.len().min(MAX_ITEMS - take_declined);
    adopted.truncate(take_adopted);
    declined.truncate(take_declined);
    let projects: BTreeSet<&ProjectId> = adopted
        .iter()
        .chain(declined.iter())
        .map(|(a, _)| &a.project)
        .collect();
    let several = projects.len() > 1;
    adopted
        .into_iter()
        .chain(declined)
        .map(|(asked, title)| {
            let text = option_text(title, &asked, several);
            (asked, text)
        })
        .collect()
}

/// 見送りのラベルがあっても、しまっていない Track が Idea より先に進めているか（あとから採り直した）。
fn adopted_elsewhere(state: &StoredState, work: &WorkRef) -> bool {
    let item = GitHubItem::new(work.repo.clone(), work.issue);
    state.tracks.iter().any(|t| {
        t.project == work.project
            && t.column != Column::Idea
            && t.links.iter().any(|l| l.item.github() == Some(&item))
    })
}

/// 選択肢の文。「採用：題（やってよかった）」「見送り：題（見送ってよかった）」。
fn option_text(title: &str, asked: &Asked, several: bool) -> String {
    let mut short: String = title.chars().take(TITLE_CHARS).collect();
    if title.chars().count() > TITLE_CHARS {
        short.push('…');
    }
    let project = if several {
        format!("［{}］", asked.project.0)
    } else {
        String::new()
    };
    match asked.judged {
        Judged::Adopted => format!("採用：{project}{short}（やってよかった）"),
        Judged::Declined => format!("見送り：{project}{short}（見送ってよかった）"),
    }
}

/// 問いの文。
fn ask_text(adopted: usize, declined: usize) -> String {
    format!(
        "判断の答え合わせです（採用して終えたもの {adopted} 件・見送ったもの {declined} 件）。\
         決めたとおりで良かったもの（当たり）をすべて選んでください。採用は「やってよかった」、見送りは\
         「見送ってよかった」を当たりとします。どれも当たりでなければ「{NONE_OPTION}」を選んでください。\
         答えなくても困りません。7日たつと取り下げ、結果は残しません。"
    )
}

/// 答え合わせの判断待ち。
pub(crate) fn calibration_item(asked: &[(Asked, String)], now: Timestamp) -> AttentionItem {
    let adopted = asked
        .iter()
        .filter(|(a, _)| a.judged == Judged::Adopted)
        .count();
    let mut options: Vec<String> = asked.iter().map(|(_, text)| text.clone()).collect();
    options.push(NONE_OPTION.into());
    AttentionItem {
        id: AttentionId(format!("{CALIBRATION_PREFIX}{:x}", now.unix_secs())),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: ask_text(adopted, asked.len() - adopted),
        options,
        multi_select: true,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: Timestamp::from_unix_secs(now.unix_secs() + DEADLINE_SECS),
        on_timeout: TimeoutDefault::Cancel,
        premise: None,
        replaces: None,
        resolution: None,
        risk: Some(RiskTier::Read),
        by_policy: None,
        reversal: None,
        display: None,
    }
}

impl Service {
    /// 週に1回、判断の答え合わせを開く（定期の処理）。
    pub fn ask_calibration(&self) -> Result<(), StoreError> {
        if self.draining() {
            return Ok(());
        }
        let now = self.clock.now();
        let Some(since) = lock(&self.calibration).due(now) else {
            return Ok(());
        };
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        if state.open_attention.iter().any(|a| is_calibration(&a.id)) {
            // 前の答え合わせが閉じるまで待つ（期限で取り下げられる）。見た時刻は進めない。
            return Ok(());
        }
        let asked = lock(&self.calibration).asked_keys();
        let found = candidates(&state, &asked, since, now);
        if found.is_empty() {
            lock(&self.calibration).looked(now, None);
            return Ok(());
        }
        let item = calibration_item(&found, now);
        let id = item.id.clone();
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
        drop(inner);
        eprintln!(
            "deck-service: 判断の答え合わせを開いた（{} 件、{id}）",
            found.len()
        );
        let asked = found.into_iter().map(|(asked, _)| asked).collect();
        lock(&self.calibration).looked(now, Some((id, asked)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;
    const DAY: i64 = 24 * 60 * 60;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, project: &str, column: Column, updated: i64) -> Track {
        let mut track: Track = serde_json::from_value(serde_json::json!({
            "id": id,
            "project": project,
            "title": format!("題 {id}"),
            "column": "idea",
            "created_at": at(-30 * DAY),
            "updated_at": at(updated),
        }))
        .unwrap();
        track.column = column;
        track
    }

    fn declined(issue: u32, updated: i64) -> WorkSummary {
        let mut work: WorkSummary = serde_json::from_value(serde_json::json!({
            "work": {"project": "p", "repo": {"owner": "o", "name": "r"}, "issue": issue},
            "title": format!("案 {issue}"), "column": "idea", "tags": []
        }))
        .unwrap();
        work.tags = vec![Tag(IDEA_DECLINED_LABEL.into())];
        work.updated_at = Some(at(updated));
        work
    }

    fn name(asked: &Asked) -> String {
        match (&asked.track, &asked.work) {
            (Some(t), _) => t.0.clone(),
            (None, Some(w)) => format!("#{}", w.issue.0),
            _ => String::new(),
        }
    }

    fn state(tracks: Vec<Track>, works: Vec<WorkSummary>) -> StoredState {
        StoredState {
            tracks,
            works,
            ..StoredState::default()
        }
    }

    #[test]
    fn done_tracks_and_declined_ideas_in_the_window_are_asked_once() {
        let mut kept = declined(7, -DAY);
        kept.tags.clear();
        // 見送りのラベルがあっても、あとから採り直して進めているものは聞かない。
        let mut retaken = track("retaken", "p", Column::InProgress, -DAY);
        retaken.links = vec![TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(8))),
            origin: LinkOrigin::Manual,
        }];
        let s = state(
            vec![
                track("done", "p", Column::Done, -2 * DAY),
                track("old-done", "p", Column::Done, -8 * DAY),
                track("going", "p", Column::InProgress, -DAY),
                track("edge", "p", Column::Done, -7 * DAY),
                retaken,
            ],
            vec![
                declined(5, -DAY),
                declined(6, -9 * DAY),
                kept,
                declined(8, -DAY),
            ],
        );
        let found = candidates(&s, &BTreeSet::new(), at(-7 * DAY), at(0));
        let ids: Vec<(String, Judged)> = found.iter().map(|(a, _)| (name(a), a.judged)).collect();
        assert_eq!(
            ids,
            [
                ("done".to_string(), Judged::Adopted),
                ("edge".to_string(), Judged::Adopted),
                ("#5".to_string(), Judged::Declined)
            ]
        );
        assert_eq!(found[0].1, "採用：題 done（やってよかった）");
        assert_eq!(found[2].1, "見送り：案 5（見送ってよかった）");
        // 前に聞いたものは聞き直さない。
        let asked: BTreeSet<Key> = found.iter().filter_map(|(a, _)| a.key()).take(2).collect();
        let again = candidates(&s, &asked, at(-7 * DAY), at(0));
        assert_eq!(again.len(), 1);
        assert_eq!(name(&again[0].0), "#5");
    }

    #[test]
    fn at_most_ten_and_the_smaller_side_keeps_up_to_half() {
        let tracks: Vec<Track> = (0..12)
            .map(|i| track(&format!("d{i:02}"), "p", Column::Done, -DAY + i))
            .collect();
        let works = (0..3).map(|i| declined(100 + i, -DAY)).collect();
        let found = candidates(&state(tracks, works), &BTreeSet::new(), at(-7 * DAY), at(0));
        assert_eq!(found.len(), MAX_ITEMS);
        let declined = found
            .iter()
            .filter(|(a, _)| a.judged == Judged::Declined)
            .count();
        assert_eq!(declined, 3);
        // 新しいものから。
        assert_eq!(name(&found[0].0), "d11");
    }

    #[test]
    fn several_projects_are_named_in_the_options() {
        let s = state(
            vec![
                track("a", "p", Column::Done, -DAY),
                track("b", "q", Column::Done, -DAY),
            ],
            Vec::new(),
        );
        let found = candidates(&s, &BTreeSet::new(), at(-7 * DAY), at(0));
        assert!(
            found.iter().all(|(_, text)| text.contains('［')),
            "{found:?}"
        );
    }

    #[test]
    fn the_ask_is_low_risk_multi_select_and_withdrawn_after_a_week() {
        let s = state(vec![track("done", "p", Column::Done, -DAY)], Vec::new());
        let found = candidates(&s, &BTreeSet::new(), at(-7 * DAY), at(0));
        let item = calibration_item(&found, at(0));
        assert!(is_calibration(&item.id));
        assert!(item.multi_select);
        assert_eq!(item.recommended, None);
        assert_eq!(item.risk, Some(RiskTier::Read));
        assert_eq!(item.on_timeout, TimeoutDefault::Cancel);
        assert_eq!(item.deadline, Some(at(DEADLINE_SECS)));
        assert_eq!(item.options.last().map(String::as_str), Some(NONE_OPTION));
        let choice = |indexes: Vec<u32>| {
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes,
                edits: None,
            })
        };
        assert!(check_calibration_answer(&item, &choice(vec![0])).is_ok());
        assert!(check_calibration_answer(&item, &choice(vec![1])).is_ok());
        assert!(check_calibration_answer(&item, &choice(vec![0, 1])).is_err());
    }

    #[test]
    fn it_looks_once_a_week_and_remembers_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("deck-calibration-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut memory = Calibration::open(&dir);
        assert_eq!(memory.due(at(0)), Some(at(-EVERY_SECS)), "初めては直近7日");
        let asked = vec![Asked {
            track: Some(TrackId("done".into())),
            work: None,
            project: ProjectId("p".into()),
            judged: Judged::Adopted,
            at: at(-DAY),
        }];
        let id = AttentionId(format!("{CALIBRATION_PREFIX}1"));
        memory.looked(at(0), Some((id.clone(), asked.clone())));
        assert_eq!(memory.due(at(EVERY_SECS - 1)), None);
        assert_eq!(memory.due(at(EVERY_SECS)), Some(at(0)));
        let reopened = Calibration::open(&dir);
        assert_eq!(reopened.asked(&id), Some(asked.as_slice()));
        assert!(
            reopened
                .asked_keys()
                .contains(&Key::Track(TrackId("done".into())))
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
