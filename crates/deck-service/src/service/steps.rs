//! セッションごとの手順の一覧（[`StateSnapshot::steps`](deck_api::StateSnapshot::steps)、#1226）。
//!
//! Claude Code の手順の道具の呼び出しは、ほかのツールと同じく会話の発言として保存してある。ここでは、保存した
//! 呼び出しを古い順に当てて今の一覧を作る（一覧そのものは保存しない。サービスを起こし直しても、同じ発言から
//! 同じ一覧になる）。セッションごとに一覧と、読んだ最新の発言の `seq` を覚え、次からは新しい発言だけを読む。
//!
//! 読む道具は2つの形がある。
//!
//! - 今の形：`TaskCreate` で1つ足し、`TaskUpdate` で進みや文を変える。番号は `TaskCreate` の結果の文
//!   （「Task #1 created successfully: …」）で分かる。結果が失敗か、番号を読めない形なら、その手順は進みを
//!   追えないので一覧から外す。
//! - 前の形：`TodoWrite` が、呼ぶたびに一覧の全部を渡す。
//!
//! 知らない形の入力は、その呼び出しだけを読み飛ばす。サブエージェントの中の呼び出しは読まない（本体の一覧では
//! ない）。すべて済んだあと、別のターンで `TaskCreate` が来たら、次の仕事の一覧として初めから数える。

use std::collections::{HashMap, HashSet};

use deck_api::{
    AgentSession, MAX_STEPS, STEP_TOOLS, SessionId, SessionSteps, Step, StepState, TASK_CREATE,
    TASK_UPDATE, TODO_WRITE, Timestamp, TurnId,
};
use deck_store::{DeckStore, StoreError, ToolCall, ToolOutput};
use serde_json::Value;

/// 動いていないセッションの一覧を、最後の発言からどれだけ出すか（7日）。起こし直したサービスは、初めて引く
/// セッションの会話を初めから読むので、古いものまで読まないように切る。
const RECENT_SECS: i64 = 7 * 24 * 60 * 60;

/// 手順の文の長さの上限（文字）。
const TEXT_CHARS: usize = 120;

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
    /// 足した `TaskCreate` の呼び出し。`TodoWrite` の手順では空。
    call: String,
    /// `TaskUpdate` が指す番号。`TaskCreate` の結果が届くまで `None`。
    task: Option<String>,
    step: Step,
}

