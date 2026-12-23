//! セッションごとの手順の一覧（[`StateSnapshot::steps`](deck_api::StateSnapshot::steps)、#1226）。
//!
//! Claude Code の手順の道具の呼び出しは、ほかのツールと同じく会話の発言として保存してある。ここでは、保存した
//! 呼び出しを古い順に当てて今の一覧を作る（一覧そのものは保存しない。サービスを起こし直しても、同じ発言から
//! 同じ一覧になる）。セッションごとに一覧と、読んだ最新の発言の `seq` を覚え、次からは新しい発言だけを読む。
//!
//! 読む道具は2つの形がある。
//!
//! - 今の形：`TaskCreate` で1つ足し、`TaskUpdate` で進みや文を変える。番号は `TaskCreate` の結果の文
//!   （「Task #1 created successfully: …」）で分かる。
//! - 前の形：`TodoWrite` が、呼ぶたびに一覧の全部を渡す。
//!
//! 呼び出しは、成功した結果が届いたときに、結果の順に当てる。1回の応答に並べた `TaskCreate` と `TaskUpdate`
//! は、呼び出しが全部届いてから結果が届くので、番号を知ってから当てられる。失敗した呼び出しと、結果が届く前に
//! 止まった呼び出しは、一覧に入らない。
//!
//! 知らない形の入力や結果は、その呼び出しだけを読み飛ばす。サブエージェントの中の呼び出しは読まない（本体の
//! 一覧ではない）。すべて済んだあと、別のターンで `TaskCreate` が来たら、次の仕事の一覧として初めから数える。
//! 番号が前より小さくなったら（`/clear` のあとは1から始まる）、前の一覧の手順は外す。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use deck_api::{
    AgentSession, MAX_STEPS, STEP_TOOLS, SessionId, SessionSteps, Step, StepState, TASK_CREATE,
    TASK_UPDATE, TODO_WRITE, Timestamp, TurnId,
};
use deck_store::{DeckStore, StoreError, ToolCall, ToolOutput};
use serde_json::Value;

use super::{Inner, Service, lock};

/// 動いていないセッションの一覧を、最後の発言からどれだけ出すか（7日）。起こし直したサービスは、初めて引く
/// セッションの会話を初めから読むので、古いものまで読まないように切る。
const RECENT_SECS: i64 = 7 * 24 * 60 * 60;

/// 手順の文の長さの上限（文字）。
const TEXT_CHARS: usize = 120;

/// 1回に、初めて引くセッションを読み始めてよい時間。読む間は保存のロックを持つので、起こし直した直後にほかの
/// 要求を長く待たせないように切り、ロックを放してから残りを読む（[`Service::read_steps`]）。
const FIRST_READ_BUDGET: Duration = Duration::from_millis(200);

/// 結果を待つ呼び出しを覚えておく数。結果が届かないまま止まったものが増え続けないようにする。
const MAX_WAITING: usize = 100;

/// 手順の道具の呼び出しを読む先。サービスでは保存（[`DeckStore`]）。
pub(crate) trait StepSource {
    /// `sessions` のそれぞれの、最新の発言の `seq` と時刻。
    fn latest(&self, sessions: &[SessionId]) -> Result<Latest, StoreError>;
    fn calls(&self, session: &SessionId, after: Option<u32>) -> Result<Vec<ToolCall>, StoreError>;
    fn outputs(
        &self,
        session: &SessionId,
        calls: &[String],
        after: Option<u32>,
    ) -> Result<Vec<ToolOutput>, StoreError>;
}

type Latest = HashMap<SessionId, (u32, Timestamp)>;

impl StepSource for dyn DeckStore {
    fn latest(&self, sessions: &[SessionId]) -> Result<Latest, StoreError> {
        self.latest_messages(sessions)
    }

    fn calls(&self, session: &SessionId, after: Option<u32>) -> Result<Vec<ToolCall>, StoreError> {
        self.tool_calls(session, &STEP_TOOLS, after)
    }

