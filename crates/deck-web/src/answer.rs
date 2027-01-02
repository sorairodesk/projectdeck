//! 判断待ちに答えるときの、入力の持ち方と送る値。ブラウザなしで試験できる。
//!
//! 1つ選択の判断待ちは、肢を押すとすぐには送らず、端末の中で [`UNDO_MS`] だけ持つ（[`Hold`]）。
//! そのあいだだけ取り消せる。送ったあとはエージェントがすぐ動き出すので取り消せない。

use std::collections::{HashMap, HashSet};

use deck_api::{
    AnswerRequest, ApiErrorHint, ApiErrorKind, AttentionAnswer, AttentionId, AttentionItem,
    AttentionKind, AttentionResolution, AttentionStatus, IdempotencyKey, PermissionRequest,
    ReversalPlan, Reversibility, RiskTier, Timestamp,
};
use serde::{Deserialize, Serialize};

use crate::base::{ClientError, RetryKey};
use crate::sort::SmallSort;

pub mod delivery;
pub mod limits;
pub mod renotified;

/// 1つ選択の肢を押してから送るまで、取り消せる時間（ミリ秒）。
pub const UNDO_MS: f64 = 4_000.0;

/// 複数選択で最初に選んでおく案（推奨の案）。1つ選択は押すとすぐ送る（送る待ちに入る）ので、
/// 推奨の案は選んでおかず、「推奨」の印を付けるだけにする。
pub fn initial_selection(item: &AttentionItem) -> Vec<u32> {
    if item.multi_select {
        item.recommended.into_iter().collect()
    } else {
        Vec::new()
    }
}

/// 1タップで答えるか。サービスが1タップでよいとした（[`deck_api::AttentionDisplay::one_tap`]）、
/// 選択肢があり1つだけ選ぶ判断待ち。権限の確認は、印があっても1タップにしない。
/// 複数選択・文章と、1タップにしない選択肢（「使っていいよ」の頼みなど）は「回答する」で送る。
pub fn answers_in_one_tap(item: &AttentionItem) -> bool {
    !item.options.is_empty()
        && !item.multi_select
        && item.kind != AttentionKind::Permission
        && item.permission.is_none()
        && item.display.as_ref().is_some_and(|d| d.one_tap)
}

/// 判断の戻しやすさ（#268）。頼んだ側が添えた `reversal` を使う。添えていない前の版の判断待ちでも、
/// 「やり直せない」の印（`risk` が `irreversible`）があれば、戻し方の分からない「戻せない」として扱う。
/// 権限の確認は操作の段階（`risk`）なので、ここでは扱わない。
pub fn reversal_of(item: &AttentionItem) -> Option<ReversalPlan> {
    if item.kind == AttentionKind::Permission || item.permission.is_some() {
        return None;
    }
    item.reversal.clone().or_else(|| {
        (item.risk == Some(RiskTier::Irreversible)).then_some(ReversalPlan {
            reversibility: Reversibility::Irreversible,
            how: None,
            until: None,
        })
    })
}

/// 戻しやすさの重さ。札の色と、確かめを重くするかを決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReversalTone {
    /// すぐ戻せる。
    Light,
    /// 期限までなら戻せる（期限の前）。
    Windowed,
    /// 戻せない。期限つきで期限を過ぎたものも含む。
    Heavy,
}

impl ReversalTone {
    /// 札の class。
    pub const fn class(self) -> &'static str {
        match self {
            ReversalTone::Light => "chip reversal",
            ReversalTone::Windowed => "chip reversal windowed",
            ReversalTone::Heavy => "chip reversal heavy",
        }
    }
}

/// 戻しやすさの重さ。`now` は今の時刻。
pub fn reversal_tone(plan: &ReversalPlan, now: Timestamp) -> ReversalTone {
    match plan.reversibility {
        Reversibility::Instant => ReversalTone::Light,
        Reversibility::Windowed if plan.until.is_some_and(|until| until > now) => {
            ReversalTone::Windowed
        }
        Reversibility::Windowed | Reversibility::Irreversible => ReversalTone::Heavy,
    }
}

/// 一覧の行と右の欄に出す、戻しやすさの札の文言。期限は `今日 18:00` の形（`offset_secs` は時間帯）。
pub fn reversal_badge(plan: &ReversalPlan, now: Timestamp, offset_secs: i64) -> String {
    match (plan.reversibility, plan.until) {
        (Reversibility::Instant, _) => "すぐ戻せる".to_owned(),
        (Reversibility::Windowed, Some(until)) if until > now => format!(
            "{} まで戻せる",
            crate::snooze::when_label(until, now, offset_secs)
        ),
        (Reversibility::Windowed, _) => "戻せる期限を過ぎた".to_owned(),
        (Reversibility::Irreversible, _) => "戻せない".to_owned(),
    }
}

/// main・費用・権限・公開にかかわる質問（`high_impact`、#829）に出す札の文言。おやすみモードの夜も、期限が
/// 来ても、Deck が代わりに答えないもの。ほかは出さない。
pub fn high_impact_badge(item: &AttentionItem) -> Option<&'static str> {
    (item.high_impact == Some(true)).then_some("main・費用・権限・公開にかかわる")
}

/// 戻し方の欄の名前。戻せない判断の `how` は、通したあとに傷を小さくする手。
pub fn reversal_how_label(plan: &ReversalPlan) -> &'static str {
    if plan.reversibility == Reversibility::Irreversible {
        "通したあとの手当て"
    } else {
        "戻し方"
    }
}

/// 選んだあと、もう一度押して決める（確かめを一段重くする）判断待ちか。戻せない判断と、戻せる期限を
/// 過ぎた判断。数秒の取り消しは、決めたあとも今までどおり付く。
pub fn needs_second_press(item: &AttentionItem, now: Timestamp) -> bool {
    reversal_of(item).is_some_and(|plan| reversal_tone(&plan, now) == ReversalTone::Heavy)
}

/// 選んだあとに出す、戻せないことの知らせ。
pub fn second_press_note(label: &str) -> String {
    format!("「{label}」は、通すと戻せません。")
}

/// 案を押したあとの選択。1つ選択は入れ替え、複数選択は足し引きする。
pub fn toggle(selected: &mut Vec<u32>, index: u32, multi: bool) {
    if !multi {
        *selected = vec![index];
    } else if let Some(at) = selected.iter().position(|&i| i == index) {
        selected.remove(at);
    } else {
        selected.push(index);
        selected.small_sort();
    }
}

/// 内容がすべて画面に出ているか。省略されていれば、取った全文が揃うまで許可できない。
pub fn can_allow(request: &PermissionRequest, full: Option<&str>) -> bool {
    request.truncation.is_none() || full.is_some_and(|full| request.is_full_input(full))
}

/// 権限の確認で出すボタン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionButtons {
    pub allow: bool,
    /// 断るボタンの文。
    pub deny: Option<&'static str>,
    /// 断る理由の欄。版を確かめる確認では、理由はエージェントに渡らないので出さない。
    pub reason: bool,
    /// 押せない答えがあるわけ。
    pub note: Option<&'static str>,
}

/// 版を確かめる確認（#90）では、サービスが選べると言った答えだけを出す。知らない名前の答えは出さない。
pub fn permission_buttons(request: &PermissionRequest) -> PermissionButtons {
    use deck_api::ApprovalChoice;
    let Some(offer) = &request.approval else {
        return PermissionButtons {
            allow: true,
            deny: Some("拒否"),
            reason: true,
            note: None,
        };
    };
    let allow = offer.offers(ApprovalChoice::AllowOnce);
    let deny = offer.refusal().map(|choice| match choice {
        ApprovalChoice::Cancel => "拒否して作業を止める",
        _ => "拒否",
    });
    PermissionButtons {
        allow,
        deny,
        reason: false,
        note: match (allow, deny) {
            (true, _) => None,
            (false, Some(_)) => {
                Some("この確認は、Deck からは許可できません。断ることだけできます。")
            }
            (false, None) => {
                Some("この確認には、この画面では答えられません。画面を新しくしてください。")
            }
        },
    }
}

/// 許可が後から選べるようになったカードで、「許可」を押せないままにする時間（ミリ秒）。
pub const LATE_ALLOW_MS: f64 = 1_000.0;

/// 許可できないと見せた確認と、その後に初めて許可できると見せた時刻（#90）。「拒否」のあった所に「許可」が来るので、
/// 「拒否」を押そうとしていた指やキーで許可しないよう、少しの間だけ押せなくする。
#[derive(Debug, Default)]
pub struct LateAllows(HashMap<AttentionId, Option<f64>>);

impl LateAllows {
    /// 確認を見せる。「許可」を押せるようになるまでの残り（ミリ秒）を返す。
    pub fn show(&mut self, id: &AttentionId, allow: bool, now_ms: f64) -> f64 {
        if !allow {
            self.0.insert(id.clone(), None);
            return 0.0;
        }
        let Some(since) = self.0.get_mut(id) else {
            return 0.0;
        };
        let since = *since.get_or_insert(now_ms);
        (since + LATE_ALLOW_MS - now_ms).clamp(0.0, LATE_ALLOW_MS)
    }
}

/// 修正して許可するときに、直し始める入力。JSON なら読みやすく整え、そうでなければそのまま。
pub fn editable_input(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| raw.to_owned()),
        Err(_) => raw.to_owned(),
    }
}

/// 直した入力を確かめ、送る形（詰めた JSON）にする。JSON のオブジェクトでなければ理由を返す。
pub fn edited_input(text: &str) -> Result<String, &'static str> {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value @ serde_json::Value::Object(_)) => Ok(value.to_string()),
        Ok(_) => Err("入力は { } で囲んだ JSON のオブジェクトにしてください。"),
        Err(_) => Err("JSON として読めません。括弧や引用符を確かめてください。"),
    }
}

/// 修正して選ぶときに、最初に選んでおく案。推奨の案、なければ最初の案。
pub fn edit_choice(item: &AttentionItem) -> u32 {
    item.recommended
        .filter(|&index| (index as usize) < item.options.len())
        .unwrap_or(0)
}

/// 修正して選んだ答え。直してほしいことが空なら `None`（送らない）。
pub fn edited_choice(index: u32, edits: &str) -> Option<AttentionAnswer> {
    let edits = edits.trim();
    (!edits.is_empty()).then(|| {
        AttentionAnswer::Choice(deck_api::ChoiceAnswer {
            indexes: vec![index],
            edits: Some(edits.to_owned()),
            reason: None,
        })
    })
}

/// 判断パケットの材料不足の印（#226）の文言。「材料不足：推しなし・前提なし」。欠けがなければ `None`。
pub fn missing_label(missing: &[deck_api::PacketGap]) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let names: Vec<&str> = missing.iter().map(|gap| gap.label()).collect();
    Some(format!("材料不足：{}", names.join("・")))
}

/// 欠けているもの1つで、頼んだ側に足してほしいもの（[`ask_back_text`] とカードの説明に使う）。
pub fn missing_need(gap: deck_api::PacketGap) -> &'static str {
    use deck_api::PacketGap;
    match gap {
        PacketGap::Options => "選べる案を2つ以上",
        PacketGap::Recommendation => "どれを推すかと、その理由",
        PacketGap::Premise => "決める根拠になる事実や、今の状態",
        PacketGap::Deadline => "いつまでに決める必要があるか（やり直せない判断なので）",
    }
}

/// 材料不足の判断待ちに、文章で答えて聞き返す文（#226）。答えの欄に入れるだけで、送るのは利用者。
/// 欠けがなければ `None`。
pub fn ask_back_text(missing: &[deck_api::PacketGap]) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let mut text = "決める材料が足りないので、次を足してもう一度聞いてください。".to_owned();
    for gap in missing {
        text.push_str("\n- ");
        text.push_str(missing_need(*gap));
    }
    Some(text)
}

/// 判断パケットの機械チェックの集計（#226）の1行。「材料不足：調べた 40 件のうち 9 件（22%）。
/// 推しなし 5・前提なし 3」。調べたものがなければ `None`。
pub fn packet_stats_line(stats: &deck_api::PacketStats) -> Option<String> {
    if stats.checked == 0 {
        return None;
    }
    let mut line = format!(
        "材料不足：調べた {} 件のうち {} 件",
        stats.checked, stats.incomplete
    );
    if let Some(percent) = stats.incomplete_percent {
        line.push_str(&format!("（{percent}%）"));
    }
    let gaps: Vec<String> = stats
        .gaps
        .iter()
        .filter(|g| g.count > 0)
        .map(|g| format!("{} {}", g.gap.label(), g.count))
        .collect();
    if !gaps.is_empty() {
        line.push('。');
        line.push_str(&gaps.join("・"));
    }
    Some(line)
}

/// 看板の上に出す注意の予算（#272）の1行。「判断待ち 3 件（いちばん古いのは 2時間前）・今日答えた 7 件」。
/// `oldest` はいちばん古い待ちを「2時間前」の形にしたもの。`answered_today` が読めなければ、その分を省く。
pub fn budget_line(open: usize, oldest: Option<&str>, answered_today: Option<u32>) -> String {
    let mut line = format!("判断待ち {open} 件");
    if open > 0
        && let Some(oldest) = oldest
    {
        line.push_str(&format!("（いちばん古いのは {oldest}）"));
    }
    if let Some(answered) = answered_today {
        line.push_str(&format!("・今日答えた {answered} 件"));
    }
    line
}

