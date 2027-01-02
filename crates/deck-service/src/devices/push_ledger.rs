//! 判断待ちの最初の知らせ（ntfy）を送り終えたかの覚え（#1850）。`<data_dir>/attention-pushes.json` に、開いて
//! いる判断待ちごとに、何回送ろうとしたかと、送り終えたかを残す。送るのは `push.rs`。
//!
//! - 開いたら「送る前」と書いてから待つ。送れなかった・取りこぼした・待つ間に起動し直した判断待ちは、1分ごとの
//!   見回りで、開いている間に合わせて [`TRIES`] 回まで送る。閉じたものは見回りで消すので、大きくならない。
//! - 送る前に回数を書く。送れたあと、そう書く前に落ちると、次の起動でもう1回送る（二重は1回まで許す。逆の順に
//!   書くと、届かないまま送り終えたことになる）。
//!
//! # 覚えにない判断待ち
//!
//! 起動して最初の見回りで、覚えにないのに開いている判断待ちは、前の版が送ったかもしれない。この版が開いたと
//! 言えるものだけを送り、ほかは送り終えたことにする（分からなければ送らない）。言えるのは次の2つ。
//!
//! - この起動を始めたあとに開いた（見張りを始める前の、起動の途中のもの）。今より先の時刻のものは、時計が進んで
//!   いた間に前の版が開いたものなので、含めない。
//! - 1つ前の起動が覚えを書く版で、その最後の見回りの前後 [`STOP_SECS`] 秒に開いた（止めるときに開く
//!   「再開しますか」や、落ちて書けなかったもの）。間にほかの版が動いたかは、起動の番号が続いているかで見る。
//!   番号を付けない古い版も、写しから戻して番号が戻った保存先もあるので、時刻でも限る。
//!
//! 覚えのファイルがない（入れた直後）か読めないときは、1つ前の起動を知らないので、前から開いている分は送らない。
//! 最初の見回りのあとに見つかる覚えにないものは、取りこぼした自分の分なので送る。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::PathBuf;

use deck_api::{AttentionId, AttentionItem, AttentionStatus, Timestamp};
use serde::{Deserialize, Serialize};

/// 1件を送ろうとする回数（最初の1回を含む）。
pub(super) const TRIES: u32 = 3;
/// 失敗のあと、次に送るまで空ける秒数。見回りは1分ごとなので、失敗の直後の見回りで続けて送らないためのもの。
const RETRY_GAP_SECS: i64 = 30;
/// 1つ前の起動の最後の見回りの前後で、その起動が開いたと見なす秒数（見回りの間隔と、止め終わるまで）。
const STOP_SECS: i64 = 180;

/// 判断待ち1件の知らせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Push {
    #[serde(default)]
    tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tried_at: Option<Timestamp>,
    /// もう送らない（届いた、朝のまとめに回した、通知を切っていた、前からの分）。
    #[serde(default)]
    done: bool,
}

impl Push {
    fn is_over(&self) -> bool {
        self.done || self.tries >= TRIES
    }

    /// 失敗したばかりか。
    fn just_tried(&self, now: Timestamp) -> bool {
        self.tried_at
            .is_some_and(|at| (0..RETRY_GAP_SECS).contains(&at.secs_until(now)))
    }
}

/// 最後に見回った起動の番号と、その時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Swept {
    boot: u64,
    at: Timestamp,
}

/// `attention-pushes.json` の中身。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LedgerFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    swept: Option<Swept>,
    #[serde(default)]
    pushes: BTreeMap<AttentionId, Push>,
}

/// 知らせの覚え。
#[derive(Debug)]
pub(super) struct PushLedger {
    /// `None` なら残さない（試験）。
    path: Option<PathBuf>,
    /// この起動の番号と、始めた時刻。
    boot: u64,
    started: Timestamp,
    /// この起動で見回ったか。
    swept_now: bool,
    file: LedgerFile,
}

/// 知らせる判断待ちか。リスクの段階の設定で Deck がその場で答えたものは知らせない。保留の確認（#841）も、
/// 元の確認で10分前に知らせているので、見回りでも送らない。
pub(super) fn is_told(item: &AttentionItem) -> bool {
    let is_open = item.status == AttentionStatus::Open && !item.is_by_policy();
    is_open && !deck_api::is_held_permission(&item.id)
}

impl PushLedger {
    pub(super) fn open(path: Option<PathBuf>, boot: u64, started: Timestamp) -> Self {
        let file = path
            .as_ref()
            .and_then(|path| match fs::read_to_string(path) {
                Ok(text) => serde_json::from_str(&text)
                    .map_err(|error| {
                        eprintln!("deck-service: {} を読めない: {error}", path.display());
                    })
                    .ok(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    eprintln!("deck-service: {} を読めない: {error}", path.display());
                    None
                }
            });
        Self {
            path,
            boot,
            started,
            swept_now: false,
            file: file.unwrap_or_default(),
        }
    }

