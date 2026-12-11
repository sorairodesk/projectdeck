//! 統括 dot から利用者への質問（MCP の `ask_user`）。Orca の bot の「Needs you」に当たる。
//!
//! 質問は判断待ちとして開く。選択肢があれば `decision`、なければ自由に答える `question` にする。
//! 利用者が答えるか閉じると、答えを頼んだ dot の会話へ「Deck からの答えの知らせ」として送る
//! （止まっている会話は再開する。送れないものは承認の結果と同じく定期整理で送り直す）。
//!
//! 判断待ちの ID は `dot-ask:<dot の ID>:...` にして、答えを返す先の dot を持つ。dot の会話は
//! 引き継ぎで替わるので、セッションからは引かない。
//!
//! 質問には期限と、期限までに答えがなかったときにすること、前提の印を付けられる（`attention_timeout.rs`）。
//! 期限で Deck が答えたときも、答えの知らせでそうと分かるように送る。前提が変わった質問は、dot が
//! `supersede_asks` で失効させ、`ask_user` の `replaces` で出し直す。Deck が前提の違いだけを見て
//! 質問を失効させることはない（違う前提の同じ文の質問は、別の質問として開く）。

use std::hash::{BuildHasher, RandomState};

use serde_json::{Value, json};

use super::attention_timeout::{
    ask_timeout, parse_premise, premise_key_value, same_timeout, superseded,
};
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
    deadline_minutes: Option<u32>,
    on_timeout: Option<TimeoutDefault>,
    premise: Option<String>,
    replaces: Option<String>,
}

/// 確かめた質問。期限と既定は、省いたところに既定を入れたもの。
pub(super) struct Ask {
    pub question: String,
    pub options: Vec<String>,
    pub multi_select: bool,
    pub recommended: Option<u32>,
    pub kind: AttentionKind,
    pub deadline: Option<Timestamp>,
    pub on_timeout: TimeoutDefault,
    pub premise: Option<String>,
    /// 出し直す前の質問。頼んだエージェントのものかは、呼ぶ側が確かめる。
    pub replaces: Option<AttentionId>,
}