/// 注意の予算の1行のあとに出す、判断待ちが多いので新しい作業の始まりを止めている企画の1行（#272）。
pub fn held_line(name: &str, open: u32, limit: u32) -> String {
    format!("止めている：{name}（{open} 件/上限 {limit} 件。{limit} 件を下回れば戻ります）")
}

/// bot の書き込みの承認か。ツールの名前ではなく、Deck が付ける判断待ちの ID で見分ける。
pub fn is_bot_write(id: &deck_api::AttentionId) -> bool {
    id.0.starts_with("dot-write:")
}

/// 選んで進められない判断待ちに出す理由（#668）。
pub const ROLLBACK_BLOCKED_TEXT: &str = "戻し方がないので、このままでは進められません";

/// 選んで進められない判断待ちで、取り下げて戻し方を付けて聞き直してもらうボタンの文（#668）。
pub const ROLLBACK_DISMISS_LABEL: &str = "取り下げて聞き直す";

/// 選択肢で答えてもサービスが断る判断待ちか（#668）。戻し方のない戻せない判断
/// （[`AttentionItem::lacks_rollback`]）のうち、Deck 自身が中身を決めて出す承認（bot の書き込みと、
/// マージキューの採用）はサービスと同じく除く。ここで見落としても、断り（`rollback_needed`）が返れば
/// 同じ表示に切り替える（[`Hold::RollbackNeeded`]、[`needs_rollback`]）。
pub fn refuses_choice(item: &AttentionItem) -> bool {
    item.lacks_rollback()
        && !is_bot_write(&item.id)
        && !item.id.0.starts_with("merge-queue-promote:")
}

/// 選んで答えたら、戻し方がないので進められないと断られたか（`rollback_needed`、#668）。前の版の画面から
/// 答えたときなど、画面が [`refuses_choice`] を知らずに選ばせたときに返る。
pub fn needs_rollback(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(error) if error.hint == Some(ApiErrorHint::RollbackNeeded))
}

/// 確認の中身が変わったので、答え直してもらう断りか（`approval_validation_conflict` と
/// `fingerprint_mismatch`、#90）。自動では送り直さず、同じ答えをもう一度押しても新しい要求にする。
pub fn asks_fresh_answer(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(error) if error.asks_fresh_answer())
}

/// [`asks_fresh_answer`] のときに出す文。新しい中身は出来事のストリームで届き、行も作り直す（[`row_key`]）。
pub const FRESH_ANSWER_TEXT: &str =
    "確認の中身が変わったので、この答えは使っていません。新しい内容を見て、答え直してください。";
/// [`asks_fresh_answer`] で断られ、判断待ちがもう閉じていたときの文。
pub const CHANGED_THEN_CLOSED_TEXT: &str = "確認の中身が変わり、そのあと閉じました";

/// 答え直してもらう判断待ち（[`asks_fresh_answer`]）。遅れて着いた前の答えの断りで、新しい答えの欄に「答え直してください」を
/// 出さないよう、最後に送った答えの分だけを受け取る。
#[derive(Debug, Default)]
pub struct FreshAsks {
    asked: HashSet<AttentionId>,
    /// 返事を待っている、最後に送った答えの番号。
    last: HashMap<AttentionId, u64>,
    serial: u64,
}

impl FreshAsks {
    /// 答えを送り始めた。返事が来たら、返す番号を渡す。
    pub fn sending(&mut self, id: &AttentionId) -> u64 {
        self.asked.remove(id);
        self.serial += 1;
        self.last.insert(id.clone(), self.serial);
        self.serial
    }

    /// `serial` の返事が来た。その後に別の答えを送っているか、もう答え終えていれば `false`（この返事は古い）。
    pub fn replied(&mut self, id: &AttentionId, serial: u64) -> bool {
        let latest = self.last.get(id) == Some(&serial);
        if latest {
            self.last.remove(id);
        }
        latest
    }

    /// 答え直してもらう。
    pub fn ask(&mut self, id: &AttentionId) {
        self.asked.insert(id.clone());
    }

    /// 答えが通った。前に送った答えの返事は、もう待たない。
    pub fn answered(&mut self, id: &AttentionId) {
        self.asked.remove(id);
        self.last.remove(id);
    }

    pub fn asks(&self, id: &AttentionId) -> bool {
        self.asked.contains(id)
    }
}

/// 差分の見本の見出し。長くて切ったもの、一致をすべて置き換えるものはそう添える。
pub fn diff_head(diff: &deck_api::DiffPreview) -> String {
    let mut head = diff.path.clone();
    if diff.replace_all {
        head.push_str("（一致をすべて置き換え）");
    }
    if diff.cut {
        head.push_str("（長いので途中まで）");
    }
    head
}

/// 差分の見本を、消す行（`false`）と足す行（`true`）に分ける。
pub fn diff_lines(diff: &deck_api::DiffPreview) -> Vec<(bool, String)> {
    let removed = diff.before.lines().map(|line| (false, format!("- {line}")));
    let added = diff.after.lines().map(|line| (true, format!("+ {line}")));
    removed.chain(added).collect()
}

/// 送った回答と、その冪等性の鍵。同じ回答を送り直すときは同じ鍵を使い、二重に答えない。
pub type SentAnswer = RetryKey<AttentionAnswer>;

/// 1つ選択の判断待ちの、押してから送り終えるまでの状態。
///
/// ```text
/// Idle ─tap→ Held ─期限→ Sending ─→ Sent
///             │  ↑tap（ほかの肢に替える。時間は数え直す）
///             ├─undo→ Idle
///             └─close→ Closed（送らない）
/// Sending ─409→ Closed、400 など→ Rejected、ほかの失敗→ Failed ─retry→ Sending（同じ鍵）
///         └─つながらない→ Queued ─つながった→ Sending（同じ鍵、待った順に1つずつ）
/// ```
///
/// つながらずに送れなかった答えは `Queued`（オフラインの待ち行列、#219）に入れ、つながったら自動で
/// 送り直す。送る途中の答えとして保存するので、ページを開き直しても残る。
///
/// 一度でも送った答えのある判断待ちが閉じたときは、届いたかどうかを閉じた判断待ちの答えと比べて決め、
/// 分からなければ `Unknown` にする（[`Holds`]）。
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Hold {
    /// まだ押していない（取り消した）。
    #[default]
    Idle,
    /// 押した肢を端末で持っている。`due_ms`（`Date.now()` のミリ秒）に送る。その前なら取り消せる。
    Held { index: u32, due_ms: f64 },
    /// 送っている。もう取り消せない。
    Sending { index: u32 },
    /// サービスが受け取った。
    Sent { index: u32 },
    /// 送れなかった（サービスの中の失敗など）。判断待ちは開いたままなので、送り直せる。
    Failed { index: u32, reason: String },
    /// つながらずに送れなかった。つながったら自動で送り直す（オフラインの待ち行列）。
    Queued { index: u32 },
    /// サービスが受け付けなかった（400 など）。送り直しても同じなので、送り直さずに理由だけ出す。
    Rejected { index: u32, reason: String },
    /// 戻し方がないので選んで進められないと断られた（`rollback_needed`、#668）。肢は押せなくし、
    /// 取り下げて聞き直す道を出す。選んだ肢は使われていないので、選んでいない形で出す。
    RollbackNeeded { index: u32 },
    /// 送る前か送っている間に、判断待ちが閉じた（ほかで答えた・期限切れ・失効）。この答えは使われていない。
    Closed { index: u32 },
    /// 送った（が応答を受け取れなかった）答えのある判断待ちが閉じ、その答えが届いたか分からない。
    Unknown { index: u32 },
}

/// 送った結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// 判断待ちがもう閉じていた（409）。
    Closed,
    /// 要求を受け付けなかった（400 など）。送り直しても同じ。
    Rejected(String),
    /// 戻し方がないので選んで進められないと断られた（400 と `rollback_needed`）。
    RollbackNeeded,
    /// サービスの中の失敗など。同じ鍵で送り直せる。
    Failed(String),
    /// サービスに届かなかった（つながらない）。つながったら同じ鍵で送り直す。
    Offline,
}

impl Outcome {
    /// 応答から。409 は閉じていた、400・403・404 は受け付けなかった（送り直しても同じ）、ほかは送り直せる。
    pub fn of<T>(result: &Result<T, ClientError>) -> Self {
        let Err(failure) = result else {
            return Outcome::Sent;
        };
        match failure {
            ClientError::Api(error) if error.kind == ApiErrorKind::Conflict => Outcome::Closed,
            _ if needs_rollback(failure) => Outcome::RollbackNeeded,
            ClientError::Api(error)
                if matches!(
                    error.kind,
                    ApiErrorKind::Invalid | ApiErrorKind::Forbidden | ApiErrorKind::NotFound
                ) =>
            {
                Outcome::Rejected(failure.to_string())
            }
            ClientError::Offline(_) => Outcome::Offline,
            _ => Outcome::Failed(failure.to_string()),
        }
    }
}

impl Hold {
    /// 肢を押した。持っている間にほかの肢を押したら替え、時間を数え直す。持っている肢をもう一度押しても
    /// 時間は延ばさない。送っている・送った・閉じた・受け付けられなかったあとは何もしない（二重に答えない）。
    /// 持ち始めたら `true`。
    pub fn tap(&mut self, index: u32, now_ms: f64) -> bool {
        match self {
            Hold::Held { index: held, .. } if *held == index => false,
            Hold::Idle | Hold::Held { .. } | Hold::Failed { .. } | Hold::Queued { .. } => {
                *self = Hold::Held {
                    index,
                    due_ms: now_ms + UNDO_MS,
                };
                true
            }
            Hold::Sending { .. }
            | Hold::Sent { .. }
            | Hold::Rejected { .. }
            | Hold::RollbackNeeded { .. }
            | Hold::Closed { .. }
            | Hold::Unknown { .. } => false,
        }
    }

    /// 取り消す。持っている間だけ。取り消したら `true`。
    pub fn undo(&mut self) -> bool {
        let held = matches!(self, Hold::Held { .. });
        if held {
            *self = Hold::Idle;
        }
        held
    }

    /// 送るまでの残り（ミリ秒、0 以上）。持っていなければ `None`。
    pub fn remaining_ms(&self, now_ms: f64) -> Option<f64> {
        match self {
            Hold::Held { due_ms, .. } => Some((due_ms - now_ms).max(0.0)),
            _ => None,
        }
    }

    /// 期限が来ていれば送る側へ移し、送る肢を返す。
    pub fn take_due(&mut self, now_ms: f64) -> Option<u32> {
        match *self {
            Hold::Held { due_ms, .. } if now_ms >= due_ms => self.send_now(),
            _ => None,
        }
    }

    /// 期限を待たずに送る（「今すぐ送る」、画面が隠れたとき、送り直し）。送る肢を返す。
    pub fn send_now(&mut self) -> Option<u32> {
        match *self {
            Hold::Held { index, .. } | Hold::Failed { index, .. } | Hold::Queued { index } => {
                *self = Hold::Sending { index };
                Some(index)
            }
            _ => None,
        }
    }

    /// 送った結果を当てる。送っている間でなければ何もしない。
    pub fn finish(&mut self, outcome: Outcome) {
        let Hold::Sending { index } = *self else {
            return;
        };
        *self = match outcome {
            Outcome::Sent => Hold::Sent { index },
            Outcome::Closed => Hold::Closed { index },
            Outcome::Rejected(reason) => Hold::Rejected { index, reason },
            Outcome::RollbackNeeded => Hold::RollbackNeeded { index },
            Outcome::Failed(reason) => Hold::Failed { index, reason },
            Outcome::Offline => Hold::Queued { index },
        };
    }

    /// 判断待ちが閉じた（一覧から消えた）。持っていた答え・送れなかった答えは送らずに捨て、
    /// 捨てたことを知らせるため `Closed` にする。そうしたら `true`。送っている間は応答に任せる。
    pub fn close(&mut self) -> bool {
        match *self {
            Hold::Held { index, .. } | Hold::Failed { index, .. } | Hold::Queued { index } => {
                *self = Hold::Closed { index };
                true
            }
            _ => false,
        }
    }

    /// 選んだ肢（持っている・送っている・送った・送れなかった・閉じた・分からない）。進められないと
    /// 断られた肢は使われていないので、選んでいない扱いにする。
    pub fn chosen(&self) -> Option<u32> {
        match *self {
            Hold::Idle | Hold::RollbackNeeded { .. } => None,
            Hold::Held { index, .. }
            | Hold::Sending { index }
            | Hold::Sent { index }
            | Hold::Failed { index, .. }
            | Hold::Queued { index }
            | Hold::Rejected { index, .. }
            | Hold::Closed { index }
            | Hold::Unknown { index } => Some(index),
        }
    }

    /// 肢を押せないか。持っている間と、つながるのを待っている間は、ほかの肢に替えられるよう押せるままにする。
    pub fn locks_choices(&self) -> bool {
        !matches!(
            self,
            Hold::Idle | Hold::Held { .. } | Hold::Failed { .. } | Hold::Queued { .. }
        )
    }

