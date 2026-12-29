//! 止めた後に残ったコマンド（#90 設計 v2.9l 2.6）。
//!
//! ターンが終わっても、始めたコマンドが裏で動き続けることがある。「止める」で終わったターンの後に残っていれば、
//! 止まったと分かるまで「止める途中」のままにし、期限が来れば見張りが世代を回収する。ふつうに終わったときは止めない。

use std::collections::{HashMap, HashSet};

use deck_api::Timestamp;
use serde_json::{Value, json};

use super::requests::Request;
use super::{Call, CodexSession, Stop, StopOf};
use crate::SessionOutput;

#[derive(Debug, Default)]
pub(super) struct Leftover {
    /// 動いている `commandExecution` の item の ID と、始めたターン。
    running: HashMap<String, Option<String>>,
    rpc: Rpc,
    /// 今の `list` を出した時に知っていたコマンドと、その時に残っていたか。
    known: HashMap<String, bool>,
    /// `list` に、始まりを見ていない端末があった。
    unknown: bool,
}

/// `clean` と `list` は、合わせて同時に1つまで。
#[derive(Debug, Default, PartialEq, Eq)]
enum Rpc {
    #[default]
    None,
    Waiting,
    /// 応答が来た。まだ残っていれば、見張りの合図で `list` を出し直す。
    Answered,
    /// もう出さない。コマンドが自分で終わるか、期限が来るのを待つ。
    Failed,
}

impl CodexSession {
    pub(super) fn command_started(&mut self, id: &str, params: &Value) {
        let turn = params.get("turnId").and_then(Value::as_str);
        let turn = turn.or_else(|| self.current_turn.as_ref().map(|turn| turn.0.as_str()));
        let turn = turn.map(String::from);
        self.left.running.insert(id.to_string(), turn);
    }

    pub(super) fn command_runs(&self, id: Option<&Value>) -> bool {
        let id = id.and_then(Value::as_str);
        id.is_some_and(|id| self.left.running.contains_key(id))
    }

    /// 動いていると分かっていたコマンドなら `true`。
    pub(super) fn command_ended(&mut self, id: Option<&Value>) -> bool {
        let id = id.and_then(Value::as_str);
        id.is_some_and(|id| self.left.running.remove(id).is_some())
    }

    pub(super) fn forget_commands(&mut self) {
        self.left = Leftover::default();
    }

    /// 終わったターンのものか。動いているターンと、応答待ちの発言のものは、残ったコマンドに数えない。
    fn is_left(&self, turn: Option<&str>) -> bool {
        let running = self.current_turn.as_ref().map(|turn| turn.0.as_str());
        turn.is_some_and(|turn| self.completed_turns.iter().any(|done| done == turn))
            || (self.starting.is_none() && running.is_none_or(|now| turn.is_some_and(|t| t != now)))
    }

    /// 残ったコマンドの数。
    pub(super) fn left_commands(&self) -> usize {
        let turns = self.left.running.values();
        turns.filter(|turn| self.is_left(turn.as_deref())).count()
    }

    /// `stop` で止めるコマンドが、まだ動いている。Deck が止めたときは、そのターンのものだけを見る。
    fn holds(&self, stop: &Stop) -> bool {
        let turns = &mut self.left.running.values();
        turns.any(|turn| {
            let of = |turn: &String| stop.user || stop.turns.contains(turn);
            self.is_left(turn.as_deref()) && turn.as_ref().is_none_or(of)
        }) || (stop.user && self.left.unknown)
    }

    /// 止めた相手が終わった。`turn` のコマンドなどが残っていれば、同じ期限のまま、コマンドの終わりを待つ印に替える。
    /// 後で [`Self::clean_up`] を呼ぶ。
    pub(super) fn finish_stop(&mut self, what: &StopOf, turn: Option<&str>) {
        let Some(at) = self.stops.iter().position(|stop| stop.what == *what) else {
            return;
        };
        let mut stop = self.stops.remove(at);
        stop.what = StopOf::Commands;
        stop.sent = false;
        stop.turns.extend(turn.map(String::from));
        if !self.closing && self.holds(&stop) {
            self.merge_stop(stop);
        }
    }

