//! 判断の控え（#246 の①）。判断待ちが決まった時点の材料を、`<data_dir>/decision-packs.jsonl` に
//! 1件1行（JSON）で足していく。あとで「なぜそう決めたか」を、当時の形のまま辿れるようにする。
//!
//! - 書く時：判断待ちが閉じた出来事（`AttentionResolved`）を配るとき（[`Service::publish`]）。どの道で
//!   閉じても同じところを通る。
//! - 書くもの：決めた判断だけ。
//!   - 利用者が答えた（`user`）：画面・CLI・Apple などからの答え（[`Service::answer_attention`]）。
//!     見送り（`dismiss`）も利用者の判断として残す。main へ進める判断と bot の書き込みの承認、
//!     作業セッションの権限の確認も同じ。
//!   - おやすみモードの夜に Deck が答えた（`overnight`、#412）。
//!   - 期限が来て `on_timeout` で閉じた（`timeout`、`resolution: expired`）。
//!   - 書かないもの：前提が変わって失効した（`superseded`）判断待ち、頼んだエージェントやセッションの
//!     終わりで閉じた判断待ち（だれも決めていない）、リスクの段階の設定で Deck が聞かずに答えた権限の
//!     確認（数が多く、全体の流れの行と集計に残っている）。
//! - 1行の中身：問い・選択肢・推す案・前提・戻しやすさ・リスクの段階と、画面に出していた文言
//!   （`display`。推す理由や答えの要約）を含む、閉じた判断待ちそのもの。それに、だれが決めたか、
//!   閉じた時刻、閉じた出来事の版（`rev`）、関係するセッションと Track、材料の欠け（#226）。
//! - 秘密：保存の前に伏字（`redact.rs`）を当てる。問い・選択肢・前提・戻し方・画面の文言に加え、答えの
//!   文（自由な答え、直してほしいこと、断る理由、見送りの理由、直した入力）も伏せる。何を伏せたかは
//!   種類と件数だけを `redacted` に残す。
//! - あとから変えない：足すだけで、前の行を書き直さない。材料（判断待ちや Track）が後で変わっても、
//!   控えは当時のまま。同じ判断待ちは2回書かない。ファイルが [`MAX_BYTES`] を超えたら、新しい方から
//!   半分を残して書き直す（古い控えは消えるが、残す行の中身は変えない）。
//! - 見る口（api）と画面、書き出し（#207）への入れ込みは次の段。

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};

use super::time_use::attention_tracks;
use super::{Service, lock};
use crate::redact::{Found, redact_in_place};

/// 控えのファイル（`<data_dir>` の下）。
pub(crate) const DECISION_PACKS_FILE: &str = "decision-packs.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 16 << 20;

/// だれが決めたか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DecidedBy {
    /// 利用者が答えた（見送りを含む）。
    User,
    /// おやすみモードの夜に Deck が答えた（#412）。
    Overnight,
    /// 期限が来て、`on_timeout` に従って Deck が閉じた。
    Timeout,
}

/// 利用者の答えを、窓口のエージェント（Duet・Muse など）が代わりに届けたときの記録（#791）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AnswerVia {
    /// 送り手の名前（窓口のトークンごと）。
    pub agent: String,
    /// Deck が受けた時刻。
    pub at: Timestamp,
    /// 利用者がどこで・いつ答えたかの1行。送り手の申告で、Deck は確かめられない。
    pub approval: String,
}

/// 控えの1件（ファイルの1行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DecisionPack {
    pub v: u32,
    /// 判断待ちの ID。同じ ID は2回書かない。
    pub id: AttentionId,
    /// 閉じた時刻。
    pub at: Timestamp,
    /// 閉じた出来事の版。
    pub rev: i64,
    pub decided_by: DecidedBy,
    /// 窓口のエージェントが届けた利用者の答えなら、その送り手と根拠。画面などから直接答えたものは持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<AnswerVia>,
    /// 閉じた判断待ち（画面の文言つき、伏字を当てたもの）。
    pub item: AttentionItem,
    /// 関係するセッション（判断待ちのセッション）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionId>,
    /// 関係する Track（セッションか、判断待ちの作業の Issue をつないだ Track）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<TrackId>,
    /// 開いたときに欠けていた材料（#226 の判断パケットの機械チェック）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<PacketGap>,
    /// 伏せた秘密の種類と件数（「GitHub のトークン 2 件」の形。値は残さない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<String>,
}