    /// 文章の回答と取り下げを押せないか。選んだ答えと食い違う答えを同時に送らないようにする。
    /// 受け付けられなかった答えは使われていないので、ほかの答え方はできる。
    pub fn locks_other_answers(&self) -> bool {
        !matches!(
            self,
            Hold::Idle | Hold::Failed { .. } | Hold::Rejected { .. } | Hold::RollbackNeeded { .. }
        )
    }

    /// 戻し方がないので選んで進められないと断られたか（#668）。
    pub fn needs_rollback(&self) -> bool {
        matches!(self, Hold::RollbackNeeded { .. })
    }

    /// 送る答え。
    pub fn answer(index: u32) -> AttentionAnswer {
        AttentionAnswer::Choice(deck_api::ChoiceAnswer {
            indexes: vec![index],
            edits: None,
            reason: None,
        })
    }
}

/// 送る待ちの答え1つと、画面に出す言葉。
#[derive(Debug, Clone, PartialEq)]
pub struct HeldAnswer {
    pub hold: Hold,
    /// 押した肢の文（押した肢ごと）。
    labels: HashMap<u32, String>,
    /// 判断待ちの問い（閉じて一覧から消えたあとの知らせに出す）。
    pub ask: String,
    /// 送った答えの鍵（肢ごと）。送り直しや、ほかの肢から戻って送るときは同じ鍵で送り、二重に答えない。
    /// ここにある肢は、一度は送った（届いたかもしれない）。
    keys: HashMap<u32, IdempotencyKey>,
    /// 閉じた（`Closed`・`Unknown` になった）順。知らせを古いものから並べる。
    closed_seq: u64,
    /// `Unknown` の答えを、閉じた判断待ちの答えと比べたか。
    checked: bool,
    /// つながるのを待ち始めた（`Queued` になった）順。つながったら、この順に送る。
    queued_seq: u64,
}

impl HeldAnswer {
    /// 押した肢の文。
    pub fn label_of(&self, index: u32) -> String {
        self.labels.get(&index).cloned().unwrap_or_default()
    }

    /// 選んだ肢の文。
    pub fn label(&self) -> String {
        self.hold
            .chosen()
            .map(|index| self.label_of(index))
            .unwrap_or_default()
    }

    /// 一度でも送った答えがあるか（届いたかもしれない）。
    fn attempted(&self) -> bool {
        !self.keys.is_empty()
    }
}

/// 送る前に閉じた答えの知らせの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// 送っていない。
    NotSent,
    /// 届いたか分からない。
    Unknown,
}

/// 閉じた判断待ちの、知らせに出す答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: AttentionId,
    pub label: String,
    pub ask: String,
    pub dropped: Dropped,
}

/// 送る途中の答え（タブを閉じるまで保存し、ページを開き直したら同じ鍵で送り直す）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub id: AttentionId,
    pub index: u32,
    /// まだ一度も送っていなければ `None`（送るときに作る）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<IdempotencyKey>,
    pub label: String,
    pub ask: String,
}

/// 送る途中の答えを保存するキー（sessionStorage）。
pub const PENDING_KEY: &str = "deck-web.held-answers";

/// 保存する文字列。送る途中の答えがなければ `None`（保存を消す）。
pub fn encode_pending(pending: &[Pending]) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    serde_json::to_string(pending).ok()
}

/// 保存した文字列から読む。読めなければ空。
pub fn decode_pending(text: &str) -> Vec<Pending> {
    serde_json::from_str(text).unwrap_or_default()
}

/// 判断待ちごとの、1タップの答えの送る待ち。画面（パネル）ではなくアプリが持つので、画面を移っても残る。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Holds {
    items: HashMap<AttentionId, HeldAnswer>,
    /// 閉じた順の数え（[`HeldAnswer::closed_seq`]）。
    seq: u64,
}

impl Holds {
    pub fn get(&self, id: &AttentionId) -> Option<&HeldAnswer> {
        self.items.get(id)
    }

    /// 何も持っていないか。
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 肢を押した。持ち始めたら（替えたら）`true`。押せない状態（送った・閉じたなど）では、文も問いも変えない。
    pub fn tap(
        &mut self,
        id: &AttentionId,
        index: u32,
        label: String,
        ask: String,
        now_ms: f64,
    ) -> bool {
        let held = self.items.entry(id.clone()).or_insert_with(|| HeldAnswer {
            hold: Hold::Idle,
            labels: HashMap::new(),
            ask: String::new(),
            keys: HashMap::new(),
            closed_seq: 0,
            checked: false,
            queued_seq: 0,
        });
        let tapped = held.hold.tap(index, now_ms);
        if tapped {
            held.labels.insert(index, label);
            held.ask = ask;
        }
        tapped
    }

    /// 取り消す。取り消したら、一度も送っていなければ記録ごと消す（送った鍵は、戻って送るときのために残す）。
    pub fn undo(&mut self, id: &AttentionId) -> bool {
        let Some(held) = self.items.get_mut(id) else {
            return false;
        };
        let undone = held.hold.undo();
        if undone && !held.attempted() {
            self.items.remove(id);
        }
        undone
    }

    /// 送るまでの残り（ミリ秒）。持っていなければ `None`。
    pub fn remaining_ms(&self, id: &AttentionId, now_ms: f64) -> Option<f64> {
        self.items.get(id)?.hold.remaining_ms(now_ms)
    }

    /// 送る要求を作り、送っている印にする。`now` なら期限を待たない（今すぐ送る・送り直し・画面が隠れた）。
    /// 期限前か、送るものがなければ `None`。鍵は肢ごとに1つで、同じ肢は何度送っても同じ鍵になる。
    pub fn start_send(
        &mut self,
        id: &AttentionId,
        now_ms: f64,
        now: bool,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) -> Option<AnswerRequest> {
        let held = self.items.get_mut(id)?;
        let index = if now {
            held.hold.send_now()
        } else {
            held.hold.take_due(now_ms)
        }?;
        let idempotency_key = held.keys.entry(index).or_insert_with(new_key).clone();
        Some(AnswerRequest {
            answer: Hold::answer(index),
            idempotency_key,
            approval: None,
        })
    }

    /// 送った結果を当てる。409 でも、ほかの肢を前に送っていれば、そちらが届いたかもしれないので `Unknown`。
    pub fn finish(&mut self, id: &AttentionId, outcome: Outcome) {
        let Some(held) = self.items.get_mut(id) else {
            return;
        };
        held.hold.finish(outcome);
        if matches!(held.hold, Hold::Queued { .. }) {
            self.seq += 1;
            held.queued_seq = self.seq;
        }
        if let Hold::Closed { index } = held.hold {
            // この肢の鍵は、届いていれば同じ応答が返るので、409 なら届いていない。
            if held.keys.keys().any(|&other| other != index) {
                held.hold = Hold::Unknown { index };
                held.checked = false;
            }
            self.seq += 1;
            held.closed_seq = self.seq;
        }
    }

    /// `open` が `false` を返した判断待ち（閉じたもの）の答えを片付ける。
    /// 持っていた答え・送れなかった答えは送らずに「閉じた」にし（知らせに出す）、一度でも送った答えが
    /// あれば「分からない」にする（閉じた判断待ちの答えと比べて決める、[`Holds::settle`]）。
    /// 送り終えた・受け付けられなかった記録は消し、送っている間は応答に任せる。何か変えたら `true`。
    pub fn close_missing(&mut self, open: impl Fn(&AttentionId) -> bool) -> bool {
        let mut changed = false;
        let mut seq = self.seq;
        self.items.retain(|id, held| {
            if open(id) {
                return true;
            }
            let attempted = held.attempted();
            let closed = if held.hold.close() {
                true
            } else if held.hold == Hold::Idle
                && let Some(&index) = held.keys.keys().min()
            {
                // 送れなかった答えを取り消したあとに閉じた。送った答えが届いたかもしれない。
                held.hold = Hold::Closed { index };
                true
            } else {
                false
            };
            if closed {
                changed = true;
                seq += 1;
                held.closed_seq = seq;
                if attempted && let Hold::Closed { index } = held.hold {
                    held.hold = Hold::Unknown { index };
                    held.checked = false;
                }
            }
            let keep = matches!(
                held.hold,
                Hold::Sending { .. } | Hold::Closed { .. } | Hold::Unknown { .. }
            );
            changed |= !keep;
            keep
        });
        self.seq = seq;
        changed
    }

    /// まだ確かめていない「分からない」答えがあれば、確かめた印を付けて `true`（閉じた判断待ちを取りに行く）。
    pub fn take_unchecked(&mut self) -> bool {
        let mut any = false;
        for held in self.items.values_mut() {
            if matches!(held.hold, Hold::Unknown { .. }) && !held.checked {
                held.checked = true;
                any = true;
            }
        }
        any
    }

    /// 「分からない」答えを、閉じた判断待ち（`GET /v2/attention/resolved`）の答えと比べて決める。
    /// 送った肢のどれかで答えてあれば届いた（記録を消し、知らせない）。ほかの答えか取り下げなら、この答えは
    /// 使われていないので「送っていない」。一覧に見つからなければ「分からない」のまま。何か変えたら `true`。
    pub fn settle(&mut self, resolved: &[AttentionItem]) -> bool {
        let mut changed = false;
        self.items.retain(|id, held| {
            let Hold::Unknown { index } = held.hold else {
                return true;
            };
            let Some(item) = resolved.iter().find(|item| &item.id == id) else {
                return true;
            };
            changed = true;
            let arrived = match &item.answer {
                Some(AttentionAnswer::Choice(choice)) => match choice.indexes.as_slice() {
                    [chosen] => held.keys.contains_key(chosen),
                    _ => false,
                },
                _ => false,
            };
            if arrived {
                return false;
            }
            held.hold = Hold::Closed { index };
            true
        });
        changed
    }

    /// 閉じて送らなかった答えと、届いたか分からない答え（知らせに出す）。閉じたのが古いものから。
    pub fn notices(&self) -> Vec<Notice> {
        let mut notices: Vec<_> = self
            .items
            .iter()
            .filter_map(|(id, held)| {
                let dropped = match held.hold {
                    Hold::Closed { .. } => Dropped::NotSent,
                    Hold::Unknown { .. } => Dropped::Unknown,
                    _ => return None,
                };
                Some((
                    held.closed_seq,
                    Notice {
                        id: id.clone(),
                        label: held.label(),
                        ask: held.ask.clone(),
                        dropped,
                    },
                ))
            })
            .collect();
        notices.small_sort_by_key(|(seq, _)| *seq);
        notices.into_iter().map(|(_, notice)| notice).collect()
    }

    /// 閉じた答えの知らせを消す。
    pub fn dismiss(&mut self, id: &AttentionId) {
        if self
            .items
            .get(id)
            .is_some_and(|held| matches!(held.hold, Hold::Closed { .. } | Hold::Unknown { .. }))
        {
            self.items.remove(id);
        }
    }

    /// 文章・取り下げなど、ほかの答え方で答え終えた。送れなかった・受け付けられなかった1タップの答えは
    /// 使われていないので忘れる（閉じたあとに「送っていない」と知らせない）。
    pub fn forget(&mut self, id: &AttentionId) -> bool {
        let forget = self.items.get(id).is_some_and(|held| {
            matches!(
                held.hold,
                Hold::Idle
                    | Hold::Failed { .. }
                    | Hold::Rejected { .. }
                    | Hold::RollbackNeeded { .. }
            )
        });
        if forget {
            self.items.remove(id);
        }
        forget
    }

