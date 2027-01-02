//! 判断待ちを「見た」時刻（#237・#254）。
//!
//! 画面やアプリが判断待ちを開くと `POST /v2/attention/{attention}/seen` が届く。開いている判断待ちごとに、
//! 最初に見た時刻と最後に見た時刻だけを覚える。
//!
//! - **知らせ直し：** 答えのない判断の知らせ直し（`attention_timeout.rs`）の文を、まだ見ていないものと、
//!   見たがまだ答えていないもので分ける。知らせ直す間隔と回数は変えない。
//! - **人の時間：** 判断待ちが閉じたら（定期の処理か、読むとき）、人が答えたものは最初に見てから答える
//!   までの秒数を数えて残し、見た時刻の覚えは消す。権限の確認・期限で閉じたもの・失効したもの・Deck が
//!   設定かおやすみモードで答えたもの・答えのないまま閉じたもの・見る前に答えたものは数えない（[`decided_by_person`]。週の
//!   振り返りの「決めた判断」のうち、利用者が答えたものと同じ）。数えたものは `GET /v2/time-use` の `decisions` に、
//!   答えた時刻で期間に入るものを出す（どちらも、閉じた判断待ちの新しい方から、設定の答えを除く2000件までを見る）。見た記録のない判断は「分からない」として `decisions_unknown` に
//!   数だけ出す。開いていた長さは測らない。
//! - **置き場：** bot の記憶のフォルダの `attention_seen.json`（知らせ直しの記録と同じ置き方）。DB の形は
//!   変えない。数えた分は [`KEPT_DAYS`] 日より古いものと、[`KEPT`] 件を超えた古いものから消す。
//!
//! この時刻は仕組み（知らせ方・判断の流れ）を見直すためのもので、人の評価には使わない。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::weekly_review::{project_of, session_projects};
use super::*;

/// 数えた人の時間を残す日数（`GET /v2/time-use` の上限の2倍）。
const KEPT_DAYS: i64 = 2 * deck_api::TIME_USE_MAX_DAYS as i64;
/// 数えた人の時間を残す件数の上限。
const KEPT: usize = 2_000;
/// 残す問いの頭の長さ（文字）。
const ASK_CHARS: usize = 80;

/// 開いている判断待ちを見た時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    first: Timestamp,
    last: Timestamp,
}

/// 閉じた判断待ちの、最初に見てから答えるまで。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Counted {
    attention: AttentionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track: Option<TrackId>,
    ask: String,
    first_seen_at: Timestamp,
    answered_at: Timestamp,
}

/// `attention_seen.json` の中身。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SeenFile {
    #[serde(default)]
    version: u32,
    /// 開いている判断待ちを見た時刻。閉じたら数えて消す。
    #[serde(default)]
    open: BTreeMap<AttentionId, Seen>,
    /// 数え終えた判断。答えた時刻の古い順。
    #[serde(default)]
    counted: Vec<Counted>,
}

/// 見た時刻の覚え。持ったままほかのロックを取らない。
#[derive(Debug, Default)]
pub(crate) struct AttentionSeenLog {
    path: Option<PathBuf>,
    file: SeenFile,
}

impl AttentionSeenLog {
    /// `dir`（bot の記憶のフォルダ）の `attention_seen.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("attention_seen.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                SeenFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => SeenFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                SeenFile::default()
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
        let result = serde_json::to_vec_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|bytes| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, bytes)?;
                fs::rename(&tmp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} に書けない: {error}", path.display());
        }
    }

    /// 開いている判断待ちを見たことを覚える。最初の時刻は変えず、最後の時刻を進める。
    fn mark(&mut self, id: &AttentionId, now: Timestamp) -> Seen {
        let seen = self
            .file
            .open
            .entry(id.clone())
            .and_modify(|seen| seen.last = seen.last.max(now))
            .or_insert(Seen {
                first: now,
                last: now,
            });
        let seen = *seen;
        self.save();
        seen
    }

    /// 開いている判断待ちを見た時刻（最初、最後）。
    pub(crate) fn seen(&self, id: &AttentionId) -> Option<(Timestamp, Timestamp)> {
        self.file.open.get(id).map(|seen| (seen.first, seen.last))
    }
}

