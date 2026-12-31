//! 作業の前の確認（clarify と analyze、#95）と、企画ごとの原則（constitution）。
//!
//! 統括 dot は、Track の作業を `start_track_session` で始める前に、Issue と Track の書類を読んで、
//! 作るものが変わる曖昧な点だけを `ask_user` で聞く（spec-kit の `/speckit.clarify` と同じく、
//! 1回に5問まで、選択肢と推す案を付けて）。曖昧な点がなければ聞かない。あわせて、Issue の本文・
//! Track の書類（計画）・完了の条件・企画の原則のあいだの食い違いを確かめる（spec-kit の
//! `/speckit.analyze` にあたる）。作るものが変わる食い違いは問いにして `asked` に入れる。
//!
//! 始めるときは `clarify` で、何を確かめたかを渡す：
//!
//! - `asked`：聞いた問いの attention の ID。答えが出たもの（利用者が答えた、期限で推す案になった、
//!   おやすみモードで推す案になった）だけを渡せる。開いたままの問い、答えずに閉じた問い、ほかの dot の
//!   問いは断る。
//! - `none`：聞くことがなかった理由の1行。小さい Track を遅くしないための道。
//! - `analyzed`：突き合わせた結果。見つけた食い違いの `found`（5行まで）か、食い違いがなかった理由の
//!   `none`（1行）。`asked`・`none` のどちらとも、単独でも渡せる。
//!
//! 似た質問とそろえて、あとから答えが決まり直した問い（`attention_groups.rs`）は、決まった答えのほうを
//! 入れる。どちらにそろえるかをまだ聞いているときは、待たせずに元の答えで始め、聞いているところだと
//! 添える（[`Alignment`]）。
//!
//! 答えは「作業の前に決めたこと」、食い違いは「作業の前に確かめた食い違い」として、作業セッションへの
//! 最初の指示の後ろに Deck が足す。dot が指示に写し忘れても、作業セッションには届く。区画の待ちで
//! 後から始まるときも、足した指示のまま始まる。
//!
//! 企画の書類の `constitution.md`（`<data_dir>/docs/<企画の ID>/constitution.md`）があれば、
//! 「この企画の原則」として指示の後ろに足す（`clarify` を省いたときも）。長いときは
//! [`PRINCIPLES_MAX_CHARS`] 文字までにして、省いたことを1行書く。なければ何も足さない。
//!
//! PR が merge されたときの確かめ（converge、`dot_workers.rs`）は、足した指示から決めたこと・
//! 食い違い・原則を読み戻して知らせに添える。
//!
//! `clarify` は今は省ける（必須にしない。Issue #95 の「任意・軽量」）。省いたときは何も足さない。

use deck_api::{
    ApiError, ApiErrorKind, AttentionAnswer, AttentionId, AttentionItem, AttentionResolution,
    AttentionStatus, CoordinatorId, ProjectId,
};
use serde::Deserialize;

use super::Service;
use super::dot_questions::asker;
use super::{conflict, invalid};

/// 作業セッションへの最初の指示に足す節の見出し。
const DECIDED_HEADING: &str = "## 作業の前に決めたこと";
/// 突き合わせて見つけた食い違いの節の見出し。
const CHECKED_HEADING: &str = "## 作業の前に確かめた食い違い";
/// 足した節の終わりの区切り。
const DECIDED_END: &str = "---";

/// 企画の原則の書類（企画の書類のフォルダの直下）。
pub(super) const PRINCIPLES_FILE: &str = "constitution.md";
/// 企画の原則の節の見出し。
const PRINCIPLES_HEADING: &str = "## この企画の原則";
/// 原則の節の最初の文。
const PRINCIPLES_INTRO: &str =
    "企画の書類 constitution.md に書かれた、この企画の原則です。作業はこれに沿ってください。";
/// 原則の節の終わり。原則の本文に `---` があっても読み戻せるよう、区切りの線とは別にする。
const PRINCIPLES_END: &str = "（この企画の原則ここまで）";
/// 指示に足す原則の長さの上限（文字）。
pub(super) const PRINCIPLES_MAX_CHARS: usize = 4000;

/// `asked` に渡せる問いの数の上限（spec-kit の clarify と同じ5問）。
pub(super) const CLARIFY_ASKS_MAX: usize = 5;
/// `analyzed.found` に書ける食い違いの行の数の上限。
pub(super) const ANALYZED_FOUND_MAX: usize = 5;
/// `none` の理由と、食い違い1行の長さの上限（文字）。
const NONE_MAX_CHARS: usize = 300;