    /// 持っている答えの判断待ち（画面が隠れるときに、まとめて送る）。送れなかった答えは、利用者が
    /// 「もう一度送る」を選ぶまで送らない。
    pub fn held(&self) -> Vec<AttentionId> {
        let mut ids: Vec<_> = self
            .items
            .iter()
            .filter(|(_, held)| matches!(held.hold, Hold::Held { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        ids.small_sort();
        ids
    }

    /// 送る途中の答え（持っている・送っている）。保存して、ページを開き直したら送り直す。
    pub fn pending(&self) -> Vec<Pending> {
        let mut pending: Vec<_> = self
            .items
            .iter()
            .filter_map(|(id, held)| {
                let (Hold::Held { index, .. } | Hold::Sending { index } | Hold::Queued { index }) =
                    held.hold
                else {
                    return None;
                };
                let order = (held.queued_seq == 0, held.queued_seq);
                Some((
                    order,
                    Pending {
                        id: id.clone(),
                        index,
                        key: held.keys.get(&index).cloned(),
                        label: held.label_of(index),
                        ask: held.ask.clone(),
                    },
                ))
            })
            .collect();
        // つながるのを待っている答えを待った順に先に並べる（開き直したページはこの順に送る）。
        pending
            .small_sort_by(|(a_order, a), (b_order, b)| a_order.cmp(b_order).then(a.id.cmp(&b.id)));
        pending.into_iter().map(|(_, pending)| pending).collect()
    }

    /// 保存してあった送る途中の答えを、すぐ送る持ち方で戻す。もう持っている判断待ちは飛ばす。
    /// 戻した判断待ちを返す（呼び出し側がすぐ送る。鍵は保存した鍵を使う）。
    pub fn restore(&mut self, pending: Vec<Pending>) -> Vec<AttentionId> {
        let mut restored = Vec::new();
        for entry in pending {
            if self.items.contains_key(&entry.id) {
                continue;
            }
            restored.push(entry.id.clone());
            self.items.insert(
                entry.id,
                HeldAnswer {
                    hold: Hold::Held {
                        index: entry.index,
                        due_ms: 0.0,
                    },
                    labels: HashMap::from([(entry.index, entry.label)]),
                    ask: entry.ask,
                    keys: entry
                        .key
                        .map(|key| HashMap::from([(entry.index, key)]))
                        .unwrap_or_default(),
                    closed_seq: 0,
                    checked: false,
                    queued_seq: 0,
                },
            );
        }
        restored
    }

    /// つながるのを待っている答えの判断待ち。待ち始めた順（つながったら、この順に1つずつ送る）。
    pub fn queued(&self) -> Vec<AttentionId> {
        let mut queued: Vec<_> = self
            .items
            .iter()
            .filter(|(_, held)| matches!(held.hold, Hold::Queued { .. }))
            .map(|(id, held)| (held.queued_seq, id.clone()))
            .collect();
        queued.small_sort();
        queued.into_iter().map(|(_, id)| id).collect()
    }
}

/// 一覧・合流・読み上げの行に、判断待ちのライブの問い・答えを出してよいか。正式パックの対象
/// （`display.explained` が `Some(true)`）でないものだけ。印がない行と、`display` がない行（前の版の
/// サービス）は対象外とみなし、従来どおり出す。対象の行は、開いたときのカードが提示版から描く。
///
/// 一覧の1タップの権限の操作（`kind == Permission`）は、これとは別に「権限の確認で要求つき」だけに出す。
pub fn shows_live_question(item: &AttentionItem) -> bool {
    !item
        .display
        .as_ref()
        .is_some_and(|display| display.explained == Some(true))
}

/// 版を確かめて答える確認の、世代・指紋・選べる答え。
type ApprovalVersion = (String, String, Vec<String>);

/// 判断待ちの行を並べるときのキー。`<For>` は同じキーの行を作り直さず、行は作ったときの判断待ちを持ち続ける
/// ので、ID だけでは正式パックの印や、版を確かめて答える確認（#90）の中身が変わっても前の表示が残る。古い中身を
/// 見て答えさせないよう、その2つでだけ作り直す。版が同じまま選べる答えだけが減ることもあるので、それも見る。
/// 書きかけの答えを消さないよう、行が変わる項目はほかに足さない。
pub fn row_key(item: &AttentionItem) -> (AttentionId, bool, Option<ApprovalVersion>) {
    let version = item
        .permission
        .as_ref()
        .and_then(|request| request.approval.as_ref())
        .map(|offer| {
            (
                offer.generation.clone(),
                offer.fingerprint.clone(),
                offer.choices.clone(),
            )
        });
    (item.id.clone(), shows_live_question(item), version)
}

/// 一覧・合流・読み上げの1行の名前。ライブの問いを出してよい行は問い（`display.title`、なければ `ask`）、
/// 正式対象の行は種類と出所・経過だけの識別用。`detail` は出所（`・企画 #番号`）か経過の文字で、空でもよい。
pub fn row_label(item: &AttentionItem, detail: &str, max: usize) -> String {
    let shown = item.display.as_ref();
    if shows_live_question(item) {
        let title = shown.map_or(item.ask.as_str(), |d| d.title.as_str());
        return plain_line(title, max);
    }
    let kind = shown
        .map(|d| d.kind_label.as_str())
        .filter(|k| !k.is_empty())
        .unwrap_or("判断待ち");
    format!("{kind}{detail}")
}

/// 問いをそのままの形で使う所（検索のパレット、bot の報告、[`crate::cards::project_attention`]）の1行。
/// ライブの問いを出してよい行は問い（`ask`）を縮めずに、正式対象の行は [`row_label`] と同じ識別用の名前を返す。
pub fn ask_or_label(item: &AttentionItem, detail: &str) -> String {
    if shows_live_question(item) {
        item.ask.clone()
    } else {
        row_label(item, detail, 0)
    }
}

/// 一覧の開いた行（`OpenRow`）に出す項目。ライブの問いを出してよい行（[`shows_live_question`]）だけが持つ。
/// 正式パックの対象の行は、どれも空で、種類・出所・経過の識別用だけを描く。view はこの結果だけを描く。
#[derive(Debug, Clone, PartialEq)]
pub struct OpenRowFields {
    /// 問い（1行に縮めたもの）。
    pub ask: Option<String>,
    /// 推奨の案。
    pub recommendation: Option<String>,
    /// 期限の札（文字と近さ）。
    pub deadline: Option<(String, crate::snooze::Urgency)>,
    /// 戻しやすさ。
    pub reversal: Option<ReversalPlan>,
    /// main・費用・権限・公開にかかわることの札の文字。
    pub high_impact: Option<&'static str>,
    /// 材料不足の札の文字。
    pub missing: Option<String>,
}

/// [`OpenRowFields`] を選ぶ。`now`・`offset_secs` は期限の札の文字に使う。
pub fn open_row_fields(
    item: &AttentionItem,
    now: Timestamp,
    offset_secs: i64,
    ask_max: usize,
) -> OpenRowFields {
    if !shows_live_question(item) {
        return OpenRowFields {
            ask: None,
            recommendation: None,
            deadline: None,
            reversal: None,
            high_impact: None,
            missing: None,
        };
    }
    let shown = item.display.as_ref();
    OpenRowFields {
        ask: Some(plain_line(
            shown.map_or(item.ask.as_str(), |d| d.title.as_str()),
            ask_max,
        )),
        recommendation: shown.and_then(|d| d.recommendation.clone()),
        deadline: crate::snooze::deadline_badge(item, now, offset_secs),
        reversal: reversal_of(item),
        high_impact: high_impact_badge(item),
        missing: shown.and_then(|d| missing_label(&d.missing)),
    }
}

/// 一番上の帯の1件で、回答の欄の上に出す項目。正式パックの対象は、どちらも空（すぐ下の回答の欄が、見せた版の
/// 問いと足りない材料を描くので、重ねて出さない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandFields {
    /// 問い（`display.title`、なければ `ask`）。
    pub ask: Option<String>,
    /// 材料不足の札の文字。
    pub missing: Option<String>,
}

/// [`BandFields`] を選ぶ。
pub fn band_fields(item: &AttentionItem) -> BandFields {
    if !shows_live_question(item) {
        return BandFields {
            ask: None,
            missing: None,
        };
    }
    let shown = item.display.as_ref();
    BandFields {
        ask: Some(shown.map_or(item.ask.clone(), |d| d.title.clone())),
        missing: shown.and_then(|d| missing_label(&d.missing)),
    }
}

/// セッションの画面の「答えを待っているもの」に出す項目。正式パックの対象は、どれも空（種類の札と判断待ちの
/// 画面への案内だけにし、問いと選択肢は開いたカードが見せた版から描く）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingFields {
    /// 問い。
    pub ask: Option<String>,
    /// 選択肢の1行。
    pub options: Option<String>,
}

/// [`WaitingFields`] を選ぶ。
pub fn waiting_fields(item: &AttentionItem) -> WaitingFields {
    if !shows_live_question(item) {
        return WaitingFields {
            ask: None,
            options: None,
        };
    }
    WaitingFields {
        ask: Some(item.ask.clone()),
        options: (!item.options.is_empty()).then(|| format!("選択肢：{}", item.options.join("／"))),
    }
}

/// 一覧の片付いた行（`ResolvedRow`）に出す項目。正式パックの対象だった行は、どちらも空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRowFields {
    /// 問い。
    pub ask: Option<String>,
    /// 答えの要約。
    pub answer: Option<String>,
}

/// [`ResolvedRowFields`] を選ぶ。
pub fn resolved_row_fields(item: &AttentionItem) -> ResolvedRowFields {
    if !shows_live_question(item) {
        return ResolvedRowFields {
            ask: None,
            answer: None,
        };
    }
    let shown = item.display.as_ref();
    ResolvedRowFields {
        ask: Some(shown.map_or(item.ask.clone(), |d| d.title.clone())),
        answer: shown.and_then(|d| d.answer_summary.clone()),
    }
}

/// Markdown の問いを、記号（``` や `、箇条書きの印、強調の * など）を外した1行の文にする。
/// 一覧の行や知らせのように、Markdown を描かない狭い所に出す。コードの囲みは中身を空白でつなぐ。
/// `max` 文字を超えたら切って「…」を付ける。
pub fn plain_line(markdown: &str, max: usize) -> String {
    let mut text = String::new();
    for block in crate::markdown::parse(markdown) {
        push_block(&mut text, &block);
    }
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = joined.chars().take(max).collect();
    if joined.chars().count() > max {
        short.push('…');
    }
    short
}

fn push_block(out: &mut String, block: &crate::markdown::Block) {
    use crate::markdown::Block;
    match block {
        Block::Paragraph(inlines) | Block::Heading(_, inlines) => push_inlines(out, inlines),
        Block::Quote(blocks) => blocks.iter().for_each(|b| push_block(out, b)),
        Block::List { items, .. } => items
            .iter()
            .flat_map(|item| &item.blocks)
            .for_each(|b| push_block(out, b)),
        Block::Code { body, .. } => out.push_str(body),
        Block::Table { head, rows, .. } => head
            .iter()
            .chain(rows.iter().flatten())
            .for_each(|cell| push_inlines(out, cell)),
        Block::Rule => {}
    }
    out.push(' ');
}

fn push_inlines(out: &mut String, inlines: &[crate::markdown::Inline]) {
    use crate::markdown::Inline;
    for inline in inlines {
        match inline {
            Inline::Text(text) | Inline::Code(text) => out.push_str(text),
            Inline::Break => out.push(' '),
            Inline::Emphasis(children)
            | Inline::Strong(children)
            | Inline::Strike(children)
            | Inline::Link { children, .. } => push_inlines(out, children),
        }
    }
}

/// 文を、知らせに出せる長さの1行にする。最初の空でない行を `max` 文字までにし、切ったら「…」を付ける。
pub fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut short: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        short.push('…');
    }
    short
}

/// 答えを送り終えたことを伝える知らせの文。答えた判断待ちは一覧から消えるので、何に何と答えたかを残す。
/// `summary` はサービスが閉じた判断待ちに付ける答えの要約（[`deck_api::AttentionDisplay::answer_summary`]）。
pub fn receipt_text(ask: &str, summary: Option<&str>) -> String {
    match summary.map(|s| one_line(s, RECEIPT_SUMMARY_CHARS)) {
        Some(summary) if !summary.is_empty() => {
            format!("「{ask}」に回答しました（{summary}）。")
        }
        _ => format!("「{ask}」に回答しました。"),
    }
}

/// 答えを送れなかった（送っている間に判断待ちが閉じた）ことを伝える知らせの文。
pub fn receipt_failed_text(ask: &str, message: &str) -> String {
    format!("「{ask}」への答えは届いていません：{message}")
}

/// 閉じた判断待ちの札。済んだことを、暗くする代わりに言葉で出す。`ok` は利用者（か設定）が答えたもの。Codex に届いて
/// いないか、分からない答え（#90）は、答えていても済んだ色にしない。
pub fn resolved_label(item: &AttentionItem) -> (&'static str, bool) {
    match (item.resolution, item.status) {
        (Some(AttentionResolution::Superseded), _) => ("失効", false),
        (Some(AttentionResolution::Expired), _) => ("期限切れ", false),
        _ if item.is_by_policy() => ("自動で回答", true),
        (None, AttentionStatus::Dismissed) => ("取り下げ", false),
        _ => ("回答済み", delivery::sent(item) == delivery::Sent::Done),
    }
}

/// 回答の知らせに出す、答えの要約の長さの上限（文字）。
const RECEIPT_SUMMARY_CHARS: usize = 40;

#[cfg(test)]
mod tests {
    #[test]
    fn budget_line_reads_naturally() {
        assert_eq!(
            super::budget_line(3, Some("2時間前"), Some(7)),
            "判断待ち 3 件（いちばん古いのは 2時間前）・今日答えた 7 件"
        );
        assert_eq!(
            super::budget_line(0, None, Some(4)),
            "判断待ち 0 件・今日答えた 4 件"
        );
        assert_eq!(
            super::budget_line(1, Some("たった今"), None),
            "判断待ち 1 件（いちばん古いのは たった今）"
        );
    }

    #[test]
    fn held_line_names_the_way_back() {
        assert_eq!(
            super::held_line("Deck", 12, 10),
            "止めている：Deck（12 件/上限 10 件。10 件を下回れば戻ります）"
        );
    }

    #[test]
    fn asking_back_lists_what_to_add() {
        use deck_api::PacketGap;
        assert_eq!(super::ask_back_text(&[]), None);
        assert_eq!(
            super::ask_back_text(&[PacketGap::Recommendation, PacketGap::Premise]).as_deref(),
            Some(
                "決める材料が足りないので、次を足してもう一度聞いてください。\n- どれを推すかと、その理由\n- 決める根拠になる事実や、今の状態"
            )
        );
    }