/// 書いた控えと、決めている最中の判断待ち。`inner` を持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct DecisionPacks {
    /// `None` なら残さない。
    file: Option<PathBuf>,
    written: HashSet<AttentionId>,
    /// `written` のうち、おやすみモードの夜に Deck が答えたもの。人の判断と分けて数えるのに使う（#226）。
    overnight: HashSet<AttentionId>,
    /// 利用者・おやすみモードが答えている最中の判断待ち（閉じた出来事が、その答えのあいだに届く）。
    deciding: HashMap<AttentionId, DecidedBy>,
    /// `deciding` のうち、窓口のエージェントが届けているもの（#791）。
    vias: HashMap<AttentionId, AnswerVia>,
}

impl DecisionPacks {
    /// 残したファイルを読み、書いた判断待ちを覚える。読めない行は飛ばす。
    pub(crate) fn open(file: PathBuf) -> Self {
        let (written, overnight) = std::fs::read_to_string(&file)
            .map(|text| ids_of(&text))
            .unwrap_or_default();
        Self {
            file: Some(file),
            written,
            overnight,
            deciding: HashMap::new(),
            vias: HashMap::new(),
        }
    }

    /// 利用者・おやすみモードが答えている最中の判断待ちの、決めた人（閉鎖のタグの原因を決めるのに使う）。
    pub(crate) fn deciding_by(&self, id: &AttentionId) -> Option<DecidedBy> {
        self.deciding.get(id).copied()
    }

    /// 旧控え（JSONL）に書いた判断待ちか。
    pub(crate) fn has_receipt(&self, id: &AttentionId) -> bool {
        self.written.contains(id)
    }

    /// おやすみモードの夜に Deck が答えた判断待ち。
    pub(crate) fn overnight(&self) -> &HashSet<AttentionId> {
        &self.overnight
    }

    /// 書いた控えの数（試験用）。
    #[cfg(test)]
    fn written(&self) -> usize {
        self.written.len()
    }

    /// まだ書いていない控えを書く。書いた件数を返す。
    fn write(&mut self, packs: Vec<DecisionPack>) -> std::io::Result<usize> {
        let mut lines = String::new();
        let mut count = 0;
        for pack in packs {
            if self.written.contains(&pack.id) {
                continue;
            }
            let line = serde_json::to_string(&pack).map_err(std::io::Error::other)?;
            lines.push_str(&line);
            lines.push('\n');
            if pack.decided_by == DecidedBy::Overnight {
                self.overnight.insert(pack.id.clone());
            }
            self.written.insert(pack.id);
            count += 1;
        }
        let Some(file) = &self.file else {
            return Ok(count);
        };
        if lines.is_empty() {
            return Ok(0);
        }
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(lines.as_bytes())?;
        drop(out);
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.trim()?;
        }
        Ok(count)
    }

    /// 新しい方から [`MAX_BYTES`] の半分までを残して書き直す。残す行の中身は変えない。
    fn trim(&mut self) -> std::io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let text = std::fs::read_to_string(file)?;
        let mut kept: Vec<&str> = Vec::new();
        let mut size = 0u64;
        for line in text.lines().rev() {
            size += line.len() as u64 + 1;
            if size > MAX_BYTES / 2 {
                break;
            }
            kept.push(line);
        }
        kept.reverse();
        let mut body = kept.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        let tmp = file.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, file)?;
        // 消した行の判断待ちは閉じているので、もう書くことはない。覚えはそのまま残す。
        Ok(())
    }
}

/// 書いた判断待ちと、そのうちおやすみモードの夜に Deck が答えたもの。
fn ids_of(text: &str) -> (HashSet<AttentionId>, HashSet<AttentionId>) {
    #[derive(Deserialize)]
    struct Line {
        id: AttentionId,
        /// 知らない値の行も、書いた判断待ちには数える。
        #[serde(default)]
        decided_by: serde_json::Value,
    }
    let lines: Vec<Line> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let overnight = lines
        .iter()
        .filter(|line| line.decided_by == "overnight")
        .map(|line| line.id.clone())
        .collect();
    (lines.into_iter().map(|line| line.id).collect(), overnight)
}

