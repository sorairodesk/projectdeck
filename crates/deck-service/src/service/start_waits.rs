//! 始めるのを待っている作業の控え（`<data_dir>/start-waits.json`、#484）。
//!
//! 待ちそのものは、Track の自動の開始（`track_order.rs`）と待ち行列（`start_queue.rs`）にある。ここには、Track ごとに
//! 次の4つだけを置く。
//!
//! - **わけと時刻**（[`Wait`]）：待ち始めた時刻、今のわけ、わけごとに待った秒数。わけが変わったときだけ書く。
//! - **利用者の印**（[`Mark`]）：利用者が決めた待ちか。つなぐ Issue と指示に結び、どちらかが変われば効かない。
//! - **足した前の Track**（`added`）：区画がふさがっていて Deck が足したもの。利用者が置いた順番と見分ける（#1668）。
//! - **bot の頼み**（[`Asked`]）：自動の開始を待つ分の、頼まれた Issue と、聞かずに受けたものなら記録（`delegated_acts.rs`）の
//!   待ちの行と結ぶ印。順番待ちの分は `start_queue.rs` が持つ（同じ Track が両方で待つことがある）。
//!
//! このファイルを失っても待ちは続く。わけは次に見たときから数え直し、印は付いていないものとみなす。
//!
//! 書くのは、始める見回り（`start_round.rs`）と、bot の頼み・利用者の設定を受けた所。どれも `runtime` を持って書く。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use deck_api::{
    ActBasis, GitHubItem, ProjectId, StartWait, Timestamp, Track, TrackId, TrackItem, WorkRef,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::claude_account::write_durable;
use super::dot_writes::same_repo;
use super::{lane_lock, merge_queue};

/// 控えのファイル（`<data_dir>` の下）。
pub(crate) const START_WAITS_FILE: &str = "start-waits.json";

/// 区画がふさがっていて Deck が足した前の Track（Track ごと）。
pub(super) type Added = BTreeMap<TrackId, Vec<TrackId>>;

/// わけごとの、待った秒数。
pub(super) type WaitedBy = BTreeMap<StartWait, u64>;

/// 待っていること。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Wait {
    pub(super) project: ProjectId,
    /// 待ち始めた時刻。わけが変わっても変わらない。
    pub(super) since: Timestamp,
    pub(super) reason: StartWait,
    /// 今のわけになった時刻。
    pub(super) reason_since: Timestamp,
    /// 企画の上限で待つときの、その上限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cap: Option<u32>,
    /// 前のわけで待った秒数。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    before: WaitedBy,
}

impl Wait {
    /// `now` までに待った秒数。
    fn waited(&self, now: Timestamp) -> WaitedBy {
        let mut waited = self.before.clone();
        let secs = u64::try_from(self.reason_since.secs_until(now)).unwrap_or(0);
        *waited.entry(self.reason).or_default() += secs;
        waited
    }
}

/// 利用者が、どう決めた待ちか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MarkedBy {
    /// 画面で自動の開始を付けた。採用した Issue だけを始める。
    UserSet,
    /// 「作業を始める」を1件ずつ許可した。採用していない Issue でも始める。
    UserApproved,
}

/// 利用者の印。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    by: MarkedBy,
    work: WorkRef,
    /// 指示の指紋。中身は残さない。
    prompt: String,
    /// 印を付けてから、採用の列（Todo・作業中・Preview）に入ったことがある。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    adopted: bool,
}

/// 利用者に聞かずに受けて、待っている頼み（#236）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Unasked {
    /// 記録の行の ID。
    pub(super) act: String,
    pub(super) basis: ActBasis,
}

/// 自動の開始になった、bot の頼み。指示が変われば、別の頼みになったので効かない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    /// 頼まれた Issue。Track に Issue が2つ以上あっても、頼まれたもので始める。
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    work: Option<WorkRef>,
    /// 利用者に聞かずに受けたもの。
    #[serde(flatten)]
    unasked: Option<Unasked>,
    prompt: String,
    /// 頼まれた時刻。同じ Track の別の Issue の作業が前から順番を待っていると、待ち始めた時刻（[`Wait`]）はそちらのもの。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<Timestamp>,
}

