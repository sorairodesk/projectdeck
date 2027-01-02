//! 1日の目安に届いた企画の、急ぎでない判断待ちの携帯の知らせを、次の朝の1通にまとめる（#272）。
//!
//! 企画の設定の「1日に答える数の目安」（`attention_limits` の `daily_target`）は、今日その企画で答えた
//! 判断待ちの数と比べる。数え方は注意の予算（`attention_stats.rs` の [`budget`]）と同じで、利用者が
//! 許可・拒否・取り下げで答えたものを数え、Deck が自動で答えたもの・期限で閉じたものは数えない。「今日」は
//! サービスの PC の時刻の0時から（[`day_start`]）。
//!
//! - 目安に届いた企画の判断待ちが、待つ時間（`delay`）のあとも開いていれば、1件ずつは送らず、覚えておく。
//!   その日の最初の1件のときだけ、「今日の目安に届いたので、急ぎでない知らせは朝にまとめる」を1通送る。
//! - 覚えた分は、いちばん早く覚えた時刻の次の朝 [`DIGEST_HOUR`] 時（サービスの PC の時刻）に、企画ごとの
//!   件数を1通にまとめて送る。通知の設定にはまだ静かな時間がないので、時刻は決め打ち。
//! - 割り込むもの（戻せない判断、期限のある判断、権限の確認）は、目安に届いても今までどおり1件ずつ送る。
//!   知らせ直し（#237）と期限の前の知らせ（#268）は `attention_timeout.rs` から送るので、ここを通らない。
//! - 目安のない企画、どの企画のものか分からない判断待ちは、今までどおり1件ずつ送る。
//! - おやすみモードの夜は、もともと送らずに朝のまとめに回すので、ここより先に止まる。まとめの1通も、
//!   夜のあいだは待つ。
//! - 目安は読むだけで変えない。数えて決めるのは送る直前で、画面で目安を変えたらすぐ効く。
//!
//! 覚えた分は `<dot の記憶のフォルダ>/attention_digest.json` に残し、Deck を起こし直しても朝に送る。
//! 送れなければ次の見回りで送り直し、[`MAX_TRIES`] 回続けて送れなければ諦める（費用の見張りと同じ決まり）。
//! 通知を切っているときは、送らずに捨てる。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use super::attention_stats::{STATS_CLOSED_LIMIT, budget, day_start};
use super::*;
use crate::Ntfy;
use crate::activity::attention_of_project;
use crate::coordinator::coordinator_id;

/// まとめの1通を送る時刻（サービスの PC の時刻の、時）。
pub(crate) const DIGEST_HOUR: i64 = 8;
/// 続けて送れなかったら諦める回数。
const MAX_TRIES: u32 = 3;
/// まとめの1通に並べる企画の数の上限。
const MAX_LISTED: usize = 8;
/// サービスの PC の時間帯を読み直す間隔（夏時間の切り替えに追いつくため）。
const OFFSET_TTL_SECS: i64 = 3600;
/// 時間帯として受ける範囲（UTC との差、秒）。
const OFFSET_MAX_SECS: i32 = 14 * 3600;
const DAY_SECS: i64 = 86_400;

/// 割り込む判断待ちか：権限の確認、戻せない判断、期限のある判断。目安に届いても1件ずつ送る。
pub(crate) fn interrupts(item: &AttentionItem) -> bool {
    item.kind == AttentionKind::Permission
        || item.deadline.is_some()
        || item
            .reversal
            .as_ref()
            .is_some_and(|plan| plan.reversibility == Reversibility::Irreversible)
}

/// `at` のあとで最初の、サービスの PC の時刻の朝 [`DIGEST_HOUR`] 時。
pub(crate) fn next_morning(at: Timestamp, utc_offset_secs: i32) -> Timestamp {
    let offset = i64::from(utc_offset_secs.clamp(-OFFSET_MAX_SECS, OFFSET_MAX_SECS));
    let local = at.unix_secs() + offset;
    let mut morning = local.div_euclid(DAY_SECS) * DAY_SECS + DIGEST_HOUR * 3600;
    if morning <= local {
        morning += DAY_SECS;
    }
    Timestamp::from_unix_secs(morning - offset).unwrap_or(at)
}

/// まとめを送る朝の言い方。今日のうちの朝なら「朝 8 時」、日をまたぐなら「明日の朝 8 時」。
fn morning_label(now: Timestamp, morning: Timestamp, utc_offset_secs: i32) -> String {
    let today = day_start(now, utc_offset_secs);
    if morning.unix_secs() - today.unix_secs() < DAY_SECS {
        format!("朝 {DIGEST_HOUR} 時")
    } else {
        format!("明日の朝 {DIGEST_HOUR} 時")
    }
}