/// 閉じた判断待ちを、だれが決めたか。控えを残さないものは `None`。
fn decided_by(item: &AttentionItem, deciding: Option<DecidedBy>) -> Option<DecidedBy> {
    if item.status == AttentionStatus::Open || item.is_by_policy() {
        return None;
    }
    match item.resolution {
        Some(AttentionResolution::Superseded) => None,
        Some(AttentionResolution::Expired) => Some(DecidedBy::Timeout),
        None => deciding,
    }
}

/// 答えの文を伏せる。選択肢の添字と許す・断るの別はそのまま。
fn redact_answer(answer: &mut AttentionAnswer, found: &mut Found) {
    match answer {
        AttentionAnswer::Choice(choice) => {
            if let Some(edits) = &mut choice.edits {
                redact_in_place(edits, found);
            }
            if let Some(reason) = &mut choice.reason {
                redact_in_place(reason, found);
            }
        }
        AttentionAnswer::Text(text) => redact_in_place(&mut text.text, found),
        AttentionAnswer::Allow(allow) => {
            if let Some(input) = &mut allow.edited_input {
                redact_in_place(input, found);
            }
        }
        AttentionAnswer::Deny(deny) => redact_in_place(&mut deny.message, found),
        AttentionAnswer::Dismiss(dismiss) => {
            if let Some(reason) = &mut dismiss.reason {
                redact_in_place(reason, found);
            }
        }
    }
}

/// 閉じた判断待ち（保存から読んだもの）から控えを作る。
fn pack(
    state: &StoredState,
    mut item: AttentionItem,
    rev: i64,
    decided_by: DecidedBy,
) -> DecisionPack {
    // 材料の欠けは、開いていたときの形で調べる（閉じたものには画面に出さないので）。
    let gaps = {
        let mut open = item.clone();
        open.status = AttentionStatus::Open;
        crate::attention::packet_gaps(&open)
    };
    let tracks = attention_tracks(state)(&item).into_iter().collect();
    // 画面の文言を付けると、問い・選択肢・前提・戻し方・文言に伏字が当たる（`decorate`）。
    let mut found = Found::default();
    for text in [&mut item.ask]
        .into_iter()
        .chain(item.options.iter_mut())
        .chain(item.premise.as_mut())
        .chain(item.permission.as_mut().map(|p| &mut p.input_preview))
        .chain(item.reversal.as_mut().and_then(|plan| plan.how.as_mut()))
    {
        redact_in_place(text, &mut found);
    }
    if let Some(answer) = &mut item.answer {
        redact_answer(answer, &mut found);
    }
    // 届いたかは決めた後に決まり、控えは書き直さないので、入れない（#90）。
    if let Some(offer) = item.permission.as_mut().and_then(|p| p.approval.as_mut()) {
        offer.delivery = None;
    }
    crate::attention::decorate(&mut item);
    DecisionPack {
        v: VERSION,
        id: item.id.clone(),
        at: item.resolved_at.unwrap_or(item.created_at),
        rev,
        decided_by,
        via: None,
        sessions: item.session.iter().cloned().collect(),
        tracks,
        gaps,
        redacted: (!found.is_empty()).then(|| found.to_string()),
        item,
    }
}

/// 利用者・おやすみモードが答えている間、その判断待ちを覚えておく印。外れると忘れる。
pub(crate) struct Deciding<'a> {
    service: &'a Service,
    id: AttentionId,
}

impl Drop for Deciding<'_> {
    fn drop(&mut self) {
        let mut packs = lock(&self.service.decision_packs);
        packs.deciding.remove(&self.id);
        packs.vias.remove(&self.id);
    }
}

