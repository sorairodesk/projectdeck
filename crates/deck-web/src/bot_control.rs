//! bot の一時停止と再開（#773）の画面の決まり：いつ押せるか、版が食い違ったとき・届いたか分からないときに
//! どうするか、いつ聞き直すか。文と操作の中身は `deck_api` の [`BotControlStatus`] にある（`deck-cli` と共有）。
//!
//! 状態は [`Control`] に1つだけ持つ。描画と通信は `view/bot_control.rs`。

use deck_api::{
    ApiErrorKind, BOT_PAUSE_FENCED, BotAfterConflict, BotControlCommand, BotControlStatus,
    BotOperation, BotPhase, BotUnresolvedView, Timestamp,
};

use crate::base::ClientError;

/// 途中の段階を、短い間隔で聞く長さ。長く止まらないことがあるので、そのあとは間を空ける。届いたか分からない
/// 要求も、この長さだけ待って何も変わらなければ、届いていないとみなす。
const BUSY_MS: f64 = 120_000.0;

/// 押している途中。
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Step {
    #[default]
    Idle,
    /// 確かめの文を出している。中の状態は、文に出しているもの。
    Asking(BotOperation, Box<BotControlStatus>),
    /// 送っている（読み直し終わるまで）。中の状態は、送る要求を作ったもの。
    Sending(BotOperation, Box<BotControlStatus>),
}

/// 欄に出す知らせ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Info(String),
    Warn(String),
    Error(String),
}

/// どの画面でも本文の上に出す帯。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    /// 今の状態。`since` は止めた時刻。
    Now {
        text: String,
        since: Option<Timestamp>,
        overlong: bool,
    },
    /// 今は確かめられない。最後に確かめた時刻と、そのときの状態。
    Unconfirmed { at: Timestamp, then: String },
    /// 送った操作が届いたか分からない、または、あとになって行われていないと分かった。
    Unsure(String),
}

/// 欄の中身の1まとまり。題がなければ、段落として並べる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: Option<String>,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub href: Option<String>,
    /// 弱い字で下に添える文。
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Control {
    /// 最後に読めた状態。
    pub status: Option<BotControlStatus>,
    /// 状態を受けた回数。読み取りを送ったときの値と比べて、遅れて返った古い応答を見分ける。
    received: u32,
    /// 最後の読み取りに失敗したわけ。
    pub lost: Option<String>,
    /// 画面がサービスにつながっていない。
    pub offline: bool,
    pub step: Step,
    pub message: Option<Message>,
    /// 届いたか分からない要求。版が変わるか、しばらく待つまで持つ。
    unsure: Option<BotControlCommand>,
    /// 届いたか分からない要求について、読み直しを始めた時刻（ミリ秒）。
    unsure_from: Option<f64>,
    /// 待ったあとに、行われていないと分かった操作の知らせ。動いている間は帯がなく、欄を閉じていると気づけない
    /// ので、欄で読み終えるか、段階か世代が変わるまで帯に出す。
    missed: Option<String>,
    /// 欄の知らせが、要求は通ったのに状態を読めないというものか。読めたら消す。
    unread: bool,
    /// 途中の段階（か、届いたか分からない間）を初めて見た時刻（ミリ秒）。
    busy_from: Option<f64>,
}

const WIDENED: &str = "取り消すと残る範囲が増えました。もう一度確かめてください。";

fn op_name(op: BotOperation) -> &'static str {
    match op {
        BotOperation::Resume => "bot を再開する操作",
        BotOperation::CancelPause => "停止を取り消す操作",
        _ => "bot を止める操作",
    }
}

fn is_fenced(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(e)
        if e.kind == ApiErrorKind::Conflict && e.message.starts_with(BOT_PAUSE_FENCED))
}

impl Control {
    /// 読み取りを送るときに控える値。[`Self::read`] に渡す。
    pub fn mark(&self) -> u32 {
        self.received
    }

    /// 読み取りの結果を当てる。`mark` は送ったときの [`Self::mark`]。
    pub fn read(&mut self, mark: u32, result: Result<BotControlStatus, ClientError>, now_ms: f64) {
        match result {
            Err(error) => {
                // あとから送った読み取りがもう読めていれば、遅れて届いた失敗は捨てる。
                if mark == self.received {
                    self.lost = Some(error.to_string());
                }
            }
            Ok(status) => {
                if self.accepts(mark, &status) {
                    self.lost = None;
                    self.received = self.received.wrapping_add(1);
                    if std::mem::take(&mut self.unread) {
                        self.message = None;
                    }
                    let same = |now: &BotControlStatus| {
                        now.phase == status.phase && now.generation == status.generation
                    };
                    if !self.status.as_ref().is_some_and(same) {
                        self.missed = None;
                    }
                    self.status = Some(status);
                    self.settle();
                    self.give_up_waiting(now_ms);
                }
            }
        }
        if self.busy() {
            self.busy_from.get_or_insert(now_ms);
        } else {
            self.busy_from = None;
        }
    }

