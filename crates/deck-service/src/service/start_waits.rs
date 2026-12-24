//! 始めるのを待っている作業の控え（`<data_dir>/start-waits.json`、#484）。
//!
//! 待ちそのものは、Track の自動の開始（`track_order.rs`）と待ち行列（`start_queue.rs`）にある。ここには、Track ごとに
//! 次の3つだけを置く。
//!
//! - **わけと時刻**（[`Wait`]）：待ち始めた時刻、今のわけ、わけごとに待った秒数。わけが変わったときだけ書く。
//! - **利用者の印**（[`Mark`]）：利用者が決めた待ちか。つなぐ Issue と指示に結び、どちらかが変われば効かない。
//! - **足した前の Track**（`added`）：区画がふさがっていて Deck が足したもの。利用者が置いた順番と見分ける（#1668）。
//!
//! このファイルを失っても待ちは続く。わけは次に見たときから数え直し、印は付いていないものとみなす。
//!
//! まだだれも書かない。集計（`GET /v2/start-stats`）が読むだけ。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use deck_api::{ProjectId, StartWait, Timestamp, TrackId, WorkRef};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::claude_account::write_durable;
use super::dot_writes::same_repo;

/// 控えのファイル（`<data_dir>` の下）。
pub(crate) const START_WAITS_FILE: &str = "start-waits.json";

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
    reason_since: Timestamp,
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
    /// 印を付けてから、採用の列に入ったことがある。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    adopted: bool,
}