    /// 開いた判断待ちを「送る前」と覚える。通知を切っている間に開いたもの（`on` が `false`）は、あとから送らない。
    pub(super) fn note(&mut self, id: &AttentionId, on: bool) {
        if self.file.pushes.contains_key(id) {
            return;
        }
        let push = Push {
            done: !on,
            ..Push::default()
        };
        self.file.pushes.insert(id.clone(), push);
        self.save();
    }

    /// 1分ごとの見回り。`open`（開いている判断待ちの全部）と覚えを合わせ、今送るものを返す。開いてから
    /// `delay_secs` 秒たたないものは、まだ送らない。通知を切っていれば（`on` が `false`）、どれも送り終えた
    /// ことにする（あとで入れても、切っていた間の分は送らない）。
    pub(super) fn sweep(
        &mut self,
        open: Vec<AttentionItem>,
        now: Timestamp,
        delay_secs: i64,
        on: bool,
    ) -> Vec<AttentionItem> {
        let ids: BTreeSet<&AttentionId> = open.iter().map(|item| &item.id).collect();
        self.file.pushes.retain(|id, _| ids.contains(id));
        let told: Vec<AttentionItem> = open.into_iter().filter(is_told).collect();
        for item in &told {
            let ours = self.opened_by_us(item, now);
            let push = self
                .file
                .pushes
                .entry(item.id.clone())
                .or_insert_with(|| Push {
                    done: !ours,
                    ..Push::default()
                });
            push.done |= !on;
        }
        self.swept_now = true;
        self.file.swept = Some(Swept {
            boot: self.boot,
            at: now,
        });
        self.save();
        told.into_iter()
            .filter(|item| {
                item.created_at.secs_until(now) >= delay_secs && self.is_waiting(&item.id, now)
            })
            .collect()
    }

    /// 覚えにない判断待ちを、この版が開いて、まだ送っていないと言えるか（決まりはモジュールの説明）。
    fn opened_by_us(&self, item: &AttentionItem, now: Timestamp) -> bool {
        let since_start = (self.started..=now).contains(&item.created_at);
        if self.swept_now || since_start {
            return true;
        }
        self.file.swept.is_some_and(|last| {
            last.boot + 1 == self.boot && last.at.secs_until(item.created_at).abs() <= STOP_SECS
        })
    }

    /// 今、送ってよいか。
    fn is_waiting(&self, id: &AttentionId, now: Timestamp) -> bool {
        let push = self.file.pushes.get(id);
        push.is_some_and(|push| !push.is_over() && !push.just_tried(now))
    }

    /// 送り始める。何回目かを返す。送り終えたか、失敗したばかりなら `None`（待つ時間のあとの1通目と見回りが
    /// 同じものを続けて送らないように、送る直前にここで確かめる）。
    pub(super) fn begin(&mut self, id: &AttentionId, now: Timestamp) -> Option<u32> {
        if !self.is_waiting(id, now) {
            return None;
        }
        let push = self.file.pushes.get_mut(id)?;
        push.tries += 1;
        push.tried_at = Some(now);
        let tries = push.tries;
        self.save();
        Some(tries)
    }

