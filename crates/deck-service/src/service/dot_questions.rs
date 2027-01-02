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
//!
//! 質問には、やったあとに戻せるか（`reversibility`）と戻し方（`rollback`）・戻せる期限
//! （`rollback_until_minutes`）を付けられる（#268）。付けたものは判断待ちの `reversal` に入れ、欠け
//! （期限つき・戻せないのに戻し方がない、など）があれば質問を開かずに断る。`reversible: false` だけの
//! 質問も、戻せない判断として戻し方を求める。
//!
//! 人に出す前に、判断の材料の欠けを確かめる（#226）。選択肢があるのに推す選択肢（`recommended`）が
//! ない問いと、戻せない判断なのに期限（`deadline_minutes`）を決めていない問いは、足す欄を名指しした
//! エラーで差し戻し、journal と `attention-feedback.json`（`attention_feedback.rs`）に出し手と欠けた欄の
//! 名前を残す（値は残さない）。前提（`premise`）のない問いは差し戻さずに開き、応答の `note` で前提がないと伝える。

use std::hash::{BuildHasher, RandomState};

use serde_json::{Map, Value, json};

use super::attention_feedback::Asker;
use super::attention_timeout::{
    ask_timeout, parse_premise, premise_key_value, same_timeout, superseded, undoable_after,
};
use super::what_if::{WHAT_IF_HEADING, without_what_if};
use super::*;

const DOT_ASK_PREFIX: &str = "dot-ask:";

/// 問いの長さの上限。
const QUESTION_MAX_CHARS: usize = 1000;
/// 選択肢1つの長さの上限。
const OPTION_MAX_CHARS: usize = 200;
/// 選択肢の数の上限。
const OPTIONS_MAX: usize = 6;
/// 選択肢ごとの影響の、ファイルと送り先の数の上限。
const IMPACT_ITEMS_MAX: usize = 10;
/// 選択肢ごとの影響の、1つの値の長さの上限（文字）。
const IMPACT_VALUE_MAX_CHARS: usize = 200;
/// 問いの下に足す、選択肢ごとの影響の一覧全体の長さの上限（文字）。
const IMPACTS_MAX_CHARS: usize = 2000;
/// 戻せる期限の上限（今から何分後か、1年）。
const ROLLBACK_UNTIL_MINUTES_MAX: u32 = 365 * 24 * 60;

pub(crate) fn is_dot_ask(id: &AttentionId) -> bool {
    id.0.starts_with(DOT_ASK_PREFIX)
}

/// dot の開いた質問の ID の頭（このあとに時刻が付く）。
pub(crate) fn ask_id_head(coordinator: &CoordinatorId) -> String {
    format!("{DOT_ASK_PREFIX}{}:", coordinator.0)
}

/// 質問を開いた dot。
pub(crate) fn asker(id: &AttentionId) -> Option<CoordinatorId> {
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
    /// どの選択肢を選んでもあとでやり直せるか（おやすみモードで Deck が推す案で答えてよいか）。
    reversible: Option<bool>,
    /// やったあとに戻せるか（すぐ戻せる・期限つきで戻せる・戻せない）。
    reversibility: Option<Reversibility>,
    /// 戻し方。期限つきで戻せる・戻せない判断では要る。
    rollback: Option<String>,
    /// 戻せる期限（今から何分後か）。期限つきで戻せる判断でだけ使い、そのときは要る。
    rollback_until_minutes: Option<u32>,
    /// main・費用・権限・外への公開や送信のどれかにかかわるか。`false` と明示した質問にだけ、窓口
    /// （Duet・Muse）から答えられ、おやすみモードと期限（`on_timeout: proceed`）が推す案で答える
    /// （`cloud/answer_line.rs`、#791 #829）。
    high_impact: Option<bool>,
    /// 選択肢ごとの影響。`options` と同じ順で、影響を書かない案は `null`。
    #[serde(default)]
    impacts: Option<Vec<Option<OptionImpact>>>,
}