/// 1つのセッションの今の一覧。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StepList {
    items: Vec<Item>,
    /// 最後に道具を呼んだターン。
    turn: Option<TurnId>,
    /// `TodoWrite` で書いた一覧か。
    todo: bool,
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
    fn call(&mut self, call: &ToolCall) {
        let Ok(input) = serde_json::from_str::<Value>(&call.input) else {
            return;
        };
        match call.name.as_str() {
            TODO_WRITE => {
                let Some(todos) = input["todos"].as_array() else {
                    return;
                };
                self.items = todos
                    .iter()
                    .filter_map(|todo| {
                        Some(Item {
                            call: String::new(),
                            task: None,
                            step: Step {
                                text: line(&todo["content"])?,
                                state: state(&todo["status"]).unwrap_or_default(),
                            },
                        })
                    })
                    .collect();
                self.todo = true;
            }
            TASK_CREATE => {
                let Some(text) = line(&input["subject"]) else {
                    return;
                };
                let finished = self
                    .items
                    .iter()
                    .all(|item| item.step.state == StepState::Completed);
                if self.todo || (finished && self.turn != call.turn_id) {
                    self.items.clear();
                }
                self.todo = false;
                self.items.push(Item {
                    call: call.tool_use_id.clone(),
                    task: None,
                    step: Step {
                        text,
                        state: StepState::Pending,
                    },
                });
            }
            TASK_UPDATE => {
                let task = match &input["taskId"] {
                    Value::String(id) => id.clone(),
                    Value::Number(id) => id.to_string(),
                    _ => return,
                };
                let same = |item: &Item| item.task.as_ref() == Some(&task);
                let Some(at) = self.items.iter().position(same) else {
                    return;
                };
                if input["status"].as_str() == Some("deleted") {
                    self.items.remove(at);
                } else {
                    let step = &mut self.items[at].step;
                    if let Some(state) = state(&input["status"]) {
                        step.state = state;
                    }
                    if let Some(text) = line(&input["subject"]) {
                        step.text = text;
                    }
                }
            }
            _ => return,
        }
        self.turn = call.turn_id.clone();
    }

    fn output(&mut self, output: &ToolOutput) {
        let made = |item: &Item| item.task.is_none() && item.call == output.tool_use_id;
        let Some(at) = self.items.iter().position(made) else {
            return;
        };
        match created_task(&output.text).filter(|_| !output.is_error) {
            Some(task) => self.items[at].task = Some(task),
            None => {
                self.items.remove(at);
            }
        }
    }

    /// 番号の届いていない `TaskCreate` の呼び出し。
    fn unnumbered(&self) -> impl Iterator<Item = String> {
        self.items
            .iter()
            .filter(|item| item.task.is_none() && !item.call.is_empty())
            .map(|item| item.call.clone())
    }

    fn shown(&self, session: &SessionId) -> Option<SessionSteps> {
        let total = self.items.len();
        if total == 0 {
            return None;
        }
        let completed = |item: &&Item| item.step.state == StepState::Completed;
        let done = self.items.iter().filter(completed).count();
        // 多すぎれば、先に済んだものから省き、それでも多ければ後ろを省く。
        let mut skip = total.saturating_sub(MAX_STEPS).min(done);
        let steps = self
            .items
            .iter()
            .filter(|item| {
                let omit = skip > 0 && completed(item);
                skip -= usize::from(omit);
                !omit
            })
            .take(MAX_STEPS)
            .map(|item| item.step.clone())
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
    list: StepList,
}

/// 前のスナップショットで引いたセッションの一覧。
#[derive(Debug, Default)]
pub(crate) struct StepsMemo {
    known: HashMap<SessionId, Known>,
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
                eprintln!("deck-service: セッションの最新の発言を読めない: {error}");
                return ids
                    .iter()
                    .filter_map(|id| self.known.get(id)?.list.shown(id))
                    .collect();
            }
        };
        let mut next = HashMap::new();
        let mut out = Vec::new();
        for session in owned {
            let id = &session.id;
            let Some(&(newest, at)) = latest.get(id) else {
                continue;
            };
            // 観測の時刻は、サービスを起こし直すと消えるので使わない。
            if !session.state.in_turn() && at.secs_until(now) >= RECENT_SECS {
                continue;
            }
            let mut known = self.known.remove(id).unwrap_or_default();
            if known.newest.is_none_or(|read| read < newest) {
                match advance(source, id, &known, newest) {
                    Ok(read) => known = read,
                    Err(error) => {
                        eprintln!("deck-service: セッション {id} の手順を読めない: {error}");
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

/// 覚えた一覧に、それより新しい呼び出しと結果を、発言の順に当てる。
fn advance<S: StepSource + ?Sized>(
    source: &S,
    id: &SessionId,
    known: &Known,
    newest: u32,
) -> Result<Known, StoreError> {
    let mut list = known.list.clone();
    let calls = source.calls(id, known.newest)?;
    let created = calls
        .iter()
        .filter(|call| call.name == TASK_CREATE)
        .map(|call| call.tool_use_id.clone());
    let waiting: Vec<String> = list.unnumbered().chain(created).collect();
    let outputs = if waiting.is_empty() {
        Vec::new()
    } else {
        source.outputs(id, &waiting, known.newest)?
    };
    let mut outputs = outputs.iter().peekable();
    for call in &calls {
        while let Some(output) = outputs.next_if(|output| output.seq < call.seq) {
            list.output(output);
        }
        list.call(call);
    }
    outputs.for_each(|output| list.output(output));
    Ok(Known {
        newest: Some(newest),
        list,
    })
}

#[cfg(test)]
mod tests;
