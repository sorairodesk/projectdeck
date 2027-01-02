//! 判断待ち。権限の確認、質問、決めてほしいこと、レビューの依頼、止まっていることを1つの型で扱う。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    ApprovalOffer, ApprovalRef, AttentionId, BlockId, IdeaRecommendation, IdempotencyKey,
    ReversalPlan, RiskTier, SessionId, Timestamp, TrackId, Truncation, WorkRef,
};

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// ツールを使ってよいかの確認（stream-json の `can_use_tool`）。`permission` を持つ。
    Permission,
    /// 選択肢から決めてほしいこと。
    Decision,
    /// 自由に答える質問。
    Question,
    ReviewRequest,
    Blocked,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionStatus {
    Open,
    Answered,
    Dismissed,
}

/// 作業セッションの権限の確認（CLI の `can_use_tool`）を待つ上限（秒）。過ぎると Deck が断る
/// （[`TimeoutDefault::Cancel`]）。deck-agent が判断待ちを開くときに期限として入れる。
pub const PERMISSION_WAIT_SECS: i64 = 600;

/// 期限（`deadline`）までに答えがなかったときに、Deck がすること。
///
/// - `hold`：閉じずに待ち続ける。期限を過ぎたものは「期限切れで待っている」（[`AttentionItem::is_overdue`]）。
///   期限切れは API の `deadline`（クラウドの `get_answers` は `overdue` も）で分かる。画面（deck-web）は
///   一覧の期限の札で「期限切れ」と出す。
/// - `proceed`：推す選択肢（`recommended`）で答えたことにして進める。推す選択肢のある `decision` にだけ
///   使える。作るときに確かめるが、推す選択肢がない判断待ちや権限の確認に入っていても `hold` として扱う
///   （[`AttentionItem::timeout_action`]）。権限の確認を期限で許可することはない。
/// - `cancel`：答えずに閉じ、頼んだエージェントにその手順をやめるよう伝える。権限の確認なら断る（deny）。
///
/// 作業セッションの権限の確認は、サービスがこの欄にかかわらず、開いてから [`PERMISSION_WAIT_SECS`]
/// （それより早い期限があればその期限）でいつも断る。
///
/// 欄がない前の版の判断待ちは `hold`（期限もないので、ずっと待つ）。
#[typeshare]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutDefault {
    #[default]
    Hold,
    Proceed,
    Cancel,
}

/// 判断待ちを、利用者や頼んだエージェントの答えではない理由で閉じたときの、その理由。
/// 状態（[`AttentionStatus`]）は前の版も読める値（`answered`・`dismissed`）のままにし、理由をこの欄で足す。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionResolution {
    /// 期限が来て、`on_timeout` に従って Deck が閉じた（`proceed` なら `answered`、`cancel` なら
    /// `dismissed` か、権限の確認なら拒否の `answered`）。
    Expired,
    /// 前提（`premise`）が変わったので失効させた（`dismissed`）。新しい判断待ちが出し直されていれば、
    /// その `replaces` がこの判断待ちを指す。
    Superseded,
}

/// 権限の確認の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PermissionRequest {
    /// CLI の `control_request` の ID。答えるときにサービスが使う。
    pub request_id: String,
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// 入力の全文を `GET /v2/sessions/{session}/blocks/{block}` で取るための ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    pub input_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
    /// 作業フォルダの外への書き込みなどで止められたパス。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_path: Option<String>,
    /// 確認を出した時の作業フォルダ（絶対パス。#3129）。起動時のフォルダではなく、途中の `cd` のあとの
    /// フォルダを入れる。取れないときは省く（`None`）。省かれていれば分からないので、起動時のフォルダで
    /// 埋めない。欄がない前の版の判断待ちは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 版を確かめて答える確認の、今の版と選べる答え（#90）。ある確認には [`AnswerRequest::approval`] を
    /// 添えて答える。Claude の確認と、前の版のサービスにはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalOffer>,
}