/// `ask_user` の引数を読んで確かめる。dot とクラウドのエージェント（`super::cloud`）で使う。
pub(super) fn parse_ask(input: &Value, now: Timestamp) -> Result<Ask, ApiError> {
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
    let (deadline, on_timeout) = ask_timeout(
        args.deadline_minutes,
        args.on_timeout,
        kind,
        args.recommended,
        now,
    )?;
    let replaces = match args.replaces.map(|r| r.trim().to_string()) {
        Some(id) if id.is_empty() => return Err(invalid("replaces が空")),
        other => other.map(AttentionId),
    };
    Ok(Ask {
        question,
        options,
        multi_select: args.multi_select,
        recommended: args.recommended,
        kind,
        deadline,
        on_timeout,
        premise: parse_premise(args.premise)?,
        replaces,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupersedeArgs {
    premise: Option<String>,
    #[serde(default)]
    attention: Vec<String>,
}

/// 質問を開く前に確かめた、前の質問との関係。
pub(super) struct Prepared {
    /// 開いている同じ質問（文・選択肢・前提の印・期限の長さ・`on_timeout` が同じ）。あれば新しく開かない。
    pub waiting: Option<AttentionId>,
    /// 新しく開く質問の `replaces`。
    pub replaces: Option<AttentionId>,
    /// 失効させる質問。応答の `superseded` に返す。
    pub superseded: Vec<AttentionId>,
    /// 失効させる出来事。新しい質問と1つのトランザクションで記録する。
    pub events: Vec<DeckEvent>,
}

/// 質問を開く前に、出し直す前の質問（`replaces`）と、開いている同じ質問を確かめる。dot とクラウドの
/// エージェント（`super::cloud`）で使う。
///
/// - `replaces` は `owned` の質問だけにする（ほかのエージェントの質問・dot の書き込みの承認・権限の確認
///   などは断る）。開いていれば失効させる。
/// - `same_question` に合い、選択肢と前提の印も同じ開いた質問は、同じ質問として増やさない。前提の印が
///   違えば別の質問なので、前の質問はそのまま残して新しく開く。
/// - 同じ質問でも、期限の長さか `on_timeout` が違えば（[`same_timeout`]）、前の質問を失効させて今の設定で
///   出し直す。前の質問のままだと、頼んだものと違う既定で閉じるため。
pub(super) fn prepare_ask(
    store: &dyn DeckStore,
    ask: &Ask,
    owned: impl Fn(&AttentionId) -> bool,
    same_question: impl Fn(&AttentionItem) -> bool,
    now: Timestamp,
) -> Result<Prepared, ApiError> {
    let mut stale = Vec::new();
    if let Some(replaces) = &ask.replaces {
        let old = match store.attention(replaces) {
            Ok(old) => old,
            Err(StoreError::NotFound) => return Err(invalid("replaces の判断待ちがない")),
            Err(error) => return Err(error.into()),
        };
        if !owned(&old.id) {
            return Err(invalid(
                "replaces は自分が ask_user で出した質問の attention にする",
            ));
        }
        if old.status == AttentionStatus::Open {
            stale.push(old.id);
        }
    }
    let waiting = store.state()?.open_attention.into_iter().find(|a| {
        owned(&a.id)
            && Some(&a.id) != ask.replaces.as_ref()
            && same_question(a)
            && a.options == ask.options
            && a.multi_select == ask.multi_select
            && a.premise == ask.premise
    });
    let mut replaces = ask.replaces.clone();
    let waiting = match waiting {
        Some(item) if !same_timeout(&item, ask.deadline, ask.on_timeout, now) => {
            replaces = replaces.or(Some(item.id.clone()));
            stale.push(item.id);
            None
        }
        other => other.map(|item| item.id),
    };
    let events = stale.iter().map(|id| superseded(id, now)).collect();
    Ok(Prepared {
        waiting,
        replaces,
        superseded: stale,
        events,
    })
}

/// `ask_user` の応答。失効させた質問があれば `superseded` にその ID を入れる。
pub(super) fn asked_reply(id: &AttentionId, superseded: &[AttentionId], message: &str) -> Value {
    let mut reply = json!({
        "status": "asked",
        "attention": id,
        "message": message,
    });
    if !superseded.is_empty() {
        reply["superseded"] = json!(superseded);
        reply["superseded_note"] =
            "superseded の質問は失効させた（答えは届かない）。今の質問の答えを待つ。".into();
    }
    reply
}

impl Service {
    /// dot の質問を判断待ちとして開く。同じ dot の同じ内容の質問が開いていれば、増やさない。
    pub(crate) fn dot_ask(
        &self,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let now = self.clock.now();
        let ask = parse_ask(input, now)?;
        let mut inner = lock(&self.inner);
        let mine = |id: &AttentionId| asker(id).as_ref() == Some(coordinator);
        let Prepared {
            waiting,
            replaces,
            superseded,
            mut events,
        } = prepare_ask(
            inner.store.as_ref(),
            &ask,
            mine,
            |a| a.ask == ask.question,
            now,
        )?;
        let session = inner
            .store
            .coordinators()?
            .into_iter()
            .find(|r| &r.id == coordinator)
            .and_then(|r| r.session);
        let Ask {
            question,
            options,
            multi_select,
            recommended,
            kind,
            deadline,
            on_timeout,
            premise,
            replaces: _,
        } = ask;
        let id = match waiting {
            Some(id) => id,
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
                    deadline,
                    on_timeout,
                    premise,
                    replaces,
                    resolution: None,
                    risk: None,
                    by_policy: None,
                    display: None,
                };
                events.push(DeckEvent::AttentionOpened(item));
                id
            }
        };
        // 前の質問の失効と新しい質問は、1つのトランザクションで記録する。
        self.record_all(&mut inner, now, events)?;
        Ok(asked_reply(
            &id,
            &superseded,
            "利用者の判断待ちに出した。答えはあとでこの会話に「Deck からの答えの知らせ」として届く。同じ質問を繰り返し呼ばない。",
        ))
    }

    /// 前提が変わった dot の質問を失効させる（MCP の `supersede_asks`）。`attention` を渡すと、その
    /// 質問を失効させる（この dot が `ask_user` で出したものだけ。ほかは触らない）。`premise` は
    /// `key=value` にし、前提の印が同じ key で value が違う開いた質問を失効させる。印のない質問と、
    /// key が違う質問には触らない。出し直すのは dot が `ask_user` の `replaces` で行う。
    pub(crate) fn dot_supersede_asks(
        &self,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let args: SupersedeArgs = SupersedeArgs::deserialize(input)
            .map_err(|error| invalid(format!("引数が正しくない: {error}")))?;
        let premise = parse_premise(args.premise)?;
        let key_value = match premise.as_deref() {
            None => None,
            Some(premise) => Some(premise_key_value(premise).ok_or_else(|| {
                invalid(
                    "premise は key=value の形にする（例 pr/123=abc123）。同じ key で value が違う質問を失効させる",
                )
            })?),
        };
        if key_value.is_none() && args.attention.is_empty() {
            return Err(invalid("premise か attention を渡す"));
        }
        let ids: Vec<AttentionId> = args.attention.into_iter().map(AttentionId).collect();
        let mut inner = lock(&self.inner);
        let mine = |id: &AttentionId| asker(id).as_ref() == Some(coordinator);
        let stale = self.supersede_owned(&mut inner, mine, key_value, &ids)?;
        let superseded: Vec<Value> = stale
            .iter()
            .map(|item| {
                json!({
                    "attention": item.id,
                    "question": item.ask,
                    "options": item.options,
                    "premise": item.premise,
                })
            })
            .collect();
        Ok(json!({
            "status": "superseded",
            "superseded": superseded,
            "message": "失効させた質問には答えが届かない。まだ判断が要るものは、今の前提で ask_user に replaces を付けて出し直す。",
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
                match item.resolution {
                    Some(AttentionResolution::Expired) => {
                        format!(
                            "既定の案（recommended）で進めてください: {}",
                            picked.join("、")
                        )
                    }
                    _ => format!("選んだもの: {}", picked.join("、")),
                }
            }
            Some(AttentionAnswer::Text(text)) => format!("答え:\n{}", text.text),
            Some(AttentionAnswer::Dismiss(_)) | None => match item.resolution {
                Some(AttentionResolution::Expired) => {
                    super::attention_timeout::TIMEOUT_CANCEL_REASON.into()
                }
                _ => "利用者は答えずに閉じました。必要なら、会話で改めて聞いてください。".into(),
            },
            Some(AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_)) => return,
        };
        let text = match item.resolution {
            // 失効させたのは dot 自身なので、知らせない。
            Some(AttentionResolution::Superseded) => return,
            Some(AttentionResolution::Expired) => format!(
                "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、期限までに利用者の答えがありませんでした。\
                 on_timeout に従って Deck が閉じました（利用者が選んだものではありません）。\n質問: {}\n{answer}",
                item.ask
            ),
            None => format!(
                "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました。\n質問: {}\n{answer}",
                item.ask
            ),
        };
        self.queue_dot_result(runtime, &coordinator, text);
    }
}
