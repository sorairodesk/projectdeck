//! 版を切り替える前に、動いている作業を操作の切れ目で一時停止するための型（#1237）。
//!
//! 一時停止は [`crate::ExecutorSession::set_pausing`] で頼む。印を付けた会話は、いちばん外側の操作が1つも動いて
//! いない所まで来ると、結果を受けた同じ処理の中で自分に中断を出す（外から見張って送ると、その間に次の操作が
//! 始まる）。止まったことは [`PauseStop`] で1件ずつ受け取る。
//!
//! Claude Code の中断は、裏のサブエージェントも一緒に止める（裏の Bash は続く）。止めたものは
//! [`PauseStop::agents`] に入れる。

use deck_api::{SessionId, Timestamp};
use serde_json::Value;

/// ターンの外でも動き続ける裏の作業。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundTask {
    /// CLI が付けた ID（`task_id`）。
    pub id: String,
    /// 1回の実行ごとの ID。同じ作業を起こし直すと変わる。
    pub run_id: Option<String>,
    /// CLI の種類（`local_bash`・`local_agent` など）。言わない古い CLI では空。
    pub kind: String,
    /// Claude が付けた説明。データとして扱い、出すときは改行と秘密の値を落とす。
    pub description: String,
    pub since: Option<Timestamp>,
    /// 見張りなど、作業ではないもの。
    pub ambient: bool,
}

impl BackgroundTask {
    /// サブエージェントや workflow。CLI は、これが動いている間は「実行中」と言い、中断すると止める。
    /// 裏の Bash は、どちらも違う。
    pub fn is_agent(&self) -> bool {
        !self.ambient && !self.kind.is_empty() && self.kind != "local_bash"
    }

    /// `background_tasks_changed` の `tasks` の1つ。
    pub(crate) fn read(task: &Value) -> Self {
        let text = |key: &str| task[key].as_str().unwrap_or_default().to_string();
        Self {
            id: text("task_id"),
            run_id: task["run_id"].as_str().map(String::from),
            kind: text("task_type"),
            description: text("description"),
            since: task["start_time"]
                .as_i64()
                .and_then(|ms| Timestamp::from_unix_secs(ms.div_euclid(1000))),
            ambient: task["ambient"].as_bool() == Some(true),
        }
    }

    fn same_run(&self, other: &Self) -> bool {
        self.id == other.id && self.run_id == other.run_id
    }
}

/// いちばん外側で動いている操作（ツールの呼び出し1つ）。引数は持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTool {
    pub tool_use_id: String,
    pub name: String,
    pub since: Timestamp,
}

/// 今の様子。読むだけで、何も変えない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PauseView {
    /// ターンの途中か（権限の確認を待っている間も含む）。裏のサブエージェントだけが動く会話は、
    /// `SessionState::Working` に見えるが、途中ではない。
    pub in_turn: bool,
    pub tools: Vec<RunningTool>,
    pub background: Vec<BackgroundTask>,
    /// 最後に Deck が発言を渡したあとに、利用者か bot が止めた。
    pub stopped_by_other: bool,
    /// Deck の発言でなく、CLI が自分で始めたターン（裏の作業の知らせなど）の途中。
    pub own_turn: bool,
    /// 最後にターンが終わった時刻。まだ終わっていなければ `None`。
    pub turn_ended: Option<Timestamp>,
}

/// 何が止まったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseKind {
    /// ターンを切れ目で止めた。続きを頼む。
    Turn,
    /// ターンは普通に終わり、一時停止の中断が、裏のサブエージェントだけを止めた（すれ違い）。
    AgentsOnly,
}

/// 一時停止で止まった知らせ。[`crate::AgentRuntime::take_stops`] で1回だけ取り出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauseStop {
    pub session: SessionId,
    pub at: Timestamp,
    pub kind: PauseKind,
    /// 途中で止まった操作の名前（中断と始まりがすれ違ったもの）。
    pub tools: Vec<String>,
    /// 中断が一緒に止めた、裏のサブエージェント。
    pub agents: Vec<BackgroundTask>,
    /// Deck の発言でなく、CLI が自分で始めたターン（裏の作業の知らせなど）を止めた。
    pub own_turn: bool,
    /// 取り出すまでに、利用者か bot が止めた。
    pub stopped_by_other: bool,
}