/// `start_track_session` の `clarify`。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClarifyArgs {
    #[serde(default)]
    pub asked: Vec<AttentionId>,
    pub none: Option<String>,
    pub analyzed: Option<AnalyzedArgs>,
}

/// `clarify.analyzed`：Issue・Track の書類・完了の条件・原則を突き合わせた結果。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnalyzedArgs {
    #[serde(default)]
    pub found: Vec<String>,
    pub none: Option<String>,
}

/// 作業の前の確認の結果。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Clarified {
    /// 曖昧な点を聞いたか。`asked`・`none` を省いて `analyzed` だけ渡したときは `None`。
    pub(super) asked: Option<Asked>,
    /// 食い違いを突き合わせたか。
    pub(super) analyzed: Option<Analyzed>,
}

/// 曖昧な点の確認の結果。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Asked {
    /// 聞いた問いと答え（「作業の前に決めたこと」の行）。
    Decided(Vec<String>),
    /// 聞くことがなかった（確かめた理由）。
    Nothing(String),
}

/// 食い違いの突き合わせの結果。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Analyzed {
    /// 見つけた食い違い（「作業の前に確かめた食い違い」の行）。
    Found(Vec<String>),
    /// 食い違いがなかった（確かめた理由）。
    Nothing(String),
}

impl Clarified {
    /// 作業セッションへの最初の指示に足す。聞かなかった・食い違いがなかったときは足さない。
    pub(super) fn append_to(&self, prompt: &str) -> String {
        let mut out = prompt.to_owned();
        if let Some(Asked::Decided(lines)) = &self.asked {
            out = section(
                &out,
                DECIDED_HEADING,
                "作業を始める前に、bot が曖昧な点を確かめて決めました。これに沿って作ってください。",
                lines,
            );
        }
        if let Some(Analyzed::Found(lines)) = &self.analyzed {
            out = section(
                &out,
                CHECKED_HEADING,
                "作業を始める前に、bot が Issue・Track の書類・完了の条件・企画の原則を突き合わせて、次の\
                 食い違いを見つけました。作るものが変わる食い違いは、問いにして決めてあります。作るときは\
                 これに気をつけてください。",
                lines,
            );
        }
        out
    }

    /// 承認の判断待ちの文に添える短い説明。
    pub(super) fn note(&self) -> String {
        let mut parts = Vec::new();
        match &self.asked {
            Some(Asked::Decided(lines)) => {
                parts.push(format!("作業の前に決めたこと {} 件", lines.len()));
            }
            Some(Asked::Nothing(reason)) => parts.push(format!("確かめて、聞くことなし：{reason}")),
            None => {}
        }
        match &self.analyzed {
            Some(Analyzed::Found(lines)) => {
                parts.push(format!("確かめた食い違い {} 件", lines.len()));
            }
            Some(Analyzed::Nothing(reason)) => parts.push(format!("食い違いなし：{reason}")),
            None => {}
        }
        format!("（{}）", parts.join("、"))
    }
}

/// 箇条書きの節を、見出しと区切りの線で閉じて足す（後ろに続く Deck の進め方の文と分けるため）。
fn section(prompt: &str, heading: &str, intro: &str, lines: &[String]) -> String {
    let list: Vec<String> = lines.iter().map(|line| format!("- {line}")).collect();
    format!(
        "{}\n\n{heading}\n\n{intro}\n\n{}\n\n{DECIDED_END}",
        prompt.trim_end(),
        list.join("\n")
    )
}

/// 指示に足した「作業の前に決めたこと」の行（[`Clarified::append_to`] の逆）。足していなければ空。
/// 作業が終わったときの確かめ（converge）の知らせに添える。
pub(super) fn decided_in(prompt: &str) -> Vec<String> {
    listed_in(prompt, DECIDED_HEADING)
}

/// 指示に足した「作業の前に確かめた食い違い」の行。足していなければ空。
pub(super) fn checked_in(prompt: &str) -> Vec<String> {
    listed_in(prompt, CHECKED_HEADING)
}

fn listed_in(prompt: &str, heading: &str) -> Vec<String> {
    // 前の指示を写した指示もあるので、最後の節を読む。
    let Some((_, rest)) = prompt.rsplit_once(&format!("\n\n{heading}\n\n")) else {
        return Vec::new();
    };
    rest.lines()
        .take_while(|line| line.trim() != DECIDED_END)
        .filter_map(|line| line.strip_prefix("- "))
        .map(str::to_owned)
        .collect()
}