/// 送る直前に決めた、判断待ち1件の知らせ方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushPlan {
    /// 今までどおり1件で送る。
    Send,
    /// 目安に届いたので覚えた。その日の最初の1件なので、目安に届いたことを1通知らせる。
    Reached(Reached),
    /// 目安に届いたので覚えた。目安に届いたことはもう知らせてある。
    Held,
}

/// 目安に届いたことの知らせの中身。送れたら [`Service::mark_attention_target_reached`] に渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    project: ProjectId,
    day: Timestamp,
    answered: u32,
    target: u32,
    waiting: usize,
    morning: String,
}

impl Reached {
    /// ntfy で送る形。宛先と押したときに開く先は送り先の設定に任せ、見出しと本文だけを差し替える
    /// （本文を組み立てる push.rs の形はそのまま）。
    pub fn body(&self, ntfy: &Ntfy) -> Value {
        let mut body = ntfy.test_message();
        body["title"] = json!("Deck: 今日の目安に届きました");
        body["message"] = json!(reached_text(self));
        body["tags"] = json!(["zzz"]);
        body["priority"] = json!(2);
        body
    }
}

fn reached_text(reached: &Reached) -> String {
    format!(
        "企画 {} は今日 {} 件答えて、1日の目安 {} 件に届きました。急ぎでない知らせは{}にまとめて1通で\
         知らせます（今 {} 件）。権限の確認・戻せない判断・期限のある判断・知らせ直しは今までどおり送ります。",
        reached.project.0, reached.answered, reached.target, reached.morning, reached.waiting
    )
}

/// まとめの1通の本文。`rows` は企画ごとの（覚えた数、まだ開いている数）。
fn digest_text(rows: &BTreeMap<ProjectId, (usize, usize)>) -> String {
    let held: usize = rows.values().map(|(held, _)| held).sum();
    let open: usize = rows.values().map(|(_, open)| open).sum();
    let mut lines = vec![format!(
        "1日の目安に届いたあとで送らなかった判断待ち {held} 件（まだ開いているのは {open} 件）"
    )];
    for (project, (held, open)) in rows.iter().take(MAX_LISTED) {
        lines.push(format!(
            "- 企画 {}：{held} 件（開いている {open} 件）",
            project.0
        ));
    }
    if rows.len() > MAX_LISTED {
        lines.push(format!("ほか {} 企画", rows.len() - MAX_LISTED));
    }
    lines.join("\n")
}

/// 覚えた判断待ち1件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    project: ProjectId,
    id: AttentionId,
    held_at: Timestamp,
}

/// `attention_digest.json` の中身。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DigestFile {
    /// 次の朝のまとめに回した判断待ち（覚えた順）。
    #[serde(default)]
    held: Vec<Held>,
    /// 企画ごとに、目安に届いたことを知らせた日（その日の0時）。
    #[serde(default)]
    reached: BTreeMap<ProjectId, Timestamp>,
}

/// まとめの覚え。持ったままほかのロックは取らない。
#[derive(Debug, Default)]
pub(crate) struct AttentionDigest {
    path: Option<PathBuf>,
    file: DigestFile,
    /// 続けて送れなかった回数（メモリだけ）。
    failures: u32,
    /// 決めた時間帯（試験と、時間帯を読めない端末のため）。`None` なら PC の時間帯を読む。
    fixed_offset: Option<i32>,
    /// 読んだ PC の時間帯と、読んだ時刻。
    read_offset: Option<(Timestamp, i32)>,
}

impl AttentionDigest {
    /// `dir`（dot の記憶を置くフォルダ）の `attention_digest.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("attention_digest.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                DigestFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => DigestFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                DigestFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            ..Self::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_string_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 読み直さずに使える時間帯。決めた時間帯か、[`OFFSET_TTL_SECS`] 秒以内に読んだもの。
    fn fresh_offset(&self, now: Timestamp) -> Option<i32> {
        let read = self
            .read_offset
            .filter(|(at, _)| at.secs_until(now).abs() < OFFSET_TTL_SECS);
        self.fixed_offset.or(read.map(|(_, offset)| offset))
    }

    /// 決めた時間帯か、最後に読んだ時間帯（古くてもよい）。
    fn last_offset(&self) -> Option<i32> {
        self.fixed_offset
            .or(self.read_offset.map(|(_, offset)| offset))
    }