/// 人が答えて（取り下げを含む）閉じた判断待ちか。期限・失効・設定の答えと、セッションが終わったなどで
/// 答えのないまま閉じたもの、おやすみモードの夜に Deck が答えたもの（`overnight`、
/// [`DecisionPacks::overnight`]）、整合性の直し（`deck_store::plan_repair`）で閉じたものは違う。
///
/// [`DecisionPacks::overnight`]: super::decision_packs::DecisionPacks::overnight
pub(super) fn decided_by_person(item: &AttentionItem, overnight: &HashSet<AttentionId>) -> bool {
    item.status != AttentionStatus::Open
        && item.resolution.is_none()
        && !item.is_by_policy()
        && item.answer.is_some()
        && !overnight.contains(&item.id)
        && !closed_by_repair(item)
}

/// 整合性の直しで閉じたか。利用者が賛成したのは直す案で、この判断に答えたのではない（#1016）。
fn closed_by_repair(item: &AttentionItem) -> bool {
    matches!(
        &item.answer,
        Some(AttentionAnswer::Dismiss(DismissAnswer { reason: Some(reason) }))
            if reason == deck_store::REPAIR_REASON
    )
}

/// 閉じた判断待ちのうち、人の時間を数えるものの、答えた時刻。権限の確認は、週の振り返りの「決めた判断」と
/// 同じく判断に数えない（#819）。
fn answered_by_person(item: &AttentionItem, overnight: &HashSet<AttentionId>) -> Option<Timestamp> {
    (item.kind != AttentionKind::Permission && decided_by_person(item, overnight))
        .then_some(item.resolved_at)
        .flatten()
}

/// 問いの頭。
fn ask_head(ask: &str) -> String {
    let mut head: String = ask.chars().take(ASK_CHARS).collect();
    if ask.chars().count() > ASK_CHARS {
        head.push('…');
    }
    head
}

impl Service {
    /// `POST /v2/attention/{attention}/seen`：判断待ちを見たことを覚える。閉じた判断待ちには何も残さず
    /// `open: false` を返す。ない判断待ちは `not_found`。同じ鍵の再送は最初の応答を返す。
    pub fn mark_attention_seen(
        &self,
        id: &AttentionId,
        request: SeenRequest,
    ) -> Result<AttentionSeen, ApiError> {
        let print = Self::fingerprint(AttentionRoute::MarkAttentionSeen, &id.0, &request);
        let (response, _) = self.once(&request.idempotency_key, print, || {
            let item = lock(&self.inner).store.attention(id)?;
            if item.status != AttentionStatus::Open {
                return Ok((
                    AttentionSeen {
                        attention: id.clone(),
                        open: false,
                        first_seen_at: None,
                        last_seen_at: None,
                    },
                    Vec::new(),
                ));
            }
            let seen = lock(&self.attention_seen).mark(id, self.clock.now());
            Ok((
                AttentionSeen {
                    attention: id.clone(),
                    open: true,
                    first_seen_at: Some(seen.first),
                    last_seen_at: Some(seen.last),
                },
                Vec::new(),
            ))
        })?;
        Ok(response)
    }

    /// 閉じた判断待ちの見た時刻を、人の時間に数えて消す（定期の処理と、`GET /v2/time-use` の前）。
    pub fn settle_attention_seen(&self) {
        let ids: Vec<AttentionId> = lock(&self.attention_seen)
            .file
            .open
            .keys()
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let read = {
            let inner = lock(&self.inner);
            inner.store.state().map(|state| {
                let items: Vec<(AttentionId, Option<AttentionItem>)> = ids
                    .iter()
                    .map(|id| (id.clone(), inner.store.attention(id).ok()))
                    .collect();
                (state, items)
            })
        };
        let (state, items) = match read {
            Ok(read) => read,
            Err(error) => {
                eprintln!("deck-service: 見た時刻を数えるための判断待ちを読めない: {error}");
                return;
            }
        };
        let owners = super::time_use::attention_tracks(&state);
        let projects = session_projects(&state);
        let overnight = lock(&self.decision_packs).overnight().clone();
        let mut log = lock(&self.attention_seen);
        let mut changed = false;
        for (id, item) in items {
            if item
                .as_ref()
                .is_some_and(|item| item.status == AttentionStatus::Open)
            {
                continue;
            }
            let Some(seen) = log.file.open.remove(&id) else {
                continue;
            };
            changed = true;
            let Some(item) = item else {
                continue;
            };
            let Some(answered_at) = answered_by_person(&item, &overnight) else {
                continue;
            };
            // 見る前に答えたもの（別の端末で答えたあとに開いたなど）は分からないとする。
            if answered_at < seen.first {
                continue;
            }
            let track = owners(&item);
            let project = project_of(&item, &projects);
            log.file.counted.push(Counted {
                attention: id,
                project,
                track,
                ask: ask_head(&item.ask),
                first_seen_at: seen.first,
                answered_at,
            });
        }
        if changed {
            let now = self.clock.now();
            let oldest = now.unix_secs() - KEPT_DAYS * 86_400;
            let counted = &mut log.file.counted;
            counted.sort_by(|a, b| {
                a.answered_at
                    .cmp(&b.answered_at)
                    .then_with(|| a.attention.cmp(&b.attention))
            });
            counted.retain(|row| row.answered_at.unix_secs() >= oldest);
            if counted.len() > KEPT {
                let extra = counted.len() - KEPT;
                counted.drain(..extra);
            }
            log.save();
        }
    }

