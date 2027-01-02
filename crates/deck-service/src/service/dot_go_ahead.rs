//! 「使っていいよ」：携帯の「開発に使える」の印。
//!
//! 印が立っている間、統括 dot は利用者に頼まれなくても自分の判断で作業を進めてよく、Track の作業用の
//! セッションは承認を待たずに始めてよい（`dot_writes.rs` が承認を飛ばす）。印は利用者が画面のトグルで立てるほか、dot が
//! MCP の `request_go_ahead` で頼める。頼みは選択肢つきの判断待ちとして開き、「使っていいよ」を
//! 選ぶと携帯の印が立つ。利用者がトグルで印を立てたときも、開いている頼みは「使っていいよ」で閉じる。
//! どちらも、頼んだ dot の会話へ「Deck からの答えの知らせ」として結果を送る。印は立ててから7日で自動で下りる
//! （`devices.rs`、#865）。
//!
//! 判断待ちの ID は `dot-go:<dot の ID>:...` にして、結果を返す先の dot を持つ。

use std::hash::{BuildHasher, RandomState};

use serde_json::{Value, json};

use super::*;

const DOT_GO_PREFIX: &str = "dot-go:";

/// 頼む理由の長さの上限。
const REASON_MAX_CHARS: usize = 500;

/// 頼みの選択肢。先頭が「使っていいよ」。
pub(super) const GO_AHEAD_OPTIONS: [&str; 2] =
    ["使っていいよ（スマホの印を ON）", "今はやめておく"];

pub(crate) fn is_dot_go(id: &AttentionId) -> bool {
    id.0.starts_with(DOT_GO_PREFIX)
}