    #[test]
    fn packet_stats_read_as_one_line() {
        use deck_api::{PacketGap, PacketGapCount, PacketStats};
        assert_eq!(super::packet_stats_line(&PacketStats::default()), None);
        let stats = PacketStats {
            checked: 40,
            incomplete: 9,
            incomplete_percent: Some(22),
            gaps: vec![
                PacketGapCount {
                    gap: PacketGap::Options,
                    count: 0,
                },
                PacketGapCount {
                    gap: PacketGap::Recommendation,
                    count: 5,
                },
                PacketGapCount {
                    gap: PacketGap::Premise,
                    count: 3,
                },
            ],
        };
        assert_eq!(
            super::packet_stats_line(&stats).as_deref(),
            Some("材料不足：調べた 40 件のうち 9 件（22%）。推しなし 5・前提なし 3")
        );
        let clean = PacketStats {
            checked: 4,
            incomplete: 0,
            incomplete_percent: Some(0),
            gaps: Vec::new(),
        };
        assert_eq!(
            super::packet_stats_line(&clean).as_deref(),
            Some("材料不足：調べた 4 件のうち 0 件（0%）")
        );
    }

    #[test]
    fn missing_label_lists_each_gap() {
        use deck_api::PacketGap;
        assert_eq!(super::missing_label(&[]), None);
        assert_eq!(
            super::missing_label(&[PacketGap::Recommendation, PacketGap::Premise]).as_deref(),
            Some("材料不足：推しなし・前提なし")
        );
    }

    use deck_api::Truncation;

    use super::*;

    fn item(options: &[&str], multi: bool, recommended: Option<u32>) -> AttentionItem {
        serde_json::from_value(serde_json::json!({
            "id": "a1",
            "kind": "decision",
            "status": "open",
            "ask": "どれにしますか",
            "options": options,
            "multi_select": multi,
            "recommended": recommended,
            "created_at": "2026-12-11T00:00:00Z",
            "display": {
                "kind_label": "決めてほしいこと",
                "title": "どれにしますか",
                "can_remember": false,
                "one_tap": !multi && !options.is_empty(),
            },
        }))
        .unwrap()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn with_reversal(reversal: serde_json::Value) -> AttentionItem {
        let mut item = item(&["A", "B"], false, Some(0));
        item.reversal = Some(serde_json::from_value(reversal).unwrap());
        item
    }

    #[test]
    fn 戻しやすさの札と重さ() {
        let now = at(1_800_000_000);
        let jst = 9 * 3_600;
        let instant = with_reversal(serde_json::json!({ "reversibility": "instant" }));
        let plan = reversal_of(&instant).unwrap();
        assert_eq!(reversal_badge(&plan, now, jst), "すぐ戻せる");
        assert_eq!(reversal_tone(&plan, now), ReversalTone::Light);
        assert!(!needs_second_press(&instant, now));

        let until = now.unix_secs() + 3_600;
        let windowed = with_reversal(serde_json::json!({
            "reversibility": "windowed",
            "how": "古い版に戻す",
            "until": Timestamp::from_unix_secs(until).unwrap(),
        }));
        let plan = reversal_of(&windowed).unwrap();
        assert!(reversal_badge(&plan, now, jst).ends_with(" まで戻せる"));
        assert_eq!(reversal_tone(&plan, now), ReversalTone::Windowed);
        assert_eq!(reversal_how_label(&plan), "戻し方");
        assert!(!needs_second_press(&windowed, now));
        // 期限を過ぎたら、戻せない判断と同じく重くする
        let later = at(until + 1);
        assert_eq!(reversal_badge(&plan, later, jst), "戻せる期限を過ぎた");
        assert!(needs_second_press(&windowed, later));

        let gone = with_reversal(serde_json::json!({
            "reversibility": "irreversible",
            "how": "相手に訂正を送る",
        }));
        let plan = reversal_of(&gone).unwrap();
        assert_eq!(reversal_badge(&plan, now, jst), "戻せない");
        assert_eq!(reversal_tone(&plan, now).class(), "chip reversal heavy");
        assert_eq!(reversal_how_label(&plan), "通したあとの手当て");
        assert!(needs_second_press(&gone, now));
    }

    #[test]
    fn 戻しやすさがない判断待ちは印から読む() {
        let now = at(1_800_000_000);
        let mut old = item(&["A", "B"], false, None);
        assert!(reversal_of(&old).is_none());
        assert!(!needs_second_press(&old, now));
        old.risk = Some(RiskTier::Irreversible);
        assert!(needs_second_press(&old, now));
        assert!(reversal_of(&old).unwrap().how.is_none());
        // 権限の確認の段階は操作のもので、判断の戻しやすさではない
        old.kind = AttentionKind::Permission;
        assert!(reversal_of(&old).is_none());
    }

    fn resolved(id: &str, answer: AttentionAnswer) -> AttentionItem {
        let mut item = item(&["A", "B", "C"], false, None);
        item.id = AttentionId(id.into());
        item.status = deck_api::AttentionStatus::Answered;
        item.answer = Some(answer);
        item
    }

    fn api_error(kind: ApiErrorKind) -> ClientError {
        ClientError::Api(deck_api::ApiError {
            hint: None,
            kind,
            message: "失敗".into(),
            approval_kind: None,
        })
    }

    fn keys() -> impl FnMut() -> IdempotencyKey {
        let mut count = 0;
        move || {
            count += 1;
            IdempotencyKey(format!("k{count}"))
        }
    }

    fn conflict() -> ClientError {
        api_error(ApiErrorKind::Conflict)
    }

    #[test]
    fn receipt_says_what_was_answered() {
        assert_eq!(
            receipt_text("どれにしますか", Some("A、B")),
            "「どれにしますか」に回答しました（A、B）。"
        );
        // 要約がない（古いサービス）・空のときは、答えたことだけを言う。
        assert_eq!(
            receipt_text("どれにしますか", None),
            "「どれにしますか」に回答しました。"
        );
        assert_eq!(
            receipt_text("どれにしますか", Some("  \n")),
            "「どれにしますか」に回答しました。"
        );
        // 文章の答えは長いので、最初の行を切って出す。
        let long = format!("{}\n2行目", "あ".repeat(50));
        assert_eq!(
            receipt_text("問い", Some(&long)),
            format!("「問い」に回答しました（{}…）。", "あ".repeat(40))
        );
        assert_eq!(
            receipt_failed_text("問い", "もう閉じています"),
            "「問い」への答えは届いていません：もう閉じています"
        );
    }

    #[test]
    fn resolved_label_says_how_it_closed() {
        let mut closed = item(&["A"], false, None);
        closed.status = AttentionStatus::Answered;
        assert_eq!(resolved_label(&closed), ("回答済み", true));
        closed.by_policy = Some(true);
        assert_eq!(resolved_label(&closed), ("自動で回答", true));
        closed.by_policy = None;
        closed.resolution = Some(AttentionResolution::Expired);
        assert_eq!(resolved_label(&closed), ("期限切れ", false));
        closed.status = AttentionStatus::Dismissed;
        closed.resolution = Some(AttentionResolution::Superseded);
        assert_eq!(resolved_label(&closed), ("失効", false));
        closed.resolution = None;
        assert_eq!(resolved_label(&closed), ("取り下げ", false));

        // Codex に渡ったと分かるまで、済んだ色にしない。
        closed.status = AttentionStatus::Answered;
        for (state, ok) in [
            ("pending", false),
            ("written", true),
            ("not_sent", false),
            ("unknown", false),
        ] {
            closed.permission = serde_json::from_value(serde_json::json!({
                "request_id": "r", "tool_name": "commandExecution", "input_preview": "ls",
                "approval": { "generation": "g", "fingerprint": "f", "choices": ["deny"],
                    "delivery": { "state": state } },
            }))
            .unwrap();
            assert_eq!(resolved_label(&closed), ("回答済み", ok), "{state}");
        }
    }

    #[test]
    fn plain_line_drops_the_markdown_marks() {
        let ask = "次を実行してよいですか？\n\n```bash\ngit pull\ncargo test\n```\n\n- **速い**方\n- `--release` で";
        assert_eq!(
            plain_line(ask, 100),
            "次を実行してよいですか？ git pull cargo test 速い方 --release で"
        );
        assert_eq!(plain_line(ask, 5), "次を実行し…");
        // HTML は文字のまま（描かないので害はない）。空の問いは空。
        assert_eq!(plain_line("<b>x</b>", 20), "<b>x</b>");
        assert_eq!(plain_line("", 20), "");
    }

    #[test]
    fn one_line_takes_the_first_non_empty_line() {
        assert_eq!(one_line("\n  一行目 \n二行目", 10), "一行目");
        assert_eq!(one_line("abcdef", 3), "abc…");
        assert_eq!(one_line("", 3), "");
    }

    #[test]
    fn the_recommended_option_is_only_preselected_for_multi_select() {
        assert!(answers_in_one_tap(&item(&["A", "B"], false, Some(1))));
        assert_eq!(
            initial_selection(&item(&["A", "B"], false, Some(1))),
            [0_u32; 0]
        );
        assert!(!answers_in_one_tap(&item(&["A", "B"], true, Some(1))));
        assert_eq!(initial_selection(&item(&["A", "B"], true, Some(1))), [1]);
        // 選択肢のない判断待ちは文章で答える。
        assert!(!answers_in_one_tap(&item(&[], false, None)));
    }

    #[test]
    fn one_tap_needs_the_service_flag_and_never_applies_to_permissions() {
        let mut one = item(&["A", "B"], false, None);
        assert!(answers_in_one_tap(&one));
        // 「使っていいよ」の頼み（dot-go:）など、サービスが1タップにしないものは確かめてから送る。
        let mut go_ahead = one.clone();
        go_ahead.id = AttentionId("dot-go:c1:1-2".into());
        go_ahead.display.as_mut().unwrap().one_tap = false;
        assert!(!answers_in_one_tap(&go_ahead));
        // 印のない前の版のサービスも、確かめてから送る。
        let mut old = one.clone();
        old.display = None;
        assert!(!answers_in_one_tap(&old));
        // 印があっても、権限の確認は1タップにしない。
        one.kind = AttentionKind::Permission;
        assert!(!answers_in_one_tap(&one));
        let mut with_permission = item(&["A", "B"], false, None);
        with_permission.permission = Some(PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: "ls".into(),
            truncation: None,
            blocked_path: None,
            cwd: None,
            approval: None,
        });
        assert!(!answers_in_one_tap(&with_permission));
    }

    /// 正式対象の印（`display.explained`）を付けた判断待ち。
    fn explained(mut item: AttentionItem) -> AttentionItem {
        item.display.as_mut().unwrap().explained = Some(true);
        item
    }

    #[test]
    fn an_ordinary_row_shows_its_live_question_as_before() {
        let decision = item(&["A", "B"], false, Some(0));
        // 印のない普通の質問は、従来どおりライブの問いを出す。
        assert!(shows_live_question(&decision));
        assert_eq!(row_label(&decision, "・企画 #3", 40), "どれにしますか");
        // 印のない前の版のサービス（`display` がない）も、対象外として問い（`ask`）を出す。
        let mut old = decision.clone();
        old.display = None;
        assert!(shows_live_question(&old));
        assert_eq!(row_label(&old, "", 40), "どれにしますか");
        // 印が `false` でも対象外。
        let mut off = decision.clone();
        off.display.as_mut().unwrap().explained = Some(false);
        assert!(shows_live_question(&off));
    }

    #[test]
    fn a_row_key_changes_with_the_version_of_an_approval() {
        let versioned = |generation: &str, fingerprint: &str, choices: &[&str]| {
            let mut item = item(&[], false, None);
            item.permission = Some(PermissionRequest {
                request_id: "r".into(),
                tool_name: "Bash".into(),
                tool_use_id: None,
                block_id: None,
                input_preview: "ls".into(),
                truncation: None,
                blocked_path: None,
                cwd: None,
                approval: Some(deck_api::ApprovalOffer {
                    generation: generation.into(),
                    fingerprint: fingerprint.into(),
                    choices: choices.iter().map(|c| (*c).into()).collect(),
                    delivery: None,
                }),
            });
            row_key(&item)
        };
        let first = versioned("g1", "f1", &["allow_once", "deny"]);
        assert_eq!(first, versioned("g1", "f1", &["allow_once", "deny"]));
        assert_ne!(first, versioned("g1", "f2", &["allow_once", "deny"]));
        assert_ne!(first, versioned("g2", "f1", &["allow_once", "deny"]));
        // 同じ版のまま、許可だけが外れることがある。
        assert_ne!(first, versioned("g1", "f1", &["deny"]));
    }

    #[test]
    fn only_the_offered_answers_get_a_button() {
        let buttons = |choices: Option<&[&str]>| {
            let approval = choices.map(|choices| deck_api::ApprovalOffer {
                generation: "g".into(),
                fingerprint: "f".into(),
                choices: choices.iter().map(|c| (*c).into()).collect(),
                delivery: None,
            });
            let shown = permission_buttons(&PermissionRequest {
                request_id: "r".into(),
                tool_name: "command".into(),
                tool_use_id: None,
                block_id: None,
                input_preview: "ls".into(),
                truncation: None,
                blocked_path: None,
                cwd: None,
                approval,
            });
            (shown.allow, shown.deny, shown.reason, shown.note)
        };
        assert_eq!(buttons(None), (true, Some("拒否"), true, None));
        let all = ["allow_once", "deny", "cancel"];
        assert_eq!(buttons(Some(&all)), (true, Some("拒否"), false, None));
        assert_eq!(buttons(Some(&all[..1])), (true, None, false, None));
        // 許可できないカードでは、わけを言う。
        let refuse = Some("この確認は、Deck からは許可できません。断ることだけできます。");
        let deny = Some("拒否");
        assert_eq!(buttons(Some(&all[1..])), (false, deny, false, refuse));
        let stops = Some("拒否して作業を止める");
        assert_eq!(buttons(Some(&["cancel"])), (false, stops, false, refuse));
        let renew = Some("この確認には、この画面では答えられません。画面を新しくしてください。");
        assert_eq!(
            buttons(Some(&["something_new"])),
            (false, None, false, renew)
        );
    }