/// 順番待ちの会話が、メモリにだけ持っている発言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingMessages {
    pub session: SessionId,
    pub messages: Vec<(String, Vec<crate::ImageInput>)>,
}

/// 送った中断は、だれが頼んだか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoppedBy {
    /// 一時停止。
    Pause,
    /// 利用者・bot の停止と、プロセスを終わらせるための中断。
    Other,
    /// 「今すぐ伝える」（#487）。会話は止まらず、すぐあとに渡した発言で続く。
    Overtaken,
}

/// 「今すぐ伝える」で途中で止めたターンの `stop_reason`。止めた人のいる `interrupted` と違い、同じ会話が
/// すぐ続くので、止まった・失敗した・続きを頼む、のどれにも数えない。
pub const OVERTAKEN: &str = "overtaken";

/// 送って、結果を待っている中断。
#[derive(Debug)]
pub(crate) struct Interrupting {
    pub by: StoppedBy,
    request_id: String,
    /// CLI が受け取った（`control_response`）。まだなら、このあとのターンに当たるかもしれない。
    received: bool,
    /// 止める相手のターンの `result` がまだ来ていない。`false` なら、`idle` だけで片付く（ターンの外で
    /// 送った中断には `result` が返らない）。
    needs_result: bool,
    /// 今のターンで `idle` が来た。`idle` と `result` は、どちらが先に来るか決まっていない。
    got_idle: bool,
    /// 前の中断が片付かないうちに送った。次に来る中断の `result` は、前の分かもしれない。
    second: bool,
    /// 中断で途中になった操作の名前。
    cut: Vec<String>,
}

impl Interrupting {
    /// `idle` は、送る前に `idle` まで来ていたか。`before` は、まだ片付いていない前の中断。途中になった操作は
    /// 引き継ぐ。
    pub fn new(
        by: StoppedBy,
        request_id: String,
        needs_result: bool,
        idle: bool,
        before: Option<Self>,
    ) -> Self {
        Self {
            by,
            request_id,
            received: false,
            needs_result,
            got_idle: idle,
            second: before.is_some(),
            cut: before.map(|sent| sent.cut).unwrap_or_default(),
        }
    }

    /// 中断で終わったあいだに途中になった操作を足す。
    pub fn cut(&mut self, tool: String) {
        self.cut.push(tool);
    }
}

/// [`Interrupting`] を、中断の `result` で進める。止めた人と、途中になった操作を返す。続けて送った2つ目がまだ
/// 受け取られていなければ、次のターンに当たるので残す（受け取りは、必ず中断の `result` より先に来る）。
pub(crate) fn cut_turn(slot: &mut Option<Interrupting>) -> Option<(StoppedBy, Vec<String>)> {
    let sent = slot.as_mut()?;
    let ended = (sent.by, std::mem::take(&mut sent.cut));
    if sent.second && !sent.received {
        sent.second = false;
        sent.needs_result = false;
    } else {
        *slot = None;
    }
    Some(ended)
}

/// [`Interrupting`] を、中断でない `result` で進める。片付いたら `None` になる。
pub(crate) fn plain_result(slot: &mut Option<Interrupting>) {
    if let Some(sent) = slot {
        // 受け取ったあとに普通に終わったなら、何も止めずに使い終わっている。順番待ちの発言があると、
        // CLI は `idle` を出さずに次のターンを始めるので、`idle` を待たない。受け取りが来ないまま2つ目の
        // ターンまで普通に終わったときも、もう待たない。
        let another = !std::mem::take(&mut sent.needs_result);
        if sent.received || another {
            *slot = None;
        }
    }
}

/// [`Interrupting`] を `idle` で進める。
pub(crate) fn idle(slot: &mut Option<Interrupting>) {
    if let Some(sent) = slot {
        sent.got_idle = true;
        if sent.received && !sent.needs_result {
            *slot = None;
        }
    }
}