impl PermissionRequest {
    /// `GET /v2/sessions/{session}/blocks/{block}` で取った `full` が、省く前の入力の全文か。
    /// `input_preview` の続きで、長さが `truncation` の元の大きさと同じときだけ認める。
    /// 省いた入力は、これを確かめるまで画面で許可させない。
    pub fn is_full_input(&self, full: &str) -> bool {
        self.truncation.as_ref().is_some_and(|truncation| {
            full.starts_with(&self.input_preview)
                && u32::try_from(full.len()) == Ok(truncation.total_bytes)
        })
    }
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChoiceAnswer {
    /// 選んだ `options` の添字。`multi_select` でなければ1つだけ。
    pub indexes: Vec<u32>,
    /// 「修正して選ぶ」で添えた、選んだ案に直してほしいこと（文章）。頼んだエージェントに選んだ案と
    /// 一緒に渡す。答えの種類は `choice` のまま足した欄で、ない答え（前の版を含む）は修正なし。
    /// 頼んだエージェントに渡せる判断待ち（[`AttentionDisplay::can_edit`]）にだけ使える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<String>,
    /// この答えを選んだ理由。まとめて判断しても、判断待ち1件ごとに持つ。記録に残すための欄で、ない答え（前の
    /// 版を含む）は理由なし。複数の提案をまとめて判断するときは、同じ答えと理由を
    /// 判断待ち1件ずつに送る（まとめて送るルートはない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextAnswer {
    pub text: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AllowAnswer {
    /// 同じ種類の操作を、このセッションでは以後も許可する。
    pub remember: bool,
    /// 「修正して許可」で直した入力（JSON のオブジェクトの文字列）。元の入力の代わりにこれを行う。
    /// 答えの種類は `allow` のまま足した欄で、ない答え（前の版を含む）は見せた入力のとおりに許可した。
    /// 直せる権限の確認（[`AttentionDisplay::can_edit`]）にだけ使え、`remember` とは一緒に使えない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_input: Option<String>,
    /// 直した入力を Deck が段階分けし直した結果が、見せた入力の段階（[`AttentionItem::risk`]）と
    /// 違うときの、実際に行った入力の段階。Deck が入れる欄で、答えるときには付けない。見せた入力より
    /// 上の段階になる修正は受けないので、入るのは下がったときだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_risk: Option<RiskTier>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DenyAnswer {
    /// Agent に返す理由。
    pub message: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DismissAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 判断待ちへの答え。`allow`・`deny` は `permission` の判断待ちにだけ使える。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum AttentionAnswer {
    Choice(ChoiceAnswer),
    Text(TextAnswer),
    Allow(AllowAnswer),
    Deny(DenyAnswer),
    Dismiss(DismissAnswer),
}
crate::adjacent::adjacent_deserialize!(AttentionAnswer, content = "data", {
    "choice" => Choice(ChoiceAnswer),
    "text" => Text(TextAnswer),
    "allow" => Allow(AllowAnswer),
    "deny" => Deny(DenyAnswer),
    "dismiss" => Dismiss(DismissAnswer),
});

/// 確度がしきい値に届かず、利用者の判断を待つ Idea の提案（[`AttentionItem::suggestion`]）。
///
/// 確度は目安で、権限の境界ではない。自動で進めるのは「精査済み」の印（[`crate::CardIdea::vetted`]）までで、
/// 採用は利用者だけが決める。この判断待ちの `options` にも採用は入れない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaSuggestion {
    /// 提案の対象の Track。
    pub track: TrackId,
    /// 確度（0〜100、エージェントの自己申告）。
    pub confidence: u8,
    /// 精査の勧め。読むための情報で、`adopt` でも採用はしない。
    pub recommend: IdeaRecommendation,
    /// 根拠（Markdown）。
    pub rationale_markdown: String,
}

/// 判断待ち。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionItem {
    pub id: AttentionId,
    pub kind: AttentionKind,
    pub status: AttentionStatus,
    /// 何を聞いているか（画面にそのまま出す1〜2文）。
    pub ask: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// `options` から複数を選べるか。1つの判断待ちは1つの問いにし、問いが複数あるときは判断待ちを分ける。
    #[serde(default)]
    pub multi_select: bool,
    /// 推す選択肢の添字。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AttentionAnswer>,
    pub created_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
    /// 答えの期限。過ぎたら `on_timeout` に従う。ないものは期限なし（前の版の判断待ちも）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<Timestamp>,
    /// 期限までに答えがなかったときにすること。サービスは判断待ちを開くたびに必ず決めて入れる。
    /// 欄がない前の版の判断待ちは `hold`。
    #[serde(default)]
    pub on_timeout: TimeoutDefault,
    /// 問いの前提の印（コミットの SHA や書類の版など、頼んだエージェントが渡す中身を読まない文字列）。
    /// 前提が変わったら、この判断待ちは失効させて（`superseded`）出し直す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premise: Option<String>,
    /// 前提が変わって出し直した判断待ちなら、失効させた前の判断待ち。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<AttentionId>,
    /// 答えではない理由で閉じたときの、その理由（期限切れ・失効）。開いている間と、利用者や頼んだ
    /// エージェントが閉じたときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<AttentionResolution>,
    /// 操作のリスクの段階。権限の確認（CLI の `can_use_tool` と dot の書き込みの承認）にサービスが入れる。
    /// dot とクラウドのエージェントの質問には、頼んだ側の「やり直せる」の印（`ask_user` の `reversible`）を
    /// 入れる（true は `reversible_write`、false は `irreversible`）。ほかの判断待ちと、欄がない前の版の
    /// 判断待ちは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTier>,
    /// main（本番が追うブランチ）への反映・費用・権限・外への公開や送信のどれかにかかわるか（#829）。dot と
    /// クラウドのエージェントの質問に、頼んだ側が `ask_user` の `high_impact` で付けたものを入れる。
    /// `false` と明示された質問にだけ、利用者の代わり（おやすみモード、期限の `proceed`）や窓口から
    /// 答えられる。印のない質問は、かかわるか分からないものとして利用者を待つ。ほかの判断待ちと、欄がない
    /// 前の版の判断待ちは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high_impact: Option<bool>,
    /// main（本番が追うブランチ）への反映か、本番にかかわるか（#3129）。`high_impact` のうち、この2つだけを
    /// 分けて申告する欄。`Some(true)` はかかわる、`Some(false)` はかかわらないと頼んだ側が明示した、`None` は
    /// 分からない（申告のない質問と、欄がない前の版の判断待ち）。`None` を `false` と同じに扱わない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches_main: Option<bool>,
    /// リスクの段階の設定（`risk_policy`）で、Deck が利用者に聞かずに答えた権限の確認なら `true`。
    /// 開いたときに決まり、同じときに閉じる（答えは `answer` の allow か deny）。ほかは省く。
    /// 記録として残し、`GET /v2/attention-stats` の `auto_approved`・`auto_denied` に数える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_policy: Option<bool>,
    /// やったあとに戻せるか、戻し方、いつまで戻せるか（#268）。dot とクラウドのエージェントの質問に、
    /// 頼んだ側が `ask_user` で渡したものを入れる（`reversible` の印だけのときは、`true` を「すぐ戻せる」
    /// として入れる）。欠け（[`ReversalPlan::gaps`]）のあるものは判断待ちに載せない。ほかの判断待ちと、
    /// 欄がない前の版の判断待ちは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversal: Option<ReversalPlan>,
    /// Idea の提案の判断待ちなら、その中身。ほかの判断待ちと、欄がない前の版の判断待ちは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<IdeaSuggestion>,
    /// 画面に出す文言。サービスが応答と出来事を返すときに入れる。保存はしない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<AttentionDisplay>,
}

/// 答えのないまま期限が来た権限の確認を保留にしたもの（#841）の ID の頭。続きは、元の確認の ID。
pub const HELD_PERMISSION_PREFIX: &str = "held-permission:";

/// 保留の確認か。種類は権限の確認だが、会話は止まっておらず、期限もない。許可すると、会話が同じ操作をもう一度
/// 頼んだときに1回だけ通る。
pub fn is_held_permission(id: &AttentionId) -> bool {
    id.0.starts_with(HELD_PERMISSION_PREFIX)
}

impl AttentionItem {
    /// リスクの段階の設定で Deck が聞かずに答えたか。
    pub fn is_by_policy(&self) -> bool {
        self.by_policy == Some(true)
    }

