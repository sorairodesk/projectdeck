//! 答えたあとの判断待ちの「材料が足りなかった」の印と、`ask_user` を人に出す前に差し戻した記録（#226）。
//!
//! 手元の1つの JSON ファイル（`attention-feedback.json`）に残す。DB の形は変えない。
//!
//! - **印：** 利用者が画面から付け外しする（[`Service::set_material_mark`]）。bot・クラウドのエージェント・
//!   窓口の道具には出さない。付けられるのは [`deck_api::takes_material_mark`] の判断待ちだけ。
//! - **差し戻し：** 出し手・時刻・欠けた欄の名前だけを足す（[`Asker`]）。問いの文は残さない。
//!
//! どちらも新しいものから [`KEPT`] 件まで残す。読めないファイルは上書きせず、書き込みを断る（壊れたまま空で
//! 上書きすると、付けた印が消えるため）。数えるのは [`material_stats`] で、`GET /v2/attention-stats` の
//! `material` に出す。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use deck_api::{
    AskSender, AskSenderKind, MaterialCounts, MaterialMark, MaterialMarks, MaterialStats,
    SenderMaterial, SetMaterialMarkRequest, material_percent, takes_material_mark,
};

use super::attention_stale::cloud_asker;
use super::*;

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const ATTENTION_FEEDBACK_FILE: &str = "attention-feedback.json";

/// 残す印と、残す差し戻しの、それぞれの上限。集計が数える閉じた判断待ちの上限に合わせる。
const KEPT: usize = super::attention_stats::STATS_CLOSED_LIMIT as usize;

/// ファイルの形の版。項目を足すだけなら上げない（前の版は知らない項目を読み飛ばす）。
const FILE_VERSION: u32 = 1;

/// 人に出す前に差し戻した `ask_user` 1回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SentBack {
    sender: AskSender,
    at: Timestamp,
    /// 欠けた欄の名前（`recommended`・`deadline_minutes`）。
    fields: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FeedbackFile {
    #[serde(default)]
    version: u32,
    /// 付けたのが古い順。
    #[serde(default)]
    marks: Vec<MaterialMark>,
    /// 印を付けられるようになった時刻（このファイルを作ったとき）。これより前の判断は、だれも
    /// 印を付けられなかったので、不足の割合の分母に入れない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marks_since: Option<Timestamp>,
    /// 差し戻しの漏れなく残っている始まり。上限を超えて古いものを消したら、消した最後の時刻の次まで進める。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_back_since: Option<Timestamp>,
    #[serde(default)]
    sent_back: Vec<SentBack>,
}

/// 印と差し戻しの覚え。持ったままほかのロックを取らない。
#[derive(Debug)]
pub(crate) struct AttentionFeedback {
    path: PathBuf,
    file: FeedbackFile,
    /// 読めなかった理由。あれば書き込みを断る。
    broken: Option<String>,
}

impl AttentionFeedback {
    pub(super) fn open(path: PathBuf, now: Timestamp) -> Self {
        let (mut file, broken) = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<FeedbackFile>(&text) {
                Ok(file) if file.version <= FILE_VERSION => (file, None),
                Ok(file) => (
                    FeedbackFile::default(),
                    Some(format!("知らない版 {} のファイル", file.version)),
                ),
                Err(error) => (FeedbackFile::default(), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (FeedbackFile::default(), None)
            }
            Err(error) => (FeedbackFile::default(), Some(error.to_string())),
        };
        if let Some(reason) = &broken {
            eprintln!("deck-service: {} を読めない: {reason}", path.display());
        }
        let started = file.marks_since.is_some() && file.sent_back_since.is_some();
        file.marks_since.get_or_insert(now);
        file.sent_back_since.get_or_insert(now);
        let mut feedback = Self {
            path,
            file: file.clone(),
            broken,
        };
        // 数え始めた時刻は、再起動で動かないよう、始めたときに残す（あとからは分からない）。
        if !started
            && feedback.broken.is_none()
            && let Err(error) = feedback.save(file)
        {
            eprintln!("deck-service: 数え始めた時刻を残せない: {error}");
        }
        feedback
    }

    /// 印を付ける・外す。もう同じなら何も書かない。
    fn set_mark(&mut self, id: &AttentionId, short: bool, now: Timestamp) -> Result<(), ApiError> {
        let marked = self.file.marks.iter().any(|mark| &mark.attention == id);
        if marked == short {
            return Ok(());
        }
        let mut file = self.file.clone();
        if short {
            file.marks.push(MaterialMark {
                attention: id.clone(),
                at: now,
            });
            let extra = file.marks.len().saturating_sub(KEPT);
            file.marks.drain(..extra);
        } else {
            file.marks.retain(|mark| &mark.attention != id);
        }
        self.save(file).map_err(internal)
    }