    /// 利用者の「止める」。もう止めている途中のものも、利用者が頼んだことにする。動いているターンがなければ、残った
    /// コマンドを止める。
    pub(super) fn stop_commands(&mut self, now: Timestamp, out: &mut SessionOutput) {
        for stop in &mut self.stops {
            // Deck の `clean` が失敗していたら、もう1回だけ出す。
            stop.sent &= stop.user || stop.what != StopOf::Commands || self.left.rpc != Rpc::Failed;
            stop.user = true;
        }
        if self.stops.is_empty() && !self.closing && self.left_commands() > 0 {
            self.mark_stop(StopOf::Commands, true, out);
        }
        if self.cleaning() {
            self.clean_up(now, out);
            self.settle_state();
        }
    }

    pub(super) fn cleaning(&self) -> bool {
        self.stops.iter().any(|stop| stop.what == StopOf::Commands)
    }

    /// 残ったコマンドが終わっていれば印を消す。まだなら、`clean` を1回出す。応答を待つ間は
    /// 終わりにしない（応答は受付だけのこともあるが、その後の要求は `clean` の後ろに並ぶ）。
    pub(super) fn clean_up(&mut self, now: Timestamp, out: &mut SessionOutput) {
        let commands = |stop: &Stop| stop.what == StopOf::Commands;
        let Some(at) = self.stops.iter().position(commands) else {
            return;
        };
        if self.fatal || self.left.rpc == Rpc::Waiting {
            return;
        }
        if !self.holds(&self.stops[at]) {
            self.stops.remove(at);
            self.left.rpc = Rpc::None;
            self.left.unknown = false;
            self.settle_state();
            self.refresh(now, out);
        } else if !self.stops[at].sent {
            self.stops[at].sent = true;
            self.left.unknown = false;
            self.ask_terminals(Call::Clean, Request::TerminalsClean, out);
        }
    }

    /// まだ残っていれば、`list` を出し直す。
    pub(super) fn recheck_commands(&mut self, serial: u64, out: &mut SessionOutput) {
        let sent = |stop: &Stop| stop.what == StopOf::Commands && stop.serial == serial;
        if !self.fatal && self.left.rpc == Rpc::Answered && self.stops.iter().any(sent) {
            let running = self.left.running.iter();
            let known = running.map(|(id, turn)| (id.clone(), self.is_left(turn.as_deref())));
            self.left.known = known.collect();
            self.ask_terminals(Call::Terminals, Request::TerminalsList, out);
        }
    }

    fn ask_terminals(&mut self, call: Call, request: Request, out: &mut SessionOutput) {
        self.left.rpc = Rpc::Waiting;
        let frame = self.call(call, request, json!({ "threadId": self.thread_id }));
        out.replies.push(frame);
    }

    pub(super) fn cleaned(&mut self, ok: bool, now: Timestamp, out: &mut SessionOutput) {
        self.left.rpc = if ok { Rpc::Answered } else { Rpc::Failed };
        self.clean_up(now, out);
        let serial = self.stops.iter().find(|stop| stop.what == StopOf::Commands);
        if let Some(serial) = serial.map(|stop| stop.serial) {
            self.recheck_commands(serial, out);
        }
    }

    pub(super) fn listed(
        &mut self,
        result: Option<&Value>,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let data = result.and_then(|result| result.get("data")?.as_array());
        let ids =
            data.and_then(|data| data.iter().map(|one| one.get("itemId")?.as_str()).collect());
        let ids: Option<HashSet<&str>> = ids;
        self.left.rpc = if ids.is_some() {
            Rpc::Answered
        } else {
            Rpc::Failed
        };
        // 続きのページがあれば、全部は見えていない。
        let whole =
            result.is_some_and(|result| result.get("nextCursor").is_none_or(Value::is_null));
        if let Some(ids) = ids.filter(|_| whole) {
            let known = std::mem::take(&mut self.left.known);
            let mut running = std::mem::take(&mut self.left.running);
            self.left.unknown = ids
                .iter()
                .any(|id| !known.contains_key(*id) && !running.contains_key(*id));
            // `list` を出した時に残っていなかったもの（後から始まったか、動いているターンのもの）は、載っていなくても
            // 分からない。
            running.retain(|id, turn| {
                ids.contains(id.as_str())
                    || known.get(id) != Some(&true)
                    || !self.is_left(turn.as_deref())
            });
            self.left.running = running;
        }
        self.clean_up(now, out);
    }
}