    /// PC の時間帯を最後に読んだ時刻（読んでいなければ `None`）。
    #[cfg(test)]
    pub(super) fn read_offset_at(&self) -> Option<Timestamp> {
        self.read_offset.map(|(at, _)| at)
    }

    /// PC の時間帯を `at` に読んだことにする。
    #[cfg(test)]
    pub(super) fn set_read_offset(&mut self, at: Timestamp, offset: i32) {
        self.read_offset = Some((at, offset));
    }

    /// `id` を覚える（同じものは二度覚えない）。`project` で覚えた数を返す。
    fn hold(&mut self, project: &ProjectId, id: &AttentionId, now: Timestamp) -> usize {
        if !self.file.held.iter().any(|held| &held.id == id) {
            self.file.held.push(Held {
                project: project.clone(),
                id: id.clone(),
                held_at: now,
            });
            self.save();
        }
        self.file
            .held
            .iter()
            .filter(|held| &held.project == project)
            .count()
    }

    /// まとめを送り終えた（送れた・諦めた・通知を切っていた）。
    fn clear(&mut self) {
        self.file.held.clear();
        self.failures = 0;
        self.save();
    }
}

/// サービスの PC の時間帯を `date +%z`（`+0900` の形）で読む。
fn system_utc_offset_secs() -> Option<i32> {
    let output = Command::new("date").arg("+%z").output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_utc_offset(String::from_utf8_lossy(&output.stdout).trim())
}

/// `+0900`・`-0330` を秒に直す。
fn parse_utc_offset(text: &str) -> Option<i32> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    let secs = sign * (hours * 3600 + minutes * 60);
    (minutes < 60 && secs.abs() <= OFFSET_MAX_SECS).then_some(secs)
}

impl Service {
    /// サービスの PC の時間帯（UTC との差、秒）。読めなければ UTC。1時間に1回、`date` コマンドを待つので、
    /// `runtime`・`inner` のロックを持たずに呼ぶ（持っているときは [`Self::last_utc_offset`]）。
    pub(super) fn utc_offset(&self, now: Timestamp) -> i32 {
        self.utc_offset_from(now, system_utc_offset_secs)
    }

    /// `date` を待つ間は、覚えのロックも持たない（`runtime` を持つ側がこのロックを待つことがある、#2355）。
    fn utc_offset_from(&self, now: Timestamp, read: impl FnOnce() -> Option<i32>) -> i32 {
        let fresh = lock(&self.attention_digest).fresh_offset(now);
        fresh.unwrap_or_else(|| {
            let offset = read().unwrap_or(0);
            lock(&self.attention_digest).read_offset = Some((now, offset));
            offset
        })
    }

    /// 最後に読んだ、サービスの PC の時間帯。`runtime` のロックを持ったままでも `date` を待たない。1分ごとの
    /// [`Self::attention_digest_tick`] が読み直しておく。起動してから一度も読んでいないときだけ、ここで読む。
    pub(super) fn last_utc_offset(&self) -> i32 {
        let last = lock(&self.attention_digest).last_offset();
        last.unwrap_or_else(|| self.utc_offset(self.clock.now()))
    }