    fn outputs(
        &self,
        session: &SessionId,
        calls: &[String],
        after: Option<u32>,
    ) -> Result<Vec<ToolOutput>, StoreError> {
        self.tool_outputs(session, calls, after)
    }
}

/// 一覧の中の手順1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    /// `TaskUpdate` が指す番号。`TodoWrite` の手順にはない。
    task: Option<String>,
    /// 足したターン。
    turn: Option<TurnId>,
    step: Step,
}

/// 1つのセッションの今の一覧。
#[derive(Debug, Clone, Default)]
struct StepList {
    items: Vec<Item>,
    /// 最後に当てた呼び出しのターン。
    turn: Option<TurnId>,
}

/// 手順の文を、画面に出す1行にする。空なら `None`。伏字は切り詰める前に掛ける（鍵の途中で切れると、鍵の形に
/// 見えなくなる）。
fn line(value: &Value) -> Option<String> {
    let text = crate::redact::redacted(value.as_str()?);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(TEXT_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    })
}

fn state(value: &Value) -> Option<StepState> {
    match value.as_str()? {
        "pending" => Some(StepState::Pending),
        "in_progress" => Some(StepState::InProgress),
        "completed" => Some(StepState::Completed),
        _ => None,
    }
}

/// `TaskCreate` の結果の文から番号を読む。
fn created_task(text: &str) -> Option<String> {
    let id = text.trim_start().strip_prefix("Task #")?;
    let id = id.split_whitespace().next()?;
    Some(id.trim_end_matches(':').to_owned()).filter(|id| !id.is_empty())
}

impl StepList {
    /// 成功した呼び出し1つを当てる。`output` は結果の文。
    fn apply(&mut self, call: &ToolCall, output: &str) {
        let Ok(input) = serde_json::from_str::<Value>(&call.input) else {
            return;
        };
        let applied = match call.name.as_str() {
            TODO_WRITE => self.write_all(&input),
            TASK_CREATE => self.create(call, &input, output),
            TASK_UPDATE => self.update(&input, output),
            _ => None,
        };
        if applied.is_some() {
            self.turn = call.turn_id.clone();
        }
    }

    fn write_all(&mut self, input: &Value) -> Option<()> {
        let item = |todo: &Value| {
            Some(Item {
                task: None,
                turn: None,
                step: Step {
                    text: line(&todo["content"])?,
                    state: state(&todo["status"]).unwrap_or_default(),
                },
            })
        };
        self.items = input["todos"].as_array()?.iter().filter_map(item).collect();
        Some(())
    }

    fn create(&mut self, call: &ToolCall, input: &Value, output: &str) -> Option<()> {
        let text = line(&input["subject"])?;
        // 番号が分からなければ、進みを追えないので足さない。
        let task = created_task(output)?;
        let finished = self
            .items
            .iter()
            .all(|item| item.step.state == StepState::Completed);
        if finished && self.turn != call.turn_id {
            self.items.clear();
        }
        // 前のターンの手順より小さい番号が付いたら、番号が振り直されている（`/clear` のあと）。その前の手順は
        // もう進まないので外す。`TodoWrite` で書いた手順（番号がない）も、形が替わったら残さない。
        let number = |task: &str| task.parse::<u64>().ok();
        let new = number(&task);
        let earlier = |item: &Item| item.turn != call.turn_id;
        let restarted = new.is_some()
            && self
                .items
                .iter()
                .any(|item| earlier(item) && item.task.as_deref().and_then(number) >= new);
        self.items.retain(|item| {
            item.task.is_some()
                && item.task.as_ref() != Some(&task)
                && !(restarted && earlier(item))
        });
        self.items.push(Item {
            task: Some(task),
            turn: call.turn_id.clone(),
            step: Step {
                text,
                state: StepState::Pending,
            },
        });
        Some(())
    }