    /// 遅れて返った応答で、新しい状態を巻き戻さない。版は書くたびに進むが、保存先を写しから戻すと下がるので、
    /// 今の状態を受けたあとに送った読み取りなら、小さくても受ける。
    fn accepts(&self, mark: u32, next: &BotControlStatus) -> bool {
        self.status.as_ref().is_none_or(|current| {
            mark == self.received
                || next.revision > current.revision
                || (next.revision == current.revision && next.checked_at >= current.checked_at)
        })
    }

    /// 届いたか分からない要求を待つのをやめる。押し直している間は、その結果を待つ。
    fn give_up_waiting(&mut self, now_ms: f64) {
        if matches!(self.step, Step::Sending(..)) {
            return;
        }
        let Some(sent) = &self.unsure else {
            self.unsure_from = None;
            return;
        };
        if now_ms - *self.unsure_from.get_or_insert(now_ms) >= BUSY_MS {
            let missed = format!("{}は、届いていないようです", op_name(sent.op));
            self.message = Some(Message::Warn(format!(
                "{missed}。必要なら、もう一度押してください。"
            )));
            self.missed = Some(missed);
            self.unsure = None;
        }
    }

    /// 新しい状態を受けて、出している確かめの文と、届いたか分からない要求を見直す。
    fn settle(&mut self) {
        let Some(now) = &self.status else { return };
        if let Some(sent) = &self.unsure
            && sent.expected_revision != now.revision
        {
            let what = op_name(sent.op);
            let reached = now.reached(sent.op);
            self.message = Some(match reached {
                true => Message::Info(format!("{what}は、届いていました。")),
                false => Message::Warn(format!(
                    "{what}は、行われませんでした。ほかの操作が先に入ったか、状態が変わっています。"
                )),
            });
            // 送り直している間の分は、その結果を `again` が欄に出す。
            let sending = matches!(self.step, Step::Sending(..));
            self.missed = (!reached && !sending).then(|| format!("{what}は、行われませんでした"));
            self.unsure = None;
        }
        if let Step::Asking(op, seen) = &self.step {
            let moved = seen.phase != now.phase || seen.generation != now.generation;
            if moved || now.operation() != Some(*op) {
                self.message = Some(Message::Warn(
                    "状態が変わったので、確かめを閉じました。".into(),
                ));
                self.step = Step::Idle;
            } else if *op == BotOperation::CancelPause && seen.widens(now) {
                // 読む前に押せないように、文を閉じる。
                self.message = Some(Message::Warn(WIDENED.into()));
                self.step = Step::Idle;
            } else {
                self.step = Step::Asking(*op, Box::new(now.clone()));
            }
        }
    }

    /// 今の状態を、今のものとして出してよいか。
    pub fn confirmed(&self) -> bool {
        self.status.is_some() && self.lost.is_none() && !self.offline
    }

    /// 今押せる操作。確かめられないとき、送っている間、この画面から操作できないときは `None`。
    pub fn can_press(&self) -> Option<BotOperation> {
        let status = self.status.as_ref().filter(|s| s.read_only.is_none())?;
        let free = self.confirmed() && !matches!(self.step, Step::Sending(..));
        status.operation().filter(|_| free)
    }

    /// 確かめの文を出す。
    pub fn ask(&mut self) {
        if let (Some(op), Some(status)) = (self.can_press(), &self.status) {
            self.step = Step::Asking(op, Box::new(status.clone()));
            // 届いたか分からない間の注意は、出したままにする。
            if self.unsure.is_none() {
                self.message = None;
            }
        }
    }

    /// 確かめをやめる、または欄を閉じる。読み終えた知らせも片付ける。
    pub fn decline(&mut self) {
        if matches!(self.step, Step::Sending(..)) {
            return;
        }
        self.step = Step::Idle;
        self.missed = None;
        self.unread = false;
        if self.unsure.is_none() {
            self.message = None;
        }
    }

    /// 送った操作が、そのとおりにならなかった知らせがあるか（欄を閉じていたら、開いて見せる）。
    pub fn needs_a_look(&self) -> bool {
        matches!(self.message, Some(Message::Warn(_) | Message::Error(_)))
    }