    fn record_sent_back(&mut self, sender: AskSender, fields: &[&str], now: Timestamp) {
        let mut file = self.file.clone();
        file.sent_back.push(SentBack {
            sender,
            at: now,
            fields: fields.iter().map(|field| (*field).to_owned()).collect(),
        });
        let extra = file.sent_back.len().saturating_sub(KEPT);
        if let Some(last) = file.sent_back.drain(..extra).next_back() {
            file.sent_back_since = Timestamp::from_unix_secs(last.at.unix_secs() + 1);
        }
        if let Err(error) = self.save(file) {
            eprintln!("deck-service: 差し戻しを残せない: {error}");
        }
    }

    fn save(&mut self, mut file: FeedbackFile) -> Result<(), String> {
        if let Some(reason) = &self.broken {
            return Err(format!(
                "「材料が足りなかった」の印のファイルを読めないので書き換えない（{reason}）"
            ));
        }
        file.version = FILE_VERSION;
        write_atomic(&self.path, &file)
            .map_err(|error| format!("{} に書けない: {error}", self.path.display()))?;
        self.file = file;
        Ok(())
    }

    /// 付いている印。読めなければ、付いていないことにせずにエラーにする。
    fn marks(&self) -> Result<Vec<MaterialMark>, ApiError> {
        match &self.broken {
            None => Ok(self.file.marks.clone()),
            Some(reason) => Err(internal(format!(
                "「材料が足りなかった」の印のファイルを読めない（{reason}）"
            ))),
        }
    }
}

fn write_atomic(path: &Path, file: &FeedbackFile) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(file).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// `ask_user` の出し手。材料の欠けで差し戻したことを、journal とファイルに残す。
pub(super) struct Asker<'a> {
    log: &'a Mutex<AttentionFeedback>,
    sender: AskSender,
}

impl Asker<'_> {
    /// 差し戻したことを残す。`fields` は欠けた欄の名前（値は残さない）。
    pub(super) fn sent_back(&self, fields: &[&str], now: Timestamp) {
        let kind = match self.sender.kind {
            AskSenderKind::Bot => "dot",
            AskSenderKind::CloudTrack => "クラウド",
        };
        eprintln!(
            "deck-service: ask_user を差し戻した（{kind} {}）: 欠けた欄 {}",
            self.sender.id,
            fields.join(",")
        );
        lock(self.log).record_sent_back(self.sender.clone(), fields, now);
    }
}

/// 判断待ちを `ask_user` で出したもの。
fn sender_of(id: &AttentionId) -> Option<AskSender> {
    let (kind, id) = if is_dot_ask(id) {
        (AskSenderKind::Bot, dot_questions::asker(id)?.0)
    } else if is_cloud_ask(id) {
        (AskSenderKind::CloudTrack, cloud_asker(id)?.0)
    } else {
        return None;
    };
    Some(AskSender { kind, id })
}