/// `work` の Issue を、`track` に今もつないでいるか。
fn linked(track: &Track, work: &WorkRef) -> bool {
    let same =
        |item: &GitHubItem| item.number() == work.issue && same_repo(item.repo(), &work.repo);
    let mut links = track.links.iter();
    work.project == track.project
        && links.any(|link| matches!(&link.item, TrackItem::Issue(item) if same(item)))
}

/// 指示の指紋。指示がなければ空の指示と同じ。
fn fingerprint(prompt: Option<&str>) -> String {
    Sha256::digest(prompt.unwrap_or_default().trim().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 読める形のときだけ読む。あとの版が足したわけがあっても、前の版に戻したときに、控えの全部を失わないようにする。
pub(super) fn known<'de, D, T>(input: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(input)?;
    Ok(serde_json::from_value(value).ok())
}

/// 1つの Track の控え。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    wait: Option<Wait>,
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    mark: Option<Mark>,
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    added: Option<Vec<TrackId>>,
    #[serde(
        default,
        alias = "unasked",
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    asked: Option<Asked>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct WaitsFile {
    version: u32,
    /// 前の版が足した前の Track を片付けた（`lane_lock.rs` の `settle_old_lane_waits`）。
    #[serde(default)]
    settled: bool,
    #[serde(default)]
    tracks: BTreeMap<TrackId, Kept>,
}

/// 控え。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。変わり目には、ロックを持ったままファイルに
/// 書く。
#[derive(Debug, Default)]
pub(crate) struct StartWaits {
    path: PathBuf,
    tracks: BTreeMap<TrackId, Kept>,
    settled: bool,
    /// まだファイルに書いていない変わり目がある。書けなかったときも残り、次に触ったときに書き直す。
    unsaved: bool,
    /// まとめて書く間（[`StartWaits::together`]）。
    together: bool,
}

impl StartWaits {
    /// `path` を読む。なければ空。壊れていれば、次に書くときに消さないよう別の名前に移して、空で始める。
    pub(crate) fn open(path: PathBuf) -> Self {
        // 壊れていて読めなければ、前の版が足した分の片付けはもうしない（どれを足したかの控えがないまま、利用者が置いた順番を
        // 外さないように、待つ側に倒す）。別の名前に移したあとで起こし直しても同じになるよう、済んだ印は起動のときに書く。
        let mut settled = true;
        let tracks = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<WaitsFile>(&bytes) {
                Ok(file) => {
                    settled = file.settled;
                    file.tracks
                }
                Err(error) => {
                    let kept = path.with_extension("json.broken");
                    eprintln!(
                        "deck-service: {} を読めないので {} に移す: {error}",
                        path.display(),
                        kept.display()
                    );
                    if let Err(error) = fs::rename(&path, &kept) {
                        eprintln!("deck-service: {} を移せない: {error}", path.display());
                    }
                    BTreeMap::new()
                }
            },
            Err(error) => {
                settled = error.kind() != io::ErrorKind::NotFound;
                if settled {
                    eprintln!("deck-service: {} を読めない: {error}", path.display());
                }
                BTreeMap::new()
            }
        };
        Self {
            path,
            tracks,
            settled,
            unsaved: false,
            together: false,
        }
    }

    /// 今待っている Track と、そのわけ。
    pub(super) fn waits(&self) -> impl Iterator<Item = (&TrackId, &Wait)> {
        let tracks = self.tracks.iter();
        tracks.filter_map(|(id, kept)| Some((id, kept.wait.as_ref()?)))
    }
}

impl StartWaits {
    /// `run` の間の書き換えを、終わりに1回だけ書く。
    pub(super) fn together<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> R {
        self.together = true;
        let result = run(self);
        self.together = false;
        self.save();
        result
    }