/// 作業を始めた指示に Deck が足した、作業の前の確認の記録（PR が merge されたときの確かめに使う）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BeforeWork {
    /// 作業の前に決めたこと。
    pub(crate) decided: Vec<String>,
    /// 作業の前に確かめた食い違い。
    pub(crate) checked: Vec<String>,
    /// この企画の原則（指示に足したとおり。切ったときは切ったまま）。
    pub(crate) principles: Option<String>,
}

impl BeforeWork {
    /// 指示から読み戻す。
    pub(super) fn read(prompt: &str) -> Self {
        Self {
            decided: decided_in(prompt),
            checked: checked_in(prompt),
            principles: principles_in(prompt),
        }
    }

    /// 終わりの確かめで突き合わせるもの（決めたこと・食い違い）があるか。原則だけでは知らせない
    /// （原則のある企画のすべての PR に知らせが届くのを避ける）。
    pub(crate) fn to_check(&self) -> bool {
        !self.decided.is_empty() || !self.checked.is_empty()
    }
}

/// 企画の原則を、作業セッションへの最初の指示に足す。`principles` が空なら足さない。
pub(super) fn with_principles(prompt: &str, principles: Option<&str>) -> String {
    let Some(body) = principles.map(str::trim).filter(|p| !p.is_empty()) else {
        return prompt.to_owned();
    };
    format!(
        "{}\n\n{PRINCIPLES_HEADING}\n\n{PRINCIPLES_INTRO}\n\n{}\n\n{PRINCIPLES_END}",
        prompt.trim_end(),
        principles_body(body)
    )
}

/// 原則の本文を、指示に足す形にする。Deck の節の見出しや区切りと同じ行は、読み戻しを狂わせない
/// よう頭に `\` を付ける（Markdown では見出しにならず、そのまま読める）。長いときは
/// [`PRINCIPLES_MAX_CHARS`] 文字までの行で切り、省いたことを1行書く。
fn principles_body(text: &str) -> String {
    let markers = [
        PRINCIPLES_HEADING,
        PRINCIPLES_END,
        DECIDED_HEADING,
        CHECKED_HEADING,
    ];
    let mut kept = Vec::new();
    let mut used = 0;
    let mut cut = false;
    for line in text.lines() {
        let line = if markers.contains(&line.trim()) {
            format!("\\{line}")
        } else {
            line.to_owned()
        };
        let len = line.chars().count() + 1;
        if used + len > PRINCIPLES_MAX_CHARS {
            if kept.is_empty() {
                // 1行目から長すぎるときは、行の途中で切る。
                kept.push(line.chars().take(PRINCIPLES_MAX_CHARS).collect());
            }
            cut = true;
            break;
        }
        used += len;
        kept.push(line);
    }
    let mut body = kept.join("\n").trim_end().to_owned();
    if cut {
        body.push_str(&format!(
            "\n\n（原則が長いので、{PRINCIPLES_MAX_CHARS} 文字までにしました。続きは企画の書類 \
             constitution.md にあります。）"
        ));
    }
    body
}

/// 指示に足した原則（[`with_principles`] の逆）。足していなければ `None`。
pub(super) fn principles_in(prompt: &str) -> Option<String> {
    let (_, rest) = prompt.rsplit_once(&format!("\n\n{PRINCIPLES_HEADING}\n\n"))?;
    let rest = rest.strip_prefix(PRINCIPLES_INTRO)?.strip_prefix("\n\n")?;
    let (body, _) = rest.split_once(&format!("\n\n{PRINCIPLES_END}"))?;
    Some(body.to_owned())
}

impl Service {
    /// 企画の原則の書類を読む。ないときは黙って `None`。あるのに読めない（大きすぎる、文章として
    /// 読めない、開けない）ときは、足さずに journal に1行書いて `None`。
    pub(super) fn project_principles(&self, project: &ProjectId) -> Option<String> {
        match self.vault_doc(project, PRINCIPLES_FILE) {
            Ok(doc) => match doc.text {
                Some(text) => Some(text).filter(|t| !t.trim().is_empty()),
                None => {
                    eprintln!(
                        "deck-service: 企画 {} の原則 {PRINCIPLES_FILE} が大きすぎるか文章として読めないので、作業の指示に足さない",
                        project.0
                    );
                    None
                }
            },
            Err(error) if error.kind == ApiErrorKind::NotFound => None,
            Err(error) => {
                eprintln!(
                    "deck-service: 企画 {} の原則 {PRINCIPLES_FILE} を読めないので、作業の指示に足さない: {}",
                    project.0, error.message
                );
                None
            }
        }
    }
}