    #[test]
    fn allow_that_came_later_cannot_be_pressed_at_once() {
        let id = AttentionId("a".into());
        let mut late = LateAllows::default();
        // 初めから許可できる確認（Claude の確認も）は、待たせない。
        assert_eq!(late.show(&id, true, 0.0), 0.0);
        assert_eq!(late.show(&id, false, 100.0), 0.0);
        assert_eq!(late.show(&id, true, 5_000.0), LATE_ALLOW_MS);
        // 同じ確認を別の欄でも見せたり、作り直したりしても、数え直さない。
        assert_eq!(late.show(&id, true, 5_400.0), LATE_ALLOW_MS - 400.0);
        assert_eq!(late.show(&id, true, 5_000.0 + LATE_ALLOW_MS), 0.0);
        assert_eq!(late.show(&id, true, 60_000.0), 0.0);
        // 時計が戻っても、長く待たせない。
        assert_eq!(late.show(&id, true, 0.0), LATE_ALLOW_MS);
        // また許可できなくなってから増えたら、もう一度待つ。
        late.show(&id, false, 70_000.0);
        assert_eq!(late.show(&id, true, 80_000.0), LATE_ALLOW_MS);
        assert_eq!(late.show(&AttentionId("b".into()), true, 80_000.0), 0.0);
    }

    #[test]
    fn a_late_refusal_does_not_ask_again_over_a_newer_answer() {
        let id = AttentionId("a".into());
        let mut asks = FreshAsks::default();
        let first = asks.sending(&id);
        assert!(asks.replied(&id, first));
        asks.ask(&id);
        assert!(asks.asks(&id));
        // 答え直すと消える。前の答えの返事が後から来ても、受け取らない。
        let second = asks.sending(&id);
        assert!(!asks.asks(&id));
        let third = asks.sending(&id);
        assert!(!asks.replied(&id, second));
        assert!(asks.replied(&id, third));
        let fourth = asks.sending(&id);
        asks.ask(&id);
        asks.answered(&id);
        assert!(!asks.replied(&id, fourth));
        assert!(!asks.asks(&id));
    }

    #[test]
    fn a_row_key_changes_with_the_explained_mark_and_with_nothing_else() {
        let on = explained(item(&["A", "B"], false, Some(0)));
        let mut off = on.clone();
        off.display.as_mut().unwrap().explained = None;
        assert_ne!(row_key(&on), row_key(&off), "印が消えたら行を作り直す");
        for original in [on, off] {
            let mut changed = original.clone();
            changed.ask = "問いを直した".into();
            changed.display.as_mut().unwrap().title = "問いを直した".into();
            changed.deadline = Some(at(1_796_117_400));
            changed.display.as_mut().unwrap().recommendation = Some("B を推す".into());
            assert_eq!(row_key(&original), row_key(&changed), "書きかけを消さない");
        }
    }

    #[test]
    fn a_row_label_never_carries_the_live_question_of_an_explained_row() {
        let decision = explained(item(&["A", "B"], false, Some(0)));
        assert!(!shows_live_question(&decision));
        assert_eq!(
            row_label(&decision, "・企画 #3", 40),
            "決めてほしいこと・企画 #3"
        );
        assert!(!row_label(&decision, "", 40).contains("どれにしますか"));
        // 閉じた行も同じ（答えの要約は出さない側の判定が同じ）。
        let mut closed = decision.clone();
        closed.status = AttentionStatus::Answered;
        assert!(!shows_live_question(&closed));
        // 種類の名前がなければ「判断待ち」だけ。
        let mut bare = decision.clone();
        bare.display.as_mut().unwrap().kind_label = String::new();
        assert_eq!(row_label(&bare, "", 40), "判断待ち");
    }

    #[test]
    fn a_plain_ask_line_is_the_live_question_unless_the_row_is_explained() {
        let decision = item(&["A", "B"], false, Some(0));
        assert_eq!(ask_or_label(&decision, "・企画 #3"), decision.ask);
        let mut off = decision.clone();
        off.display.as_mut().unwrap().explained = Some(false);
        assert_eq!(ask_or_label(&off, "・企画 #3"), decision.ask);
        let mut old = decision.clone();
        old.display = None;
        assert_eq!(ask_or_label(&old, "・企画 #3"), decision.ask);
        assert_eq!(
            ask_or_label(&explained(decision), "・企画 #3"),
            "決めてほしいこと・企画 #3"
        );
    }