/// 指示の指紋。指示がなければ空の指示と同じ。
fn fingerprint(prompt: Option<&str>) -> String {
    Sha256::digest(prompt.unwrap_or_default().trim().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 読める形のときだけ読む。あとの版が足したわけがあっても、前の版に戻したときに、控えの全部を失わないようにする。
fn known<'de, D, T>(input: D) -> Result<Option<T>, D::Error>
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
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct WaitsFile {
    version: u32,
    #[serde(default)]
    tracks: BTreeMap<TrackId, Kept>,
}

/// 控え。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct StartWaits {
    path: PathBuf,
    tracks: BTreeMap<TrackId, Kept>,
    /// 前に書けなかった。次に触ったときに書き直す。
    unsaved: bool,
}

impl StartWaits {
    /// `path` を読む。なければ空。壊れていれば、次に書くときに消さないよう別の名前に移して、空で始める。
    pub(crate) fn open(path: PathBuf) -> Self {
        let tracks = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<WaitsFile>(&bytes) {
                Ok(file) => file.tracks,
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
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("deck-service: {} を読めない: {error}", path.display());
                }
                BTreeMap::new()
            }
        };
        Self {
            path,
            tracks,
            unsaved: false,
        }
    }

    /// 今待っている Track と、そのわけ。
    pub(super) fn waits(&self) -> impl Iterator<Item = (&TrackId, &Wait)> {
        let tracks = self.tracks.iter();
        tracks.filter_map(|(id, kept)| Some((id, kept.wait.as_ref()?)))
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "始める処理につなぐのは次の PR"))]
impl StartWaits {
    fn save(&mut self) {
        let file = WaitsFile {
            version: 1,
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
        if after == before {
            if self.unsaved {
                self.save();
            }
            return false;
        }
        match after == Kept::default() {
            true => self.tracks.remove(track),
            false => self.tracks.insert(track.clone(), after),
        };
        self.save();
        true
    }

    /// `track` が `reason` で待っている。待ち始めたか、わけが変わったら `true`。
    pub(super) fn note(
        &mut self,
        track: &TrackId,
        project: &ProjectId,
        reason: StartWait,
        now: Timestamp,
    ) -> bool {
        self.change(track, |kept| match &mut kept.wait {
            Some(wait) if wait.reason == reason => {}
            Some(wait) => {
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
                    before: WaitedBy::new(),
                });
            }
        })
    }

    /// `track` を始めたか、待つのをやめた。控えを全部消し（足した前の Track も。始めるのは、どれも終わったか、もう
    /// 待たない分を `after` から外したあとなので、要らない）、わけごとに待った秒数を返す。待っていなければ空。
    pub(super) fn finish(&mut self, track: &TrackId, now: Timestamp) -> WaitedBy {
        let wait = self.tracks.get(track).and_then(|kept| kept.wait.as_ref());
        let waited = wait.map(|wait| wait.waited(now)).unwrap_or_default();
        self.change(track, |kept| *kept = Kept::default());
        waited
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
        });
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

    /// `track` が今、採用の列にあるかを伝える。1件ずつの許可は、一度採用の列に入ったあとで出たら効かなくなる。
    pub(super) fn note_adopted(&mut self, track: &TrackId, adopted: bool) {
        self.change(track, |kept| {
            let Some(mark) = &mut kept.mark else {
                return;
            };
            if adopted {
                mark.adopted = true;
            } else if mark.adopted && mark.by == MarkedBy::UserApproved {
                kept.mark = None;
            }
        });
    }

    /// 区画がふさがっていて Deck が足した、前の Track。前に残したものに代える。
    pub(super) fn set_added(&mut self, track: &TrackId, added: Vec<TrackId>) {
        self.change(track, |kept| {
            kept.added = (!added.is_empty()).then_some(added);
        });
    }

    pub(super) fn added(&self, track: &TrackId) -> &[TrackId] {
        let kept = self.tracks.get(track);
        kept.and_then(|kept| kept.added.as_deref()).unwrap_or(&[])
    }

    /// `keep` が `false` を返した Track の控えを消す（なくなったか、しまわれた）。
    pub(super) fn retain(&mut self, keep: impl Fn(&TrackId) -> bool) {
        let before = self.tracks.len();
        self.tracks.retain(|id, _| keep(id));
        if self.tracks.len() != before {
            self.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{IssueNumber, RepoRef};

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
        assert!(waits.note(&t, &project(), StartWait::Lane, at(0)));
        let written = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        for secs in 1..10 {
            assert!(!waits.note(&t, &project(), StartWait::Lane, at(secs * 10)));
        }
        assert!(!path.exists(), "見回るたびには書かない");
        fs::write(&path, written).unwrap();

        // 起こし直しても、待ち始めた時刻と、前のわけで待った分は残る。同じわけに戻れば足し合わせる。
        let mut waits = StartWaits::open(path.clone());
        assert!(waits.note(&t, &project(), StartWait::Host, at(100)));
        assert!(waits.note(&t, &project(), StartWait::Lane, at(130)));
        let mut waits = StartWaits::open(path.clone());
        let (id, wait) = waits.waits().next().unwrap();
        assert_eq!((id, wait.reason, wait.since), (&t, StartWait::Lane, at(0)));
        let waited = waits.finish(&t, at(135));
        assert_eq!(
            waited,
            WaitedBy::from([(StartWait::Lane, 105), (StartWait::Host, 30)])
        );
        assert_eq!(waits.waits().count(), 0);
        assert_eq!(StartWaits::open(path).waits().count(), 0);
        assert!(waits.finish(&t, at(200)).is_empty());
    }

    /// 時計が戻っても、待った時間は負にならない。
    #[test]
    fn a_clock_that_goes_back_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        waits.note(&track("t"), &project(), StartWait::Host, at(100));
        let waited = waits.finish(&track("t"), at(0));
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
        waits.note(&t, &project(), StartWait::Host, at(0));
        waits.note(&t, &project(), StartWait::Lane, at(5));
        assert!(marked(&waits, 1, Some("進めて")).is_some());
        waits.finish(&t, at(10));
        assert_eq!(marked(&waits, 1, Some("進めて")), None);
    }

    /// 1件ずつの許可は、Todo に上げてから戻すと効かなくなる。はじめから Idea のままなら効く。自動の開始を付けた印は、
    /// 採用を別に見るので残す。
    #[test]
    fn an_approval_ends_when_the_track_leaves_the_adopted_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        for (by, left) in [
            (MarkedBy::UserApproved, None),
            (MarkedBy::UserSet, Some(MarkedBy::UserSet)),
        ] {
            let t = track("t");
            waits.mark(&t, by, &work(1), None, false);
            waits.note_adopted(&t, false);
            assert_eq!(waits.marked(&t, &work(1), None), Some(by));
            waits.note_adopted(&t, true);
            assert_eq!(waits.marked(&t, &work(1), None), Some(by));
            waits.note_adopted(&t, false);
            assert_eq!(waits.marked(&t, &work(1), None), left);
        }
    }

    /// 採用の列にあるときに許可したものは、その列を出たときに効かなくなる（見回りの前に出ても）。
    #[test]
    fn an_approval_given_in_an_adopted_column_ends_when_it_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let mut waits = StartWaits::open(dir.path().join(START_WAITS_FILE));
        let t = track("t");
        waits.mark(&t, MarkedBy::UserApproved, &work(1), None, true);
        waits.note_adopted(&t, false);
        assert_eq!(waits.marked(&t, &work(1), None), None);
    }

    /// 書けなかった控えは、次に触ったときに、中身が変わらなくても書き直す。
    #[test]
    fn a_failed_write_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        fs::create_dir(&path).unwrap();
        waits.note(&track("t"), &project(), StartWait::Host, at(0));
        fs::remove_dir(&path).unwrap();
        assert!(!waits.note(&track("t"), &project(), StartWait::Host, at(1)));
        assert_eq!(StartWaits::open(path).waits().count(), 1);
    }

    #[test]
    fn added_tracks_are_kept_until_the_wait_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_WAITS_FILE);
        let mut waits = StartWaits::open(path.clone());
        waits.set_added(&track("t"), vec![track("a"), track("b")]);
        waits.set_added(&track("u"), vec![track("a")]);
        waits.set_added(&track("t"), vec![track("b")]);
        let mut waits = StartWaits::open(path.clone());
        assert_eq!(waits.added(&track("t")), [track("b")]);
        waits.retain(|id| id != &track("u"));
        waits.finish(&track("t"), at(0));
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
            waits.note(&track(id), &project(), StartWait::Host, at(0));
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
        waits.note(&track("t"), &project(), StartWait::Host, at(0));
        assert_eq!(StartWaits::open(path.clone()).waits().count(), 1);
        let kept = fs::read_to_string(path.with_extension("json.broken")).unwrap();
        assert_eq!(kept, "{こわれた");
    }
}