    /// 待つ時間のあとも開いている判断待ち1件を、今送るか、朝のまとめに回すかを決める（決まりはモジュールの
    /// 説明）。まとめに回すときは、ここで覚える。
    pub fn attention_push_plan(&self, item: &AttentionItem) -> PushPlan {
        if interrupts(item) {
            return PushPlan::Send;
        }
        let read = {
            let inner = lock(&self.inner);
            inner.store.state().and_then(|state| {
                let closed = inner
                    .store
                    .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)?;
                Ok((state, closed))
            })
        };
        let (state, closed) = match read {
            Ok(read) => read,
            Err(error) => {
                // 数えられないときは、知らせを落とさないほうを選ぶ。
                eprintln!(
                    "deck-service: 判断待ちの1日の目安を数えられないので、そのまま知らせる: {error}"
                );
                return PushPlan::Send;
            }
        };
        let now = self.clock.now();
        let offset = self.utc_offset(now);
        let mut digest = lock(&self.attention_digest);
        let today = day_start(now, offset);
        let of_project = |item: &AttentionItem, project: &ProjectId| {
            attention_of_project(item, &state.bindings, &state.tracks, project)
                || super::dot_questions::asker(&item.id).as_ref() == Some(&coordinator_id(project))
        };
        let reached = state.attention_limits.iter().find_map(|limit| {
            let target = limit.daily_target?;
            if !of_project(item, &limit.project) {
                return None;
            }
            let items: Vec<AttentionItem> = state
                .open_attention
                .iter()
                .chain(closed.iter())
                .filter(|other| of_project(other, &limit.project))
                .cloned()
                .collect();
            let answered = budget(&items, now, today).answered_today;
            (answered >= target).then(|| (limit.project.clone(), answered, target))
        });
        let Some((project, answered, target)) = reached else {
            return PushPlan::Send;
        };
        let waiting = digest.hold(&project, &item.id, now);
        if digest.file.reached.get(&project) == Some(&today) {
            return PushPlan::Held;
        }
        let morning = next_morning(now, offset);
        PushPlan::Reached(Reached {
            morning: morning_label(now, morning, offset),
            project,
            day: today,
            answered,
            target,
            waiting,
        })
    }

    /// 目安に届いたことを知らせ終えた。同じ日にもう送らない。
    pub fn mark_attention_target_reached(&self, reached: &Reached) {
        let mut digest = lock(&self.attention_digest);
        digest
            .file
            .reached
            .insert(reached.project.clone(), reached.day);
        // 古い日の印は要らない。
        let day = reached.day;
        digest.file.reached.retain(|_, at| *at >= day);
        digest.save();
    }

    /// 朝のまとめ。見回りから1分ごとに呼び、覚えた分があって、いちばん早く覚えた時刻の次の朝
    /// [`DIGEST_HOUR`] 時を過ぎていれば、1通にまとめて送る。
    pub fn attention_digest_tick(&self) {
        let now = self.clock.now();
        // 覚えた分がなくても読んでおく。ロックを持ったまま時間帯が要る側（`last_utc_offset`）のため。
        let offset = self.utc_offset(now);
        let held = {
            let digest = lock(&self.attention_digest);
            let Some(first) = digest.file.held.iter().map(|held| held.held_at).min() else {
                return;
            };
            if now < next_morning(first, offset) {
                return;
            }
            digest.file.held.clone()
        };
        if self.is_overnight() {
            return;
        }
        let sender = self.notifications.get().and_then(|n| n.sender());
        let Some(ntfy) = sender else {
            lock(&self.attention_digest).clear();
            return;
        };
        let mut rows: BTreeMap<ProjectId, (usize, usize)> = BTreeMap::new();
        for held in &held {
            let row = rows.entry(held.project.clone()).or_default();
            row.0 += 1;
            if self.attention_is_open(&held.id) {
                row.1 += 1;
            }
        }
        let mut body = ntfy.test_message();
        body["title"] = json!("Deck: 目安に届いたあとの判断待ちのまとめ");
        body["message"] = json!(digest_text(&rows));
        body["tags"] = json!(["sunrise"]);
        body["priority"] = json!(3);
        let result = ntfy.send(&body);
        if let Err(error) = &result {
            eprintln!("deck-service: 判断待ちの朝のまとめを ntfy に送れなかった: {error}");
        }
        let sent = result.is_ok();
        if let Some(notifications) = self.notifications.get() {
            notifications.record(now, false, result);
        }
        let mut digest = lock(&self.attention_digest);
        if sent {
            // 送っている間に覚えた分は、次の朝に回す。
            digest.file.held.retain(|h| !held.contains(h));
            digest.failures = 0;
            digest.save();
            return;
        }
        digest.failures += 1;
        if digest.failures >= MAX_TRIES {
            digest.clear();
        }
    }

    /// 1日の目安を数える「今日」の時間帯を決める（UTC との差、秒）。`None` でサービスの PC の時間帯に戻す。
    /// 試験と、PC の時間帯を読めない端末のため。
    pub fn set_attention_digest_utc_offset(&self, utc_offset_secs: Option<i32>) {
        let mut digest = lock(&self.attention_digest);
        digest.fixed_offset = utc_offset_secs;
        digest.read_offset = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    #[test]
    fn next_morning_is_the_next_eight_oclock_of_the_local_day() {
        let jst = 9 * 3600;
        // 日本の 22:00 → 次の日の 8:00（23:00Z）。
        assert_eq!(
            next_morning(at("2026-12-14T13:00:00Z"), jst),
            at("2026-12-14T23:00:00Z")
        );
        // 日本の 2:00 → その日の 8:00。
        assert_eq!(
            next_morning(at("2026-12-14T17:00:00Z"), jst),
            at("2026-12-14T23:00:00Z")
        );
        // ちょうど 8:00 なら次の日。
        assert_eq!(
            next_morning(at("2026-12-14T23:00:00Z"), jst),
            at("2026-12-15T23:00:00Z")
        );
        assert_eq!(
            next_morning(at("2026-12-14T09:00:00Z"), 0),
            at("2026-12-15T08:00:00Z")
        );
    }

    #[test]
    fn the_morning_label_says_tomorrow_only_across_midnight() {
        let jst = 9 * 3600;
        let evening = at("2026-12-14T13:00:00Z");
        assert_eq!(
            morning_label(evening, next_morning(evening, jst), jst),
            "明日の朝 8 時"
        );
        let night = at("2026-12-14T17:00:00Z");
        assert_eq!(
            morning_label(night, next_morning(night, jst), jst),
            "朝 8 時"
        );
    }

    #[test]
    fn utc_offsets_parse_from_date() {
        assert_eq!(parse_utc_offset("+0900"), Some(32_400));
        assert_eq!(parse_utc_offset("-0330"), Some(-12_600));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        assert_eq!(parse_utc_offset("0900"), None);
        assert_eq!(parse_utc_offset("+09:00"), None);
        assert_eq!(parse_utc_offset("+0960"), None);
        assert_eq!(parse_utc_offset("+1500"), None);
    }

    #[test]
    fn permissions_irreversible_and_deadlined_asks_interrupt() {
        let mut item = AttentionItem {
            id: AttentionId("a".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どうする".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at("2026-12-14T00:00:00Z"),
            resolved_at: None,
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
        };
        assert!(!interrupts(&item));
        item.deadline = Some(at("2026-12-14T01:00:00Z"));
        assert!(interrupts(&item));
        item.deadline = None;
        item.kind = AttentionKind::Permission;
        assert!(interrupts(&item));
    }

    #[test]
    fn the_digest_lists_each_project_with_its_open_count() {
        let mut rows = BTreeMap::new();
        rows.insert(ProjectId("deck".into()), (3, 1));
        rows.insert(ProjectId("lab".into()), (2, 2));
        let text = digest_text(&rows);
        assert!(text.starts_with(
            "1日の目安に届いたあとで送らなかった判断待ち 5 件（まだ開いているのは 3 件）"
        ));
        assert!(text.contains("- 企画 deck：3 件（開いている 1 件）"));
        assert!(text.contains("- 企画 lab：2 件（開いている 2 件）"));
    }

    #[test]
    fn held_asks_survive_a_restart_and_are_not_held_twice() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("deck".into());
        let now = at("2026-12-14T10:00:00Z");
        let mut digest = AttentionDigest::open(dir.path());
        assert_eq!(digest.hold(&project, &AttentionId("a".into()), now), 1);
        assert_eq!(digest.hold(&project, &AttentionId("a".into()), now), 1);
        assert_eq!(digest.hold(&project, &AttentionId("b".into()), now), 2);
        let again = AttentionDigest::open(dir.path());
        assert_eq!(again.file.held.len(), 2);
        let mut again = again;
        again.clear();
        assert!(AttentionDigest::open(dir.path()).file.held.is_empty());
    }

    #[test]
    fn the_time_zone_is_read_once_an_hour_without_holding_the_digest_lock() {
        let home = tempfile::tempdir().unwrap();
        let service = crate::service::checkpoints::tests::service(home.path());
        let now = at("2026-12-14T13:00:00Z");
        let later = |secs| Timestamp::from_unix_secs(now.unix_secs() + secs).unwrap();
        let read = |value| {
            let service = &service;
            move || {
                assert!(
                    service.attention_digest.try_lock().is_ok(),
                    "`date` を待つ間は覚えのロックを持たない"
                );
                Some(value)
            }
        };
        let unread = || -> Option<i32> { panic!("読み直さない") };
        assert_eq!(service.utc_offset_from(now, read(3600)), 3600);
        assert_eq!(service.utc_offset_from(later(3599), unread), 3600);
        assert_eq!(service.utc_offset_from(later(3600), read(7200)), 7200);
        assert_eq!(service.last_utc_offset(), 7200, "古くても最後に読んだもの");
        service.set_attention_digest_utc_offset(Some(60));
        assert_eq!(service.utc_offset_from(later(9999), unread), 60);
        assert_eq!(service.last_utc_offset(), 60);
    }

    #[test]
    fn the_tick_reads_the_time_zone_even_when_nothing_is_held() {
        let home = tempfile::tempdir().unwrap();
        let service = crate::service::checkpoints::tests::service(home.path());
        assert_eq!(lock(&service.attention_digest).read_offset_at(), None);
        service.attention_digest_tick();
        assert!(lock(&service.attention_digest).read_offset_at().is_some());
    }
}
