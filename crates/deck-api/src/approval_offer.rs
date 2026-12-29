//! 版を確かめて答える権限の確認（#90）。カードを見た時点の版（世代と指紋）を答えに添えてもらい、
//! 違う版への許可を通さないための型と、断った理由の名前。
//!
//! 付くのは Codex の確認だけ。Claude の権限の確認には付かず、答え方も変わらない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AnswerRequest, AttentionAnswer, AttentionItem, AttentionKind, IdempotencyKey};

/// 権限の確認で選べる答え。
///
/// 答えの側（[`ApprovalRef`]）だけがこの enum を使う。応答の側（[`ApprovalOffer::choices`]）は文字列にして、
/// 値が増えても前の版のアプリが状態の全体を読めるようにする。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    /// 今回だけ許可する。
    AllowOnce,
    /// 断る。エージェントは続ける。
    Deny,
    /// 断って、今のターンを止める。
    Cancel,
}

impl ApprovalChoice {
    /// JSON での名前。
    pub fn name(self) -> &'static str {
        match self {
            ApprovalChoice::AllowOnce => "allow_once",
            ApprovalChoice::Deny => "deny",
            ApprovalChoice::Cancel => "cancel",
        }
    }
}

/// 権限の確認に添える、今の版と選べる答え（[`crate::PermissionRequest::approval`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalOffer {
    /// 確認を出した実行の世代。起動し直すと変わる。
    pub generation: String,
    /// 見せている内容の指紋。
    pub fingerprint: String,
    /// 選べる答え（[`ApprovalChoice::name`]）。ここにないものは出さず、送っても断られる。知らない名前は
    /// 出さない。
    pub choices: Vec<String>,
    /// 答えをエージェントに渡せたか。答える前は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<ApprovalDelivery>,
}

impl ApprovalOffer {
    /// この答えを選べるか。
    pub fn offers(&self, choice: ApprovalChoice) -> bool {
        self.choices.iter().any(|name| name == choice.name())
    }

    /// 断るときの答え。`deny` があれば、`cancel` は出さない。
    pub fn refusal(&self) -> Option<ApprovalChoice> {
        [ApprovalChoice::Deny, ApprovalChoice::Cancel]
            .into_iter()
            .find(|choice| self.offers(*choice))
    }
}

impl AttentionItem {
    /// 見せているこの判断待ちへ `answer` を送る要求。版を確かめる確認では、その版を添える。選べない答えでは
    /// 作らずに、断る文を返す。
    pub fn answer_request(
        &self,
        answer: AttentionAnswer,
        idempotency_key: IdempotencyKey,
    ) -> Result<AnswerRequest, &'static str> {
        Ok(AnswerRequest {
            approval: self.approval_ref(&answer)?,
            answer,
            idempotency_key,
        })
    }

    /// 「拒否」で送られる答え。権限の確認でないか、断れなければ `None`。版のない確認は、いつも `deny`。
    pub fn refusal(&self) -> Option<ApprovalChoice> {
        let permission = self.permission.as_ref()?;
        match &permission.approval {
            Some(offer) => offer.refusal(),
            None => Some(ApprovalChoice::Deny),
        }
        .filter(|_| self.kind == AttentionKind::Permission)
    }

    /// `answer` に添える、見ていた版と選んだ答え（[`crate::AnswerRequest::approval`]）。版を確かめる確認でなければ
    /// `None`。選べない答えは送らずに、断る文を返す。
    fn approval_ref(&self, answer: &AttentionAnswer) -> Result<Option<ApprovalRef>, &'static str> {
        let offer = self.permission.as_ref().and_then(|p| p.approval.as_ref());
        let Some(offer) = offer else {
            return Ok(None);
        };
        let choice = match answer {
            // 「以後も許可」と、入力を直した許可は、受け付けない。
            AttentionAnswer::Allow(allow) if !allow.remember && allow.edited_input.is_none() => {
                Some(ApprovalChoice::AllowOnce).filter(|choice| offer.offers(*choice))
            }
            AttentionAnswer::Deny(_) => offer.refusal(),
            _ => None,
        };
        let choice = choice.ok_or("この確認では選べない答え")?;
        Ok(Some(ApprovalRef {
            generation: offer.generation.clone(),
            fingerprint: offer.fingerprint.clone(),
            choice,
        }))
    }
}

/// 答えに添える、見ていた版と選んだ答え（[`crate::AnswerRequest::approval`]）。
/// `generation` と `fingerprint` は [`ApprovalOffer`] の値をそのまま返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRef {
    pub generation: String,
    pub fingerprint: String,
    pub choice: ApprovalChoice,
}

