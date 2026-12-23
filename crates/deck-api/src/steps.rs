//! エージェントが自分で書いた手順の一覧（#1226）。
//!
//! Claude Code の手順の道具（`TaskCreate`・`TaskUpdate`、前の形の `TodoWrite`）の呼び出しから、サービスが
//! 作る。進み具合はエージェントの自己申告なので、見せるだけに使い、列の移動や終わったかの判断には使わない。
//! 今の公式の設定では、新しいモデルは手順の道具を初めから持たない。一覧を書いていないセッションには何も出ない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ContentBlock, ConversationMessage, SessionId};

/// 一覧に手順を1つ足す道具。
pub const TASK_CREATE: &str = "TaskCreate";
/// 一覧の手順の進みや文を変える道具。
pub const TASK_UPDATE: &str = "TaskUpdate";
/// 一覧の全部を書き直す道具（前の形）。
pub const TODO_WRITE: &str = "TodoWrite";
/// 手順の道具の名前（Claude Code）。
pub const STEP_TOOLS: [&str; 3] = [TASK_CREATE, TASK_UPDATE, TODO_WRITE];

impl ConversationMessage {
    /// 手順の一覧を変えうる発言か（セッションの本体が手順の道具を呼んだ）。
    pub fn writes_steps(&self) -> bool {
        self.parent_tool_use_id.is_none()
            && self.blocks.iter().any(|block| {
                matches!(block, ContentBlock::ToolUse(tool) if STEP_TOOLS.contains(&tool.name.as_str()))
            })
    }
}

/// 手順1つの進み。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// まだ。
    #[default]
    Pending,
    /// 今やっている。
    InProgress,
    /// 済み。
    Completed,
}

/// 手順1つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Step {
    /// 手順の文（1行。長ければサービスが先頭だけにして「…」を付ける）。鍵らしい文字列は伏字にしてある。
    pub text: String,
    pub state: StepState,
}

/// セッションごとの手順の一覧（[`crate::StateSnapshot::steps`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSteps {
    pub session: SessionId,
    /// 済んだ数。`steps` から省いた分も数える。
    pub done: u32,
    /// 全部の数。`steps` から省いた分も数える。
    pub total: u32,
    /// 手順。エージェントが書いた順。[`MAX_STEPS`] 件より多ければ、先に済んだものから省く。
    pub steps: Vec<Step>,
}

/// [`SessionSteps::steps`] に入れる手順の数の上限。
pub const MAX_STEPS: usize = 50;

impl SessionSteps {
    /// 今の行。やっている手順の先頭、なければ次にやる（まだの）手順の先頭。すべて済んでいれば `None`。
    pub fn current(&self) -> Option<&Step> {
        let first = |state| self.steps.iter().find(|step| step.state == state);
        first(StepState::InProgress).or_else(|| first(StepState::Pending))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(states: &[StepState]) -> SessionSteps {
        SessionSteps {
            session: SessionId("s".into()),
            done: 0,
            total: states.len() as u32,
            steps: states
                .iter()
                .enumerate()
                .map(|(i, state)| Step {
                    text: i.to_string(),
                    state: *state,
                })
                .collect(),
        }
    }

    #[test]
    fn current_is_the_running_step_then_the_next_one() {
        use StepState::*;
        let text = |s: &SessionSteps| s.current().map(|step| step.text.clone());
        assert_eq!(
            text(&steps(&[Completed, Pending, InProgress])),
            Some("2".into())
        );
        assert_eq!(
            text(&steps(&[Completed, Pending, Pending])),
            Some("1".into())
        );
        assert_eq!(text(&steps(&[Completed, Completed])), None);
    }

    #[test]
    fn json_shape() {
        use StepState::*;
        let mut list = steps(&[Completed, InProgress, Pending]);
        list.done = 1;
        let json = serde_json::json!({
            "session": "s",
            "done": 1,
            "total": 3,
            "steps": [
                { "text": "0", "state": "completed" },
                { "text": "1", "state": "in_progress" },
                { "text": "2", "state": "pending" },
            ],
        });
        assert_eq!(serde_json::to_value(&list).unwrap(), json);
        assert_eq!(serde_json::from_value::<SessionSteps>(json).unwrap(), list);
    }
}
