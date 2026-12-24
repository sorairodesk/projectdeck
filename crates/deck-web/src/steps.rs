//! エージェントが書いた手順の一覧（#1226）の見せ方。一覧はサービスが作る（[`deck_api::SessionSteps`]）。

use deck_api::{SessionId, SessionSteps, StateSnapshot, StepState};

/// セッションの手順の一覧。書いていなければ `None`。
pub fn of<'a>(snapshot: &'a StateSnapshot, session: &SessionId) -> Option<&'a SessionSteps> {
    snapshot
        .steps
        .iter()
        .find(|steps| &steps.session == session)
}

/// 進みの1行：「3/7 試験を直す」。やっている手順がなければ次の手順、すべて済んでいればそのことを添える。
pub fn line(steps: &SessionSteps) -> String {
    let (done, total) = (steps.done, steps.total);
    match steps.current() {
        Some(step) if step.state == StepState::InProgress => {
            format!("{done}/{total} {}", step.text)
        }
        Some(step) => format!("{done}/{total} 次：{}", step.text),
        None if done < total => format!("{done}/{total}"),
        None => format!("{done}/{total} すべて済み"),
    }
}

/// 一覧から省いた手順の断り。省いていなければ `None`。
pub fn omitted(steps: &SessionSteps) -> Option<String> {
    let left = (steps.total as usize).saturating_sub(steps.steps.len());
    (left > 0).then(|| format!("ほか {left} 件は省いています"))
}

/// 手順の進みの、印・クラス・読み上げる名前。
pub fn mark(state: StepState) -> (&'static str, &'static str, &'static str) {
    match state {
        StepState::Completed => ("✓", "step step-done", "済み"),
        StepState::InProgress => ("▶", "step step-now", "今"),
        StepState::Pending => ("○", "step", "まだ"),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Step;

    use super::*;

    fn steps(states: &[StepState], total: u32) -> SessionSteps {
        let done = states.iter().filter(|s| **s == StepState::Completed);
        SessionSteps {
            session: SessionId("s".into()),
            done: done.count() as u32,
            total,
            steps: states
                .iter()
                .enumerate()
                .map(|(i, state)| Step {
                    text: format!("手順{i}"),
                    state: *state,
                })
                .collect(),
        }
    }

    #[test]
    fn line_shows_the_count_and_the_current_step() {
        use StepState::*;
        assert_eq!(
            line(&steps(&[Completed, InProgress, Pending], 3)),
            "1/3 手順1"
        );
        assert_eq!(line(&steps(&[Completed, Pending], 2)), "1/2 次：手順1");
        assert_eq!(line(&steps(&[Completed, Completed], 2)), "2/2 すべて済み");
    }

    #[test]
    fn omitted_counts_what_the_service_left_out() {
        use StepState::*;
        assert_eq!(omitted(&steps(&[Pending], 1)), None);
        assert_eq!(
            omitted(&steps(&[Pending], 4)),
            Some("ほか 3 件は省いています".into())
        );
    }
}