    fn update(&mut self, input: &Value, output: &str) -> Option<()> {
        // フックが完了を断ったときなどは、失敗の印がなく、断った文だけが届く。
        if !output.trim_start().starts_with("Updated task #") {
            return None;
        }
        let task = match &input["taskId"] {
            Value::String(id) => id.clone(),
            Value::Number(id) => id.to_string(),
            _ => return None,
        };
        let same = |item: &Item| item.task.as_ref() == Some(&task);
        let at = self.items.iter().position(same)?;
        if input["status"].as_str() == Some("deleted") {
            self.items.remove(at);
            return Some(());
        }
        let step = &mut self.items[at].step;
        if let Some(state) = state(&input["status"]) {
            step.state = state;
        }
        if let Some(text) = line(&input["subject"]) {
            step.text = text;
        }
        Some(())
    }

    fn shown(&self, session: &SessionId) -> Option<SessionSteps> {
        let total = self.items.len();
        if total == 0 {
            return None;
        }
        let count = |state| self.items.iter().filter(|i| i.step.state == state).count();
        let (done, pending) = (count(StepState::Completed), count(StepState::Pending));
        // 多すぎれば、先に済んだものから省き、それでも多ければ、まだのものを後ろから省く。
        let over = total.saturating_sub(MAX_STEPS);
        let mut skip_done = over.min(done);
        let mut keep_pending = pending.saturating_sub(over - skip_done);
        let steps = self
            .items
            .iter()
            .map(|item| &item.step)
            .filter(|step| match step.state {
                StepState::Completed if skip_done > 0 => {
                    skip_done -= 1;
                    false
                }
                StepState::Pending if keep_pending == 0 => false,
                StepState::Pending => {
                    keep_pending -= 1;
                    true
                }
                StepState::Completed | StepState::InProgress => true,
            })
            .take(MAX_STEPS)
            .cloned()
            .collect();
        Some(SessionSteps {
            session: session.clone(),
            done: u32::try_from(done).unwrap_or(u32::MAX),
            total: u32::try_from(total).unwrap_or(u32::MAX),
            steps,
        })
    }
}

/// 1つのセッションについて覚えた一覧。
#[derive(Debug, Clone, Default)]
struct Known {
    /// 当て終えた最新の発言の `seq`。まだ何も読んでいなければ `None`。
    newest: Option<u32>,
    /// 初めて読んだときに失敗したか。次に引くときは、まだ試していないものより後に読む。
    failed: bool,
    /// 結果を待つ呼び出し。
    waiting: Vec<ToolCall>,
    list: StepList,
}

/// 前のスナップショットで引いたセッションの一覧。
#[derive(Debug)]
pub(crate) struct StepsMemo {
    known: HashMap<SessionId, Known>,
    /// [`FIRST_READ_BUDGET`]。試験では変える。
    budget: Duration,
    /// まだ読もうとしていないセッションが残っているか。起こし直した直後は、読んでみるまで残っているものとする。
    /// 読もうとして失敗したものは数えない（数えると、読めない間は [`Service::read_steps`] が終わらない）。
    unread: bool,
}

impl Default for StepsMemo {
    fn default() -> Self {
        Self {
            known: HashMap::new(),
            budget: FIRST_READ_BUDGET,
            unread: true,
        }
    }
}