    /// 書いていない変わり目があれば書く。
    fn save(&mut self) {
        if !self.unsaved || self.together {
            return;
        }
        let file = WaitsFile {
            version: 1,
            settled: self.settled,
            tracks: self.tracks.clone(),
        };
        let written = serde_json::to_string_pretty(&file)
            .map_err(|error| error.to_string())
            .and_then(|text| write_durable(&self.path, &text));
        self.unsaved = written.is_err();
        if let Err(error) = written {
            eprintln!("deck-service: 始めるのを待つ作業の控えを書けない: {error}");
        }
    }

    /// `track` を書き換え、中身が変わったときだけ保存する。空になったら消す。変わったら `true`。
    fn change(&mut self, track: &TrackId, change: impl FnOnce(&mut Kept)) -> bool {
        let before = self.tracks.get(track).cloned().unwrap_or_default();
        let mut after = before.clone();
        change(&mut after);
        let changed = after != before;
        if changed {
            match after == Kept::default() {
                true => self.tracks.remove(track),
                false => self.tracks.insert(track.clone(), after),
            };
            self.unsaved = true;
        }
        self.save();
        changed
    }

    /// `track` が `reason` で待っている。待ち始めたか、わけ（企画の上限なら、その数も）が変わったら `true`。
    pub(super) fn note(
        &mut self,
        track: &TrackId,
        project: &ProjectId,
        reason: StartWait,
        cap: Option<u32>,
        now: Timestamp,
    ) -> bool {
        self.change(track, |kept| match &mut kept.wait {
            Some(wait) if wait.reason == reason => wait.cap = cap,
            Some(wait) => {
                wait.cap = cap;
                wait.before = wait.waited(now);
                wait.reason = reason;
                wait.reason_since = now;
            }
            None => {
                kept.wait = Some(Wait {
                    project: project.clone(),
                    since: now,
                    reason,
                    reason_since: now,
                    cap,
                    before: WaitedBy::new(),
                });
            }
        })
    }

    /// `track` が待っていれば、そのわけ。
    pub(super) fn wait(&self, track: &TrackId) -> Option<&Wait> {
        self.tracks.get(track)?.wait.as_ref()
    }

    /// 控えのある Track。
    pub(super) fn kept(&self) -> Vec<TrackId> {
        self.tracks.keys().cloned().collect()
    }

    /// `track` を始めたか、待つのをやめた。わけと印を消し、わけごとに待った秒数を返す。待っていなければ空。足した前の
    /// Track は、`after` に残っている間は残す（`lane_lock.rs` の `drop_stale_lane_waits` が外す）。
    /// bot の頼みの控えも残す（頼み直しが先に始まっても、自動の開始はまだ待っていることがある）。`auto_goes_on` は、その
    /// 自動の開始がまだ待っているか。待っていれば、利用者の印も残す。
    pub(super) fn finish(
        &mut self,
        track: &TrackId,
        auto_goes_on: bool,
        now: Timestamp,
    ) -> WaitedBy {
        let wait = self.tracks.get(track).and_then(|kept| kept.wait.as_ref());
        let waited = wait.map(|wait| wait.waited(now)).unwrap_or_default();
        self.change(track, |kept| {
            kept.wait = None;
            kept.mark.take_if(|_| !auto_goes_on);
        });
        waited
    }

    /// `track` の今の自動の開始が、`work` を始める bot の頼みだと残す。
    pub(super) fn set_asked(
        &mut self,
        track: &Track,
        work: &WorkRef,
        unasked: Option<Unasked>,
        at: Timestamp,
    ) {
        let auto = track.auto_start.as_ref();
        let prompt = fingerprint(auto.and_then(|auto| auto.prompt.as_deref()));
        self.change(&track.id, |kept| {
            // 前に別の Issue へ付けた印は、この頼みのものではない。
            kept.mark.take_if(|mark| &mark.work != work);
            kept.asked = Some(Asked {
                work: Some(work.clone()),
                unasked,
                prompt,
                at: Some(at),
            });
        });
    }