/// 選択肢1つを選んだときの影響。頼んだエージェントが書く。
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct OptionImpact {
    /// 触るファイル。
    #[serde(default)]
    files: Vec<String>,
    /// 外への送り先。
    #[serde(default)]
    destinations: Vec<String>,
    /// 費用（「約 $2」など）。
    cost: Option<String>,
    /// 所要時間（「約10分」など）。
    time: Option<String>,
}

/// `ask_user` の `impacts` の引数の説明。dot とクラウドの MCP のツールの説明に足す。
pub(crate) fn ask_impact_properties() -> Map<String, Value> {
    let mut properties = Map::new();
    properties.insert(
        "impacts".into(),
        json!({
            "type": "array",
            "description": "選択肢ごとの影響（options と同じ数・同じ順。書かない案は null）。利用者が却下して出し直させずに選べるよう、案ごとに触るファイル・外への送り先・費用・所要時間を分かる範囲で書く。問いの下に一覧で出る（一覧全体で2000文字まで）",
            "items": {
                "type": ["object", "null"],
                "properties": {
                    "files": { "type": "array", "items": { "type": "string" }, "description": "触るファイル（10個まで）" },
                    "destinations": { "type": "array", "items": { "type": "string" }, "description": "外への送り先（GitHub のリポジトリ、送る相手、外部のサービスなど。10個まで）" },
                    "cost": { "type": "string", "description": "費用（例 約 $2、なし）" },
                    "time": { "type": "string", "description": "所要時間（例 約10分）" },
                },
            },
        }),
    );
    properties.insert(
        "reversibility".into(),
        json!({
            "type": "string",
            "enum": ["instant", "windowed", "irreversible"],
            "description": "選んだ案をやったあとに戻せるか。instant はいつでもすぐ戻せる（Git の revert、Track を元の列に戻す、など）、windowed は期限までなら戻せる（rollback と rollback_until_minutes が要る）、irreversible は戻せない（外の人に届く、お金、本番、データの削除など。rollback に被害を小さくする手順を書く）。付けると判断の重さが一覧とカードに出る。main・費用・権限・公開にかかわるかは、ここでなく high_impact に書く。reversible と一緒に渡すなら食い違わせない（instant・windowed は reversible: true、irreversible は false）",
        }),
    );
    properties.insert(
        "high_impact".into(),
        json!({
            "type": "boolean",
            "description": "どれかの案が次のどれかにかかわるなら true、どの案もかかわらないなら false と、はっきり書く：main（本番が追うブランチ）へのマージや本番への反映、費用（API・契約・購入）、権限・鍵・設定や公開範囲の変更、外への公開・送信。revert できるものや、迷うものも true。データや作業を消すなど、あとで戻せないことは、ここでなく reversibility: irreversible に書く。impacts に費用（「なし」のほか）か destinations を書いた質問は、false でも true と同じに扱う。戻せる（reversibility が instant・windowed）うえに false の質問だけ、利用者は Duet や Muse のチャットからも答えられ、利用者が寝ている間（おやすみモード）は Deck が recommended で答える。on_timeout: proceed も false のときだけ使える。true か省いた質問は、利用者が Deck の画面で答えるまで待つ",
        }),
    );
    properties.insert(
        "rollback".into(),
        json!({
            "type": "string",
            "description": format!("戻し方の手順（{REVERSAL_HOW_MAX_CHARS} 文字まで、Markdown 可）。reversibility が windowed か irreversible のとき、または reversible: false のときは必ず書く（ないと問いを出せない）"),
        }),
    );
    properties.insert(
        "rollback_until_minutes".into(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": ROLLBACK_UNTIL_MINUTES_MAX,
            "description": "戻せる期限（今から何分後か）。reversibility が windowed のときだけ使い、そのときは必ず渡す",
        }),
    );
    properties
}

/// 同じ問いとして待たせてよい可逆性か。段階と戻し方で比べ、戻せる期限は出し直した時刻で動くので、
/// あるかないかだけを比べる。違えば、呼ぶ側は前の問いを失効させて出し直す（おやすみモードが前の段階で
/// 答えたり、一覧に前の戻し方が出たりしないように）。
fn same_reversal(old: Option<&ReversalPlan>, new: Option<&ReversalPlan>) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            old.reversibility == new.reversibility
                && old.how == new.how
                && old.until.is_some() == new.until.is_some()
        }
        _ => false,
    }
}