/// 答えの出た問いについて、似た質問への違う答えとのあいだで決まったこと（#270）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Alignment {
    /// 利用者が、あとからこの答えに決めた。
    Settled {
        answer: String,
        edits: Option<String>,
    },
    /// どちらにそろえるかを、利用者に聞いているところ。
    Asking,
}

/// `clarify.asked` に渡された問い。
#[derive(Debug, Clone)]
pub(super) struct AskedItem {
    pub(super) item: AttentionItem,
    pub(super) alignment: Option<Alignment>,
}

/// `clarify` を確かめて、作業の前に決めたことにする。`attention` は ID から問いを引く（ないときは
/// `None`）。
pub(super) fn clarify(
    args: ClarifyArgs,
    coordinator: &CoordinatorId,
    attention: &dyn Fn(&AttentionId) -> Result<Option<AskedItem>, ApiError>,
    overnight: &dyn Fn(&AttentionId) -> bool,
) -> Result<Clarified, ApiError> {
    if !args.asked.is_empty() && args.none.is_some() {
        return Err(invalid("clarify の asked と none は片方だけ渡す"));
    }
    let analyzed = args.analyzed.map(analyzed).transpose()?;
    let none = args.none.as_deref().map(one_line).filter(|s| !s.is_empty());
    let asked = match (args.asked.is_empty(), none) {
        (true, None) if args.none.is_none() && analyzed.is_some() => None,
        (true, None) => {
            return Err(invalid(
                "clarify には、聞いた問いの asked か、聞くことがなかった理由の none か、突き合わせた\
                 結果の analyzed を渡す",
            ));
        }
        (false, Some(_)) => unreachable!("asked と none の両方は先に断っている"),
        (true, Some(reason)) => {
            if reason.chars().count() > NONE_MAX_CHARS {
                return Err(invalid(format!(
                    "clarify の none は {NONE_MAX_CHARS} 文字までにする"
                )));
            }
            Some(Asked::Nothing(reason))
        }
        (false, None) => {
            if args.asked.len() > CLARIFY_ASKS_MAX {
                return Err(invalid(format!(
                    "clarify の asked は {CLARIFY_ASKS_MAX} 問までにする（作るものが変わる点だけ聞く）"
                )));
            }
            let mut lines = Vec::new();
            for (index, id) in args.asked.iter().enumerate() {
                if args.asked[..index].contains(id) {
                    continue;
                }
                if asker(id).as_ref() != Some(coordinator) {
                    return Err(invalid(format!(
                        "{} はあなたが ask_user で出した問いではない",
                        id.0
                    )));
                }
                let AskedItem { item, alignment } =
                    attention(id)?.ok_or_else(|| invalid(format!("{} という問いはない", id.0)))?;
                lines.push(decided_line(&item, alignment, overnight(id))?);
            }
            Some(Asked::Decided(lines))
        }
    };
    Ok(Clarified { asked, analyzed })
}

/// `clarify.analyzed` を確かめる。
fn analyzed(args: AnalyzedArgs) -> Result<Analyzed, ApiError> {
    let found: Vec<String> = args
        .found
        .iter()
        .map(|line| one_line(line))
        .filter(|line| !line.is_empty())
        .collect();
    let none = args.none.as_deref().map(one_line).filter(|s| !s.is_empty());
    let too_long = |line: &String| line.chars().count() > NONE_MAX_CHARS;
    match (found.is_empty(), none) {
        (false, Some(_)) => Err(invalid("clarify.analyzed の found と none は片方だけ渡す")),
        (true, None) => Err(invalid(
            "clarify.analyzed には、見つけた食い違いの found か、食い違いがなかった理由の none を渡す",
        )),
        (true, Some(reason)) if too_long(&reason) => Err(invalid(format!(
            "clarify.analyzed の none は {NONE_MAX_CHARS} 文字までにする"
        ))),
        (true, Some(reason)) => Ok(Analyzed::Nothing(reason)),
        (false, None) if found.len() > ANALYZED_FOUND_MAX => Err(invalid(format!(
            "clarify.analyzed の found は {ANALYZED_FOUND_MAX} 行までにする（作るものが変わる食い違いは \
             ask_user で聞いて asked に入れる）"
        ))),
        (false, None) if found.iter().any(too_long) => Err(invalid(format!(
            "clarify.analyzed の found は1行 {NONE_MAX_CHARS} 文字までにする"
        ))),
        (false, None) => Ok(Analyzed::Found(found)),
    }
}