    /// main・費用・権限・公開にかかわらないと、頼んだ側が明示したか。印のないものは `false`。
    pub fn is_low_impact(&self) -> bool {
        self.high_impact == Some(false)
    }

    /// 期限を過ぎたときに実際に行うこと。`proceed` は、推す選択肢が `options` の中にある `decision`
    /// で、main・費用・権限・公開にかかわらないと明示されたもの（[`Self::is_low_impact`]）だけで、
    /// ほか（権限の確認を含む）は `hold` にする。
    pub fn timeout_action(&self) -> TimeoutDefault {
        match self.on_timeout {
            TimeoutDefault::Proceed
                if !self.can_proceed() || self.cannot_undo() || !self.is_low_impact() =>
            {
                TimeoutDefault::Hold
            }
            other => other,
        }
    }

    /// 戻せない判断か。戻し方（`reversal`）が `irreversible` か、戻し方がなくリスクの段階が
    /// `irreversible`。権限の確認は除く（1つの操作の段階で、判断の戻しやすさではない）。
    pub fn cannot_undo(&self) -> bool {
        self.kind != AttentionKind::Permission
            && match &self.reversal {
                Some(plan) => plan.is_irreversible(),
                None => self.risk == Some(RiskTier::Irreversible),
            }
    }

    /// 戻し方のない、戻せない（または期限つきで戻せる）判断か（#268③）。戻し方がなくリスクの段階が
    /// `irreversible` か、戻し方を添えるべき判断なのに戻し方の欄が空。権限の確認は除く。
    ///
    /// サービスはこの判断待ちへの進める答え（選択肢を選ぶこと）を断り（[`ApiErrorHint::RollbackNeeded`](crate::ApiErrorHint::RollbackNeeded)）、
    /// 取り下げたら戻し方を付けて聞き直すようエージェントに返す。Deck 自身が出す bot の書き込みの承認は、
    /// 承認すると行う中身が決まっているので、サービスが ID で除く。
    pub fn lacks_rollback(&self) -> bool {
        self.kind != AttentionKind::Permission
            && match &self.reversal {
                Some(plan) => {
                    plan.reversibility.needs_how()
                        && plan.how.as_deref().is_none_or(|how| how.trim().is_empty())
                }
                None => self.risk == Some(RiskTier::Irreversible),
            }
    }