    /// 一覧の開いた行に出す項目の元になる、推奨・期限・戻しやすさ・材料不足を持つ判断待ち。
    fn rich(explained_mark: bool) -> AttentionItem {
        let mut decision = item(&["A", "B"], false, Some(0));
        decision.high_impact = Some(true);
        decision.deadline = Some(at(1_796_117_400 + 3600));
        decision.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Irreversible,
            how: Some("訂正を送る".into()),
            until: None,
        });
        let display = decision.display.as_mut().unwrap();
        display.recommendation = Some("A を推す".into());
        display.missing = vec![deck_api::PacketGap::Premise];
        if explained_mark {
            display.explained = Some(true);
        }
        decision
    }

    #[test]
    fn only_a_question_marked_as_high_impact_gets_the_badge() {
        let mut decision = item(&["A", "B"], false, Some(0));
        for (mark, shown) in [(Some(true), true), (Some(false), false), (None, false)] {
            decision.high_impact = mark;
            assert_eq!(high_impact_badge(&decision).is_some(), shown, "{mark:?}");
        }
    }

    const ROW_NOW: i64 = 1_796_117_400;

    #[test]
    fn an_ordinary_open_row_has_the_question_the_recommendation_the_deadline_and_the_reversal() {
        let fields = open_row_fields(&rich(false), at(ROW_NOW), 0, 120);
        assert_eq!(fields.ask.as_deref(), Some("どれにしますか"));
        assert_eq!(fields.recommendation.as_deref(), Some("A を推す"));
        assert!(fields.deadline.is_some(), "期限の札");
        assert!(fields.reversal.is_some(), "戻しやすさ");
        assert_eq!(fields.high_impact, Some("main・費用・権限・公開にかかわる"));
        assert!(fields.missing.is_some(), "材料不足の札");
        // 印のない前の版のサービス（`display` がない）も、問いだけは出す。
        let mut old = rich(false);
        old.display = None;
        let fields = open_row_fields(&old, at(ROW_NOW), 0, 120);
        assert_eq!(fields.ask.as_deref(), Some("どれにしますか"));
        assert!(fields.recommendation.is_none() && fields.missing.is_none());
    }

    #[test]
    fn an_explained_open_row_has_none_of_the_live_fields() {
        let fields = open_row_fields(&rich(true), at(ROW_NOW), 0, 120);
        assert_eq!(
            fields,
            OpenRowFields {
                ask: None,
                recommendation: None,
                deadline: None,
                reversal: None,
                high_impact: None,
                missing: None,
            }
        );
    }

    #[test]
    fn a_band_card_leaves_the_question_to_the_answer_panel_when_explained() {
        let mut decision = item(&["A", "B"], false, Some(0));
        decision.display.as_mut().unwrap().missing = vec![deck_api::PacketGap::Premise];
        let live = band_fields(&decision);
        assert_eq!(live.ask.as_deref(), Some("どれにしますか"));
        assert!(live.missing.is_some());
        let mut off = decision.clone();
        off.display.as_mut().unwrap().explained = Some(false);
        assert_eq!(band_fields(&off), live);
        let mut old = decision.clone();
        old.display = None;
        assert_eq!(band_fields(&old).ask.as_deref(), Some("どれにしますか"));
        assert_eq!(band_fields(&old).missing, None);
        assert_eq!(
            band_fields(&explained(decision)),
            BandFields {
                ask: None,
                missing: None,
            }
        );
    }

    #[test]
    fn a_waiting_card_in_a_session_hides_the_live_question_and_options_when_explained() {
        let decision = item(&["A", "B"], false, Some(0));
        let live = WaitingFields {
            ask: Some(decision.ask.clone()),
            options: Some("選択肢：A／B".into()),
        };
        assert_eq!(waiting_fields(&decision), live);
        let mut off = decision.clone();
        off.display.as_mut().unwrap().explained = Some(false);
        assert_eq!(waiting_fields(&off), live);
        let mut old = decision.clone();
        old.display = None;
        assert_eq!(waiting_fields(&old), live);
        assert_eq!(waiting_fields(&item(&[], false, None)).options, None);
        assert_eq!(
            waiting_fields(&explained(decision)),
            WaitingFields {
                ask: None,
                options: None,
            }
        );
    }

    #[test]
    fn a_closed_ordinary_row_shows_its_question_and_answer_but_an_explained_one_does_not() {
        let mut closed = item(&["A", "B"], false, None);
        closed.status = AttentionStatus::Answered;
        closed.display.as_mut().unwrap().answer_summary = Some("A".into());
        let fields = resolved_row_fields(&closed);
        assert_eq!(fields.ask.as_deref(), Some("どれにしますか"));
        assert_eq!(fields.answer.as_deref(), Some("A"));
        // 印つきの片付いた行は、問いも答えも出さない。
        let fields = resolved_row_fields(&explained(closed));
        assert_eq!(
            fields,
            ResolvedRowFields {
                ask: None,
                answer: None
            }
        );
    }

    #[test]
    fn permission_requests_keep_their_live_row() {
        // 権限の確認（要求つき）は正式対象にならないので、印がなく、問いを出す。
        let mut permission = item(&["A", "B"], false, None);
        permission.kind = AttentionKind::Permission;
        permission.permission = Some(PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: "ls".into(),
            truncation: None,
            blocked_path: None,
            cwd: None,
            approval: None,
        });
        assert!(shows_live_question(&permission));
        assert_eq!(row_label(&permission, "・x", 40), "どれにしますか");
    }

    #[test]
    fn a_tap_is_held_and_sent_when_the_window_elapses() {
        let mut hold = Hold::default();
        assert!(hold.tap(1, 1_000.0));
        assert_eq!(hold.chosen(), Some(1));
        assert_eq!(hold.remaining_ms(1_000.0), Some(UNDO_MS));
        // 持っている間は、ほかの肢に替えられるが、文章や取り下げとは食い違わせない。
        assert!(!hold.locks_choices());
        assert!(hold.locks_other_answers());
        assert_eq!(hold.take_due(1_000.0 + UNDO_MS - 1.0), None);
        assert_eq!(hold.take_due(1_000.0 + UNDO_MS), Some(1));
        assert_eq!(hold, Hold::Sending { index: 1 });
        // 送り始めたら取り消せず、押し直しても二重に送らない。
        assert!(!hold.undo());
        assert!(!hold.tap(0, 9_000.0));
        assert!(hold.locks_choices());
        assert_eq!(hold.take_due(99_000.0), None);
        hold.finish(Outcome::of(&Ok::<(), ClientError>(())));
        assert_eq!(hold, Hold::Sent { index: 1 });
        assert!(!hold.close());
    }

    #[test]
    fn undo_only_works_while_held() {
        let mut hold = Hold::default();
        assert!(!hold.undo());
        hold.tap(0, 0.0);
        assert!(hold.undo());
        assert_eq!(hold, Hold::Idle);
        assert_eq!(hold.chosen(), None);
        // 取り消したあとに期限が来ても送らない。
        assert_eq!(hold.take_due(UNDO_MS * 2.0), None);
        assert_eq!(hold.remaining_ms(0.0), None);
    }

    #[test]
    fn tapping_another_option_restarts_the_window() {
        let mut hold = Hold::default();
        hold.tap(0, 0.0);
        // 同じ肢をもう一度押しても延ばさない。
        assert!(!hold.tap(0, 1_000.0));
        assert_eq!(hold.remaining_ms(1_000.0), Some(UNDO_MS - 1_000.0));
        assert!(hold.tap(2, 3_000.0));
        assert_eq!(hold.chosen(), Some(2));
        // 最初の押下の期限では送らない（先に起きた待ちは何もしない）。
        assert_eq!(hold.take_due(UNDO_MS), None);
        assert_eq!(hold.take_due(3_000.0 + UNDO_MS), Some(2));
    }

    #[test]
    fn send_now_skips_the_rest_of_the_window() {
        let mut hold = Hold::default();
        assert_eq!(hold.send_now(), None);
        hold.tap(1, 0.0);
        assert_eq!(hold.send_now(), Some(1));
        assert_eq!(hold.send_now(), None);
    }

    #[test]
    fn a_closed_item_drops_the_held_answer() {
        let mut hold = Hold::default();
        assert!(!hold.close());
        hold.tap(1, 0.0);
        assert!(hold.close());
        assert_eq!(hold, Hold::Closed { index: 1 });
        assert_eq!(hold.take_due(UNDO_MS), None);
        assert!(!hold.tap(0, UNDO_MS));
        assert!(!hold.undo());
    }

    #[test]
    fn a_409_while_sending_means_closed_and_other_failures_can_be_retried() {
        let mut hold = Hold::default();
        hold.tap(0, 0.0);
        hold.send_now();
        // 送っている間に閉じても、応答を待つ。
        assert!(!hold.close());
        hold.finish(Outcome::of(&Err::<(), _>(conflict())));
        assert_eq!(hold, Hold::Closed { index: 0 });

        let mut hold = Hold::default();
        hold.tap(1, 0.0);
        hold.send_now();
        hold.finish(Outcome::of(&Err::<(), _>(api_error(
            ApiErrorKind::Internal,
        ))));
        assert!(matches!(hold, Hold::Failed { index: 1, .. }));
        assert!(!hold.locks_choices());
        assert!(!hold.locks_other_answers());
        assert_eq!(hold.send_now(), Some(1));
        hold.finish(Outcome::Failed("x".into()));
        // 送れなかったまま判断待ちが閉じたら、送らずに知らせる。
        assert!(hold.close());
        assert_eq!(hold, Hold::Closed { index: 1 });
    }

    #[test]
    fn an_answer_sent_while_offline_waits_and_goes_when_connected() {
        let mut hold = Hold::default();
        hold.tap(1, 0.0);
        hold.send_now();
        hold.finish(Outcome::Offline);
        assert_eq!(hold, Hold::Queued { index: 1 });
        // 待っている間は、ほかの肢に替えられる。文章で答えたり取り下げたりはできない（自動で送るため）。
        assert!(!hold.locks_choices());
        assert!(hold.locks_other_answers());
        assert!(!hold.undo());
        assert_eq!(hold.chosen(), Some(1));
        // つながったら送る。
        assert_eq!(hold.send_now(), Some(1));
        hold.finish(Outcome::Sent);
        assert_eq!(hold, Hold::Sent { index: 1 });
        // 待っている間に判断待ちが閉じたら、送らずに知らせる。
        let mut hold = Hold::Queued { index: 0 };
        assert!(hold.close());
        assert_eq!(hold, Hold::Closed { index: 0 });
    }

    #[test]
    fn a_result_outside_sending_is_ignored() {
        let mut hold = Hold::default();
        hold.finish(Outcome::Sent);
        assert_eq!(hold, Hold::Idle);
        hold.tap(0, 0.0);
        hold.finish(Outcome::Sent);
        assert!(matches!(hold, Hold::Held { .. }));
        assert_eq!(
            Hold::answer(2),
            AttentionAnswer::Choice(deck_api::ChoiceAnswer {
                indexes: vec![2],
                edits: None,
                reason: None,
            })
        );
    }

    #[test]
    fn edited_input_must_be_a_json_object() {
        assert_eq!(
            edited_input("{\n  \"command\": \"ls\"\n}"),
            Ok(r#"{"command":"ls"}"#.to_owned())
        );
        assert!(edited_input("ls").is_err());
        assert!(edited_input("[1]").is_err());
        assert_eq!(
            editable_input(r#"{"command":"ls"}"#),
            "{\n  \"command\": \"ls\"\n}"
        );
        assert_eq!(editable_input("ls"), "ls");
    }

    #[test]
    fn edited_choice_starts_at_the_recommended_option_and_needs_edits() {
        let mut item = item(&["承認", "却下"], false, None);
        assert_eq!(edit_choice(&item), 0);
        item.recommended = Some(1);
        assert_eq!(edit_choice(&item), 1);
        item.recommended = Some(5);
        assert_eq!(edit_choice(&item), 0);
        assert_eq!(edited_choice(0, "  "), None);
        assert_eq!(
            edited_choice(0, " 題を短く "),
            Some(AttentionAnswer::Choice(deck_api::ChoiceAnswer {
                indexes: vec![0],
                edits: Some("題を短く".into()),
                reason: None,
            }))
        );
    }

    #[test]
    fn diff_lines_mark_removed_and_added_lines() {
        let diff = deck_api::DiffPreview {
            path: "a".into(),
            before: "x\ny".into(),
            after: "z".into(),
            cut: false,
            replace_all: false,
        };
        assert_eq!(
            diff_lines(&diff),
            [
                (false, "- x".to_owned()),
                (false, "- y".to_owned()),
                (true, "+ z".to_owned()),
            ]
        );
        assert_eq!(diff_head(&diff), "a");
        let marked = deck_api::DiffPreview {
            cut: true,
            replace_all: true,
            ..diff
        };
        assert_eq!(
            diff_head(&marked),
            "a（一致をすべて置き換え）（長いので途中まで）"
        );
    }

    #[test]
    fn bot_writes_are_told_by_their_id() {
        assert!(is_bot_write(&deck_api::AttentionId("dot-write:c:1".into())));
        assert!(!is_bot_write(&deck_api::AttentionId(
            "permission:s:mcp__deck__x".into()
        )));
    }

    #[test]
    fn toggle_replaces_or_adds_and_removes() {
        let mut selected = vec![1];
        toggle(&mut selected, 0, false);
        assert_eq!(selected, [0]);
        toggle(&mut selected, 2, true);
        toggle(&mut selected, 1, true);
        assert_eq!(selected, [0, 1, 2]);
        toggle(&mut selected, 0, true);
        assert_eq!(selected, [1, 2]);
    }

    #[test]
    fn truncated_input_needs_the_full_text_before_allow() {
        let mut request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: "ls".into(),
            truncation: None,
            blocked_path: None,
            cwd: None,
            approval: None,
        };
        assert!(can_allow(&request, None));
        request.truncation = Some(Truncation {
            shown_chars: 2,
            total_bytes: 5,
        });
        assert!(!can_allow(&request, None));
        assert!(!can_allow(&request, Some("ls")));
        assert!(!can_allow(&request, Some("rm -r")));
        assert!(can_allow(&request, Some("ls -l")));
    }

    #[test]
    fn holds_survive_and_send_with_one_key_per_answer() {
        let id = AttentionId("a1".into());
        let mut new_key = keys();
        let mut holds = Holds::default();
        assert!(holds.tap(&id, 1, "B".into(), "どれ".into(), 0.0));
        assert_eq!(holds.remaining_ms(&id, 1_000.0), Some(UNDO_MS - 1_000.0));
        assert_eq!(holds.held(), std::slice::from_ref(&id));
        assert_eq!(holds.start_send(&id, 1_000.0, false, &mut new_key), None);
        let request = holds.start_send(&id, UNDO_MS, false, &mut new_key).unwrap();
        assert_eq!(request.answer, Hold::answer(1));
        assert_eq!(request.idempotency_key.0, "k1");
        // 送れなかった答えは、同じ鍵で送り直す。
        holds.finish(&id, Outcome::Failed("x".into()));
        let again = holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        assert_eq!(again.idempotency_key.0, "k1");
        holds.finish(&id, Outcome::Sent);
        assert_eq!(holds.get(&id).unwrap().hold, Hold::Sent { index: 1 });
        assert!(holds.held().is_empty());
        // 一覧から消えたら（答えが届いた）、記録も消す。知らせは出さない。
        assert!(holds.close_missing(|_| false));
        assert!(holds.is_empty());
        assert!(holds.notices().is_empty());
    }

    #[test]
    fn offline_answers_queue_in_order_and_survive_a_reload() {
        let (a, b) = (AttentionId("a".into()), AttentionId("b".into()));
        let mut new_key = keys();
        let mut holds = Holds::default();
        // b を先に送ってつながらず、次に a。
        for id in [&b, &a] {
            holds.tap(id, 0, "はい".into(), "どれ".into(), 0.0);
            holds.start_send(id, 0.0, true, &mut new_key).unwrap();
            holds.finish(id, Outcome::Offline);
        }
        assert_eq!(holds.queued(), [b.clone(), a.clone()]);
        // 待っている答えは保存し、開き直したら同じ鍵で送る。
        let pending = holds.pending();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|p| p.key.is_some()));
        assert_eq!(pending[0].id, b, "待った順に保存する");
        let mut reopened = Holds::default();
        assert_eq!(reopened.restore(pending.clone()), [b.clone(), a.clone()]);
        let request = reopened.start_send(&b, 0.0, true, &mut new_key).unwrap();
        assert_eq!(
            Some(request.idempotency_key),
            pending.iter().find(|p| p.id == b).unwrap().key
        );
        // つながったら待った順に送り、届いたものは待ち行列から外れる。
        let request = holds.start_send(&b, 0.0, true, &mut new_key).unwrap();
        assert_eq!(request.idempotency_key.0, "k1");
        holds.finish(&b, Outcome::Sent);
        assert_eq!(holds.queued(), std::slice::from_ref(&a));
        // 待っている間に閉じた判断待ちは、一度送りかけたので「分からない」として確かめる。
        assert!(holds.close_missing(|id| id != &a));
        assert!(holds.queued().is_empty());
        assert_eq!(holds.get(&a).unwrap().hold, Hold::Unknown { index: 0 });
    }

    #[test]
    fn switching_back_to_an_option_reuses_its_key() {
        let id = AttentionId("a1".into());
        let mut new_key = keys();
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        let first = holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        holds.finish(&id, Outcome::Failed("x".into()));
        // 送れなかったあと、ほかの肢に替えて送ると、その肢の鍵を作る。
        assert!(holds.tap(&id, 1, "B".into(), "どれ".into(), 0.0));
        let other = holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        assert_ne!(other.idempotency_key, first.idempotency_key);
        holds.finish(&id, Outcome::Failed("x".into()));
        // 最初の肢に戻すと、最初の鍵で送る（前の要求が届いていても二重に答えない）。
        assert!(holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0));
        let back = holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        assert_eq!(back.idempotency_key, first.idempotency_key);
        assert_eq!(back.answer, Hold::answer(0));
    }

    #[test]
    fn an_item_closed_while_sending_waits_for_the_reply_and_is_cleaned_up() {
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        // 送っている間に一覧から消えても（答えの出来事が先に届いた）、応答を待つ。
        assert!(!holds.close_missing(|_| false));
        assert_eq!(holds.get(&id).unwrap().hold, Hold::Sending { index: 0 });
        assert_eq!(
            holds.pending(),
            [Pending {
                id: id.clone(),
                index: 0,
                key: Some(IdempotencyKey("k1".into())),
                label: "A".into(),
                ask: "どれ".into(),
            }]
        );
        holds.finish(&id, Outcome::Sent);
        // 応答のあとに片付ける。届いたので知らせない。
        assert!(holds.close_missing(|_| false));
        assert!(holds.is_empty());
        assert!(holds.notices().is_empty());
        assert!(holds.pending().is_empty());
    }

    #[test]
    fn a_tap_on_a_closed_answer_keeps_its_label_and_ask() {
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.close_missing(|_| false);
        // 一覧に残ったままの画面から押しても、知らせの文は変えない。
        assert!(!holds.tap(&id, 1, "B".into(), "別の問い".into(), 0.0));
        assert_eq!(
            holds.notices(),
            [Notice {
                id,
                label: "A".into(),
                ask: "どれ".into(),
                dropped: Dropped::NotSent,
            }]
        );
    }

    #[test]
    fn held_excludes_failed_answers() {
        let held = AttentionId("held".into());
        let failed = AttentionId("failed".into());
        let mut holds = Holds::default();
        holds.tap(&held, 0, "A".into(), "どれ".into(), 0.0);
        holds.tap(&failed, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&failed, 0.0, true, keys()).unwrap();
        holds.finish(&failed, Outcome::Failed("x".into()));
        // 画面が隠れても、送れなかった答えは利用者が選ぶまで送り直さない。
        assert_eq!(holds.held(), std::slice::from_ref(&held));
        assert_eq!(
            holds.pending().iter().map(|p| &p.id).collect::<Vec<_>>(),
            [&held]
        );
    }

    #[test]
    fn errors_other_than_409_are_failed_or_rejected() {
        let outcome = |error| Outcome::of(&Err::<(), _>(error));
        assert_eq!(outcome(conflict()), Outcome::Closed);
        for kind in [
            ApiErrorKind::Invalid,
            ApiErrorKind::Forbidden,
            ApiErrorKind::NotFound,
        ] {
            assert!(
                matches!(outcome(api_error(kind)), Outcome::Rejected(ref m) if m.contains("失敗")),
                "{kind:?}"
            );
        }
        for kind in [
            ApiErrorKind::Internal,
            ApiErrorKind::Upstream,
            ApiErrorKind::NotFetched,
            ApiErrorKind::StorageFull,
        ] {
            assert!(
                matches!(outcome(api_error(kind)), Outcome::Failed(_)),
                "{kind:?}"
            );
        }
        assert_eq!(outcome(ClientError::Offline("x".into())), Outcome::Offline);
        assert!(matches!(
            outcome(ClientError::Decode("x".into())),
            Outcome::Failed(_)
        ));

        // 受け付けられなかった答えは送り直さず、ほかの肢も押せない。文章や取り下げでは答えられる。
        let mut hold = Hold::default();
        hold.tap(0, 0.0);
        hold.send_now();
        hold.finish(outcome(api_error(ApiErrorKind::Invalid)));
        assert!(matches!(hold, Hold::Rejected { index: 0, .. }));
        assert_eq!(hold.send_now(), None);
        assert!(!hold.tap(1, 0.0));
        assert!(hold.locks_choices());
        assert!(!hold.locks_other_answers());
        // 閉じたら記録を消す（使われていないので知らせない）。
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        holds.finish(&id, outcome(api_error(ApiErrorKind::Invalid)));
        assert!(holds.close_missing(|_| false));
        assert!(holds.is_empty());
    }

    #[test]
    fn items_without_a_way_back_refuse_choices_like_the_service() {
        // 戻し方を添えるべきなのに戻し方の欄が空・戻し方がなくリスクが戻せない、は選ばせない（#668）
        let empty_how = with_reversal(serde_json::json!({ "reversibility": "irreversible" }));
        assert!(refuses_choice(&empty_how));
        let blank_how = with_reversal(serde_json::json!({
            "reversibility": "windowed",
            "how": "  ",
            "until": at(10),
        }));
        assert!(refuses_choice(&blank_how));
        let mut risky = item(&["A", "B"], false, Some(0));
        risky.risk = Some(RiskTier::Irreversible);
        assert!(refuses_choice(&risky));
        // 戻し方があれば、ふだんどおり選べる
        let with_how = with_reversal(serde_json::json!({
            "reversibility": "irreversible",
            "how": "相手に訂正を送る",
        }));
        assert!(!refuses_choice(&with_how));
        assert!(!refuses_choice(&item(&["A", "B"], false, Some(0))));
        let instant = with_reversal(serde_json::json!({ "reversibility": "instant" }));
        assert!(!refuses_choice(&instant));
        // Deck 自身が中身を決めて出す承認は、サービスと同じく除く
        for id in ["dot-write:c:1", "merge-queue-promote:p:1"] {
            let mut own = risky.clone();
            own.id = AttentionId(id.into());
            assert!(!refuses_choice(&own), "{id}");
        }
        // 権限の確認は判断の戻しやすさではない
        let mut permission = risky.clone();
        permission.kind = AttentionKind::Permission;
        assert!(!refuses_choice(&permission));
    }

    #[test]
    fn a_changed_approval_asks_for_a_fresh_answer_unless_it_is_closed() {
        let refused = |kind| {
            ClientError::Api(
                deck_api::ApiError::new(kind, "確かめている間に変わった")
                    .with_hint(ApiErrorHint::RetryLater)
                    .with_approval_kind(deck_api::approval_kinds::APPROVAL_VALIDATION_CONFLICT),
            )
        };
        let open = refused(ApiErrorKind::NotFetched);
        assert!(asks_fresh_answer(&open));
        // 自動で送り直す待ち行列には入れず、閉じた扱いにもしない
        assert!(matches!(
            Outcome::of(&Err::<(), _>(open)),
            Outcome::Failed(_)
        ));
        // 閉じていれば（409）今までどおり閉じた扱い
        let closed = refused(ApiErrorKind::Conflict);
        assert!(!asks_fresh_answer(&closed));
        assert_eq!(Outcome::of(&Err::<(), _>(closed)), Outcome::Closed);
        // 理由の名前がない・知らない応答は今までどおり
        assert!(!asks_fresh_answer(&api_error(ApiErrorKind::NotFetched)));
        let unknown = deck_api::ApiError::new(ApiErrorKind::NotFetched, "x")
            .with_approval_kind("something_new");
        assert!(!asks_fresh_answer(&ClientError::Api(unknown)));
        assert!(!asks_fresh_answer(&ClientError::Offline("x".into())));
    }

    #[test]
    fn a_rollback_needed_reply_turns_the_choice_into_the_same_blocked_state() {
        let rollback = || {
            ClientError::Api(deck_api::ApiError {
                hint: Some(ApiErrorHint::RollbackNeeded),
                kind: ApiErrorKind::Invalid,
                message: "戻し方のない戻せない判断".into(),
                approval_kind: None,
            })
        };
        assert!(needs_rollback(&rollback()));
        assert!(!needs_rollback(&api_error(ApiErrorKind::Invalid)));
        assert!(!needs_rollback(&ClientError::Offline("x".into())));
        let outcome = |error| Outcome::of(&Err::<(), _>(error));
        assert_eq!(outcome(rollback()), Outcome::RollbackNeeded);
        // ほかの 400 はこれまでどおり受け付けなかった扱い
        assert!(matches!(
            outcome(api_error(ApiErrorKind::Invalid)),
            Outcome::Rejected(_)
        ));

        // 前の版の画面から選んで断られたら、肢は押せず選んでいない形にし、取り下げや文章では答えられる
        let mut hold = Hold::default();
        hold.tap(0, 0.0);
        hold.send_now();
        hold.finish(outcome(rollback()));
        assert_eq!(hold, Hold::RollbackNeeded { index: 0 });
        assert!(hold.needs_rollback());
        assert_eq!(hold.chosen(), None);
        assert!(!hold.tap(1, 0.0));
        assert_eq!(hold.send_now(), None);
        assert!(hold.locks_choices());
        assert!(!hold.locks_other_answers());
        assert!(
            !Hold::Rejected {
                index: 0,
                reason: "x".into()
            }
            .needs_rollback()
        );

        // 取り下げて答えたら記録を忘れ、閉じたら知らせずに消す
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        holds.finish(&id, outcome(rollback()));
        assert!(holds.pending().is_empty());
        assert!(holds.forget(&id));
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        holds.finish(&id, outcome(rollback()));
        holds.close_missing(|_| false);
        assert!(holds.is_empty());
        assert!(holds.notices().is_empty());
    }

    #[test]
    fn a_sent_but_unconfirmed_answer_is_checked_against_the_closed_item() {
        let id = AttentionId("a1".into());
        let failed_then_closed = || {
            let mut holds = Holds::default();
            holds.tap(&id, 1, "B".into(), "どれ".into(), 0.0);
            holds.start_send(&id, 0.0, true, keys()).unwrap();
            holds.finish(&id, Outcome::Failed("時間切れ".into()));
            assert!(holds.close_missing(|_| false));
            holds
        };
        // 時間切れでも届いていたかもしれないので、「送っていない」とは言わない。
        let mut holds = failed_then_closed();
        assert_eq!(holds.get(&id).unwrap().hold, Hold::Unknown { index: 1 });
        assert_eq!(holds.notices()[0].dropped, Dropped::Unknown);
        assert_eq!(holds.notices()[0].label, "B");
        assert!(holds.get(&id).unwrap().hold.locks_choices());
        assert!(holds.take_unchecked());
        assert!(!holds.take_unchecked(), "確かめるのは1度");
        // 閉じた判断待ちに見つからなければ、分からないまま。
        assert!(!holds.settle(&[resolved("other", Hold::answer(1))]));
        assert_eq!(holds.notices()[0].dropped, Dropped::Unknown);
        // この肢で答えてあれば、届いた。知らせない。
        assert!(holds.settle(&[resolved("a1", Hold::answer(1))]));
        assert!(holds.is_empty());

        // ほかの答えなら、この答えは使われていない。
        let mut holds = failed_then_closed();
        assert!(holds.settle(&[resolved("a1", Hold::answer(0))]));
        assert_eq!(holds.notices()[0].dropped, Dropped::NotSent);
        assert_eq!(holds.notices()[0].label, "B");

        // 前に送った肢から替えて送ったものが 409 なら、前の肢が届いたかもしれない。
        let mut holds = Holds::default();
        let mut new_key = keys();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        holds.finish(&id, Outcome::Failed("x".into()));
        holds.tap(&id, 1, "B".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, &mut new_key).unwrap();
        holds.finish(&id, Outcome::of(&Err::<(), _>(conflict())));
        assert_eq!(holds.get(&id).unwrap().hold, Hold::Unknown { index: 1 });
        assert!(holds.settle(&[resolved("a1", Hold::answer(0))]));
        assert!(holds.is_empty(), "前に送った肢で答えてある");

        // 送れなかった答えを取り消してから閉じても、送った答えのことは知らせる。
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        holds.finish(&id, Outcome::Failed("x".into()));
        holds.tap(&id, 1, "B".into(), "どれ".into(), 0.0);
        assert!(holds.undo(&id));
        assert!(holds.close_missing(|_| false));
        assert_eq!(holds.get(&id).unwrap().hold, Hold::Unknown { index: 0 });
        assert_eq!(holds.notices()[0].label, "A");
    }

    #[test]
    fn another_answer_forgets_a_failed_tap() {
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        assert!(!holds.forget(&id), "持っている答えは忘れない");
        holds.start_send(&id, 0.0, true, keys()).unwrap();
        holds.finish(&id, Outcome::Failed("x".into()));
        // 文章で答え終えたら、送れなかった1タップの答えは使われていないので、閉じても知らせない。
        assert!(holds.forget(&id));
        assert!(!holds.close_missing(|_| false));
        assert!(holds.notices().is_empty());
    }

    #[test]
    fn pending_answers_round_trip_and_resend_with_the_same_key() {
        let sending = AttentionId("sending".into());
        let held = AttentionId("held".into());
        let mut holds = Holds::default();
        holds.tap(&sending, 2, "C".into(), "送っている".into(), 0.0);
        holds.start_send(&sending, 0.0, true, || IdempotencyKey("kept".into()));
        holds.tap(&held, 0, "A".into(), "持っている".into(), 0.0);
        let pending = holds.pending();
        assert_eq!(pending.len(), 2);
        let text = encode_pending(&pending).unwrap();
        assert_eq!(decode_pending(&text), pending);
        assert_eq!(encode_pending(&[]), None);
        assert!(decode_pending("{壊れた").is_empty());

        // 開き直したページで戻し、すぐ送る。送っていた答えは同じ鍵で、持っていた答えは新しい鍵で送る。
        let mut restored = Holds::default();
        let mut ids = restored.restore(decode_pending(&text));
        ids.sort();
        assert_eq!(ids, [held.clone(), sending.clone()]);
        let again = restored
            .start_send(&sending, 0.0, true, || IdempotencyKey("new".into()))
            .unwrap();
        assert_eq!(again.idempotency_key.0, "kept");
        assert_eq!(again.answer, Hold::answer(2));
        let first = restored
            .start_send(&held, 0.0, true, || IdempotencyKey("new".into()))
            .unwrap();
        assert_eq!(first.idempotency_key.0, "new");
        // 開き直したあとの 409 は、ふだんどおり「送っていない」と知らせる。
        restored.finish(&sending, Outcome::of(&Err::<(), _>(conflict())));
        assert_eq!(
            restored.notices(),
            [Notice {
                id: sending.clone(),
                label: "C".into(),
                ask: "送っている".into(),
                dropped: Dropped::NotSent,
            }]
        );
        restored.finish(&held, Outcome::Sent);
        assert_eq!(
            restored.pending(),
            [],
            "送り終えたら保存から消える（送っていない答えは知らせだけ残る）"
        );
        // すでに持っている判断待ちは戻さない。
        assert!(restored.restore(pending).is_empty());
    }

    #[test]
    fn undo_forgets_the_item() {
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        assert!(!holds.undo(&id));
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        assert!(holds.undo(&id));
        assert!(holds.is_empty());
    }

    #[test]
    fn an_item_closed_while_held_is_not_sent_and_is_reported_until_dismissed() {
        let open = AttentionId("open".into());
        let gone = AttentionId("gone".into());
        let later = AttentionId("a-later".into());
        let mut holds = Holds::default();
        holds.tap(&open, 0, "A".into(), "残る".into(), 0.0);
        holds.tap(&gone, 1, "B".into(), "消える".into(), 0.0);
        holds.tap(&later, 0, "C".into(), "あとで消える".into(), 0.0);
        assert!(holds.close_missing(|id| id != &gone));
        // 2回目は新たに閉じたものがない。
        assert!(!holds.close_missing(|id| id != &gone));
        assert!(holds.close_missing(|id| id == &open));
        // 閉じたのが古いものから（ID の順ではない）。
        let notices = holds.notices();
        assert_eq!(
            notices.iter().map(|n| &n.id).collect::<Vec<_>>(),
            [&gone, &later]
        );
        assert_eq!(notices[0].label, "B");
        assert_eq!(notices[0].ask, "消える");
        assert_eq!(notices[0].dropped, Dropped::NotSent);
        assert_eq!(
            holds.start_send(&gone, UNDO_MS, true, || IdempotencyKey("k".into())),
            None
        );
        assert_eq!(holds.held(), std::slice::from_ref(&open));
        holds.dismiss(&open);
        assert!(
            holds.get(&open).is_some(),
            "持っている答えは知らせを消しても残す"
        );
        holds.dismiss(&gone);
        holds.dismiss(&later);
        assert!(holds.notices().is_empty());
    }

    #[test]
    fn a_409_reply_is_reported_as_closed() {
        let id = AttentionId("a1".into());
        let mut holds = Holds::default();
        holds.tap(&id, 0, "A".into(), "どれ".into(), 0.0);
        holds
            .start_send(&id, 0.0, true, || IdempotencyKey("k".into()))
            .unwrap();
        holds.finish(&id, Outcome::of(&Err::<(), _>(conflict())));
        assert_eq!(holds.notices().len(), 1);
        assert_eq!(holds.notices()[0].dropped, Dropped::NotSent);
    }
}