impl Service {
    /// `id` の判断待ちを `by` が答えている間の印。返した値を持っている間に閉じたら、`by` が決めたことにする。
    pub(super) fn deciding(&self, id: &AttentionId, by: DecidedBy) -> Deciding<'_> {
        lock(&self.decision_packs).deciding.insert(id.clone(), by);
        Deciding {
            service: self,
            id: id.clone(),
        }
    }

    /// [`Self::deciding`] と同じ印。利用者の答えを、窓口のエージェントが届けている間に使う（#791）。
    pub(super) fn deciding_via(&self, id: &AttentionId, via: AnswerVia) -> Deciding<'_> {
        lock(&self.decision_packs).vias.insert(id.clone(), via);
        self.deciding(id, DecidedBy::User)
    }

    /// いま窓口のエージェントが届けている答えなら、その送り手と根拠。
    pub(super) fn delivering_via(&self, id: &AttentionId) -> Option<AnswerVia> {
        lock(&self.decision_packs).vias.get(id).cloned()
    }

    /// 記録した出来事のうち、判断待ちが閉じたものの控えを残す（[`Service::publish`] から、`inner` を
    /// 持ったまま呼ぶ）。`closed` は（閉じた判断待ち、出来事の版）。
    pub(super) fn record_decision_packs(
        &self,
        state: &StoredState,
        closed: Vec<(AttentionItem, i64)>,
    ) {
        if closed.is_empty() {
            return;
        }
        let mut packs = lock(&self.decision_packs);
        let found: Vec<DecisionPack> = closed
            .into_iter()
            .filter_map(|(item, rev)| {
                let by = decided_by(&item, packs.deciding.get(&item.id).copied())?;
                let via = packs.vias.get(&item.id).cloned();
                Some(DecisionPack {
                    via,
                    ..pack(state, item, rev, by)
                })
            })
            .collect();
        if let Err(error) = packs.write(found) {
            eprintln!("deck-service: 判断の控えを書けない: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn closed(id: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Answered,
            ask: "どちらで進めますか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: Some(0),
            work: None,
            session: Some(SessionId("s1".into())),
            permission: None,
            answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![1],
                edits: None,
                reason: None,
            })),
            created_at: at(10),
            resolved_at: Some(at(20)),
            deadline: Some(at(100)),
            on_timeout: TimeoutDefault::Hold,
            premise: Some("pr/1=abc".into()),
            replaces: None,
            resolution: None,
            risk: Some(RiskTier::Irreversible),
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn only_decided_closes_get_a_pack() {
        let item = closed("d");
        assert_eq!(
            decided_by(&item, Some(DecidedBy::User)),
            Some(DecidedBy::User)
        );
        assert_eq!(
            decided_by(&item, Some(DecidedBy::Overnight)),
            Some(DecidedBy::Overnight)
        );
        // 答えている最中でなければ、頼んだ側やセッションの終わりで閉じたもの。
        assert_eq!(decided_by(&item, None), None);
        let mut expired = closed("e");
        expired.status = AttentionStatus::Dismissed;
        expired.resolution = Some(AttentionResolution::Expired);
        assert_eq!(decided_by(&expired, None), Some(DecidedBy::Timeout));
        let mut superseded = closed("s");
        superseded.status = AttentionStatus::Dismissed;
        superseded.resolution = Some(AttentionResolution::Superseded);
        assert_eq!(decided_by(&superseded, Some(DecidedBy::User)), None);
        let mut by_policy = closed("p");
        by_policy.by_policy = Some(true);
        assert_eq!(decided_by(&by_policy, Some(DecidedBy::User)), None);
        let mut open = closed("o");
        open.status = AttentionStatus::Open;
        assert_eq!(decided_by(&open, Some(DecidedBy::User)), None);
    }

    #[test]
    fn a_pack_hides_a_key_in_the_reason_of_a_choice() {
        let secret = format!("ghp_{}", "a".repeat(36));
        let mut item = closed("d");
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: Some(format!("{secret} を使うから")),
        }));
        let pack = pack(&StoredState::default(), item, 7, DecidedBy::User);
        let line = serde_json::to_string(&pack).unwrap();
        assert!(!line.contains(&secret), "{line}");
        assert!(line.contains("を使うから"), "{line}");
    }

    #[test]
    fn a_pack_keeps_the_materials_and_hides_secrets() {
        let secret = format!("ghp_{}", "a".repeat(36));
        let mut item = closed("d");
        item.ask = format!("{secret} を使ってよいか");
        item.answer = Some(AttentionAnswer::Text(TextAnswer {
            text: format!("これは {secret}"),
        }));
        let pack = pack(&StoredState::default(), item, 7, DecidedBy::User);
        let line = serde_json::to_string(&pack).unwrap();
        assert!(!line.contains(&secret), "{line}");
        assert!(
            pack.redacted.as_deref().is_some_and(|r| r.contains('2')),
            "{:?}",
            pack.redacted
        );
        assert_eq!(pack.rev, 7);
        assert_eq!(pack.at, at(20));
        assert_eq!(pack.sessions, vec![SessionId("s1".into())]);
        assert_eq!(pack.item.premise.as_deref(), Some("pr/1=abc"));
        let display = pack.item.display.as_ref().expect("画面の文言を残す");
        assert!(display.answer_summary.is_some());
    }

    #[test]
    fn a_pack_does_not_say_that_an_answer_is_still_on_its_way() {
        for (answer, resolution, want) in [
            (
                r#"{"kind":"allow","data":{"remember":false}}"#,
                None,
                "許可",
            ),
            (
                r#"{"kind":"deny","data":{"message":""}}"#,
                Some(AttentionResolution::Expired),
                "拒否（期限切れで既定）",
            ),
        ] {
            let mut item = closed("p");
            item.kind = AttentionKind::Permission;
            item.answer = Some(serde_json::from_str(answer).unwrap());
            item.resolution = resolution;
            let request = serde_json::json!({
                "request_id": "r", "tool_name": "commandExecution", "input_preview": "ls",
                "approval": {
                    "generation": "g", "fingerprint": "f", "choices": ["allow_once", "deny"],
                    "delivery": { "state": delivery_states::PENDING },
                },
            });
            item.permission = Some(serde_json::from_value(request).unwrap());
            let pack = pack(&StoredState::default(), item, 1, DecidedBy::User);
            let shown = pack.item.display.unwrap().answer_summary;
            assert_eq!(shown.as_deref(), Some(want));
            let offer = pack.item.permission.unwrap().approval.unwrap();
            assert_eq!(offer.delivery, None);
            assert_eq!(offer.fingerprint, "f", "見ていた版は残す");
        }
    }

    #[test]
    fn packs_are_appended_once_and_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(DECISION_PACKS_FILE);
        let state = StoredState::default();
        let mut packs = DecisionPacks::open(file.clone());
        let first = pack(&state, closed("a"), 1, DecidedBy::User);
        assert_eq!(packs.write(vec![first.clone()]).unwrap(), 1);
        // 同じ判断待ちは、版を替えて来ても2回書かない（再起動のあとも）。
        let mut reopened = DecisionPacks::open(file.clone());
        assert_eq!(reopened.written(), 1);
        let mut changed = closed("a");
        changed.ask = "あとで書き換えた".into();
        assert_eq!(
            reopened
                .write(vec![pack(&state, changed, 2, DecidedBy::User)])
                .unwrap(),
            0
        );
        reopened
            .write(vec![pack(&state, closed("b"), 3, DecidedBy::Timeout)])
            .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<DecisionPack> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], first, "前の行はそのまま");
        assert_eq!(lines[1].decided_by, DecidedBy::Timeout);
    }

    #[test]
    fn what_was_decided_at_night_is_known_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(DECISION_PACKS_FILE);
        let state = StoredState::default();
        let mut packs = DecisionPacks::open(file.clone());
        packs
            .write(vec![
                pack(&state, closed("day"), 1, DecidedBy::User),
                pack(&state, closed("night"), 2, DecidedBy::Overnight),
            ])
            .unwrap();
        let night = HashSet::from([AttentionId("night".into())]);
        assert_eq!(packs.overnight(), &night);
        // 決めた人の分からない行も、書いた判断待ちには数える。
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"id\":\"old\"}\n");
        std::fs::write(&file, text).unwrap();
        let reopened = DecisionPacks::open(file);
        assert_eq!(reopened.overnight(), &night);
        assert_eq!(reopened.written(), 3);
    }
}