/// `ask_user` の可逆性の引数を読んで確かめる。どれもなければ `None`。
fn parse_reversal(
    reversible: Option<bool>,
    reversibility: Option<Reversibility>,
    rollback: Option<String>,
    until_minutes: Option<u32>,
    now: Timestamp,
) -> Result<Option<ReversalPlan>, ApiError> {
    let reversibility = match (reversibility, reversible) {
        (Some(r), Some(flag)) if flag != (r != Reversibility::Irreversible) => {
            return Err(invalid(
                "reversible と reversibility が食い違っている（instant・windowed は reversible: true、irreversible は false）",
            ));
        }
        (Some(r), _) => r,
        // 前からの印だけ：true はすぐ戻せる、false は戻せない（戻し方を求める）。
        (None, Some(flag)) => Reversibility::from_reversible_flag(flag),
        (None, None) if rollback.is_none() && until_minutes.is_none() => return Ok(None),
        (None, None) => {
            return Err(invalid(
                "rollback と rollback_until_minutes は reversibility と一緒に使う",
            ));
        }
    };
    let until = match until_minutes {
        None => None,
        Some(m) if (1..=ROLLBACK_UNTIL_MINUTES_MAX).contains(&m) => {
            super::attention_timeout::after(now, i64::from(m) * 60)
        }
        Some(_) => {
            return Err(invalid(format!(
                "rollback_until_minutes は 1〜{ROLLBACK_UNTIL_MINUTES_MAX} にする"
            )));
        }
    };
    let how = rollback
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    if how
        .as_deref()
        .is_some_and(|h| h.chars().any(|c| c.is_control() && c != '\n' && c != '\t'))
    {
        return Err(invalid("rollback に制御文字を入れない"));
    }
    let plan = ReversalPlan {
        reversibility,
        how,
        until,
    };
    let gaps = plan.gaps(now);
    if !gaps.is_empty() {
        let labels: Vec<_> = gaps.iter().map(|g| g.label()).collect();
        return Err(invalid(format!(
            "「{}」の判断に足りないものがある: {}。rollback に戻し方を書き、windowed なら rollback_until_minutes に戻せる期限を渡す",
            reversibility.label(),
            labels.join("、")
        )));
    }
    Ok(Some(plan))
}

/// 選択肢の影響に、費用（「なし」のほか）か外への送り先があるか。
fn costs_or_sends(impacts: &[Option<OptionImpact>]) -> bool {
    impacts.iter().flatten().any(|impact| {
        !impact.destinations.is_empty()
            || impact
                .cost
                .as_deref()
                .is_some_and(|cost| cost.trim() != "なし")
    })
}

/// 影響の値を確かめて、前後の空白を落とす。
fn impact_value(value: &str) -> Result<String, ApiError> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > IMPACT_VALUE_MAX_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "impacts の値は 1〜{IMPACT_VALUE_MAX_CHARS} 文字の1行にする"
        )));
    }
    Ok(value.to_owned())
}