    /// 期限で推す選択肢に進めてよいか。推す選択肢が `options` の中にある `decision` だけ。
    pub fn can_proceed(&self) -> bool {
        self.kind == AttentionKind::Decision
            && self
                .recommended
                .is_some_and(|index| (index as usize) < self.options.len())
    }

    /// 開いたまま期限を過ぎているか（`hold` の判断待ちは、期限を過ぎても閉じずにこうなる）。API の
    /// 受け手が `deadline` から計算する（画面（deck-web）は一覧の期限の札で「期限切れ」と出す）。
    pub fn is_overdue(&self, now: Timestamp) -> bool {
        self.status == AttentionStatus::Open
            && self.deadline.is_some_and(|deadline| deadline <= now)
    }
}

/// 判断待ちの画面に出す文言。クライアントは組み立てず、受け取ったものを描く。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionDisplay {
    /// 種類の名前（「権限の確認」など）。
    pub kind_label: String,
    /// 一覧と詳細の題名。CLI の権限の確認はツール名を入れた問い、ほか（dot の書き込みの承認を含む）は
    /// `ask`。
    pub title: String,
    /// 推す選択肢の1行（「推奨：A（ほか1案）」）。推す選択肢がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// 権限の確認の入力を読む形にしたもの。省いた入力は、省いたままの文字列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_input: Option<String>,
    /// 閉じた判断待ちの答えの要約。開いている間は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_summary: Option<String>,
    /// 許可するときに「以後も許可」を選べる。
    pub can_remember: bool,
    /// 選択肢を1つ押すだけで答えてよい（画面は押した肢を数秒持ってから送り、そのあいだだけ取り消せる）。
    /// 1つ選択の `decision`・`question` のうち、押した答えで権限や以後の許しを与えないものだけ `true`。
    /// 権限の確認、dot の書き込みの承認、「使っていいよ」の頼みなどは `false` で、画面は確かめてから送る。
    /// 欄がない前の版は `false`（確かめてから送る）として読む。
    #[serde(default)]
    pub one_tap: bool,
    /// 「修正して承認」できる。選択肢の判断待ちは案を選んで直してほしいことを添え（`choice` の
    /// `edits`）、権限の確認は入力を直して許可する（`allow` の `edited_input`）。修正した答えは1タップに
    /// せず、確かめてから送る。答えを頼んだエージェントに渡せるものだけ `true`。欄がない前の版は `false`。
    #[serde(default)]
    pub can_edit: bool,
    /// 許可すると起きること（触るファイル、実行するコマンド、外への送り先、変更の差分）。権限の確認の
    /// 入力から読み取れた分だけをサービスが入れる。読み取れなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<ActionImpact>,
    /// 判断パケットで欠けているもの（#226）。エージェントが `ask_user` で出した判断待ちだけを調べ、
    /// 開いている間だけ入れる。揃っていれば空で、省く。画面は「材料不足」の印を出す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<PacketGap>,
    /// 正式パック（#246）の対象（今も有効な登録がある。閉じた判断は、閉じたときに対象だったもの）なら
    /// `true`。ほかは省く。画面は `true` の行だけ、問い・答えをライブの値でなく固定の提示版から描く。
    /// 欄がない前の版は対象外として読む。保存はせず、画面に返す道でサービスが付ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explained: Option<bool>,
}