    /// もう送らない。
    pub(super) fn finish(&mut self, id: &AttentionId) {
        if let Some(push) = self.file.pushes.get_mut(id) {
            push.done = true;
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_string_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|text| {
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use deck_api::{AttentionKind, TimeoutDefault};

    use super::*;

    const DELAY: i64 = 10;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn id(id: &str) -> AttentionId {
        AttentionId(id.into())
    }

    fn item(name: &str, opened: i64) -> AttentionItem {
        AttentionItem {
            id: id(name),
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
            created_at: at(opened),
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
        }
    }

    /// 起動 `boot` を `started` に始める。
    fn boot(dir: &Path, boot: u64, started: i64) -> PushLedger {
        PushLedger::open(Some(dir.join("pushes.json")), boot, at(started))
    }

    /// `now` に見回って、送るものの ID。
    fn due(ledger: &mut PushLedger, open: &[AttentionItem], now: i64) -> Vec<String> {
        let due = ledger.sweep(open.to_vec(), at(now), DELAY, true);
        due.into_iter().map(|item| item.id.0).collect()
    }

    #[test]
    fn a_held_permission_is_not_told_again() {
        let mut ledger = PushLedger::open(None, 1, at(1_000));
        let held = format!("{}permission:s:1", deck_api::HELD_PERMISSION_PREFIX);
        let open = [item(&held, 1_001), item("a", 1_001)];
        assert_eq!(due(&mut ledger, &open, 1_060), ["a"]);
    }

    #[test]
    fn unknown_asks_are_sent_only_when_this_version_surely_opened_them() {
        let dir = tempfile::tempdir().unwrap();
        // 覚えがないうちは、前からの分を送らず、起動の途中で開いた分だけを送る。
        let mut first = boot(dir.path(), 7, 1_000);
        let mut open = vec![item("before", 990), item("starting", 1_001)];
        assert_eq!(due(&mut first, &open, 1_020), ["starting"]);
        first.finish(&id("starting"));
        // 見回ったあとに見つかる、覚えにないもの（取りこぼし）は送る。
        open.push(item("missed", 1_050));
        assert_eq!(due(&mut first, &open, 2_000), ["missed"]);
        first.finish(&id("missed"));

        // 続く起動：最後の見回り（2,000）のすぐあとに開いた分だけを送る。
        open.push(item("stopping", 2_000 + STOP_SECS));
        open.push(item("unnumbered", 2_001 + STOP_SECS));
        let mut next = boot(dir.path(), 8, 9_000);
        assert_eq!(due(&mut next, &open, 9_000), ["stopping"]);
        next.finish(&id("stopping"));

        // 間に別の起動がはさまれば、その版が送ったかもしれないので送らない。
        open.push(item("other", 9_010));
        let mut later = boot(dir.path(), 10, 9_100);
        assert!(due(&mut later, &open, 9_100).is_empty());
        // 送らないと決めたものは、あとの見回りでも送らない。
        assert!(due(&mut later, &open, 9_200).is_empty());
    }

    #[test]
    fn asks_dated_in_the_future_by_a_wrong_clock_are_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = boot(dir.path(), 7, 1_000);
        // 前の版の時計が進んでいた間に開いた。直した時計が追いついても送らない。
        let open = [item("ahead", 5_000)];
        assert!(due(&mut ledger, &open, 1_020).is_empty());
        assert!(due(&mut ledger, &open, 5_100).is_empty());
    }

    #[test]
    fn a_store_restored_from_a_copy_does_not_send_its_old_asks() {
        let dir = tempfile::tempdir().unwrap();
        assert!(due(&mut boot(dir.path(), 51, 1_000), &[], 5_000).is_empty());
        // 写しから戻すと、閉じて忘れた判断待ちがまた開き、起動の番号も戻る。
        let old = [item("reopened", 500)];
        for number in [51, 52] {
            assert!(due(&mut boot(dir.path(), number, 6_000), &old, 6_000).is_empty());
        }
    }

    #[test]
    fn a_crash_while_sending_costs_one_more_push_and_never_more_than_three() {
        let dir = tempfile::tempdir().unwrap();
        let open = [item("a", 1_000)];
        boot(dir.path(), 1, 900).note(&id("a"), true);
        for (number, tries) in [(2, 1), (3, 2), (4, 3)] {
            let now = 1_000 + 100 * i64::from(tries);
            let mut ledger = boot(dir.path(), number, now);
            assert_eq!(due(&mut ledger, &open, now), ["a"]);
            assert_eq!(ledger.begin(&id("a"), at(now)), Some(tries));
            // 結果を書く前に落ちた。
        }
        let mut last = boot(dir.path(), 5, 2_000);
        assert!(due(&mut last, &open, 2_000).is_empty());
        assert_eq!(last.begin(&id("a"), at(2_000)), None);
    }

    #[test]
    fn the_first_push_and_the_sweep_do_not_send_the_same_ask_twice() {
        let mut ledger = PushLedger::open(None, 1, at(0));
        let open = [item("a", 100)];
        ledger.note(&id("a"), true);
        assert!(due(&mut ledger, &open, 100 + DELAY - 1).is_empty());
        assert_eq!(due(&mut ledger, &open, 100 + DELAY), ["a"]);
        assert_eq!(ledger.begin(&id("a"), at(110)), Some(1));
        // 失敗したばかりなら、列に残っていたもう1つも、すぐの見回りも送らない。
        assert_eq!(ledger.begin(&id("a"), at(111)), None);
        assert!(due(&mut ledger, &open, 111).is_empty());
        assert_eq!(due(&mut ledger, &open, 110 + RETRY_GAP_SECS), ["a"]);
        ledger.finish(&id("a"));
        assert_eq!(ledger.begin(&id("a"), at(500)), None);
    }

    #[test]
    fn closed_asks_are_forgotten_and_fields_of_later_versions_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pushes.json");
        let mut ledger = boot(dir.path(), 1, 0);
        for i in 0..50 {
            ledger.note(&id(&format!("a{i}")), true);
        }
        let open = [item("a7", 1)];
        assert_eq!(due(&mut ledger, &open, 100), ["a7"]);
        assert_eq!(ledger.file.pushes.len(), 1);
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("a8"), "{saved}");

        let later = saved.replacen('{', "{ \"added_later\": [1],", 1);
        fs::write(&path, later).unwrap();
        assert_eq!(boot(dir.path(), 2, 200).file, ledger.file);
    }
}