/// 確定した答えを、エージェントに渡せたか。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalDelivery {
    /// 段階（[`delivery_states`]）。知らない値は `unknown` と同じに扱う。
    pub state: String,
    /// 渡していない・分からない理由の名前。画面の文ではない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// [`ApprovalDelivery::state`] の値。
pub mod delivery_states {
    /// 渡している途中。
    pub const PENDING: &str = "pending";
    /// エージェントに渡した。実行したかは別。
    pub const WRITTEN: &str = "written";
    /// 渡していない。
    pub const NOT_SENT: &str = "not_sent";
    /// 渡ったか分からない。操作が途中まで行われた可能性がある。
    pub const UNKNOWN: &str = "unknown";
}

/// [`ApprovalDelivery::reason`] の値のうち、画面の文か見せ方を変えるもの。ほかの名前も入る。
pub mod delivery_reasons {
    /// 渡す前に期限が過ぎた。
    pub const DEADLINE_AT_ASSEMBLY: &str = "deadline_at_assembly";
    /// 書く直前に期限が過ぎた。
    pub const DEADLINE_AT_WRITER: &str = "deadline_at_writer";
    /// 取消を返信で表せないので、作業を止めて断った。
    pub const CANCEL_UNREPRESENTABLE: &str = "cancel_unrepresentable";
    /// 期限の断りを返信で表せないので、作業を止めて断った。
    pub const DECLINE_UNREPRESENTABLE: &str = "decline_unrepresentable";
    /// 答えを保存できたか読めなかったので、渡さずに断った。
    pub const STORE_ERROR: &str = "store_error";
}

/// [`crate::ApiError::approval_kind`] の値。
///
/// enum にしないのは、値が増えても前の版のクライアントが失敗の応答を読めるようにするため。知らない値は、
/// 今までどおり `kind` と `hint` で扱う。
pub mod approval_kinds {
    /// 期限が過ぎた。
    pub const DEADLINE_ELAPSED: &str = "deadline_elapsed";
    /// もう答えが確定している。
    pub const ALREADY_CONSUMED: &str = "already_consumed";
    /// 確認を出した実行が、もう終わったか入れ替わった。
    pub const STALE_GENERATION: &str = "stale_generation";
    /// 返す先の要求が見つからない。
    pub const RPC_BINDING_MISSING: &str = "rpc_binding_missing";
    /// 答えを確かめている間に、確認の中身が変わった。
    pub const APPROVAL_VALIDATION_CONFLICT: &str = "approval_validation_conflict";
    /// 今は中身を確かめられない。
    pub const VALIDATION_UNAVAILABLE: &str = "validation_unavailable";
    /// 選べない答え。
    pub const RESPONSE_NOT_ALLOWED: &str = "response_not_allowed";
    /// 見ていた内容が、今の内容と違う。
    pub const FINGERPRINT_MISMATCH: &str = "fingerprint_mismatch";
    /// ほかの経路の確認への答え。
    pub const WRONG_ROUTE: &str = "wrong_route";

    /// 起動の枠が空いていない。
    pub const NO_SLOT: &str = "no_slot";
    /// 枠を、手の空いているセッションか本人の答え待ちのセッションが持っている。
    pub const SLOT_HELD_IDLE: &str = "slot_held_idle";
    /// 実行ファイルをまだ確かめている途中。
    pub const BINARY_PENDING: &str = "binary_pending";
    /// 実行ファイルを確かめられなかった。
    pub const BINARY_UNVERIFIED: &str = "binary_unverified";
    /// 許可の方針が受け入れられない。
    pub const APPROVAL_POLICY_REJECTED: &str = "approval_policy_rejected";
    /// 前の実行を止めている途中。
    pub const RECLAIMING: &str = "reclaiming";
    /// 前の実行が止まったと確かめられていない。
    pub const UNRECLAIMED: &str = "unreclaimed";

    /// 発言を相手へ書いたが、届いたか分からない。同じ文をもう一度送ると、2回届くことがある（#487）。
    pub const DELIVERY_UNKNOWN: &str = "delivery_unknown";
}

/// 秘密鍵の頭の行の部品。この表で自分を見つけないよう、分けて持つ。
pub const KEY_DASHES: &str = "-----";
/// 頭の行の、はじめのダッシュのあと。
pub const KEY_BEGIN: &str = "BEGIN";
/// 頭の行の、終わりのダッシュの前。
pub const KEY_KIND: &str = "PRIVATE KEY";