    /// `track` の今の自動の開始になった頼みに、聞かずに受けた印を付ける。
    pub(super) fn set_unasked(&mut self, track: &Track, unasked: Unasked) {
        if self.asked(track).is_some() {
            self.change(&track.id, |kept| {
                if let Some(asked) = &mut kept.asked {
                    asked.unasked = Some(unasked);
                }
            });
        }
    }

    /// 聞かずに受けた頼みを始める決まりが、`basis` に変わった。
    pub(super) fn rebase_unasked(&mut self, track: &TrackId, basis: ActBasis) {
        self.change(track, |kept| {
            let unasked = kept.asked.as_mut().and_then(|asked| asked.unasked.as_mut());
            if let Some(unasked) = unasked {
                unasked.basis = basis;
            }
        });
    }

    /// `track` の自動の開始を待ち始めた時刻。
    pub(super) fn auto_since(&self, track: &TrackId) -> Option<Timestamp> {
        let kept = self.tracks.get(track)?;
        let asked = kept.asked.as_ref().and_then(|asked| asked.at);
        Some(kept.wait.as_ref()?.since).max(asked)
    }

    /// 自動の開始が済んだので、利用者の印を外す。
    pub(super) fn drop_mark(&mut self, track: &TrackId) {
        self.change(track, |kept| kept.mark = None);
    }

    pub(super) fn drop_asked(&mut self, track: &TrackId) {
        self.change(track, |kept| kept.asked = None);
    }

    fn asked(&self, track: &Track) -> Option<&Asked> {
        let kept = self.tracks.get(&track.id)?.asked.as_ref()?;
        let auto = track.auto_start.as_ref()?;
        (kept.prompt == fingerprint(auto.prompt.as_deref())).then_some(kept)
    }

    /// `track` の今の自動の開始が、聞かずに受けた頼みなら、その印。
    pub(super) fn unasked(&self, track: &Track) -> Option<&Unasked> {
        self.asked(track)?.unasked.as_ref()
    }

    /// `track` の今の自動の開始が、bot の頼みなら、頼まれた Issue。Track から外れていれば `None`。
    pub(super) fn asked_work(&self, track: &Track) -> Option<&WorkRef> {
        let work = self.asked(track)?.work.as_ref()?;
        linked(track, work).then_some(work)
    }

    /// 利用者が決めた待ちだと残す。`adopted` は、今、採用の列にあるか。
    pub(super) fn mark(
        &mut self,
        track: &TrackId,
        by: MarkedBy,
        work: &WorkRef,
        prompt: Option<&str>,
        adopted: bool,
    ) {
        self.change(track, |kept| {
            kept.mark = Some(Mark {
                by,
                work: work.clone(),
                prompt: fingerprint(prompt),
                adopted,
            });
            kept.asked = None;
        });
    }

    /// 利用者が自動の開始を書き直したので、前の印をどれも外す。
    pub(super) fn unmark(&mut self, track: &TrackId) {
        self.change(track, |kept| (kept.mark, kept.asked) = (None, None));
    }

    /// 利用者が「作業を始める」を1件ずつ許可した自動の開始なら、許可した Issue。許可してから指示が変わったか、
    /// その Issue が Track から外れていれば `None`。
    pub(super) fn approved(&self, track: &Track) -> Option<&WorkRef> {
        let mark = self.mark_of(track)?;
        (mark.by == MarkedBy::UserApproved).then_some(&mark.work)
    }

    /// `track` の今の自動の開始に効いている、利用者の印。
    fn mark_of(&self, track: &Track) -> Option<&Mark> {
        let mark = self.tracks.get(&track.id)?.mark.as_ref()?;
        let auto = track.auto_start.as_ref()?;
        (linked(track, &mark.work) && mark.prompt == fingerprint(auto.prompt.as_deref()))
            .then_some(mark)
    }

    /// `track` の今の自動の開始が始める Issue。bot が頼んだもの、利用者が決めたもの。控えがなければ `None`（つないだ最初の
    /// Issue で始める）。
    pub(super) fn own_work(&self, track: &Track) -> Option<&WorkRef> {
        let asked = self.asked_work(track);
        asked.or_else(|| Some(&self.mark_of(track)?.work))
    }