impl StepsMemo {
    /// `sessions` のうち、手順の一覧を書いたものの今の一覧。読めないときは、覚えている一覧のまま答える。
    pub(crate) fn steps<S: StepSource + ?Sized>(
        &mut self,
        source: &S,
        sessions: &[AgentSession],
        now: Timestamp,
    ) -> Vec<SessionSteps> {
        let mut seen = HashSet::new();
        let owned: Vec<&AgentSession> = sessions
            .iter()
            .filter(|s| s.ownership.accepts_send() && seen.insert(&s.id))
            .collect();
        let ids: Vec<SessionId> = owned.iter().map(|s| s.id.clone()).collect();
        let latest = match source.latest(&ids) {
            Ok(latest) => latest,
            Err(error) => {
                self.unread = false;
                eprintln!("deck-service: セッションの最新の発言を読めない: {error}");
                return ids
                    .iter()
                    .filter_map(|id| self.known.get(id)?.list.shown(id))
                    .collect();
            }
        };
        // 観測の時刻は、サービスを起こし直すと消えるので、最後の発言の時刻で切る。
        let mut wanted: Vec<(&SessionId, u32, Timestamp)> = owned
            .iter()
            .filter_map(|session| {
                let &(newest, at) = latest.get(&session.id)?;
                let recent = session.state.in_turn() || at.secs_until(now) < RECENT_SECS;
                recent.then_some((&session.id, newest, at))
            })
            .collect();
        // 新しく動いたものから読む。前に失敗したものは、まだ試していないものの時間を使わないよう後に回す。
        wanted.sort_by_key(|(id, _, at)| {
            let failed = self.known.get(*id).is_some_and(|known| known.failed);
            (failed, std::cmp::Reverse(*at))
        });
        let mut next = HashMap::new();
        let mut out = Vec::new();
        let mut first_read = None::<Instant>;
        self.unread = false;
        for (id, newest, _) in wanted {
            let mut known = self.known.remove(id).unwrap_or_default();
            if known.newest.is_none() {
                match first_read {
                    None => first_read = Some(Instant::now()),
                    Some(started) if started.elapsed() >= self.budget => {
                        self.unread |= !known.failed;
                        next.insert(id.clone(), known);
                        continue;
                    }
                    Some(_) => {}
                }
            }
            if known.newest.is_none_or(|read| read < newest) {
                match advance(source, id, &known, newest) {
                    Ok(read) => known = read,
                    Err(error) => {
                        eprintln!("deck-service: セッション {id} の手順を読めない: {error}");
                        known.failed = known.newest.is_none();
                    }
                }
            }
            out.extend(known.list.shown(id));
            next.insert(id.clone(), known);
        }
        self.known = next;
        out
    }
}

impl Service {
    /// 読み残したセッションの手順を、短く区切って全部読む。区切りごとにロックを放し、ほかの要求を通す。
    ///
    /// 状態を返す前に呼ぶ。残したまま返すと、同じ版番号で中身の違う状態になり、次に出来事があるまで画面が
    /// 欠けたままになる。1回ごとに、まだ試していないセッションが少なくとも1つ減るので、必ず終わる。
    pub(super) fn read_steps(&self, now: Timestamp) -> Result<(), StoreError> {
        loop {
            {
                let mut inner = lock(&self.inner);
                let Inner { store, steps, .. } = &mut *inner;
                if !steps.unread {
                    return Ok(());
                }
                steps.steps(&**store, &store.state()?.sessions, now);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// 覚えた一覧に、それより新しい呼び出しを、結果の届いた順に当てる。
fn advance<S: StepSource + ?Sized>(
    source: &S,
    id: &SessionId,
    known: &Known,
    newest: u32,
) -> Result<Known, StoreError> {
    let mut list = known.list.clone();
    let mut waiting = known.waiting.clone();
    waiting.extend(source.calls(id, known.newest)?);
    if !waiting.is_empty() {
        let ids: Vec<String> = waiting.iter().map(|c| c.tool_use_id.clone()).collect();
        let mut calls: HashMap<String, ToolCall> = waiting
            .drain(..)
            .map(|call| (call.tool_use_id.clone(), call))
            .collect();
        for output in source.outputs(id, &ids, known.newest)? {
            if let Some(call) = calls.remove(&output.tool_use_id)
                && !output.is_error
            {
                list.apply(&call, &output.text);
            }
        }
        waiting = calls.into_values().collect();
        waiting.sort_by_key(|call| call.seq);
        let dropped = waiting.len().saturating_sub(MAX_WAITING);
        waiting.drain(..dropped);
    }
    Ok(Known {
        newest: Some(newest),
        failed: false,
        waiting,
        list,
    })
}

#[cfg(test)]
mod tests;