/// `from` 以降で最初の、秘密鍵の頭の行の位置。サービスは、ここから終わりの行（なければ文の終わり）までを伏せる。
/// カードの文を組む側も同じものを見て、伏せて見えなくなる所のある確認を許可させない（#2177）。
pub fn private_key_header(text: &str, from: usize) -> Option<usize> {
    let begin = format!("{KEY_DASHES}{KEY_BEGIN}");
    let close = format!("{KEY_KIND}{KEY_DASHES}");
    let (mut search, mut end) = (from, from);
    while let Some(found) = text[search..].find(&begin) {
        let at = search + found;
        // 行の終わりや同じ `end` を毎回探すと、長い行や頭だけが並ぶ文で時間がかかる。
        if end <= at {
            end = at + text[at..].find(&close)?;
        }
        match text[at..end].find('\n') {
            None => return Some(at),
            Some(line) => search = at + line,
        }
    }
    None
}

/// 表示を書き換えられるか、画面で見えない文字（制御文字、行の区切り、文字の向きを変えるもの、幅のないもの）。
/// カードの文と CLI は、逃がした形で見せる。異体字の印は、日本語と絵文字で使うので入れない。
pub fn unseen_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_names_match_their_json() {
        for choice in [
            ApprovalChoice::AllowOnce,
            ApprovalChoice::Deny,
            ApprovalChoice::Cancel,
        ] {
            assert_eq!(serde_json::to_value(choice).unwrap(), choice.name());
        }
    }

    #[test]
    fn an_offer_with_names_we_do_not_know_is_still_read() {
        let offer: ApprovalOffer = serde_json::from_value(serde_json::json!({
            "generation": "g",
            "fingerprint": "f",
            "choices": ["deny", "something_new"],
            "delivery": { "state": "something_new" },
        }))
        .unwrap();
        assert!(offer.offers(ApprovalChoice::Deny));
        assert!(!offer.offers(ApprovalChoice::AllowOnce));
    }

    #[test]
    fn an_answer_carries_the_version_it_saw_and_only_an_offered_choice() {
        let item = |approval: Option<&[&str]>| -> AttentionItem {
            let mut item = serde_json::json!({
                "id": "a", "kind": "permission", "ask": "x", "options": [], "multi_select": false,
                "status": "open", "created_at": "2026-12-24T00:00:00Z",
                "permission": { "request_id": "r", "tool_name": "command", "input_preview": "ls" },
            });
            if let Some(choices) = approval {
                item["permission"]["approval"] = serde_json::json!({
                    "generation": "g", "fingerprint": "f", "choices": choices,
                });
            }
            serde_json::from_value(item).unwrap()
        };
        let allow = |remember, edited_input| {
            AttentionAnswer::Allow(crate::AllowAnswer {
                remember,
                edited_input,
                edited_risk: None,
            })
        };
        let once = allow(false, None);
        let deny = AttentionAnswer::Deny(crate::DenyAnswer {
            message: String::new(),
        });
        // 版のない確認（Claude）は、今までどおり何も添えない。
        for answer in [&once, &allow(true, None), &deny] {
            assert_eq!(item(None).approval_ref(answer), Ok(None));
        }
        let chosen = |choices: &[&str], answer: &AttentionAnswer| {
            let chosen = item(Some(choices)).approval_ref(answer).ok()?.unwrap();
            assert_eq!((&*chosen.generation, &*chosen.fingerprint), ("g", "f"));
            Some(chosen.choice)
        };
        let all = ["allow_once", "deny", "cancel"];
        assert_eq!(chosen(&all, &once), Some(ApprovalChoice::AllowOnce));
        assert_eq!(chosen(&all, &deny), Some(ApprovalChoice::Deny));
        assert_eq!(chosen(&["cancel"], &deny), Some(ApprovalChoice::Cancel));
        assert_eq!(chosen(&["deny", "cancel"], &once), None);
        assert_eq!(chosen(&["allow_once", "new"], &deny), None);
        assert_eq!(chosen(&all, &allow(true, None)), None);
        assert_eq!(chosen(&all, &allow(false, Some("{}".into()))), None);

        // 権限の確認でないものには、断る答えがない。
        let mut other = item(None);
        assert_eq!(other.refusal(), Some(ApprovalChoice::Deny));
        other.kind = AttentionKind::Decision;
        assert_eq!(other.refusal(), None);
    }
}