    /// `track` の今の自動の開始を、利用者が画面で付けたか。bot の頼みを1件ずつ許可したものは含まない。
    pub(super) fn set_by_user(&self, track: &Track) -> bool {
        self.mark_of(track)
            .is_some_and(|mark| mark.by == MarkedBy::UserSet)
    }

    /// `track` の控えに残っている Issue。[`Self::own_work`] と違い、指示が変わっていても、今もつないであれば返す。
    pub(super) fn kept_work(&self, track: &Track) -> Option<&WorkRef> {
        let kept = self.tracks.get(&track.id)?;
        let asked = kept.asked.as_ref().and_then(|asked| asked.work.as_ref());
        let marked = kept.mark.as_ref().map(|mark| &mark.work);
        asked.or(marked).filter(|work| linked(track, work))
    }

    /// `track` の `work` を `prompt` で始める待ちに、効いている印。
    pub(super) fn marked(
        &self,
        track: &TrackId,
        work: &WorkRef,
        prompt: Option<&str>,
    ) -> Option<MarkedBy> {
        let mark = self.tracks.get(track)?.mark.as_ref()?;
        let same_issue = mark.work.project == work.project
            && mark.work.issue == work.issue
            && same_repo(&mark.work.repo, &work.repo);
        (same_issue && mark.prompt == fingerprint(prompt)).then_some(mark.by)
    }

    /// `track` の今の列を伝える。1件ずつの許可は、一度採用の列に入ったあとで出たときと、Done に入るかしまったときに
    /// 切れる。
    pub(super) fn note_column(&mut self, track: &Track) {
        if self.tracks.get(&track.id).is_none_or(|k| k.mark.is_none()) {
            return;
        }
        let adopted = merge_queue::adopted_column(track.column);
        self.change(&track.id, |kept| {
            let Some(mark) = &mut kept.mark else {
                return;
            };
            if lane_lock::released(track) || (mark.adopted && !adopted) {
                kept.mark.take_if(|mark| mark.by == MarkedBy::UserApproved);
            } else if adopted {
                mark.adopted = true;
            }
        });
    }

    /// 区画がふさがっていて Deck が足した、前の Track。前に残したものに代える。ファイルに書けていれば `true`。
    pub(super) fn set_added(&mut self, track: &TrackId, added: Vec<TrackId>) -> bool {
        self.change(track, |kept| {
            kept.added = (!added.is_empty()).then_some(added);
        });
        !self.unsaved
    }

    /// 足した前の Track の全部。
    pub(super) fn all_added(&self) -> Added {
        let added = |(id, kept): (&TrackId, &Kept)| Some((id.clone(), kept.added.clone()?));
        self.tracks.iter().filter_map(added).collect()
    }

    /// 前の版が足した前の Track の片付けが、もう要らないか。
    pub(super) fn settled(&self) -> bool {
        self.settled
    }

    /// 片付けが済んだ（か、しない）ことを残す。
    pub(super) fn settle(&mut self) {
        self.settled = true;
        self.unsaved = true;
        self.save();
    }

    /// 壊れていて、別の名前に移したか。
    pub(super) fn lost(&self) -> bool {
        self.settled && !self.path.exists()
    }