/// 空白と改行を1つの空白にまとめて、箇条書きの1行に収める。
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 問いの本文（`ask_user` が後ろに足す選択肢ごとの影響の一覧は除く）。
fn question(item: &AttentionItem) -> String {
    let ask = item
        .ask
        .split_once(IMPACTS_HEADING)
        .map_or(item.ask.as_str(), |(ask, _)| ask);
    one_line(ask)
}

/// `ask_user` が問いの後ろに足す、選択肢ごとの影響の一覧の見出し（`dot_questions.rs`）。
pub(super) const IMPACTS_HEADING: &str = "\n\n選択肢ごとの影響:";

/// 答えに、添えた直してほしいことを付ける。
fn with_edits(answer: String, edits: Option<&str>) -> String {
    let edits = edits.map(one_line).unwrap_or_default();
    if edits.is_empty() {
        answer
    } else {
        format!("{answer}（直してほしいこと：{edits}）")
    }
}

/// 答えの出た問い1つを「問い → 答え（誰が決めたか）」の1行にする。
fn decided_line(
    item: &AttentionItem,
    alignment: Option<Alignment>,
    overnight: bool,
) -> Result<String, ApiError> {
    let ask = question(item);
    if item.status == AttentionStatus::Open {
        return Err(conflict(format!(
            "問い「{ask}」にまだ答えがない。答えが届いてから始める。待たずに始めるなら、その問いを \
             supersede_asks で取り下げ、推す案を prompt に書いて、clarify を省いて始める"
        )));
    }
    let answer = match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => {
            let picked: Vec<String> = choice
                .indexes
                .iter()
                .filter_map(|&index| item.options.get(index as usize))
                .map(|option| one_line(option))
                .collect();
            if picked.is_empty() || picked.len() != choice.indexes.len() {
                return Err(conflict(format!("問い「{ask}」の答えが読めない")));
            }
            with_edits(picked.join("、"), choice.edits.as_deref())
        }
        Some(AttentionAnswer::Text(text)) if !text.text.trim().is_empty() => one_line(&text.text),
        _ => {
            return Err(conflict(format!(
                "問い「{ask}」は答えずに閉じた。決まっていないので、聞き直すか、自分で決めた案を \
                 prompt に書き、その問いを asked から外して始める"
            )));
        }
    };
    if let Some(Alignment::Settled {
        answer: settled,
        edits,
    }) = &alignment
    {
        let settled = with_edits(one_line(settled), edits.as_deref());
        let first = match settled == answer {
            true => String::new(),
            false => format!("。はじめの答えは {answer}"),
        };
        return Ok(format!(
            "{ask} → {settled}（利用者が、似た質問とそろえて決めた{first}）"
        ));
    }
    let by = match (&item.resolution, &item.answer) {
        (Some(AttentionResolution::Expired), _) => "期限までに答えがなく、推す案",
        _ if overnight => "おやすみモードで、推す案",
        (_, Some(AttentionAnswer::Text(_))) => "利用者が答えた",
        _ => "利用者が選んだ",
    };
    let asking = match alignment {
        Some(Alignment::Asking) => {
            "。似た質問に違う答えが出ていて、どちらにそろえるかを利用者に聞いているところ"
        }
        _ => "",
    };
    Ok(format!("{ask} → {answer}（{by}{asking}）"))
}

#[cfg(test)]
mod tests {
    use deck_api::*;

    use super::super::dot_questions::ask_id_head;
    use super::*;

    fn coordinator() -> CoordinatorId {
        CoordinatorId("project-p".into())
    }