/// 判断パケット（判断待ちを出す側が揃える材料）で欠けているもの。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacketGap {
    /// 選ぶ判断なのに、選択肢が2つ未満。
    Options,
    /// 選択肢はあるが、推す選択肢がない。
    Recommendation,
    /// 前提（決める根拠になる事実や状態）がない。
    Premise,
    /// やり直せない判断なのに、期限がない。
    Deadline,
}

impl PacketGap {
    pub const ALL: [PacketGap; 4] = [
        PacketGap::Options,
        PacketGap::Recommendation,
        PacketGap::Premise,
        PacketGap::Deadline,
    ];

    /// 画面とログに出す名前（「推しなし」など）。
    pub fn label(self) -> &'static str {
        match self {
            PacketGap::Options => "選択肢が2つ未満",
            PacketGap::Recommendation => "推しなし",
            PacketGap::Premise => "前提なし",
            PacketGap::Deadline => "期限なし",
        }
    }
}

/// 許可すると起きること。権限の確認の入力からサービスが読み取る。どの欄も、分からなければ空。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionImpact {
    /// 書き換える・作るファイル。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// 実行するコマンド。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// 外への送り先（URL のホスト、GitHub のリポジトリ、送る先のセッションなど）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
    /// 変更の差分の見本（ファイルの書き換え）。大きさは上限で切る。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diffs: Vec<DiffPreview>,
    /// 見本の数の上限で `diffs` に入れなかった書き換えの件数（MultiEdit の残りなど）。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more_diffs: Option<u32>,
}

impl ActionImpact {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.commands.is_empty()
            && self.destinations.is_empty()
            && self.diffs.is_empty()
            && self.more_diffs.is_none()
    }
}

