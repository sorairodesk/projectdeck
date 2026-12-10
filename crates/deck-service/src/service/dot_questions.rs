//! 統括 dot から利用者への質問（MCP の `ask_user`）。Orca の bot の「Needs you」に当たる。
//!
//! 質問は判断待ちとして開く。選択肢があれば `decision`、なければ自由に答える `question` にする。
//! 利用者が答えるか閉じると、答えを頼んだ dot の会話へ「Deck からの答えの知らせ」として送る
//! （止まっている会話は再開する。送れないものは承認の結果と同じく定期整理で送り直す）。
//!
//! 判断待ちの ID は `dot-ask:<dot の ID>:...` にして、答えを返す先の dot を持つ。dot の会話は
//! 引き継ぎで替わるので、セッションからは引かない。

use std::hash::{BuildHasher, RandomState};

use serde_json::{Value, json};

use super::*;

const DOT_ASK_PREFIX: &str = "dot-ask:";

/// 問いの長さの上限。
const QUESTION_MAX_CHARS: usize = 1000;
/// 選択肢1つの長さの上限。
const OPTION_MAX_CHARS: usize = 200;
/// 選択肢の数の上限。
const OPTIONS_MAX: usize = 6;

pub(crate) fn is_dot_ask(id: &AttentionId) -> bool {
    id.0.starts_with(DOT_ASK_PREFIX)
}

/// 質問を開いた dot。
fn asker(id: &AttentionId) -> Option<CoordinatorId> {
    let rest = id.0.strip_prefix(DOT_ASK_PREFIX)?;
    let (coordinator, _) = rest.split_once(':')?;
    Some(CoordinatorId(coordinator.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskArgs {
    question: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    multi_select: bool,
    recommended: Option<u32>,
}

/// 確かめた質問。
pub(super) struct Ask {
    pub question: String,
    pub options: Vec<String>,
    pub multi_select: bool,
    pub recommended: Option<u32>,
    pub kind: AttentionKind,
}

/// `ask_user` の引数を読んで確かめる。dot とクラウドのエージェント（`super::cloud`）で使う。
pub(super) fn parse_ask(input: &Value) -> Result<Ask, ApiError> {
    let args: AskArgs = AskArgs::deserialize(input)
        .map_err(|error| invalid(format!("引数が正しくない: {error}")))?;
    let question = args.question.trim().to_string();
    if question.is_empty()
        || question.chars().count() > QUESTION_MAX_CHARS
        || question
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(invalid(format!(
            "question は 1〜{QUESTION_MAX_CHARS} 文字にし、制御文字を入れない"
        )));
    }
    let options: Vec<String> = args.options.iter().map(|o| o.trim().to_string()).collect();
    if options.len() == 1 || options.len() > OPTIONS_MAX {
        return Err(invalid(format!(
            "options は省くか、2〜{OPTIONS_MAX} 個にする"
        )));
    }
    if options.iter().any(|o| {
        o.is_empty() || o.chars().count() > OPTION_MAX_CHARS || o.chars().any(char::is_control)
    }) {
        return Err(invalid(format!(
            "選択肢は 1〜{OPTION_MAX_CHARS} 文字の1行にする"
        )));
    }
    if options
        .iter()
        .enumerate()
        .any(|(i, o)| options[..i].contains(o))
    {
        return Err(invalid("同じ選択肢が2つある"));
    }
    if args.multi_select && options.is_empty() {
        return Err(invalid("multi_select は options と一緒に使う"));
    }
    if args
        .recommended
        .is_some_and(|index| index as usize >= options.len())
    {
        return Err(invalid("recommended は options の添字にする"));
    }
    let kind = match options.is_empty() {
        true => AttentionKind::Question,
        false => AttentionKind::Decision,
    };
    Ok(Ask {
        question,
        options,
        multi_select: args.multi_select,
        recommended: args.recommended,
        kind,
    })
}

impl Service {
    /// dot の質問を判断待ちとして開く。同じ dot の同じ内容の質問が開いていれば、増やさない。
    pub(crate) fn dot_ask(
        &self,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let Ask {
            question,
            options,
            multi_select,
            recommended,
            kind,
        } = parse_ask(input)?;
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let session = inner
            .store
            .coordinators()?
            .into_iter()
            .find(|r| &r.id == coordinator)
            .and_then(|r| r.session);
        let waiting = inner.store.state()?.open_attention.into_iter().find(|a| {
            asker(&a.id).as_ref() == Some(coordinator)
                && a.ask == question
                && a.options == options
                && a.multi_select == multi_select
        });
        let id = match waiting {
            Some(item) => item.id,
            None => {
                let random = RandomState::new().hash_one((&question, &options));
                let id = AttentionId(format!(
                    "{DOT_ASK_PREFIX}{}:{:x}-{random:016x}",
                    coordinator.0,
                    now.unix_secs()
                ));
                let item = AttentionItem {
                    id: id.clone(),
                    kind,
                    status: AttentionStatus::Open,
                    ask: question,
                    options,
                    multi_select,
                    recommended,
                    work: None,
                    session,
                    permission: None,
                    answer: None,
                    created_at: now,
                    resolved_at: None,
                    display: None,
                };
                self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
                id
            }
        };
        Ok(json!({
            "status": "asked",
            "attention": id,
            "message": "利用者の判断待ちに出した。答えはあとでこの会話に「Deck からの答えの知らせ」として届く。同じ質問を繰り返し呼ばない。",
        }))
    }

    /// 閉じた dot の質問の答えを、頼んだ dot に送る。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn deliver_dot_answer(&self, runtime: &mut dyn AgentRuntime, item: &AttentionItem) {
        let Some(coordinator) = asker(&item.id) else {
            return;
        };
        let answer = match &item.answer {
            Some(AttentionAnswer::Choice(choice)) => {
                let picked: Vec<&str> = choice
                    .indexes
                    .iter()
                    .filter_map(|&index| item.options.get(index as usize))
                    .map(String::as_str)
                    .collect();
                format!("選んだもの: {}", picked.join("、"))
            }
            Some(AttentionAnswer::Text(text)) => format!("答え:\n{}", text.text),
            Some(AttentionAnswer::Dismiss(_)) | None => {
                "利用者は答えずに閉じました。必要なら、会話で改めて聞いてください。".into()
            }
            Some(AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_)) => return,
        };
        let text = format!(
            "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました。\n質問: {}\n{answer}",
            item.ask
        );
        self.queue_dot_result(runtime, &coordinator, text);
    }
}