/// 材料の質を数える。`items` は集計が数える判断待ち（開いているものと、新しい閉じたもの）。
/// `by_deck` はおやすみモードの夜に Deck が答えたもので、人の判断に数えない。`counted_from` は、閉じたものが
/// 上限で切れているときの、漏れなく数えている始まり。`name` は出し手の名前。
///
/// 不足の割合は、印を付けられるようになってから答えたものと、印の付いたものだけで割る（前からの判断を全部
/// 入れると、割合が低く出すぎる）。差し戻しは、差し戻しの記録と `items` のどちらも漏れなく残っている期間だけで数える（期間をそろえないと、
/// 割合が高すぎるか低すぎる）。
fn material_stats(
    items: &[AttentionItem],
    file: &FeedbackFile,
    by_deck: &HashSet<AttentionId>,
    counted_from: Option<Timestamp>,
    name: impl Fn(&AskSender) -> Option<String>,
) -> Option<MaterialStats> {
    /// 数えている途中の1つ。`tried` は差し戻しを数える期間に出したもの。
    #[derive(Default)]
    struct Tally {
        counts: MaterialCounts,
        tried: u32,
    }
    impl Tally {
        fn add(&mut self, other: &Tally) {
            self.counts.asked += other.counts.asked;
            self.counts.incomplete += other.counts.incomplete;
            self.counts.decided += other.counts.decided;
            self.counts.short += other.counts.short;
            self.counts.sent_back += other.counts.sent_back;
            self.tried += other.tried;
        }

        fn finish(self) -> MaterialCounts {
            let mut counts = self.counts;
            counts.incomplete_percent = material_percent(counts.incomplete, counts.asked);
            counts.short_percent = material_percent(counts.short, counts.decided);
            counts.sent_back_percent =
                material_percent(counts.sent_back, counts.sent_back + self.tried);
            counts
        }
    }

    let marks_since = file.marks_since?;
    let since = file.sent_back_since.max(counted_from)?;
    let marks: HashSet<&AttentionId> = file.marks.iter().map(|mark| &mark.attention).collect();
    let mut senders: BTreeMap<AskSender, Tally> = BTreeMap::new();
    for item in items
        .iter()
        .filter(|item| crate::attention::packet_checked(item))
    {
        let Some(sender) = sender_of(&item.id) else {
            continue;
        };
        let marked = marks.contains(&item.id);
        let decided = takes_material_mark(item)
            && !by_deck.contains(&item.id)
            && (marked || item.resolved_at.is_some_and(|at| at >= marks_since));
        senders.entry(sender).or_default().add(&Tally {
            counts: MaterialCounts {
                asked: 1,
                incomplete: u32::from(!crate::attention::packet_gaps(item).is_empty()),
                decided: u32::from(decided),
                short: u32::from(decided && marked),
                ..MaterialCounts::default()
            },
            tried: u32::from(item.created_at >= since),
        });
    }
    for sent_back in file.sent_back.iter().filter(|row| row.at >= since) {
        let tally = senders.entry(sent_back.sender.clone()).or_default();
        tally.counts.sent_back += 1;
    }

    let mut total = Tally::default();
    for tally in senders.values() {
        total.add(tally);
    }
    let mut senders: Vec<SenderMaterial> = senders
        .into_iter()
        .map(|(sender, tally)| SenderMaterial {
            name: name(&sender),
            sender,
            counts: tally.finish(),
        })
        .collect();
    // 同じ数なら出し手の順のまま。
    senders.sort_by_key(|row| std::cmp::Reverse(row.counts.asked + row.counts.sent_back));
    Some(MaterialStats {
        total: total.finish(),
        senders,
        decided_since: marks_since,
        sent_back_since: since,
    })
}

impl Service {
    /// dot の `ask_user` の出し手。
    pub(super) fn dot_asker(&self, coordinator: &CoordinatorId) -> Asker<'_> {
        Asker {
            log: &self.attention_feedback,
            sender: AskSender {
                kind: AskSenderKind::Bot,
                id: coordinator.0.clone(),
            },
        }
    }

    /// Track のクラウドのエージェントの `ask_user` の出し手。
    pub(super) fn cloud_track_asker(&self, track: &TrackId) -> Asker<'_> {
        Asker {
            log: &self.attention_feedback,
            sender: AskSender {
                kind: AskSenderKind::CloudTrack,
                id: track.0.clone(),
            },
        }
    }

    /// `GET /v2/attention-feedback`：付いている「材料が足りなかった」の印と、閉じた一覧のうち付けられるもの。
    pub fn material_marks(&self) -> Result<MaterialMarks, ApiError> {
        let items = lock(&self.attention_feedback).marks()?;
        let closed = lock(&self.inner).store.closed_attention(MAX_PAGE)?;
        let packs = lock(&self.decision_packs);
        let markable = closed
            .into_iter()
            .filter(|item| takes_material_mark(item) && !packs.overnight().contains(&item.id))
            .map(|item| item.id)
            .collect();
        Ok(MaterialMarks { items, markable })
    }

    /// `PUT /v2/attention-feedback`：「材料が足りなかった」を付ける・外す。利用者の操作だけで、bot・クラウドの
    /// エージェント・窓口の道具には出さない。まだ開いているものと、人が答えていないものは `conflict` で断る。
    pub fn set_material_mark(&self, request: &SetMaterialMarkRequest) -> Result<(), ApiError> {
        let id = &request.attention;
        let item = lock(&self.inner).store.attention(id)?;
        if item.status == AttentionStatus::Open {
            return Err(conflict(
                "まだ答えていない判断待ちには「材料が足りなかった」を付けられない",
            ));
        }
        if !takes_material_mark(&item) || lock(&self.decision_packs).overnight().contains(id) {
            return Err(conflict(
                "「材料が足りなかった」を付けられるのは、bot かクラウドのエージェントが聞いて、人が答えた判断待ちだけ",
            ));
        }
        lock(&self.attention_feedback).set_mark(id, request.short, self.clock.now())
    }

    /// `GET /v2/attention-stats` の `material`。引数は [`material_stats`] と同じ。印のファイルを
    /// 読めないときは `None`。
    pub(super) fn count_material(
        &self,
        items: &[AttentionItem],
        counted_from: Option<Timestamp>,
        state: &StoredState,
    ) -> Option<MaterialStats> {
        let name = |sender: &AskSender| match sender.kind {
            AskSenderKind::Bot => state
                .projects
                .iter()
                .find(|project| crate::coordinator::coordinator_id(&project.id).0 == sender.id)
                .map(|project| project.name.clone()),
            AskSenderKind::CloudTrack => state
                .tracks
                .iter()
                .find(|track| track.id.0 == sender.id)
                .map(|track| track.title.clone()),
        };
        let by_deck = lock(&self.decision_packs).overnight().clone();
        let feedback = lock(&self.attention_feedback);
        // 印のファイルを読めないときは、「不足 0」のような正しく見える数を出さない。
        if feedback.broken.is_some() {
            return None;
        }
        material_stats(items, &feedback.file, &by_deck, counted_from, name)
    }
}