    /// 期間 `[since, until)` に答えた判断ごとの人の時間と、見た記録がなくて分からない判断の数
    /// （`GET /v2/time-use`）。`project` を渡すとその企画の判断だけ。
    pub(crate) fn decision_times(
        &self,
        state: &StoredState,
        since: Timestamp,
        until: Timestamp,
        project: Option<&ProjectId>,
    ) -> Result<(Vec<DecisionTime>, u32), ApiError> {
        self.settle_attention_seen();
        let closed = lock(&self.inner)
            .store
            .closed_attention_by_policy(false, super::attention_stats::STATS_CLOSED_LIMIT)?;
        let in_period = |at: Timestamp| since <= at && at < until;
        let overnight = lock(&self.decision_packs).overnight().clone();
        let hidden = self.hidden_ids(state);
        let projects = session_projects(state);
        // 閉じた判断待ちごとの、答えた時刻（人の判断に数えなければ `None`）と企画。出さないセッションのものと
        // 企画の決め方も、週の振り返りの「決めた判断」に合わせる。
        let closed: HashMap<&AttentionId, (Option<Timestamp>, Option<ProjectId>)> = closed
            .iter()
            .map(|item| {
                let shown = item.session.as_ref().is_none_or(|id| !hidden.contains(id));
                let answered = answered_by_person(item, &overnight).filter(|_| shown);
                (&item.id, (answered, project_of(item, &projects)))
            })
            .collect();
        // 前の版は、権限の確認なども数え、企画も今より分からないまま残した。読むときに今の数え方に直す。読む
        // 件数から押し出された古い判断は、「決めた判断」にも出ないので、こちらでも数えない。企画も、残した
        // ときのものではなく今の紐づけで決める（#1456）。
        let counts = |row: &Counted| {
            closed
                .get(&row.attention)
                .is_some_and(|(answered, _)| answered.is_some())
        };
        let row_project = |row: &Counted| {
            closed
                .get(&row.attention)
                .and_then(|(_, project)| project.clone())
        };
        let log = lock(&self.attention_seen);
        let decisions: Vec<DecisionTime> = log
            .file
            .counted
            .iter()
            .filter(|row| in_period(row.answered_at) && counts(row))
            .map(|row| (row, row_project(row)))
            .filter(|(_, own)| project.is_none() || own.as_ref() == project)
            .map(|(row, own)| DecisionTime {
                attention: row.attention.clone(),
                project: own,
                track: row.track.clone(),
                ask: row.ask.clone(),
                first_seen_at: row.first_seen_at,
                answered_at: row.answered_at,
                human_secs: row.first_seen_at.secs_until(row.answered_at),
            })
            .collect();
        let counted: HashSet<&AttentionId> =
            log.file.counted.iter().map(|row| &row.attention).collect();
        let unknown = closed
            .iter()
            .filter(|(_, (answered, _))| answered.is_some_and(in_period))
            .filter(|(_, (_, own))| project.is_none() || own.as_ref() == project)
            .filter(|(id, _)| !counted.contains(*id))
            .count();
        Ok((decisions, u32::try_from(unknown).unwrap_or(u32::MAX)))
    }

    /// 開いている判断待ちを最後に見てからの秒数。見ていなければ `None`（知らせ直しの文に使う）。
    pub(crate) fn seen_secs_ago(&self, id: &AttentionId, now: Timestamp) -> Option<i64> {
        lock(&self.attention_seen)
            .seen(id)
            .map(|(_, last)| last.secs_until(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    #[test]
    fn mark_keeps_the_first_and_moves_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = AttentionSeenLog::open(dir.path());
        let id = AttentionId("a".into());
        log.mark(&id, at(10));
        log.mark(&id, at(50));
        // 時計が戻っても最後の時刻は戻さない。
        log.mark(&id, at(30));
        assert_eq!(log.seen(&id), Some((at(10), at(50))));
        let again = AttentionSeenLog::open(dir.path());
        assert_eq!(again.seen(&id), Some((at(10), at(50))));
    }

    #[test]
    fn old_files_and_missing_fields_still_read() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("attention_seen.json"), "{}").unwrap();
        let log = AttentionSeenLog::open(dir.path());
        assert!(log.file.open.is_empty() && log.file.counted.is_empty());
    }