    /// 送る要求を作り、送っている印を付ける。押せないとき（二度押しを含む）は `None`。
    ///
    /// 届いたか分からない要求と同じ操作で、版も変わっていなければ、同じ要求をそのまま送る。サービスは同じ
    /// `request_id` を1度しか行わない。
    pub fn start(
        &mut self,
        note: &str,
        new_id: impl FnOnce() -> String,
    ) -> Option<BotControlCommand> {
        self.can_press()?;
        let Step::Asking(op, seen) = std::mem::take(&mut self.step) else {
            return None;
        };
        let command = match &self.unsure {
            Some(sent) if sent.op == op && sent.expected_revision == seen.revision => sent.clone(),
            _ => {
                let note = Some(note.trim()).filter(|n| !n.is_empty() && op == BotOperation::Pause);
                seen.command(op, new_id(), note.map(Into::into))
            }
        };
        self.step = Step::Sending(op, seen);
        self.message = None;
        self.missed = None;
        self.unread = false;
        Some(command)
    }

    /// 要求は通り、読み直しも終えた。読み直せていなければ、前の状態だけを見て「行われていない」と取られないように知らせる。
    pub fn landed(&mut self, op: BotOperation) {
        if self.lost.is_some() {
            self.unread = true;
            self.message = Some(Message::Warn(format!(
                "{}は届きましたが、今の状態を読めません。",
                op_name(op)
            )));
        }
    }

    /// 失敗を当てる。版の違いで断られたときは真（読み直して [`Self::again`] を呼ぶ）。
    pub fn failed(&mut self, command: &BotControlCommand, error: &ClientError) -> bool {
        if is_fenced(error) {
            return true;
        }
        self.message = Some(match error {
            ClientError::Api(_) => {
                self.unsure = None;
                Message::Error(error.to_string())
            }
            // 応答を読めなかったときも、行われたかもしれない。
            ClientError::Offline(_) | ClientError::Decode(_) => {
                self.unsure = Some(command.clone());
                self.unsure_from = None;
                let late = match command.op {
                    BotOperation::Resume => {
                        "遅れて再開されることがあるので、Deck の外の作業を始めるのは待ってください。"
                    }
                    _ => "",
                };
                Message::Warn(format!(
                    "{}が届いたか分かりません。状態を確かめています。{late}",
                    op_name(command.op)
                ))
            }
        });
        false
    }

    /// 版の違いで断られ、読み直したあと。もう1度送ってよければ、その要求を返す。
    pub fn again(
        &mut self,
        sent: &BotControlCommand,
        resent: bool,
        new_id: impl FnOnce() -> String,
    ) -> Option<BotControlCommand> {
        let Step::Sending(op, seen) = &self.step else {
            return None;
        };
        let op = *op;
        let Some(now) = self.status.as_ref().filter(|_| self.lost.is_none()) else {
            self.message = Some(Message::Error(
                "状態が変わっていたので、行いませんでした。今の状態を読めません。".into(),
            ));
            return None;
        };
        let warn = |text: String| Some(Message::Warn(text));
        self.message = match seen.after_conflict(op, now) {
            BotAfterConflict::Resend if !resent => {
                let command = now.command(op, new_id(), sent.note.clone());
                self.step = Step::Sending(op, Box::new(now.clone()));
                // 読み直しで付いた知らせは、送り直すので消す。
                self.message = None;
                return Some(command);
            }
            BotAfterConflict::Resend => {
                warn("状態が続けて変わっています。もう一度押してください。".into())
            }
            BotAfterConflict::Widened => warn(WIDENED.into()),
            // 届いたか分からなかった要求の押し直しは、自分の分が先に済んでいることがある（知らせは読み直しで付く）。
            BotAfterConflict::Moved if self.message.is_some() => return None,
            BotAfterConflict::Moved
                if op == BotOperation::CancelPause && now.phase == BotPhase::Paused =>
            {
                warn("先に停止済みになったので、取り消しませんでした。".into())
            }
            BotAfterConflict::Moved => warn(format!(
                "ほかの操作が先に入ったので、行いませんでした。{}。",
                now.headline()
            )),
        };
        None
    }

    /// 送り終えて、読み直しも済んだ。
    pub fn finish(&mut self) {
        if matches!(self.step, Step::Sending(..)) {
            self.step = Step::Idle;
        }
    }

    /// すぐに変わりそうな間か。
    fn busy(&self) -> bool {
        self.unsure.is_some()
            || self
                .status
                .as_ref()
                .is_some_and(|s| matches!(s.phase, BotPhase::Pausing | BotPhase::Resuming))
    }