    pub(super) fn added(&self, track: &TrackId) -> &[TrackId] {
        let kept = self.tracks.get(track);
        kept.and_then(|kept| kept.added.as_deref()).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{GitHubItem, IssueNumber, RepoRef};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn track(id: &str) -> TrackId {
        TrackId(id.into())
    }

    fn project() -> ProjectId {
        ProjectId("p".into())
    }

    fn work(issue: u32) -> WorkRef {
        WorkRef {
            project: project(),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(issue),
        }
    }

    #[test]
    fn a_wait_is_written_only_when_the_reason_changes_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        let t = track("t");
        assert!(waits.note(&t, &project(), StartWait::Lane, None, at(0)));
        let written = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        for secs in 1..10 {
            assert!(!waits.note(&t, &project(), StartWait::Lane, None, at(secs * 10)));
        }
        assert!(!path.exists(), "見回るたびには書かない");
        fs::write(&path, written).unwrap();

        // 起こし直しても、待ち始めた時刻と、前のわけで待った分は残る。同じわけに戻れば足し合わせる。
        let mut waits = StartWaits::open(path.clone());
        assert!(waits.note(&t, &project(), StartWait::Host, None, at(100)));
        assert!(waits.note(&t, &project(), StartWait::Lane, None, at(130)));
        let mut waits = StartWaits::open(path.clone());
        let (id, wait) = waits.waits().next().unwrap();
        assert_eq!((id, wait.reason, wait.since), (&t, StartWait::Lane, at(0)));
        let waited = waits.finish(&t, false, at(135));
        assert_eq!(
            waited,
            WaitedBy::from([(StartWait::Lane, 105), (StartWait::Host, 30)])
        );
        assert_eq!(waits.waits().count(), 0);
        assert_eq!(StartWaits::open(path).waits().count(), 0);
        assert!(waits.finish(&t, false, at(200)).is_empty());
    }