/// 頼んだ dot。
fn asker(id: &AttentionId) -> Option<CoordinatorId> {
    let rest = id.0.strip_prefix(DOT_GO_PREFIX)?;
    let (coordinator, _) = rest.split_once(':')?;
    Some(CoordinatorId(coordinator.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    reason: String,
}

/// 「使っていいよ」を選んだ答え。
fn allowed(answer: Option<&AttentionAnswer>) -> bool {
    matches!(answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

impl Service {
    /// dot の「使っていいよ」の頼みを、判断待ちとして開く。もう印が立っていれば開かない。同じ dot の
    /// 頼みが開いていれば、増やさない。
    pub(crate) fn dot_request_go_ahead(
        &self,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let args: RequestArgs = RequestArgs::deserialize(input)
            .map_err(|error| invalid(format!("引数が正しくない: {error}")))?;
        let reason = args.reason.trim().to_string();
        if reason.is_empty()
            || reason.chars().count() > REASON_MAX_CHARS
            || reason
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            return Err(invalid(format!(
                "reason は 1〜{REASON_MAX_CHARS} 文字にし、制御文字を入れない"
            )));
        }
        let Some(phone) = self.devices.phone() else {
            return Err(conflict(
                "「使っていいよ」の印を立てる携帯が設定にない。必要なら ask_user で利用者に聞く",
            ));
        };
        if self.devices.go_ahead() {
            return Ok(json!({
                "status": "already_on",
                "message": "「使っていいよ」はもう ON。利用者に頼まれていなくても自分の判断で作業を進めてよい（start_track_session は承認を待たない）。",
            }));
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        // bot 一時停止（#773）：停止も `inner` の内側でフェンスを閉じるので、停止が先なら1件も開かない。
        if !self.bot_running() {
            return Err(super::bot_control::fenced());
        }
        let session = inner
            .store
            .coordinators()?
            .into_iter()
            .find(|r| &r.id == coordinator)
            .and_then(|r| r.session);
        let waiting = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .find(|a| asker(&a.id).as_ref() == Some(coordinator));
        let id = match waiting {
            Some(item) => item.id,
            None => {
                let random = RandomState::new().hash_one(&reason);
                let id = AttentionId(format!(
                    "{DOT_GO_PREFIX}{}:{:x}-{random:016x}",
                    coordinator.0,
                    now.unix_secs()
                ));
                let item = AttentionItem {
                    id: id.clone(),
                    kind: AttentionKind::Decision,
                    status: AttentionStatus::Open,
                    ask: format!(
                        "bot が自分で作業を進めてよいか聞いています。\n理由: {reason}\n「使っていいよ」にすると {} の印を ON にします。OFF にするか7日たって切れるまで、bot は承認を待たずに作業を始めます。",
                        phone.name
                    ),
                    options: GO_AHEAD_OPTIONS.iter().map(|o| (*o).to_owned()).collect(),
                    multi_select: false,
                    recommended: None,
                    work: None,
                    session,
                    permission: None,
                    answer: None,
                    created_at: now,
                    resolved_at: None,
                    // 印を立てるかは利用者だけが決めるので、期限を過ぎても待つ（期限切れの印だけ付く）。
                    deadline: super::attention_timeout::after(
                        now,
                        super::attention_timeout::ASK_DEADLINE_SECS,
                    ),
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
                };
                self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
                id
            }
        };
        Ok(json!({
            "status": "asked",
            "attention": id,
            "message": "利用者の判断待ちに出した。答えはあとでこの会話に「Deck からの答えの知らせ」として届く。ON になるまでは、頼まれていない作業を始めない。同じ頼みを繰り返し呼ばない。",
        }))
    }

    /// 利用者が答えた「使っていいよ」の頼み。「使っていいよ」なら携帯の印を立て、ほかの頼みも閉じる。
    /// 結果は頼んだ dot に送る。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn deliver_go_ahead_answer(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Result<(), ApiError> {
        if allowed(item.answer.as_ref()) {
            let Some(phone) = self.devices.phone().map(|phone| phone.id.clone()) else {
                if let Some(coordinator) = asker(&item.id) {
                    self.queue_dot_answer(
                        runtime,
                        &coordinator,
                        Vec::new(),
                        "［Deck からの答えの知らせ］利用者は「使っていいよ」を選びましたが、印を立てる携帯が設定にないので、ON になっていません。頼まれていない作業は始めないでください。".into(),
                    );
                }
                return Ok(());
            };
            self.devices
                .set_available(&phone, true, self.clock.now())
                .map_err(internal)?;
            self.close_go_ahead_requests(runtime, Some(&item.id))?;
        }
        let Some(coordinator) = asker(&item.id) else {
            return Ok(());
        };
        let text = go_ahead_notice(item.answer.as_ref());
        self.queue_dot_answer(runtime, &coordinator, Vec::new(), text);
        Ok(())
    }

    /// 開いている「使っていいよ」の頼みを「使っていいよ」で閉じ、頼んだ dot に知らせる。携帯の印が
    /// 立ったときに呼ぶ。`except` はもう閉じた頼み。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn close_go_ahead_requests(
        &self,
        runtime: &mut dyn AgentRuntime,
        except: Option<&AttentionId>,
    ) -> Result<(), ApiError> {
        let now = self.clock.now();
        let answer = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        });
        let closed: Vec<CoordinatorId> = {
            let mut inner = lock(&self.inner);
            let open: Vec<AttentionItem> = inner
                .store
                .state()?
                .open_attention
                .into_iter()
                .filter(|a| is_dot_go(&a.id) && Some(&a.id) != except)
                .collect();
            let mut closed = Vec::new();
            for item in open {
                let resolved = AttentionResolved {
                    id: item.id.clone(),
                    status: AttentionStatus::Answered,
                    answer: Some(answer.clone()),
                    resolved_at: now,
                    resolution: None,
                };
                self.record(&mut inner, now, DeckEvent::AttentionResolved(resolved))?;
                closed.extend(asker(&item.id));
            }
            closed
        };
        for coordinator in closed {
            let text = go_ahead_notice(Some(&answer));
            self.queue_dot_answer(runtime, &coordinator, Vec::new(), text);
        }
        Ok(())
    }
}

/// 頼んだ dot に送る知らせ。
fn go_ahead_notice(answer: Option<&AttentionAnswer>) -> String {
    let result = match answer {
        _ if allowed(answer) => {
            "「使っていいよ」が ON になりました。OFF になるまで、頼まれていなくても自分の判断で作業を進めてよく、start_track_session は承認を待ちません。"
        }
        Some(AttentionAnswer::Dismiss(_)) | None => {
            "利用者は答えずに閉じました。ON になるまで、頼まれていない作業は始めないでください。"
        }
        Some(_) => {
            "利用者は「今はやめておく」を選びました。頼まれていない作業は始めないでください。"
        }
    };
    format!(
        "［Deck からの答えの知らせ］あなたが頼んだ「使っていいよ」に、利用者が答えました。\n{result}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_option_allows() {
        let choice = |indexes: Vec<u32>| {
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes,
                edits: None,
                reason: None,
            })
        };
        assert!(allowed(Some(&choice(vec![0]))));
        assert!(!allowed(Some(&choice(vec![1]))));
        assert!(!allowed(None));
        assert!(go_ahead_notice(Some(&choice(vec![0]))).contains("ON になりました"));
        assert!(go_ahead_notice(Some(&choice(vec![1]))).contains("今はやめておく"));
        assert_eq!(
            asker(&AttentionId("dot-go:coordinator-p:1-2".into())),
            Some(CoordinatorId("coordinator-p".into()))
        );
        assert_eq!(asker(&AttentionId("dot-ask:coordinator-p:1".into())), None);
    }
}