/// 選択肢ごとの影響を、問いの下に足す1行ずつの一覧にする（Web は Markdown、アプリは平文で読める形）。
/// 影響は問いの文として残すので、保存の形を変えず、前の版も同じ文を出す。影響がなければ `None`。
fn impacts_section(
    options: &[String],
    impacts: &[Option<OptionImpact>],
) -> Result<Option<String>, ApiError> {
    if impacts.is_empty() {
        return Ok(None);
    }
    if impacts.len() != options.len() {
        return Err(invalid(
            "impacts は options と同じ数にする（影響を書かない案は null）",
        ));
    }
    let mut lines = Vec::new();
    for (option, impact) in options.iter().zip(impacts) {
        let Some(impact) = impact else {
            continue;
        };
        if impact.files.len() > IMPACT_ITEMS_MAX || impact.destinations.len() > IMPACT_ITEMS_MAX {
            return Err(invalid(format!(
                "impacts の files と destinations は {IMPACT_ITEMS_MAX} 個までにする"
            )));
        }
        let list = |values: &[String], code: bool| -> Result<String, ApiError> {
            let values = values
                .iter()
                .map(|value| {
                    let value = impact_value(value)?;
                    Ok(match code {
                        true => format!("`{}`", value.replace('`', "")),
                        false => value,
                    })
                })
                .collect::<Result<Vec<_>, ApiError>>()?;
            Ok(values.join("、"))
        };
        let mut parts = Vec::new();
        if !impact.files.is_empty() {
            parts.push(format!("ファイル {}", list(&impact.files, true)?));
        }
        if !impact.destinations.is_empty() {
            parts.push(format!("送り先 {}", list(&impact.destinations, false)?));
        }
        if let Some(cost) = &impact.cost {
            parts.push(format!("費用 {}", impact_value(cost)?));
        }
        if let Some(time) = &impact.time {
            parts.push(format!("時間 {}", impact_value(time)?));
        }
        if !parts.is_empty() {
            lines.push(format!("- 「{option}」 {}", parts.join(" ／ ")));
        }
    }
    let Some(section) =
        (!lines.is_empty()).then(|| format!("選択肢ごとの影響:\n{}", lines.join("\n")))
    else {
        return Ok(None);
    };
    if section.chars().count() > IMPACTS_MAX_CHARS {
        return Err(invalid(format!(
            "impacts は一覧にして {IMPACTS_MAX_CHARS} 文字までにする（ファイルや送り先を絞る）"
        )));
    }
    Ok(Some(section))
}

/// 人に出す前に足りない判断の材料（#226）。欠けた欄の名前と、足してほしいことの組を、欠けた順に返す。
/// - 選択肢があるのに、推す選択肢（`recommended`）がない。
/// - 戻せない判断（`reversibility: irreversible`、`reversible: false`）なのに、期限
///   （`deadline_minutes`）を決めていない（省いたときの24時間の既定では足りないとする）。
///
/// 期限は渡したかどうかを見る。判断待ちには既定の期限が入るので、集計の材料不足（`packet_gaps` の
/// 期限なし）は、保存した判断待ちの期限だけを見る別の数え方になる。
fn missing_material(
    options: &[String],
    recommended: Option<u32>,
    irreversible: bool,
    deadline_minutes: Option<u32>,
) -> Vec<(&'static str, &'static str)> {
    let mut missing = Vec::new();
    if !options.is_empty() && recommended.is_none() {
        missing.push((
            "recommended",
            "options を渡すときは、推す選択肢を recommended（options の添字）で付ける",
        ));
    }
    if irreversible && deadline_minutes.is_none() {
        missing.push((
            "deadline_minutes",
            "戻せない判断（reversibility: irreversible、reversible: false）には、いつまでに決めてほしいかを deadline_minutes で付ける",
        ));
    }
    missing
}

/// 開いた質問の応答に添える注記（#226）。前提（`premise`）のない問いは差し戻さずに開き、そう伝える。
/// 開いている同じ問いを返すとき（繰り返し呼んだとき）も同じ注記を添える。
pub(super) fn ask_note(ask: &Ask) -> Option<&'static str> {
    ask.premise.is_none().then_some(
        "前提（premise）がない。判断の根拠になるコミットや書類の版があれば、次から premise に key=value の形で付ける",
    )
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
    /// 頼んだエージェントの「やり直せる」の印（`reversible`）。true なら元に戻せる書き込み、false なら
    /// 元に戻せない操作、省けば印なし。判断待ちの `risk` に入れ、おやすみモードが読む
    /// （`overnight_decide.rs`）。`reversibility` を渡したときは、その段階から決める。
    pub risk: Option<RiskTier>,
    /// 戻せるか・戻し方・戻せる期限（#268）。判断待ちの `reversal` に入れる。
    pub reversal: Option<ReversalPlan>,
    /// main・費用・権限・公開にかかわるか（`high_impact`）。省けば `None`（分からない）。選択肢の影響に
    /// 費用か外への送り先があれば、`false` と付けていても `Some(true)`。判断待ちの `high_impact` に入れる。
    pub high_impact: Option<bool>,
}