    /// 次に聞くまでの間（ミリ秒）。
    pub fn wait_ms(&self, saver: bool, now_ms: f64) -> i32 {
        let secs = if self.lost.is_some() {
            if saver { 30 } else { 10 }
        } else if self.busy() {
            let fresh = self.busy_from.is_none_or(|from| now_ms - from < BUSY_MS);
            match (saver, fresh) {
                (true, _) => 30,
                (false, true) => 3,
                (false, false) => 20,
            }
        } else if saver {
            300
        } else if self
            .status
            .as_ref()
            .is_some_and(|s| s.phase == BotPhase::Paused)
        {
            30
        } else {
            60
        };
        secs * 1000
    }

    /// どの画面でも出す帯。ふつうに動いていれば `None`。
    pub fn band(&self) -> Option<Band> {
        let status = self.status.as_ref()?;
        if let Some(sent) = &self.unsure {
            return Some(Band::Unsure(format!(
                "{}が届いたか分かりません",
                op_name(sent.op)
            )));
        }
        if status.phase == BotPhase::Running && status.held_scopes().is_empty() {
            return self.missed.clone().map(Band::Unsure);
        }
        Some(match self.confirmed() {
            true => Band::Now {
                text: status.headline(),
                since: status.since.filter(|_| status.phase == BotPhase::Paused),
                overlong: status.overlong,
            },
            false => Band::Unconfirmed {
                at: status.checked_at,
                then: status.headline(),
            },
        })
    }
}