/// 試験用の出し手（bot）。残す先は `log`。
#[cfg(test)]
pub(super) fn bot_asker<'a>(log: &'a Mutex<AttentionFeedback>, id: &str) -> Asker<'a> {
    Asker {
        log,
        sender: AskSender {
            kind: AskSenderKind::Bot,
            id: id.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    fn id(text: &str) -> AttentionId {
        AttentionId(text.into())
    }

    fn open(dir: &Path, now: i64) -> AttentionFeedback {
        AttentionFeedback::open(dir.join(ATTENTION_FEEDBACK_FILE), at(now))
    }

    fn bot(name: &str) -> AskSender {
        AskSender {
            kind: AskSenderKind::Bot,
            id: name.into(),
        }
    }

    /// `created` に開き、材料のそろった、答えの済んだ質問。
    fn answered(name: &str, created: i64) -> AttentionItem {
        AttentionItem {
            id: id(name),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Answered,
            ask: "?".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: Some(0),
            work: None,
            session: None,
            permission: None,
            answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0],
                edits: None,
                reason: None,
            })),
            created_at: at(created),
            resolved_at: Some(at(created + 60)),
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: Some("x=1".into()),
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

    fn count(items: &[AttentionItem], file: &FeedbackFile) -> MaterialStats {
        material_stats(items, file, &HashSet::new(), None, |_| None).unwrap()
    }

    #[test]
    fn marks_survive_a_restart_and_keep_the_first_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(dir.path(), 0);
        log.set_mark(&id("a"), true, at(10)).unwrap();
        log.set_mark(&id("a"), true, at(20)).unwrap();
        log.set_mark(&id("b"), true, at(30)).unwrap();
        log.set_mark(&id("b"), false, at(40)).unwrap();
        log.set_mark(&id("b"), false, at(50)).unwrap();
        let marks = open(dir.path(), 100).marks().unwrap();
        assert_eq!(
            marks,
            [MaterialMark {
                attention: id("a"),
                at: at(10)
            }]
        );
    }

    #[test]
    fn the_start_of_the_counts_does_not_move_on_a_restart_without_marks() {
        let dir = tempfile::tempdir().unwrap();
        open(dir.path(), 0);
        let again = open(dir.path(), 900).file;
        assert_eq!(again.marks_since, Some(at(0)));
        assert_eq!(again.sent_back_since, Some(at(0)));
    }

    #[test]
    fn an_unreadable_file_is_kept_and_refuses_writes() {
        for text in ["{", r#"{"version": 99, "marks": []}"#] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(ATTENTION_FEEDBACK_FILE);
            std::fs::write(&path, text).unwrap();
            let mut log = open(dir.path(), 0);
            assert!(log.set_mark(&id("a"), true, at(10)).is_err());
            log.record_sent_back(bot("p"), &["recommended"], at(10));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            assert!(log.marks().is_err());
        }
    }

    #[test]
    fn unknown_and_missing_fields_still_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(ATTENTION_FEEDBACK_FILE),
            r#"{"later": 1, "marks": [{"attention": "a", "at": "2026-12-01T00:00:00Z", "why": "x"}]}"#,
        )
        .unwrap();
        let log = open(dir.path(), 0);
        assert!(log.broken.is_none());
        assert_eq!(log.marks().unwrap().len(), 1);
        assert_eq!(log.file.sent_back_since, Some(at(0)));
    }

    #[test]
    fn sent_back_keeps_no_question_and_moves_the_start_when_old_ones_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(dir.path(), 0);
        log.record_sent_back(bot("p"), &["recommended", "deadline_minutes"], at(5));
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join(ATTENTION_FEEDBACK_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            saved["sent_back"],
            serde_json::json!([{
                "sender": { "kind": "bot", "id": "p" },
                "at": at(5).to_string(),
                "fields": ["recommended", "deadline_minutes"],
            }])
        );
        // 始まりは、再起動しても最初に書いたときのまま。
        let again = open(dir.path(), 900).file;
        assert_eq!(again.sent_back_since, Some(at(0)));
        assert_eq!(again.marks_since, Some(at(0)));
        // 上限まで埋めてから1件足すと、いちばん古い1件を消し、始まりをその次へ進める。
        log.file.sent_back = (0..KEPT)
            .map(|n| SentBack {
                sender: bot("p"),
                at: at(5 + i64::try_from(n).unwrap()),
                fields: Vec::new(),
            })
            .collect();
        log.record_sent_back(bot("p"), &["recommended"], at(9_000));
        assert_eq!(log.file.sent_back.len(), KEPT);
        assert_eq!(log.file.sent_back_since, Some(at(6)));
    }

    #[test]
    fn counts_each_sender_and_hides_percents_of_small_counts() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(dir.path(), 0);
        let mut items: Vec<AttentionItem> = (0..8)
            .map(|n| answered(&format!("dot-ask:project-p:{n}"), 10 + n))
            .collect();
        // 前提のない問い、期限で閉じた問い、まだ開いている問い。
        items[0].premise = None;
        items[1].resolution = Some(AttentionResolution::Expired);
        items[2].status = AttentionStatus::Open;
        items[2].answer = None;
        items.push(answered("cloud-ask:t1:20261201", 20));
        // 出し手の材料を問わないもの。
        items.push(answered("dot-go:project-p:1", 20));
        for marked in [
            "dot-ask:project-p:0",
            "dot-ask:project-p:1",
            "cloud-ask:t1:20261201",
            "dot-ask:gone:1",
        ] {
            log.set_mark(&id(marked), true, at(100)).unwrap();
        }
        log.record_sent_back(bot("project-p"), &["recommended"], at(15));
        log.record_sent_back(bot("project-p"), &["recommended"], at(16));
        log.record_sent_back(bot("only-sent-back"), &["recommended"], at(17));

        let stats = material_stats(&items, &log.file, &HashSet::new(), None, |sender| {
            (sender.id == "t1").then(|| "入口を直す".to_owned())
        })
        .unwrap();
        assert_eq!(stats.sent_back_since, at(0));
        let row = |id: &str| {
            stats
                .senders
                .iter()
                .find(|row| row.sender.id == id)
                .unwrap()
        };
        assert_eq!(
            row("project-p").counts,
            MaterialCounts {
                asked: 8,
                incomplete: 1,
                incomplete_percent: Some(12),
                // 期限で閉じたものと開いているものは、人の判断に数えない（付いていた印も数えない）。
                decided: 6,
                short: 1,
                short_percent: Some(16),
                sent_back: 2,
                sent_back_percent: Some(20),
            }
        );
        let cloud = row("t1");
        assert_eq!(cloud.sender.kind, AskSenderKind::CloudTrack);
        assert_eq!(cloud.name.as_deref(), Some("入口を直す"));
        assert_eq!((cloud.counts.decided, cloud.counts.short), (1, 1));
        assert_eq!(cloud.counts.short_percent, None);
        assert_eq!(row("only-sent-back").counts.sent_back, 1);
        assert_eq!(row("only-sent-back").counts.sent_back_percent, None);
        assert_eq!(stats.senders[0].sender.id, "project-p");
        assert_eq!(stats.total.asked, 9);
        assert_eq!((stats.total.decided, stats.total.short), (7, 2));
        assert_eq!(stats.total.short_percent, Some(28));
        assert_eq!(stats.total.sent_back, 3);
        assert_eq!(stats.total.sent_back_percent, Some(25));
    }

    #[test]
    fn what_the_deck_answered_at_night_is_not_a_persons_decision() {
        let mut file = FeedbackFile {
            marks_since: Some(at(0)),
            sent_back_since: Some(at(0)),
            ..FeedbackFile::default()
        };
        let items: Vec<AttentionItem> = (0..3)
            .map(|n| answered(&format!("dot-ask:p:{n}"), 10))
            .collect();
        file.marks.push(MaterialMark {
            attention: id("dot-ask:p:0"),
            at: at(20),
        });
        let night = HashSet::from([id("dot-ask:p:0"), id("dot-ask:p:1")]);
        let total = material_stats(&items, &file, &night, None, |_| None)
            .unwrap()
            .total;
        assert_eq!((total.asked, total.decided, total.short), (3, 1, 0));
    }

    #[test]
    fn decisions_before_marks_existed_do_not_thin_the_percent() {
        let mut file = FeedbackFile {
            marks_since: Some(at(1_000)),
            sent_back_since: Some(at(1_000)),
            ..FeedbackFile::default()
        };
        let mut items: Vec<AttentionItem> = (0..100)
            .map(|n| answered(&format!("dot-ask:p:old{n}"), 10))
            .collect();
        items.extend((0..5).map(|n| answered(&format!("dot-ask:p:new{n}"), 2_000)));
        for name in ["dot-ask:p:new0", "dot-ask:p:new1"] {
            file.marks.push(MaterialMark {
                attention: id(name),
                at: at(3_000),
            });
        }
        let total = count(&items, &file).total;
        assert_eq!((total.asked, total.decided, total.short), (105, 5, 2));
        assert_eq!(total.short_percent, Some(40));
        // 前からの判断にも印は付けられ、付けたら数に入る。
        file.marks.push(MaterialMark {
            attention: id("dot-ask:p:old0"),
            at: at(3_000),
        });
        let total = count(&items, &file).total;
        assert_eq!((total.decided, total.short), (6, 3));
    }

    #[test]
    fn sent_back_percent_counts_the_same_period_on_both_sides() {
        let mut file = FeedbackFile {
            marks_since: Some(at(100)),
            sent_back_since: Some(at(100)),
            ..FeedbackFile::default()
        };
        for secs in [150, 250] {
            file.sent_back.push(SentBack {
                sender: bot("p"),
                at: at(secs),
                fields: Vec::new(),
            });
        }
        // 記録を始める前に出したものは、差し戻しの割合の分母に入れない。
        let items: Vec<AttentionItem> = (0..10)
            .map(|n| answered(&format!("dot-ask:p:{n}"), 60 + n * 10))
            .collect();
        let counts = count(&items, &file).total;
        assert_eq!((counts.asked, counts.sent_back), (10, 2));
        assert_eq!(counts.sent_back_percent, Some(25));
        // 閉じたものが上限で切れていれば、そろっている所から数える。
        let later =
            material_stats(&items, &file, &HashSet::new(), Some(at(200)), |_| None).unwrap();
        assert_eq!(later.sent_back_since, at(200));
        assert_eq!(later.total.sent_back, 1);
        assert_eq!(later.total.sent_back_percent, None);
    }

    #[test]
    fn marks_are_taken_only_where_the_material_is_checked() {
        for name in [
            "dot-ask:p:1",
            "cloud-ask:t:1",
            "dot-go:p:1",
            "dot-write:p:1",
            "budget:p:1",
        ] {
            let item = answered(name, 0);
            assert_eq!(
                takes_material_mark(&item),
                crate::attention::packet_checked(&item),
                "{name}"
            );
            assert_eq!(
                sender_of(&item.id).is_some(),
                takes_material_mark(&item),
                "{name}"
            );
        }
        let item = answered("dot-ask:p:1", 0);
        let refused = |change: fn(&mut AttentionItem)| {
            let mut item = item.clone();
            change(&mut item);
            !takes_material_mark(&item)
        };
        assert!(refused(|i| i.status = AttentionStatus::Open));
        assert!(refused(|i| i.answer = None));
        assert!(refused(
            |i| i.resolution = Some(AttentionResolution::Superseded)
        ));
        assert!(refused(|i| i.by_policy = Some(true)));
        assert!(refused(|i| i.kind = AttentionKind::Permission));
        // 取り下げたものには付けられる。
        let mut dismissed = item;
        dismissed.status = AttentionStatus::Dismissed;
        dismissed.answer = Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }));
        assert!(takes_material_mark(&dismissed));
    }
}