    fn ask(id: &str, status: AttentionStatus, answer: Option<AttentionAnswer>) -> AttentionItem {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "decision",
            "status": "open",
            "ask": "一覧の並びはどうする？",
            "options": ["新しい順", "名前順"],
            "recommended": 0,
            "created_at": "2026-12-13T00:00:00Z",
        }))
        .unwrap();
        item.status = status;
        item.answer = answer;
        item
    }

    /// 似た質問との食い違いのない問い。
    fn plain(item: AttentionItem) -> AskedItem {
        AskedItem {
            item,
            alignment: None,
        }
    }

    fn mine(n: u32) -> AttentionId {
        AttentionId(format!("{}{n}", ask_id_head(&coordinator())))
    }

    fn choice(index: u32) -> AttentionAnswer {
        AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![index],
            edits: None,
            reason: None,
        })
    }

    fn asked(lines: Vec<&str>) -> Clarified {
        Clarified {
            asked: Some(Asked::Decided(lines.into_iter().map(Into::into).collect())),
            analyzed: None,
        }
    }

    fn run(args: serde_json::Value, items: Vec<AttentionItem>) -> Result<Clarified, ApiError> {
        let args: ClarifyArgs = serde_json::from_value(args).unwrap();
        clarify(
            args,
            &coordinator(),
            &|id| Ok(items.iter().find(|i| &i.id == id).cloned().map(plain)),
            &|_| false,
        )
    }

    #[test]
    fn answered_asks_become_what_was_decided_before_the_work() {
        let answered = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(1)));
        let decided = run(serde_json::json!({"asked": [mine(1)]}), vec![answered]).unwrap();
        assert_eq!(
            decided,
            asked(vec!["一覧の並びはどうする？ → 名前順（利用者が選んだ）"])
        );
        let prompt = decided.append_to("#12 を直してください。\n");
        assert!(
            prompt.starts_with("#12 を直してください。\n\n## 作業の前に決めたこと"),
            "{prompt}"
        );
        assert!(
            prompt.ends_with("- 一覧の並びはどうする？ → 名前順（利用者が選んだ）\n\n---"),
            "{prompt}"
        );
        assert_eq!(decided.note(), "（作業の前に決めたこと 1 件）");
        // 作業の終わりの確かめのために、足した指示から決めたことを読み戻せる。
        let with_guide = format!("{prompt}\n\n［Deck での進め方］- 箇条ではない");
        assert_eq!(
            decided_in(&with_guide),
            vec!["一覧の並びはどうする？ → 名前順（利用者が選んだ）".to_string()]
        );
        assert!(decided_in("#12 を直してください。").is_empty());
    }

    #[test]
    fn a_question_taken_by_its_deadline_or_overnight_says_so() {
        let mut expired = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(0)));
        expired.resolution = Some(AttentionResolution::Expired);
        let decided = run(serde_json::json!({"asked": [mine(1)]}), vec![expired]).unwrap();
        assert_eq!(
            decided,
            asked(vec![
                "一覧の並びはどうする？ → 新しい順（期限までに答えがなく、推す案）"
            ])
        );
        let night = ask(&mine(2).0, AttentionStatus::Answered, Some(choice(0)));
        let args: ClarifyArgs =
            serde_json::from_value(serde_json::json!({"asked": [mine(2)]})).unwrap();
        let decided = clarify(
            args,
            &coordinator(),
            &|_| Ok(Some(plain(night.clone()))),
            &|_| true,
        )
        .unwrap();
        assert!(
            matches!(&decided.asked, Some(Asked::Decided(lines)) if lines[0].ends_with("（おやすみモードで、推す案）"))
        );
    }

    #[test]
    fn a_settled_answer_carries_its_edits_and_the_first_answer_once() {
        let line = |first: u32, edits: Option<&str>| {
            let item = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(first)));
            let settled = Alignment::Settled {
                answer: "名前順".into(),
                edits: edits.map(Into::into),
            };
            decided_line(&item, Some(settled), true).unwrap()
        };
        assert_eq!(
            line(0, Some("大文字と\n小文字は分けない")),
            "一覧の並びはどうする？ → 名前順（直してほしいこと：大文字と 小文字は分けない）\
             （利用者が、似た質問とそろえて決めた。はじめの答えは 新しい順）"
        );
        // 同じ答えに決まったときは、はじめの答えをくり返さない。
        assert_eq!(
            line(1, None),
            "一覧の並びはどうする？ → 名前順（利用者が、似た質問とそろえて決めた）"
        );
    }

    #[test]
    fn nothing_to_ask_adds_nothing() {
        let decided = run(
            serde_json::json!({"none": "Issue に手順と完了の条件が書いてある"}),
            vec![],
        )
        .unwrap();
        assert_eq!(
            decided,
            Clarified {
                asked: Some(Asked::Nothing(
                    "Issue に手順と完了の条件が書いてある".into()
                )),
                analyzed: None,
            }
        );
        assert_eq!(decided.append_to("指示"), "指示");
        assert_eq!(
            decided.note(),
            "（確かめて、聞くことなし：Issue に手順と完了の条件が書いてある）"
        );
    }

    #[test]
    fn each_decision_stays_on_one_line() {
        // 問いの改行と、ask_user が足す選択肢ごとの影響の一覧は、1行に入れない。
        let mut item = ask(
            &mine(1).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 1],
                edits: Some("名前は\n大文字で".into()),
                reason: None,
            })),
        );
        item.ask = "一覧の\n並びは？\n\n選択肢ごとの影響:\n- 「新しい順」: a.rs".into();
        let text = ask(
            &mine(2).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Text(TextAnswer {
                text: " 青と\n白 ".into(),
            })),
        );
        let decided = run(
            serde_json::json!({"asked": [mine(1), mine(2), mine(1)]}),
            vec![item, text],
        )
        .unwrap();
        assert_eq!(
            decided,
            asked(vec![
                "一覧の 並びは？ → 新しい順、名前順（直してほしいこと：名前は 大文字で）（利用者が選んだ）",
                "一覧の並びはどうする？ → 青と 白（利用者が答えた）",
            ])
        );
    }

    #[test]
    fn a_choice_outside_the_options_is_refused() {
        let item = ask(
            &mine(1).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 7],
                edits: None,
                reason: None,
            })),
        );
        assert!(run(serde_json::json!({"asked": [mine(1)]}), vec![item]).is_err());
    }

    #[test]
    fn unanswered_foreign_or_malformed_clarify_is_refused() {
        // 何も渡さない、両方渡す。
        assert!(run(serde_json::json!({}), vec![]).is_err());
        assert!(run(serde_json::json!({"none": "  "}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(1)], "none": "x"}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(1)], "none": " "}), vec![]).is_err());
        // まだ開いている問い。
        let open = ask(&mine(1).0, AttentionStatus::Open, None);
        let error = run(serde_json::json!({"asked": [mine(1)]}), vec![open]).unwrap_err();
        assert!(
            error.message.contains("まだ答えがない"),
            "{}",
            error.message
        );
        // 答えずに閉じた問い。
        let dismissed = ask(
            &mine(1).0,
            AttentionStatus::Dismissed,
            Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None })),
        );
        assert!(run(serde_json::json!({"asked": [mine(1)]}), vec![dismissed]).is_err());
        // ほかの dot の問い、ない問い、多すぎる問い。
        let other = AttentionId(format!("{}1", ask_id_head(&CoordinatorId("other".into()))));
        assert!(run(serde_json::json!({"asked": [other]}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(9)]}), vec![]).is_err());
        let many: Vec<AttentionId> = (0..=CLARIFY_ASKS_MAX as u32).map(mine).collect();
        assert!(run(serde_json::json!({"asked": many}), vec![]).is_err());
        // 長すぎる理由。
        let long = "あ".repeat(301);
        assert!(run(serde_json::json!({"none": long}), vec![]).is_err());
    }

    #[test]
    fn analyzed_goes_alone_with_asked_or_with_none() {
        // 突き合わせだけ。
        let found = run(
            serde_json::json!({"analyzed": {"found": ["Issue は一覧\nだが計画は表", " "]}}),
            vec![],
        )
        .unwrap();
        assert_eq!(
            found,
            Clarified {
                asked: None,
                analyzed: Some(Analyzed::Found(vec!["Issue は一覧 だが計画は表".into()])),
            }
        );
        assert_eq!(found.note(), "（確かめた食い違い 1 件）");
        let prompt = found.append_to("実装して");
        assert!(
            prompt.starts_with("実装して\n\n## 作業の前に確かめた食い違い\n\n"),
            "{prompt}"
        );
        assert!(
            prompt.ends_with("- Issue は一覧 だが計画は表\n\n---"),
            "{prompt}"
        );
        let with_guide = format!("{prompt}\n\n［Deck での進め方］- 箇条ではない");
        assert_eq!(
            checked_in(&with_guide),
            vec!["Issue は一覧 だが計画は表".to_string()]
        );
        assert!(decided_in(&with_guide).is_empty());

        // 聞いた問いと一緒に。決めたことの後ろに食い違いが続く。
        let answered = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(1)));
        let both = run(
            serde_json::json!({"asked": [mine(1)], "analyzed": {"found": ["完了の条件に並びがない"]}}),
            vec![answered],
        )
        .unwrap();
        assert_eq!(
            both.note(),
            "（作業の前に決めたこと 1 件、確かめた食い違い 1 件）"
        );
        let prompt = both.append_to("実装して");
        assert_eq!(
            decided_in(&prompt),
            vec!["一覧の並びはどうする？ → 名前順（利用者が選んだ）".to_string()]
        );
        assert_eq!(
            checked_in(&prompt),
            vec!["完了の条件に並びがない".to_string()]
        );
        assert!(
            prompt.find(DECIDED_HEADING) < prompt.find(CHECKED_HEADING),
            "{prompt}"
        );

        // 聞くことなし・食い違いなしは、指示に何も足さない。
        let nothing = run(
            serde_json::json!({"none": "Issue に書いてある", "analyzed": {"none": "計画と同じ"}}),
            vec![],
        )
        .unwrap();
        assert_eq!(nothing.append_to("実装して"), "実装して");
        assert_eq!(
            nothing.note(),
            "（確かめて、聞くことなし：Issue に書いてある、食い違いなし：計画と同じ）"
        );
    }

    #[test]
    fn malformed_analyzed_is_refused() {
        let six: Vec<String> = (0..=ANALYZED_FOUND_MAX)
            .map(|n| format!("食い違い {n}"))
            .collect();
        let error = run(serde_json::json!({"analyzed": {"found": six}}), vec![]).unwrap_err();
        assert!(error.message.contains("5 行まで"), "{}", error.message);
        let five: Vec<String> = (0..ANALYZED_FOUND_MAX)
            .map(|n| format!("食い違い {n}"))
            .collect();
        assert!(run(serde_json::json!({"analyzed": {"found": five}}), vec![]).is_ok());
        for bad in [
            serde_json::json!({"analyzed": {}}),
            serde_json::json!({"analyzed": {"found": [" "]}}),
            serde_json::json!({"analyzed": {"found": ["a"], "none": "b"}}),
            serde_json::json!({"analyzed": {"none": "あ".repeat(301)}}),
            serde_json::json!({"analyzed": {"found": ["あ".repeat(301)]}}),
            // 空の none を analyzed で隠さない。
            serde_json::json!({"none": " ", "analyzed": {"none": "b"}}),
        ] {
            assert!(run(bad.clone(), vec![]).is_err(), "{bad}");
        }
        let unknown: Result<ClarifyArgs, _> =
            serde_json::from_value(serde_json::json!({"analyzed": {"found": [], "x": 1}}));
        assert!(unknown.is_err());
    }

    #[test]
    fn principles_are_added_and_read_back() {
        assert_eq!(with_principles("実装して", None), "実装して");
        assert_eq!(with_principles("実装して", Some(" \n ")), "実装して");
        let text = "# 原則\n\n- テストを先に書く\n\n---\n\n## この企画の原則\n（この企画の原則ここまで）\n";
        let prompt = with_principles("実装して\n", Some(text));
        assert!(
            prompt.starts_with("実装して\n\n## この企画の原則\n\n企画の書類 constitution.md"),
            "{prompt}"
        );
        assert!(
            prompt.ends_with("\n\n（この企画の原則ここまで）"),
            "{prompt}"
        );
        // 本文の中の見出しと終わりの行は、読み戻しを狂わせないよう `\` を付ける。
        let body = principles_in(&prompt).unwrap();
        assert_eq!(
            body,
            "# 原則\n\n- テストを先に書く\n\n---\n\n\\## この企画の原則\n\\（この企画の原則ここまで）"
        );
        // 後ろに決めたことと Deck の進め方が続いても読める。決めたことの読み戻しも狂わない。
        let answered = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(0)));
        let decided = run(serde_json::json!({"asked": [mine(1)]}), vec![answered]).unwrap();
        let full = format!("{}\n\n［Deck での進め方］", decided.append_to(&prompt));
        let before = BeforeWork::read(&full);
        assert_eq!(before.principles.as_deref(), Some(body.as_str()));
        assert_eq!(before.decided.len(), 1);
        assert!(before.checked.is_empty());
        assert!(before.to_check());
        // 原則だけでは、終わりの確かめはしない。
        assert!(!BeforeWork::read(&prompt).to_check());
        assert_eq!(BeforeWork::read("実装して"), BeforeWork::default());
    }

    #[test]
    fn long_principles_are_cut_at_a_line_and_say_so() {
        let line = "あ".repeat(99);
        let text = vec![line.as_str(); 100].join("\n");
        let prompt = with_principles("実装して", Some(&text));
        let body = principles_in(&prompt).unwrap();
        assert!(body.contains("4000 文字までにしました"), "{body}");
        let kept = body.split("\n\n（原則が長いので").next().unwrap();
        assert_eq!(kept.lines().count(), 40, "行の途中で切らない");
        assert!(kept.chars().count() <= PRINCIPLES_MAX_CHARS);
        // 1行だけで長すぎるときは、その行の途中で切る。
        let one = "い".repeat(PRINCIPLES_MAX_CHARS + 10);
        let body = principles_in(&with_principles("実装して", Some(&one))).unwrap();
        assert!(
            body.starts_with(&"い".repeat(PRINCIPLES_MAX_CHARS)),
            "{body}"
        );
        assert!(!body.starts_with(&"い".repeat(PRINCIPLES_MAX_CHARS + 1)));
        assert!(body.contains("4000 文字までにしました"));
        // 短い原則は切らない。
        let short = principles_in(&with_principles("実装して", Some("短い"))).unwrap();
        assert_eq!(short, "短い");
    }
}