    /// 時計が戻っても、待った時間は負にならない。
    #[test]
    fn a_clock_that_goes_back_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        waits.note(&track("t"), &project(), StartWait::Host, None, at(100));
        let waited = waits.finish(&track("t"), false, at(0));
        assert_eq!(waited, WaitedBy::from([(StartWait::Host, 0)]));
    }

    #[test]
    fn a_mark_holds_only_for_the_same_issue_and_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let t = track("t");
        let mut waits = StartWaits::open(path.clone());
        waits.mark(&t, MarkedBy::UserApproved, &work(1), Some("進めて"), false);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("進めて"), "指示の中身は残さない: {text}");
        let mut waits = StartWaits::open(path);
        let marked = |waits: &StartWaits, issue, prompt| waits.marked(&t, &work(issue), prompt);
        assert_eq!(
            marked(&waits, 1, Some("進めて")),
            Some(MarkedBy::UserApproved)
        );
        assert_eq!(marked(&waits, 2, Some("進めて")), None);
        assert_eq!(marked(&waits, 1, Some("やめて")), None);
        assert_eq!(marked(&waits, 1, None), None);
        assert_eq!(waits.marked(&track("u"), &work(1), Some("進めて")), None);

        // リポジトリの名前は、大文字と小文字を分けない。
        let mut upper = work(1);
        upper.repo.owner = "O".into();
        assert!(waits.marked(&t, &upper, Some("進めて")).is_some());

        // 待ちのわけが変わっても残り、始めたら消える。
        waits.note(&t, &project(), StartWait::Host, None, at(0));
        waits.note(&t, &project(), StartWait::Lane, None, at(5));
        assert!(marked(&waits, 1, Some("進めて")).is_some());
        waits.finish(&t, false, at(10));
        assert_eq!(marked(&waits, 1, Some("進めて")), None);
    }

    /// 1件ずつの許可は、Todo に上げてから戻すと効かなくなる。はじめから Idea のままなら効く。自動の開始を付けた印は、
    /// 採用を別に見るので残す。
    #[test]
    fn an_approval_ends_when_the_track_leaves_the_adopted_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        let column = |column: &str, archived: bool| -> Track {
            serde_json::from_value(serde_json::json!({
                "id": "t", "project": "p", "title": "t", "column": column, "tags": [],
                "links": [], "created_at": at(0), "updated_at": at(0),
                "archived_at": archived.then(|| at(1)),
            }))
            .unwrap()
        };
        for (by, left) in [
            (MarkedBy::UserApproved, None),
            (MarkedBy::UserSet, Some(MarkedBy::UserSet)),
        ] {
            let t = track("t");
            let mark = |waits: &mut StartWaits, adopted| {
                waits.mark(&t, by, &work(1), None, adopted);
            };
            mark(&mut waits, false);
            for (to, expected) in [("idea", Some(by)), ("todo", Some(by)), ("idea", left)] {
                waits.note_column(&column(to, false));
                assert_eq!(waits.marked(&t, &work(1), None), expected, "{to}");
            }
            // 採用の列にあるときに許可したものは、その列を出れば切れる。Done に入るか、しまっても切れる。
            for (adopted, to, archived) in [
                (true, "idea", false),
                (false, "done", false),
                (false, "idea", true),
            ] {
                mark(&mut waits, adopted);
                waits.note_column(&column(to, archived));
                assert_eq!(waits.marked(&t, &work(1), None), left, "{to} {archived}");
            }
        }
    }

    /// bot の頼みは、別の Issue に付けた利用者の印を外す。指示が変わっても、つないでいる間は Issue を覚えている。前の版の
    /// 名前（`unasked`）で残した頼みも読む（#1848）。
    #[test]
    fn an_ask_takes_over_the_mark_and_keeps_its_issue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        let auto = |prompt: &str, issues: &[u32]| -> Track {
            let links = issues.iter().map(|n| {
                let item = GitHubItem::new(work(0).repo, IssueNumber(*n));
                serde_json::json!({ "item": TrackItem::Issue(item), "origin": "auto" })
            });
            serde_json::from_value(serde_json::json!({
                "id": "t", "project": "p", "title": "t", "column": "todo", "tags": [],
                "links": links.collect::<Vec<_>>(), "created_at": at(0), "updated_at": at(0),
                "auto_start": { "prompt": prompt },
            }))
            .unwrap()
        };
        let t = track("t");
        let asked = auto("頼み", &[1, 3]);
        for (issue, left) in [(3, Some(MarkedBy::UserSet)), (1, None)] {
            waits.mark(&t, MarkedBy::UserSet, &work(issue), Some("頼み"), true);
            waits.set_asked(&asked, &work(3), None, at(0));
            let marked = waits.marked(&t, &work(issue), Some("頼み"));
            assert_eq!(marked, left, "#{issue}");
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"asked\""), "{text}");
        fs::write(&path, text.replace("\"asked\"", "\"unasked\"")).unwrap();
        let waits = StartWaits::open(path);
        assert_eq!(waits.own_work(&asked), Some(&work(3)));
        let edited = auto("直した頼み", &[1, 3]);
        assert_eq!(waits.own_work(&edited), None);
        assert_eq!(waits.kept_work(&edited), Some(&work(3)));
        assert_eq!(waits.kept_work(&auto("直した頼み", &[1])), None);
    }

    /// 1回の見回りの変わり目は、まとめて1回書く。
    #[test]
    fn a_round_writes_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        waits.together(|waits| {
            waits.note(&track("t"), &project(), StartWait::Host, None, at(0));
            waits.note(
                &track("u"),
                &project(),
                StartWait::ProjectCap,
                Some(2),
                at(0),
            );
            assert!(!path.exists());
        });
        let mut waits = StartWaits::open(path.clone());
        assert_eq!(waits.wait(&track("u")).unwrap().cap, Some(2));
        assert!(waits.note(
            &track("u"),
            &project(),
            StartWait::ProjectCap,
            Some(3),
            at(1)
        ));
        assert_eq!(waits.wait(&track("u")).unwrap().since, at(0));
        fs::remove_file(&path).unwrap();
        waits.together(|waits| {
            waits.note(&track("t"), &project(), StartWait::Host, None, at(9));
        });
        assert!(!path.exists(), "変わらなければ書かない");
    }

    /// 1件ずつの許可は、許可した Issue と指示のままなら効く。
    #[test]
    fn an_approval_names_the_issue_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        let link = |issue: &u32| {
            let item = GitHubItem::new(work(0).repo, IssueNumber(*issue));
            serde_json::json!({ "item": TrackItem::Issue(item), "origin": "auto" })
        };
        let make = |issues: &[u32], prompt: &str| -> Track {
            serde_json::from_value(serde_json::json!({
                "id": "t", "project": "p", "title": "t", "column": "idea", "tags": [],
                "links": issues.iter().map(link).collect::<Vec<_>>(),
                "created_at": at(0), "updated_at": at(0), "auto_start": { "prompt": prompt },
            }))
            .unwrap()
        };
        let t = make(&[1, 2], "進めて");
        assert_eq!(waits.approved(&t), None);
        waits.mark(
            &t.id,
            MarkedBy::UserApproved,
            &work(2),
            Some("進めて"),
            false,
        );
        assert_eq!(waits.approved(&t), Some(&work(2)));
        assert_eq!(waits.approved(&make(&[1, 2], "やめて")), None);
        assert_eq!(waits.approved(&make(&[1], "進めて")), None);
        waits.mark(&t.id, MarkedBy::UserSet, &work(2), Some("進めて"), false);
        assert_eq!(waits.approved(&t), None);
        waits.unmark(&t.id);
        assert!(waits.kept().is_empty());
    }

    /// 書けなかった控えは、次に触ったときに、中身が変わらなくても書き直す。
    #[test]
    fn a_failed_write_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        fs::create_dir(&path).unwrap();
        waits.note(&track("t"), &project(), StartWait::Host, None, at(0));
        fs::remove_dir(&path).unwrap();
        assert!(!waits.note(&track("t"), &project(), StartWait::Host, None, at(1)));
        assert_eq!(StartWaits::open(path).waits().count(), 1);
    }

    #[test]
    fn added_tracks_are_kept_until_they_leave_the_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        waits.set_added(&track("t"), vec![track("a"), track("b")]);
        waits.set_added(&track("u"), vec![track("a")]);
        waits.set_added(&track("t"), vec![track("b")]);
        let mut waits = StartWaits::open(path.clone());
        assert_eq!(waits.added(&track("t")), [track("b")]);
        // 待ちが終わっても、`after` に残っている間は控えも残す。
        waits.finish(&track("t"), false, at(0));
        assert_eq!(waits.added(&track("t")), [track("b")]);
        for id in ["t", "u"] {
            assert!(waits.set_added(&track(id), Vec::new()));
        }
        let waits = StartWaits::open(path);
        assert!(waits.added(&track("t")).is_empty() && waits.added(&track("u")).is_empty());
        assert!(waits.tracks.is_empty(), "空の控えは残さない");
    }

    /// あとの版が足したわけや印は、その所だけを読まない。
    #[test]
    fn what_a_later_version_added_loses_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        for id in ["t", "u"] {
            waits.note(&track(id), &project(), StartWait::Host, None, at(0));
            waits.mark(&track(id), MarkedBy::UserSet, &work(1), None, true);
            waits.set_added(&track(id), vec![track("a")]);
        }
        let text = fs::read_to_string(&path).unwrap();
        let text = text.replacen("\"host\"", "\"later\"", 1);
        // 前の Track の一覧の形が変わる。
        let mut file: serde_json::Value = serde_json::from_str(&text).unwrap();
        file["tracks"]["t"]["added"] = serde_json::json!({ "a": true });
        fs::write(&path, file.to_string()).unwrap();
        let waits = StartWaits::open(path.clone());
        let left: Vec<&TrackId> = waits.waits().map(|(id, _)| id).collect();
        assert_eq!(left, [&track("u")]);
        let marked = waits.marked(&track("t"), &work(1), None);
        assert_eq!(marked, Some(MarkedBy::UserSet));
        assert!(waits.added(&track("t")).is_empty());
        assert_eq!(waits.added(&track("u")), [track("a")]);
        assert!(!path.with_extension("json.broken").exists());
    }

    #[test]
    fn a_broken_file_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        fs::write(&path, "{こわれた").unwrap();
        let mut waits = StartWaits::open(path.clone());
        assert_eq!(waits.waits().count(), 0);
        waits.note(&track("t"), &project(), StartWait::Host, None, at(0));
        assert_eq!(StartWaits::open(path.clone()).waits().count(), 1);
        let kept = fs::read_to_string(path.with_extension("json.broken")).unwrap();
        assert_eq!(kept, "{こわれた");
    }
}