/// ファイル1つの書き換えの見本。新しく書くファイルは `before` が空。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffPreview {
    pub path: String,
    pub before: String,
    pub after: String,
    /// 上限で切ったか（全文は権限の確認の入力にある）。
    #[serde(default)]
    pub cut: bool,
    /// ファイルの中の一致をすべて置き換える（Edit・MultiEdit の `replace_all`）。欄がなければ `false`。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_all: bool,
}

/// 閉じた判断待ち（回答済みと取り下げ）。閉じたのが新しいものから、サービスの上限の件数まで。
/// 開いている判断待ちは [`crate::StateSnapshot`] の `attention` にある。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedAttentionList {
    pub items: Vec<AttentionItem>,
}

/// 判断待ちに答える（`POST /v2/attention/{attention}/answer`）。応答は更新後の [`AttentionItem`]。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerRequest {
    pub answer: AttentionAnswer,
    /// 電車の中などで再送しても、二重に答えないための鍵。
    pub idempotency_key: IdempotencyKey,
    /// 見ていた版と選んだ答え。[`PermissionRequest::approval`] のある確認に答えるときだけ添える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalRef>,
}

/// 判断待ちが閉じた出来事の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionResolved {
    pub id: AttentionId,
    pub status: AttentionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AttentionAnswer>,
    pub resolved_at: Timestamp,
    /// 答えではない理由で閉じたときの、その理由。[`AttentionItem::resolution`] と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<AttentionResolution>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 理由と提案の欄がない前の版の JSON は、どちらもなしで読む。
    #[test]
    fn old_json_without_reason_or_suggestion_still_reads() {
        let answer: AttentionAnswer =
            serde_json::from_value(serde_json::json!({"kind": "choice", "data": {"indexes": [0]}}))
                .unwrap();
        assert!(matches!(
            answer,
            AttentionAnswer::Choice(ChoiceAnswer { reason: None, .. })
        ));
        let item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": "att-1", "kind": "decision", "status": "open", "ask": "どちらか",
            "created_at": "2026-12-01T08:00:00Z",
        }))
        .unwrap();
        assert_eq!(item.suggestion, None);
    }

    fn decision() -> AttentionItem {
        AttentionItem {
            id: AttentionId("d".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どれにするか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: Some(1),
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Proceed,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: Some(false),
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn an_irreversible_decision_without_a_rollback_cannot_proceed() {
        use crate::Reversibility;
        let plan = |reversibility, how: Option<&str>| {
            Some(ReversalPlan {
                reversibility,
                how: how.map(str::to_string),
                until: None,
            })
        };
        let mut item = decision();
        assert!(!item.lacks_rollback() && !item.cannot_undo());
        assert_eq!(item.timeout_action(), TimeoutDefault::Proceed);
        // 戻し方がなく、リスクの段階だけ戻せない（前の版の reversible: false など）。
        item.risk = Some(RiskTier::Irreversible);
        assert!(item.lacks_rollback() && item.cannot_undo());
        assert_eq!(
            item.timeout_action(),
            TimeoutDefault::Hold,
            "期限で進めない"
        );
        // 戻し方の欄が空の戻せない判断。
        item.reversal = plan(Reversibility::Irreversible, Some("  "));
        assert!(item.lacks_rollback());
        // 戻し方があっても、戻せない判断は期限で進めない。
        item.reversal = plan(Reversibility::Irreversible, Some("相手に訂正を送る"));
        assert!(!item.lacks_rollback() && item.cannot_undo());
        assert_eq!(item.timeout_action(), TimeoutDefault::Hold);
        // 期限つきで戻せるのに戻し方がないものも断る。すぐ戻せるものは戻し方なしでよい。
        item.reversal = plan(Reversibility::Windowed, None);
        assert!(item.lacks_rollback() && !item.cannot_undo());
        item.reversal = plan(Reversibility::Instant, None);
        assert!(!item.lacks_rollback());
        assert_eq!(item.timeout_action(), TimeoutDefault::Proceed);
        // 権限の確認は、操作の段階なので対象にしない。
        let mut permission = decision();
        permission.kind = AttentionKind::Permission;
        permission.risk = Some(RiskTier::Irreversible);
        assert!(!permission.lacks_rollback() && !permission.cannot_undo());
    }

    #[test]
    fn old_json_without_deadline_fields_means_no_deadline_and_hold() {
        let old = r#"{"id":"a","kind":"question","status":"open","ask":"?","created_at":"2026-12-01T00:00:00Z"}"#;
        let item: AttentionItem = serde_json::from_str(old).unwrap();
        assert_eq!(item.deadline, None);
        assert_eq!(item.on_timeout, TimeoutDefault::Hold);
        assert_eq!(item.premise, None);
        assert_eq!(item.replaces, None);
        assert_eq!(item.resolution, None);
        assert_eq!(item.risk, None);
        assert_eq!(item.by_policy, None);
        assert_eq!(item.high_impact, None);
        let old = r#"{"id":"a","status":"answered","resolved_at":"2026-12-01T00:00:00Z"}"#;
        let resolved: AttentionResolved = serde_json::from_str(old).unwrap();
        assert_eq!(resolved.resolution, None);
    }

    #[test]
    fn touches_main_keeps_unknown_apart_from_off_main() {
        let old = r#"{"id":"a","kind":"question","status":"open","ask":"?","created_at":"2026-12-01T00:00:00Z","high_impact":false}"#;
        let item: AttentionItem = serde_json::from_str(old).unwrap();
        assert_eq!(item.touches_main, None, "high_impact から推し量らない");
        let mut item = decision();
        for touches_main in [None, Some(false), Some(true)] {
            item.touches_main = touches_main;
            let json = serde_json::to_value(&item).unwrap();
            assert_eq!(json.get("touches_main").is_some(), touches_main.is_some());
            let read: AttentionItem = serde_json::from_value(json).unwrap();
            assert_eq!(read.touches_main, touches_main);
        }
    }

    #[test]
    fn a_permission_without_a_working_folder_reads_as_none() {
        let old = r#"{"request_id":"r","tool_name":"Bash","input_preview":"{}"}"#;
        let permission: PermissionRequest = serde_json::from_str(old).unwrap();
        assert_eq!(permission.cwd, None);
        let json = serde_json::to_value(&permission).unwrap();
        assert_eq!(json.get("cwd"), None, "取れないときは欄を出さない");
    }

    #[test]
    fn proceed_falls_back_to_hold_without_a_recommended_option() {
        let mut item = decision();
        assert_eq!(item.timeout_action(), TimeoutDefault::Proceed);
        // main・費用・権限・公開にかかわるか、かかわるか分からないものは、期限で進めない（#829）。
        for high_impact in [Some(true), None] {
            item.high_impact = high_impact;
            assert_eq!(item.timeout_action(), TimeoutDefault::Hold);
        }
        item.high_impact = Some(false);
        item.recommended = Some(2);
        assert_eq!(item.timeout_action(), TimeoutDefault::Hold);
        item.recommended = None;
        assert_eq!(item.timeout_action(), TimeoutDefault::Hold);
        // 権限の確認は期限で許可しない。
        let mut permission = decision();
        permission.kind = AttentionKind::Permission;
        assert_eq!(permission.timeout_action(), TimeoutDefault::Hold);
        permission.on_timeout = TimeoutDefault::Cancel;
        assert_eq!(permission.timeout_action(), TimeoutDefault::Cancel);
    }

    #[test]
    fn overdue_only_while_open_and_past_the_deadline() {
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        let mut item = decision();
        assert!(!item.is_overdue(at(100)));
        item.deadline = Some(at(50));
        assert!(!item.is_overdue(at(49)));
        assert!(item.is_overdue(at(50)));
        item.status = AttentionStatus::Answered;
        assert!(!item.is_overdue(at(100)));
    }
}