/// 欄に出す中身：だれがいつ止めたか、妨げているもの、残っている保護、外した PR、注意。`time` は時刻の書き方。
pub fn sections(status: &BotControlStatus, time: impl Fn(Timestamp) -> String) -> Vec<Section> {
    let mut texts = Vec::new();
    if status.phase != BotPhase::Running {
        if let Some(who) = status.stopped_by() {
            texts.push(match status.since {
                Some(at) => format!("{} に、{who} から止めました。", time(at)),
                None => format!("{who} から止めました。"),
            });
        }
        texts.extend(status.note.as_ref().map(|note| format!("メモ：{note}")));
        if status.overlong {
            texts.push("24時間を超えて止まっています。".into());
        }
        let handoffs = status.open_handoffs();
        if !handoffs.is_empty() {
            let names: Vec<String> = handoffs.iter().map(|s| s.label()).collect();
            texts.push(format!(
                "{} を外に引き渡しています。解放するまで再開できません（解放は API から）。",
                names.join("、")
            ));
        }
    }
    if status.phase == BotPhase::Pausing {
        if status.blocking().next().is_none() {
            texts.push("動いているものが残っていないか、確かめています…".into());
        }
        texts.push("停止済みになるのを待ってから再開すると、新しい保護が残りません。".into());
    }
    texts.extend(status.condition_texts());
    texts.extend(status.unknown_boots_text());
    let texts = texts.into_iter().map(|text| Row {
        text,
        ..Row::default()
    });

    let items = |items: &mut dyn Iterator<Item = &BotUnresolvedView>, with_remedy: bool| {
        let rows = items.map(|item| Row {
            text: format!("{}（{}）", item.title(), item.scope.label()),
            href: None,
            notes: std::iter::once(item.detail.clone())
                .chain(item.remedy().filter(|_| with_remedy))
                .collect(),
        });
        rows.collect::<Vec<_>>()
    };
    let pr = |repo: &str, pr: u32, detail: &str| Row {
        text: format!("{repo}#{pr}"),
        href: Some(format!("https://github.com/{repo}/pull/{pr}")),
        notes: vec![detail.to_owned()],
    };
    let withdrawn = status.withdrawn.iter();
    let late = status.late_auto_merge.iter();
    let listed = [
        (
            "停止済みになるのを妨げているもの",
            items(&mut status.blocking(), false),
        ),
        ("残っている保護", items(&mut status.remaining(), true)),
        (
            "停止中に外した PR",
            withdrawn.map(|w| pr(&w.repo, w.pr, &w.detail)).collect(),
        ),
        (
            "遅れて自動マージが入り得る PR",
            late.map(|l| pr(&l.repo, l.pr, &l.detail)).collect(),
        ),
    ];
    let listed = listed.map(|(title, rows)| Section {
        title: Some(format!("{title}（{} 件）", rows.len())),
        rows,
    });
    let head = Section {
        title: None,
        rows: texts.collect(),
    };
    let all = std::iter::once(head).chain(listed);
    all.filter(|section| !section.rows.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use deck_api::{ApiError, BotExclusionView, BotScope, BotScopeKind, BotWithdrawnView};

    use super::*;

    const T0: i64 = 1_800_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(T0 + secs).unwrap()
    }

    fn status(phase: BotPhase, revision: i64) -> BotControlStatus {
        BotControlStatus {
            phase,
            revision,
            generation: 2,
            reason: None,
            note: None,
            origin: Some("web".into()),
            actor: Some("owner:deck".into()),
            since: Some(at(0)),
            handoff_mode: None,
            handoffs: vec![],
            unresolved: vec![],
            exclusions: vec![],
            conditions: vec![],
            prior_boots: None,
            withdrawn: vec![],
            late_auto_merge: vec![],
            external_work_ready: false,
            cancelled_unconfirmed: false,
            overlong: false,
            checked_at: at(revision),
            read_only: None,
        }
    }

    fn whole_deck() -> BotScope {
        BotScope {
            kind: BotScopeKind::InstanceAll,
            repo: None,
            partition: None,
        }
    }

    fn with_item(mut status: BotControlStatus) -> BotControlStatus {
        status.unresolved = vec![BotUnresolvedView {
            code: "bot_pause_stop_evidence_timeout".into(),
            target: "run-1".into(),
            scope: whole_deck(),
            detail: String::new(),
            item_id: Some("item-1".into()),
            origin_generation: Some(2),
            blocks_pause: Some(true),
        }];
        status
    }

    fn offline() -> ClientError {
        ClientError::Offline("時間切れ".into())
    }

    fn refused(kind: ApiErrorKind, message: &str) -> ClientError {
        ClientError::Api(ApiError::new(kind, message))
    }

    fn fenced() -> ClientError {
        refused(ApiErrorKind::Conflict, "bot_pause_fenced: 版が古い")
    }

    impl Control {
        /// 今送った読み取りが、すぐ返った。
        fn see(&mut self, status: BotControlStatus) {
            let mark = self.mark();
            self.read(mark, Ok(status), 0.0);
        }
    }

    fn seeing(status: BotControlStatus) -> Control {
        let mut control = Control::default();
        control.see(status);
        control
    }

    /// 押して、送る要求を作るまで。
    fn press(control: &mut Control, id: &str) -> Option<BotControlCommand> {
        control.ask();
        control.start("", || id.into())
    }

    fn text(control: &Control) -> &str {
        match control.message.as_ref() {
            Some(Message::Info(t) | Message::Warn(t) | Message::Error(t)) => t,
            None => "",
        }
    }

    #[test]
    fn the_second_press_sends_nothing() {
        let mut control = seeing(status(BotPhase::Running, 5));
        control.ask();
        let sent = control.start(" 手で直す ", || "a".into()).unwrap();
        assert_eq!(sent.note.as_deref(), Some("手で直す"));
        assert_eq!(sent.expected_revision, 5);
        // 送っている間は、確かめの文も出せず、もう1度も送れない。
        assert_eq!(control.start("", || "b".into()), None);
        assert_eq!(press(&mut control, "c"), None);
        control.see(status(BotPhase::Pausing, 6));
        assert!(
            matches!(control.step, Step::Sending(..)),
            "読み直しでは終わらない"
        );
        control.finish();
        assert_eq!(control.can_press(), Some(BotOperation::CancelPause));
    }

    #[test]
    fn nothing_can_be_sent_without_the_question() {
        let mut control = seeing(status(BotPhase::Running, 5));
        assert_eq!(control.start("", || "a".into()), None);
        control.ask();
        control.decline();
        assert_eq!(control.start("", || "a".into()), None);
    }

    #[test]
    fn a_status_that_cannot_be_confirmed_takes_the_buttons_away() {
        let mut control = seeing(status(BotPhase::Paused, 5));
        assert_eq!(control.can_press(), Some(BotOperation::Resume));
        let mark = control.mark();
        control.read(mark, Err(offline()), 0.0);
        assert_eq!(control.can_press(), None);
        assert_eq!(
            control.band(),
            Some(Band::Unconfirmed {
                at: at(5),
                then: "bot は停止中です".into()
            })
        );
        control.see(status(BotPhase::Paused, 5));
        assert_eq!(control.can_press(), Some(BotOperation::Resume));
        control.offline = true;
        assert_eq!(control.can_press(), None);
        assert!(matches!(control.band(), Some(Band::Unconfirmed { .. })));
    }

    #[test]
    fn a_screen_that_may_not_operate_offers_nothing() {
        let mut only_read = status(BotPhase::Running, 1);
        only_read.read_only = Some("トークンがない".into());
        let mut control = seeing(only_read);
        assert_eq!(control.can_press(), None);
        assert_eq!(press(&mut control, "a"), None);
    }

    #[test]
    fn a_change_from_another_device_closes_the_question() {
        let mut control = seeing(status(BotPhase::Running, 5));
        control.ask();
        control.see(status(BotPhase::Running, 6));
        assert!(matches!(control.step, Step::Asking(..)), "版だけなら続ける");
        control.see(status(BotPhase::Pausing, 7));
        assert_eq!(control.step, Step::Idle);
        assert!(text(&control).contains("状態が変わった"));
        assert_eq!(control.start("", || "a".into()), None);
    }

    #[test]
    fn a_question_about_cancelling_follows_the_scopes_that_would_stay() {
        let mut control = seeing(status(BotPhase::Pausing, 5));
        control.ask();
        control.see(with_item(status(BotPhase::Pausing, 6)));
        // 増えた範囲は、読んでからでないと送れない。
        assert_eq!(control.start("", || "a".into()), None);
        assert!(text(&control).contains("範囲が増えました"));
        control.ask();
        control.see(status(BotPhase::Pausing, 7));
        assert!(matches!(control.step, Step::Asking(..)), "減ったなら続ける");
    }

    #[test]
    fn a_stale_revision_is_resent_once() {
        let mut control = seeing(status(BotPhase::Pausing, 5));
        let sent = press(&mut control, "a").unwrap();
        assert!(control.failed(&sent, &fenced()));
        control.see(status(BotPhase::Pausing, 6));
        let again = control.again(&sent, false, || "b".into()).unwrap();
        assert_eq!((again.expected_revision, &*again.request_id), (6, "b"));
        assert!(control.failed(&again, &fenced()));
        control.see(status(BotPhase::Pausing, 7));
        assert_eq!(control.again(&again, true, || "c".into()), None);
        assert!(text(&control).contains("続けて変わって"));
    }

    #[test]
    fn a_cancel_is_asked_again_when_more_would_stay() {
        let mut control = seeing(status(BotPhase::Pausing, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &fenced());
        control.see(with_item(status(BotPhase::Pausing, 6)));
        assert_eq!(control.again(&sent, false, || "b".into()), None);
        control.finish();
        assert_eq!(control.step, Step::Idle);
        assert!(text(&control).contains("範囲が増えました"));
    }

    #[test]
    fn a_resend_that_succeeds_leaves_no_word_of_the_failure_before_it() {
        let mut control = seeing(status(BotPhase::Pausing, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.see(status(BotPhase::Pausing, 5));
        control.finish();
        let resent = press(&mut control, "b").unwrap();
        control.failed(&resent, &fenced());
        control.see(status(BotPhase::Pausing, 6));
        assert!(control.again(&resent, false, || "c".into()).is_some());
        control.see(status(BotPhase::Running, 7));
        control.finish();
        assert_eq!(control.message, None);
    }

    #[test]
    fn closing_the_panel_puts_read_words_away_but_not_an_open_question() {
        let mut control = seeing(status(BotPhase::Running, 5));
        control.ask();
        control.see(status(BotPhase::Pausing, 6));
        assert!(control.needs_a_look());
        control.decline();
        assert_eq!(control.message, None);
        // 送っている間と、届いたか分からない間は残す。
        let sent = press(&mut control, "a").unwrap();
        control.decline();
        assert!(matches!(control.step, Step::Sending(..)));
        control.failed(&sent, &offline());
        control.finish();
        control.decline();
        assert!(text(&control).contains("届いたか分かりません"));
    }

    #[test]
    fn another_device_that_was_first_is_told_with_the_state_now() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &fenced());
        control.see(status(BotPhase::Pausing, 6));
        assert_eq!(control.again(&sent, false, || "b".into()), None);
        control.finish();
        assert!(text(&control).contains("ほかの操作が先"));
        assert!(text(&control).contains("止めています"));
        assert_eq!(control.step, Step::Idle);
    }

    #[test]
    fn a_lost_answer_is_not_called_a_success_and_the_same_request_is_sent_again() {
        let mut control = seeing(status(BotPhase::Paused, 5));
        let sent = press(&mut control, "a").unwrap();
        assert!(!control.failed(&sent, &offline()));
        assert!(text(&control).contains("届いたか分かりません"));
        assert!(text(&control).contains("遅れて再開"));
        // 読み直せるまでは押せない。
        let mark = control.mark();
        control.read(mark, Err(offline()), 0.0);
        control.finish();
        assert_eq!(press(&mut control, "b"), None);
        // 版が変わっていなければ、注意を残したまま、同じ要求をもう1度送る。
        control.see(status(BotPhase::Paused, 5));
        assert!(matches!(control.band(), Some(Band::Unsure(_))));
        control.ask();
        assert!(text(&control).contains("届いたか分かりません"));
        assert_eq!(control.start("", || "c".into()).unwrap(), sent);
    }

    #[test]
    fn a_request_that_never_arrives_is_given_up_after_a_while() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.finish();
        for (now_ms, waiting) in [(10.0, true), (100_000.0, true), (120_010.0, false)] {
            let mark = control.mark();
            control.read(mark, Ok(status(BotPhase::Running, 5)), now_ms);
            assert_eq!(control.unsure.is_some(), waiting, "{now_ms}");
        }
        assert!(text(&control).contains("届いていないようです"));
        // 欄を閉じていても気づけるよう、読み終えるまで帯に残す。
        assert!(
            matches!(control.band(), Some(Band::Unsure(t)) if t.contains("届いていないようです"))
        );
        let mut elsewhere = control.clone();
        control.decline();
        assert_eq!(control.band(), None);
        // ほかの端末から止まったら、今の状態を出す。動き出したあとに、古い知らせへ戻らない。
        elsewhere.see(status(BotPhase::Paused, 6));
        assert!(matches!(elsewhere.band(), Some(Band::Now { .. })));
        elsewhere.see(status(BotPhase::Running, 7));
        assert_eq!(elsewhere.band(), None);
        assert_ne!(press(&mut control, "b").unwrap(), sent);
    }

    #[test]
    fn a_request_that_lost_to_another_stays_on_the_band_until_it_is_read() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.finish();
        control.see(status(BotPhase::Running, 6));
        assert!(
            matches!(control.band(), Some(Band::Unsure(t)) if t.contains("行われませんでした"))
        );
        control.decline();
        assert_eq!(control.band(), None);

        // 止まっている間は、今の状態のほうを出す。
        let mut control = seeing(status(BotPhase::Paused, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.finish();
        control.see(status(BotPhase::Paused, 6));
        assert!(matches!(control.band(), Some(Band::Now { .. })));
        assert!(text(&control).contains("行われませんでした"));
    }

    #[test]
    fn pressing_again_is_not_given_up_while_it_is_on_its_way() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.finish();
        let mark = control.mark();
        control.read(mark, Ok(status(BotPhase::Running, 5)), 0.0);
        control.ask();
        assert_eq!(control.start("", || "b".into()).unwrap(), sent);
        // 押し直す前に送っていた読み取りが、待つ長さを過ぎて返る。
        control.read(mark + 1, Ok(status(BotPhase::Running, 5)), 130_000.0);
        assert_eq!(control.message, None);
        control.see(status(BotPhase::Pausing, 6));
        control.landed(sent.op);
        control.finish();
        assert!(text(&control).contains("届いていました"));
    }

    #[test]
    fn a_request_that_went_through_is_told_even_when_the_state_cannot_be_read() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        let mark = control.mark();
        control.read(mark, Err(offline()), 0.0);
        control.landed(sent.op);
        control.finish();
        assert!(text(&control).contains("届きましたが"));
        assert!(control.needs_a_look());
        // 読めるようになったら消える。
        control.see(status(BotPhase::Pausing, 6));
        assert_eq!(control.message, None);

        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.see(status(BotPhase::Pausing, 6));
        control.landed(sent.op);
        assert_eq!(control.message, None);
    }

    #[test]
    fn a_request_that_had_arrived_is_told_so() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.finish();
        control.see(status(BotPhase::Pausing, 6));
        assert!(text(&control).contains("届いていました"));
        assert!(!matches!(control.band(), Some(Band::Unsure(_))));

        // 押し直しが版の違いで断られたときも、自分の分が先に済んだだけなら、ほかの操作とは言わない。
        let mut control = seeing(status(BotPhase::Running, 5));
        let sent = press(&mut control, "a").unwrap();
        control.failed(&sent, &offline());
        control.see(status(BotPhase::Running, 5));
        control.finish();
        let resent = press(&mut control, "b").unwrap();
        control.failed(&resent, &fenced());
        control.see(status(BotPhase::Pausing, 6));
        assert_eq!(control.again(&resent, false, || "c".into()), None);
        assert!(
            text(&control).contains("届いていました"),
            "{}",
            text(&control)
        );
    }

    #[test]
    fn a_refusal_shows_the_words_without_the_code() {
        let mut control = seeing(status(BotPhase::Paused, 5));
        let sent = press(&mut control, "a").unwrap();
        let why = refused(
            ApiErrorKind::Conflict,
            "bot_pause_handoff_unresolved: 確認対象が残っている",
        );
        assert!(!control.failed(&sent, &why));
        assert_eq!(
            control.message,
            Some(Message::Error("確認対象が残っている".into()))
        );
    }

    #[test]
    fn a_late_answer_does_not_turn_the_state_back() {
        let mut control = seeing(status(BotPhase::Running, 5));
        let early = control.mark();
        control.see(status(BotPhase::Pausing, 6));
        control.read(early, Ok(status(BotPhase::Running, 5)), 0.0);
        assert_eq!(control.status.as_ref().unwrap().revision, 6);
        control.read(early, Err(offline()), 0.0);
        assert_eq!(control.lost, None, "遅れた失敗も捨てる");
        // 同じ版でも、台帳から作る欄は変わる。新しく読んだほうを受ける。
        let mut newer = status(BotPhase::Pausing, 6);
        newer.checked_at = at(60);
        control.read(early, Ok(newer), 0.0);
        assert_eq!(control.status.as_ref().unwrap().checked_at, at(60));
        // 写しから戻して版が下がった。あとから送った読み取りなら受ける。
        control.see(status(BotPhase::Running, 1));
        assert_eq!(control.status.as_ref().unwrap().revision, 1);
    }

    #[test]
    fn the_state_is_asked_often_only_for_a_while() {
        let mut control = seeing(status(BotPhase::Running, 5));
        assert_eq!(control.wait_ms(false, 0.0), 60_000);
        assert_eq!(control.wait_ms(true, 0.0), 300_000);
        control.see(status(BotPhase::Pausing, 6));
        assert_eq!(control.wait_ms(false, 1_000.0), 3_000);
        assert_eq!(control.wait_ms(false, 121_000.0), 20_000);
        assert_eq!(control.wait_ms(true, 1_000.0), 30_000);
        let mark = control.mark();
        control.read(mark, Err(offline()), 1_000.0);
        assert_eq!(control.wait_ms(false, 1_000.0), 10_000);
        control.see(status(BotPhase::Paused, 7));
        assert_eq!(control.wait_ms(false, 200_000.0), 30_000);
    }

    #[test]
    fn the_panel_lists_what_keeps_the_stop_open_and_what_was_taken_off() {
        let time = |at: Timestamp| format!("T{}", at.unix_secs() - T0);
        let titles = |status: &BotControlStatus| -> Vec<Option<String>> {
            sections(status, time)
                .into_iter()
                .map(|s| s.title)
                .collect()
        };
        assert_eq!(sections(&status(BotPhase::Running, 1), time), []);

        let mut now = with_item(status(BotPhase::Pausing, 2));
        now.note = Some("手で直す".into());
        let shown = sections(&now, time);
        let words: Vec<&str> = shown[0].rows.iter().map(|r| &*r.text).collect();
        assert_eq!(
            words[..2],
            ["T0 に、画面 から止めました。", "メモ：手で直す"]
        );
        assert_eq!(
            shown[1].title.as_deref(),
            Some("停止済みになるのを妨げているもの（1 件）")
        );
        assert!(!words.iter().any(|w| w.contains("確かめています")));
        now.unresolved.clear();
        let shown = sections(&now, time);
        assert!(
            shown[0]
                .rows
                .iter()
                .any(|r| r.text.contains("確かめています"))
        );

        let mut paused = status(BotPhase::Paused, 3);
        paused.withdrawn = vec![BotWithdrawnView {
            repo: "example/a".into(),
            pr: 7,
            detail: "キューのラベルを外した".into(),
            at: at(1),
        }];
        assert_eq!(
            titles(&paused),
            [None, Some("停止中に外した PR（1 件）".into())]
        );
        let row = &sections(&paused, time)[1].rows[0];
        assert_eq!(row.text, "example/a#7");
        assert_eq!(
            row.href.as_deref(),
            Some("https://github.com/example/a/pull/7")
        );

        // 動いている間に残っている保護には、解き方を添える。
        let mut held = with_item(status(BotPhase::Running, 4));
        held.unresolved[0].code = "bot_pause_manual_hold_required".into();
        held.unresolved[0].blocks_pause = None;
        let shown = sections(&held, time);
        assert_eq!(shown[0].title.as_deref(), Some("残っている保護（1 件）"));
        assert!(shown[0].rows[0].notes[1].contains("release item-1"));
    }

    #[test]
    fn the_band_shows_while_stopped_and_while_a_cancelled_stop_still_holds() {
        assert_eq!(seeing(status(BotPhase::Running, 1)).band(), None);
        let mut long = status(BotPhase::Paused, 1);
        long.overlong = true;
        assert_eq!(
            seeing(long).band(),
            Some(Band::Now {
                text: "bot は停止中です".into(),
                since: Some(at(0)),
                overlong: true
            })
        );
        let mut held = status(BotPhase::Running, 1);
        held.exclusions = vec![BotExclusionView {
            exclusion_id: "excl-1".into(),
            scope: whole_deck(),
            origin_generation: 1,
            source: "local_hold".into(),
        }];
        let Some(Band::Now { text, since, .. }) = seeing(held).band() else {
            panic!("帯が出ない");
        };
        assert!(text.contains("止まったまま"));
        assert_eq!(since, None, "止めた時刻は、もう今の話ではない");
    }
}