    /// `at(100)` に人が答えた判断待ち。
    fn item(id: &str, kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Answered,
            ask: id.into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: Some(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            })),
            created_at: at(0),
            resolved_at: Some(at(100)),
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    fn counted(item: &AttentionItem) -> Counted {
        Counted {
            attention: item.id.clone(),
            project: None,
            track: None,
            ask: item.ask.clone(),
            first_seen_at: at(40),
            answered_at: at(100),
        }
    }

    /// 前の版が数えて残した権限の確認は、読むときに外す（#819）。
    #[test]
    fn permissions_counted_by_a_previous_version_are_left_out() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let mut items = [
            item("permission", AttentionKind::Permission),
            item("decision", AttentionKind::Decision),
        ];
        // 前の版は、セッションの企画を見ずに残した（下の `project: None`）。読むときに今の決め方で補う。
        items[1].session = Some(SessionId("s".into()));
        for item in &items {
            let row = counted(item);
            lock(&service.attention_seen).file.counted.push(row);
        }
        let state = {
            let mut inner = lock(&service.inner);
            let mut events = items.map(DeckEvent::AttentionOpened).to_vec();
            events.push(DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Project(ProjectId("p".into())),
                session: SessionId("s".into()),
            }));
            inner.store.commit(at(0), events).unwrap();
            inner.store.state().unwrap()
        };
        let p = ProjectId("p".into());
        for project in [None, Some(&p)] {
            let (decisions, unknown) = service
                .decision_times(&state, at(0), at(200), project)
                .unwrap();
            let ids: Vec<&str> = decisions.iter().map(|d| d.attention.0.as_str()).collect();
            assert_eq!((ids, unknown), (vec!["decision"], 0));
            assert_eq!(decisions[0].project.as_ref(), Some(&p));
        }
    }

    /// 企画は、数えたときに残したものではなく、今の紐づけで決める（#1456）。
    #[test]
    fn a_decision_follows_the_current_project_of_its_session() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let mut old = item("a", AttentionKind::Decision);
        old.session = Some(SessionId("s".into()));
        let p = ProjectId("p".into());
        let row = Counted {
            project: Some(p.clone()),
            ..counted(&old)
        };
        lock(&service.attention_seen).file.counted.push(row);
        let state = {
            let mut inner = lock(&service.inner);
            let opened = vec![DeckEvent::AttentionOpened(old)];
            inner.store.commit(at(0), opened).unwrap();
            inner.store.state().unwrap()
        };
        let count = |project| {
            let times = service.decision_times(&state, at(0), at(200), project);
            times.unwrap().0.len()
        };
        assert_eq!((count(None), count(Some(&p))), (1, 0));
    }

    /// 読む件数から押し出された判断は「決めた判断」に出ないので、見た時刻を数えてあっても出さない（#1456）。
    #[test]
    fn a_decision_pushed_out_of_the_read_range_is_left_out() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let old = item("old", AttentionKind::Decision);
        let row = counted(&old);
        lock(&service.attention_seen).file.counted.push(row);
        let add = |items: Vec<AttentionItem>| {
            let events = items.into_iter().map(DeckEvent::AttentionOpened).collect();
            let mut inner = lock(&service.inner);
            inner.store.commit(at(0), events).unwrap();
            inner.store.state().unwrap()
        };
        let counts = |state: &StoredState| {
            let (decisions, unknown) = service.decision_times(state, at(0), at(200), None).unwrap();
            (decisions.len(), unknown)
        };
        assert_eq!(counts(&add(vec![old])), (1, 0));
        let limit = super::super::attention_stats::STATS_CLOSED_LIMIT;
        let newer = (0..limit).map(|n| item(&format!("n{n}"), AttentionKind::Decision));
        assert_eq!(counts(&add(newer.collect())), (0, limit));
    }

    #[test]
    fn ask_head_cuts_long_asks() {
        assert_eq!(ask_head("短い"), "短い");
        let long = "あ".repeat(ASK_CHARS + 5);
        let head = ask_head(&long);
        assert_eq!(head.chars().count(), ASK_CHARS + 1);
        assert!(head.ends_with('…'));
    }
}