/// `ask_user` の引数を読んで確かめる。dot とクラウドのエージェント（`super::cloud`）で使う。
/// `asker` は出し手。材料の欠けで差し戻したことを残すのに使う。
pub(super) fn parse_ask(input: &Value, now: Timestamp, asker: &Asker<'_>) -> Result<Ask, ApiError> {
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
    if question.contains(WHAT_IF_HEADING.trim_start()) {
        return Err(invalid(
            "question に「Deck の記録から見た影響する Track」の節を書かない（Deck が足す）",
        ));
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
    // 選択肢ごとの影響は、問いの文の下に足す（同じ質問かどうかも、足した文で比べる）。
    let impacts = args.impacts.as_deref().unwrap_or_default();
    let question = match impacts_section(&options, impacts)? {
        Some(section) => format!("{question}\n\n{section}"),
        None => question,
    };
    let kind = match options.is_empty() {
        true => AttentionKind::Question,
        false => AttentionKind::Decision,
    };
    let reversal = parse_reversal(
        args.reversible,
        args.reversibility,
        args.rollback,
        args.rollback_until_minutes,
        now,
    )?;
    // 判断の材料の欠けは、人に出す前に差し戻す（#226）。期限や既定の確かめより先に見て、欠けた欄を
    // まとめて名指しする。
    let irreversible = reversal.as_ref().is_some_and(ReversalPlan::is_irreversible);
    let missing = missing_material(
        &options,
        args.recommended,
        irreversible,
        args.deadline_minutes,
    );
    if !missing.is_empty() {
        let fields: Vec<&str> = missing.iter().map(|(field, _)| *field).collect();
        asker.sent_back(&fields, now);
        let asks: Vec<&str> = missing.iter().map(|(_, ask)| *ask).collect();
        return Err(invalid(format!(
            "判断の材料が足りないので出さなかった（{}）: {}。足して出し直す",
            fields.join("・"),
            asks.join("。")
        )));
    }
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
    // 戻せない判断を、期限で推す案に進めて通さない（#268③）。期限で閉じたいなら hold か cancel にする。
    if on_timeout == TimeoutDefault::Proceed
        && reversal.as_ref().is_some_and(ReversalPlan::is_irreversible)
    {
        return Err(invalid(
            "戻せない判断（reversibility: irreversible、reversible: false）に on_timeout: proceed は付けられない。期限に答えがなければ hold（待つ）か cancel（やめる）にする",
        ));
    }
    let high_impact = match costs_or_sends(impacts) {
        true => Some(true),
        false => args.high_impact,
    };
    // main・費用・権限・公開にかかわるか、かかわるか分からない判断も、期限で推す案に進めない（#829）。
    if on_timeout == TimeoutDefault::Proceed && high_impact != Some(false) {
        return Err(invalid(
            "on_timeout: proceed は high_impact: false（どの案も、main へのマージや本番への反映・費用・権限・外への公開や送信にかかわらない）と付けた問いにだけ使える。かかわるか迷うなら hold（待つ）か cancel（やめる）にする",
        ));
    }
    // 戻せるか分からない判断（データの削除など）も、期限で推す案に進めない。夜の線と同じ（#829）。
    if on_timeout == TimeoutDefault::Proceed && reversal.is_none() {
        return Err(invalid(
            "on_timeout: proceed は、戻せると付けた問い（reversibility: instant か windowed、または reversible: true）にだけ使える。戻せるか分からないなら hold（待つ）か cancel（やめる）にする",
        ));
    }
    // 期限で進めたあと、利用者が気づく前に戻せなくなる判断も、推す案に進めない（#844）。
    if on_timeout == TimeoutDefault::Proceed
        && let (Some(plan), Some(deadline)) = (&reversal, deadline)
        && !undoable_after(plan, deadline)
    {
        return Err(invalid(
            "on_timeout: proceed は、答えの期限（deadline_minutes、省くと 1440）の3時間後より先まで戻せる問いにだけ使える。rollback_until_minutes を deadline_minutes ＋ 180 より大きくする（本当に戻せるときだけ）か、deadline_minutes を短くするか、on_timeout を hold（待つ）にする",
        ));
    }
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
        risk: reversal.as_ref().map(|plan| plan.reversibility.risk_tier()),
        reversal,
        high_impact,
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
///   出し直す。前の質問のままだと、頼んだものと違う既定で閉じるため。推す案（`recommended`）と
///   「やり直せる」の印（`risk`）、main などにかかわるかの印（`high_impact`）も同じで、違えば出し直す。
///   前の質問のままだと、夜におやすみモードが前の印と推す案で答えるため。開いた質問の印は、あとから
///   変わらない。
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
        Some(item)
            if !same_timeout(&item, ask.deadline, ask.on_timeout, now)
                || item.recommended != ask.recommended
                || item.risk != ask.risk
                || item.high_impact != ask.high_impact
                || !same_reversal(item.reversal.as_ref(), ask.reversal.as_ref()) =>
        {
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
pub(super) fn asked_reply(
    id: &AttentionId,
    superseded: &[AttentionId],
    message: &str,
    note: Option<&str>,
) -> Value {
    let mut reply = json!({
        "status": "asked",
        "attention": id,
        "message": message,
    });
    if let Some(note) = note {
        reply["note"] = note.into();
    }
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
        let mut ask = parse_ask(input, now, &self.dot_asker(coordinator))?;
        let note = ask_note(&ask);
        // 同じ問いかは、Deck が影響を足す前の文で比べる（足す中身は時間がたつと変わる）。
        let asked = ask.question.clone();
        if let Some(section) = self.what_if(coordinator, &asked, &ask.options, input) {
            ask.question.push_str(&section);
        }
        let mut inner = lock(&self.inner);
        // bot 一時停止（#773）：停止も `inner` の内側でフェンスを閉じるので、停止が先なら1件も開かない。
        if !self.bot_running() {
            return Err(super::bot_control::fenced());
        }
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
            |a| without_what_if(&a.ask) == asked,
            now,
        )?;
        let record = inner
            .store
            .coordinators()?
            .into_iter()
            .find(|r| &r.id == coordinator);
        // 判断の説明パック（#246）の登録の企画：サービスの永続的な関連付けで一意に決まるときだけ。
        let enroll_project = record.as_ref().and_then(|r| r.project.clone());
        let session = record.and_then(|r| r.session);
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
            risk,
            reversal,
            high_impact,
        } = ask;
        let mut enroll = None;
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
                    risk,
                    high_impact,
                    touches_main: None,
                    by_policy: None,
                    reversal,
                    display: None,
                    suggestion: None,
                };
                // 登録するのは、この新規の Open だけ（既存の Open を再利用するときは登録しない）。
                if matches!(item.kind, AttentionKind::Decision | AttentionKind::Question)
                    && let Some(project) = enroll_project
                {
                    enroll = Some(super::decision_explanation::EnrollRequest {
                        id: id.clone(),
                        project,
                    });
                }
                events.push(DeckEvent::AttentionOpened(item));
                id
            }
        };
        // 前の質問の失効と新しい質問は、1つのトランザクションで記録する。
        self.record_all_enrolling(&mut inner, now, events, enroll.as_ref())?;
        Ok(asked_reply(
            &id,
            &superseded,
            "利用者の判断待ちに出した。答えはあとでこの会話に「Deck からの答えの知らせ」として届く。同じ質問を繰り返し呼ばない。",
            note,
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
                    "question": without_what_if(&item.ask),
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
        if let Some((coordinator, text)) = self.dot_answer_notice(item) {
            let repos = self.repos_of_attention(item);
            self.queue_dot_answer(runtime, &coordinator, repos, text);
        }
    }

    /// 答えの知らせを、宛先の統括 dot の永続の順番待ちに受け付けさせる（判断ID・閉鎖 rev で冪等）。
    /// 受付と「配信済み」の印は1つのトランザクションなので、再起動をまたいでも欠落も重複もない。
    /// 知らせが要らない答えは、そのまま配信済みにする。宛先が保存先にいなければ、印を付けずに false
    /// （未配信のまま残り、定期整理が次の回にやり直す）。受け付けたか、すでに済んでいれば true。
    pub(super) fn accept_dot_answer(&self, id: &AttentionId, item: &AttentionItem) -> bool {
        let now = self.clock.now();
        let Some((coordinator, text)) = self.dot_answer_notice(item) else {
            return self.mark_delivered(id);
        };
        if self.coordinator_scope(&coordinator).is_err() {
            return false;
        }
        match lock(&self.inner)
            .store
            .accept_answer_delivery(id, &coordinator, &text, now)
        {
            Ok(_) => {
                // 順番待ちから dot へ渡すのは、いつもの取り出し（ターンの終わり・定期整理）が受け持つ。
                self.queue_dirty
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                true
            }
            Err(error) => {
                eprintln!("deck-service: 答えの知らせを受け付けさせられない {id}: {error}");
                false
            }
        }
    }

    /// 答えの知らせの宛先と本文。知らせが要らない答えは None。
    fn dot_answer_notice(&self, item: &AttentionItem) -> Option<(CoordinatorId, String)> {
        let coordinator = asker(&item.id)?;
        let answer = match &item.answer {
            Some(AttentionAnswer::Choice(choice)) => {
                let picked: Vec<&str> = choice
                    .indexes
                    .iter()
                    .filter_map(|&index| item.options.get(index as usize))
                    .map(String::as_str)
                    .collect();
                match (item.resolution, choice.edits.as_deref().map(str::trim)) {
                    (Some(AttentionResolution::Expired), _) => {
                        format!(
                            "既定の案（recommended）で進めてください: {}",
                            picked.join("、")
                        )
                    }
                    (_, Some(edits)) if !edits.is_empty() => format!(
                        "選んだもの: {}\n利用者はこの案に、直してほしいことを添えて選びました（修正して承認）。\
                         出し直しを待たずに、選んだ案をこのとおり直して進めてください。\n\
                         選んだ案に添えて直してほしいこと:\n{edits}",
                        picked.join("、")
                    ),
                    _ => format!("選んだもの: {}", picked.join("、")),
                }
            }
            Some(AttentionAnswer::Text(text)) => format!("答え:\n{}", text.text),
            Some(AttentionAnswer::Dismiss(_)) | None => match item.resolution {
                Some(AttentionResolution::Expired) => {
                    super::attention_timeout::TIMEOUT_CANCEL_REASON.into()
                }
                _ if super::attention_timeout::refuses_proceeding(item) => {
                    super::attention_timeout::ROLLBACK_REASK.into()
                }
                _ => "利用者は答えずに閉じました。必要なら、会話で改めて聞いてください。".into(),
            },
            Some(AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_)) => return None,
        };
        // Deck が問いに足した影響の節は、知らせには写さない。
        let question = without_what_if(&item.ask);
        let text = match item.resolution {
            // 失効させたのは dot 自身なので、知らせない。
            Some(AttentionResolution::Superseded) => return None,
            Some(AttentionResolution::Expired) => format!(
                "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、期限までに利用者の答えがありませんでした。\
                 on_timeout に従って Deck が閉じました（利用者が選んだものではありません）。\n質問: {}\n{answer}",
                question
            ),
            None if self.decided_overnight(&item.id) => format!(
                "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が寝ている間（おやすみモード）だったので、\
                 あなたが付けた「やり直せる」の印（reversible）に従って Deck が推す案（recommended）を選びました\
                 （利用者が選んだものではありません）。利用者は朝にこの選択を見て、戻すよう頼むことがあります。\n質問: {}\n{answer}",
                question
            ),
            None => format!(
                "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました{}。\n質問: {}\n{answer}",
                self.via_note(&item.id),
                question
            ),
        };
        Some((coordinator, text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        Timestamp::from_unix_secs(1_796_000_000).unwrap()
    }

    /// 差し戻しの記録を使い捨てのフォルダに残して読む。
    fn parse_ask(input: &Value, now: Timestamp, dot: &str) -> Result<Ask, ApiError> {
        let dir = tempfile::tempdir().unwrap();
        let log = Mutex::new(attention_feedback::AttentionFeedback::open(
            dir.path().join("feedback.json"),
            now,
        ));
        super::parse_ask(input, now, &attention_feedback::bot_asker(&log, dot))
    }

    fn refused(input: Value) -> String {
        match parse_ask(&input, now(), "d1") {
            Ok(_) => panic!("差し戻すはず: {input}"),
            Err(error) => error.message,
        }
    }

    /// 選択肢があるのに推す選択肢がない問いは、足す欄を名指しして差し戻す（#226）。
    #[test]
    fn a_decision_without_a_recommendation_is_sent_back() {
        let message = refused(json!({ "question": "どちら？", "options": ["A", "B"] }));
        assert!(message.contains("recommended"), "{message}");
        let ask = parse_ask(
            &json!({ "question": "どちら？", "options": ["A", "B"], "recommended": 1 }),
            now(),
            "d1",
        )
        .unwrap();
        assert_eq!(ask.kind, AttentionKind::Decision);
    }

    /// 戻せない判断で期限を決めていない問いは差し戻す。`reversible: false` も戻せない判断に入る。
    #[test]
    fn an_irreversible_ask_without_a_deadline_is_sent_back() {
        for mark in [
            json!({ "reversibility": "irreversible" }),
            json!({ "reversible": false }),
        ] {
            let mut input = json!({
                "question": "送りますか", "options": ["送る", "送らない"], "recommended": 1,
                "rollback": "訂正を送る",
            });
            for (key, value) in mark.as_object().unwrap() {
                input[key] = value.clone();
            }
            let message = refused(input.clone());
            assert!(message.contains("deadline_minutes"), "{message}");
            assert!(!message.contains("recommended"), "{message}");
            input["deadline_minutes"] = 60.into();
            let ask = parse_ask(&input, now(), "d1").unwrap();
            assert_eq!(ask.risk, Some(RiskTier::Irreversible));
        }
        // 推しも期限もなければ、2つをまとめて名指しする。
        let message = refused(json!({
            "question": "送りますか", "options": ["送る", "送らない"],
            "reversibility": "irreversible", "rollback": "訂正を送る",
        }));
        assert!(
            message.contains("recommended") && message.contains("deadline_minutes"),
            "{message}"
        );
        // 期限で推す案に進める問いも、推しがなければ材料の欠けとして差し戻す。
        let message = refused(json!({
            "question": "どちら？", "options": ["A", "B"], "on_timeout": "proceed",
        }));
        assert!(message.contains("判断の材料が足りない"), "{message}");
        // 戻せる判断は、期限を省いてもよい（24時間の既定が入る）。
        let ask = parse_ask(
            &json!({
                "question": "書き方は？", "options": ["A", "B"], "recommended": 0,
                "reversibility": "instant", "rollback": "書き直す",
            }),
            now(),
            "d1",
        )
        .unwrap();
        assert!(ask.deadline.is_some());
    }

    /// 前提のない問いは差し戻さずに通し、応答に添える注記を付ける。前提があれば付けない。
    #[test]
    fn an_ask_without_a_premise_passes_with_a_note() {
        let ask = parse_ask(
            &json!({ "question": "どちら？", "options": ["A", "B"], "recommended": 0 }),
            now(),
            "d1",
        )
        .unwrap();
        let note = ask_note(&ask).unwrap();
        assert!(note.contains("premise"));
        let reply = asked_reply(
            &AttentionId("dot-ask:d1:1".into()),
            &[],
            "出した",
            Some(note),
        );
        assert_eq!(reply["note"], note);
        let ask = parse_ask(
            &json!({ "question": "どちら？", "options": ["A", "B"], "recommended": 0, "premise": "pr/1=abc" }),
            now(),
            "d1",
        )
        .unwrap();
        assert!(ask_note(&ask).is_none());
        let reply = asked_reply(&AttentionId("dot-ask:d1:1".into()), &[], "出した", None);
        assert!(reply.get("note").is_none());
    }

    /// 選択肢のない自由に答える問いは、推しも期限もなしで今までどおり開く。
    #[test]
    fn a_free_question_opens_as_before() {
        let ask = parse_ask(&json!({ "question": "名前は？" }), now(), "d1").unwrap();
        assert_eq!(ask.kind, AttentionKind::Question);
        assert!(ask.options.is_empty() && ask.recommended.is_none());
    }
}