/// [`Interrupting`] を、CLI の受け取りで進める。
pub(crate) fn received(slot: &mut Option<Interrupting>, value: &Value) {
    if let Some(sent) = slot
        && value["response"]["request_id"] == sent.request_id.as_str()
    {
        sent.received = true;
        if sent.got_idle && !sent.needs_result {
            *slot = None;
        }
    }
}

/// Deck の発言への返事が来た。「今すぐ伝える」の中断が、相手のターンの普通の終わりとすれ違い、受け取りも済んで
/// いれば、何も止めずに使い終わっている。残すと、返事のターンの失敗を割り込みと取り違える。
pub(crate) fn replied(slot: &mut Option<Interrupting>) {
    if slot
        .as_ref()
        .is_some_and(|sent| sent.by == StoppedBy::Overtaken && sent.received && !sent.needs_result)
    {
        *slot = None;
    }
}

/// 「今すぐ伝える」の中断を、CLI がまだ受け取っていないか。続けて渡した発言も、まだ読まれていない。
pub(crate) fn unread_overtake(slot: Option<&Interrupting>) -> bool {
    slot.is_some_and(|sent| sent.by == StoppedBy::Overtaken && !sent.received)
}

/// 次のターンが始まった。`idle` まで来たのに `result` の来なかった中断は下ろす。まだ受け取っていない
/// 中断は、このターンに当たる。
pub(crate) fn next_turn(slot: &mut Option<Interrupting>) {
    if let Some(sent) = slot
        && std::mem::take(&mut sent.got_idle)
        && sent.received
    {
        *slot = None;
    }
}

/// 一時停止の中断を送ってから、その受け取り（`control_response`）が来るまでに止まったサブエージェント。
/// 止まった知らせは、受け取りより先に来る。
#[derive(Debug)]
pub(crate) struct KillWatch {
    request_id: String,
    /// 送った時に動いていたもの。
    running: Vec<BackgroundTask>,
    pub killed: Vec<BackgroundTask>,
    /// 受け取りが来た。
    pub answered: bool,
}

impl KillWatch {
    /// `before` は、まだ知らせていない前の中断の分。
    pub fn new(request_id: String, running: &[BackgroundTask], before: Option<Self>) -> Self {
        Self {
            request_id,
            running: running.iter().filter(|t| t.is_agent()).cloned().collect(),
            killed: before.map(|watch| watch.killed).unwrap_or_default(),
            answered: false,
        }
    }

    /// CLI の知らせ1行。`now_running` は今の一覧。
    pub fn system(&mut self, value: &Value, now_running: &[BackgroundTask]) {
        let stopped = match value["subtype"].as_str() {
            // 再開したときの「前に終わらなかった」は、確かめずに `stopped` と書かれる。
            Some("task_notification") => {
                value["status"] == "stopped" && value["reason"] != "unfinished_at_resume"
            }
            Some("task_updated") => value["patch"]["status"] == "killed",
            _ => false,
        };
        // サブエージェントの中の操作は、そのサブエージェントと一緒に数える。
        if self.answered || !stopped || value["owned_by_subagent"] == true {
            return;
        }
        let task = self.running.iter().chain(now_running).find(|task| {
            task.is_agent()
                && value["task_id"] == task.id.as_str()
                && value["run_id"]
                    .as_str()
                    .is_none_or(|run| task.run_id.as_deref().is_none_or(|own| own == run))
        });
        if let Some(task) = task
            && !self.killed.iter().any(|known| known.same_run(task))
        {
            self.killed.push(task.clone());
        }
    }

    pub fn control_response(&mut self, value: &Value) {
        if value["response"]["request_id"] == self.request_id.as_str() {
            self.answered = true;
        }
    }
}

/// CLI の行が答えている発言の ID（`user_message_uuids`、古い版は `user_message_uuid`）。
pub(crate) fn answered(value: &Value) -> Vec<&str> {
    match value["user_message_uuids"].as_array() {
        Some(ids) => ids.iter().filter_map(Value::as_str).collect(),
        None => value["user_message_uuid"].as_str().into_iter().collect(),
    }
}
