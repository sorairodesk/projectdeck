//! 判断待ちの一覧と答え（`attention list`・`attention answer`、#267）。ターミナルで作業しながら、
//! 画面に戻らずに判断待ちに答える。一覧は `GET /v2/state` の開いている判断待ち、答えは
//! `POST /v2/attention/{attention}/answer`。今ある API だけを使う。

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use deck_api::{
    AllowAnswer, ApprovalChoice, AttentionAnswer, AttentionId, AttentionItem, AttentionKind,
    AttentionRoute, BindingTarget, ChoiceAnswer, DenyAnswer, DismissAnswer, IdempotencyKey,
    ProjectId, SessionId, StateSnapshot, TextAnswer, percent_encode, unseen_char,
};
use serde::Serialize;

use crate::board::endpoint;
use crate::http::post_json;
use crate::{CliError, Endpoint, args, fetch_state};

pub const ATTENTION_USAGE: &str =
    "deck-cli attention list [--project <企画のID>] [--json] [--server <URL>]

deck-cli attention stats [--utc-offset <+09:00 の形>] [--json] [--server <URL>]
    注意の予算（開いている数・いちばん古い待ち・今日答えた数）と、材料不足の割合を出す。
    「今日」は --utc-offset の時間帯の0時から（省けば手元の時間帯）。--json は集計の JSON をそのまま出す。

deck-cli attention calibration [--weeks <週の数>] [--project <企画のID>] [--json] [--server <URL>]
    判断の答え合わせ（採用・見送りが当たっていたか）を、直近の週ごと（既定は4週、1〜104）と企画ごとに数える。
    的中率は採用して答えたうちの当たり、取りこぼし率は見送って答えたうちの外れ。--json は API の型をそのまま出す。

deck-cli attention answer --id <判断待ちの ID> <答え> [--seen <印>] [--key <再送の鍵>] [--json] [--server <URL>]
    答えは次のどれか1つ。
    --choice <番号>[,<番号>...]  選択肢を選ぶ（番号は一覧の 1 から。複数は選べる判断待ちだけ）
    --choice recommended         推す選択肢を選ぶ
        --choice には --edits <直してほしいこと> を添えられる（修正して承認。できる判断待ちだけ）
    --text <答え>                文で答える
    --allow once|always          権限の確認を許可する（always は、このセッションでは以後も許可）
    --deny <理由>                権限の確認を拒否する
        --seen は、中身の版を確かめて答える確認だけに要る。一覧の「答える」に出る印（--json では seen）を
        そのまま付ける
    --dismiss <理由>             答えずに閉じる（権限の確認には使えない。理由は \"\" でもよい）
    --json は、一覧なら判断待ちの JSON の配列を、答えなら答えたあとの判断待ちの JSON を出す。

deck-cli attention limits [--json] [--server <URL>]
    企画ごとの判断待ちの上限と1日の目安、いま上限に届いて新しい作業の始まりを止めている企画を出す。

deck-cli attention limits set --project <企画のID> [--limit <数>] [--daily <数>] [--key <再送の鍵>] [--json] [--server <URL>]
deck-cli attention limits set --project <企画のID> --clear [--key <再送の鍵>] [--json] [--server <URL>]
    企画の上限（開いている判断待ちがこの数以上なら止める。省くと既定）と1日の目安（今は表示と記録だけ。
    省くと目安なし）を決める。--clear は設定を消して既定に戻す。--json は API の型をそのまま出す。";

/// `attention list` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionListCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub json: bool,
}

/// `attention answer` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerCommand {
    pub server: Endpoint,
    pub id: AttentionId,
    pub answer: AnswerSpec,
    /// 一覧で見た版の印（[`seen_mark`]）。
    pub seen: Option<String>,
    pub key: String,
    pub json: bool,
}

/// 引数で選んだ答え。選択肢の番号は人が数える 1 からで、送るときに 0 からに直す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerSpec {
    Choice { picks: Picks, edits: Option<String> },
    Text(String),
    Allow { remember: bool },
    Deny(String),
    Dismiss(Option<String>),
}

/// 選ぶ選択肢。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picks {
    /// 一覧の番号（1 から）。
    Numbers(Vec<u32>),
    /// 推す選択肢（[`AttentionItem::recommended`]）。
    Recommended,
}

pub enum AttentionCommand {
    List(AttentionListCommand),
    Stats(crate::AttentionStatsCommand),
    Answer(AnswerCommand),
    Limits(crate::AttentionLimitsCommand),
    SetLimit(crate::SetAttentionLimitCommand),
    Calibration(crate::CalibrationCommand),
}

pub fn parse_attention(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<AttentionCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{ATTENTION_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "attention" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let mut server = server;
    match action.as_str() {
        "list" => {
            let mut project = None;
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--project" => project = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            Ok(AttentionCommand::List(AttentionListCommand {
                server: endpoint(server),
                project,
                json,
            }))
        }
        "stats" => {
            let mut offset = None;
            let mut bad = None;
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--utc-offset" => match crate::parse_utc_offset(&value) {
                        Some(secs) => offset = Some(secs),
                        None => bad = Some(format!("--utc-offset は +09:00 の形にする: {value}")),
                    },
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            if let Some(message) = bad {
                return Err(usage(&message));
            }
            Ok(AttentionCommand::Stats(crate::AttentionStatsCommand {
                server: endpoint(server),
                utc_offset_secs: offset,
                json,
            }))
        }
        "limits" => crate::attention_limits::parse_limits(&rest, json, server, now_key, &usage),
        "calibration" => {
            crate::attention_calibration::parse_calibration(&rest, json, server, &usage)
        }
        "answer" => {
            let (mut id, mut key, mut edits, mut seen) = (None, None, None, None);
            let mut answers: Vec<(String, String)> = Vec::new();
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--id" => id = Some(value),
                    "--key" => key = Some(value),
                    "--server" => server = Some(value),
                    "--edits" => edits = Some(value),
                    "--seen" => seen = Some(value),
                    "--choice" | "--text" | "--allow" | "--deny" | "--dismiss" => {
                        answers.push((name.to_owned(), value));
                    }
                    _ => return false,
                }
                true
            })?;
            let id = id.ok_or_else(|| usage("--id がない"))?;
            let [(name, value)] = <[_; 1]>::try_from(answers).map_err(|_| {
                usage("答えは --choice --text --allow --deny --dismiss のどれか1つにする")
            })?;
            if edits.is_some() && name != "--choice" {
                return Err(usage("--edits は --choice と一緒に使う"));
            }
            let answer = match name.as_str() {
                "--choice" => AnswerSpec::Choice {
                    picks: picks_from(&value).ok_or_else(|| {
                        usage(&format!(
                            "--choice は 1 からの番号（1,3 のように複数も）か recommended にする: {value}"
                        ))
                    })?,
                    edits,
                },
                "--text" => AnswerSpec::Text(value),
                "--allow" => AnswerSpec::Allow {
                    remember: match value.as_str() {
                        "once" => false,
                        "always" => true,
                        _ => return Err(usage("--allow は once か always にする")),
                    },
                },
                "--deny" => AnswerSpec::Deny(value),
                _ => AnswerSpec::Dismiss(Some(value).filter(|v| !v.trim().is_empty())),
            };
            Ok(AttentionCommand::Answer(AnswerCommand {
                server: endpoint(server),
                id: AttentionId(id),
                answer,
                seen,
                key: key.unwrap_or_else(now_key),
                json,
            }))
        }
        _ => Err(usage("知らないコマンド")),
    }
}

fn picks_from(text: &str) -> Option<Picks> {
    if text == "recommended" {
        return Some(Picks::Recommended);
    }
    let numbers: Option<Vec<u32>> = text
        .split(',')
        .map(|part| part.trim().parse::<u32>().ok().filter(|&n| n > 0))
        .collect();
    numbers.map(Picks::Numbers)
}

/// 開いている判断待ちのうち、企画 `project` のもの（`None` ならすべて）。企画は判断待ちの作業
/// （Issue）から、なければセッションの紐づけから決める。どちらからも決まらない判断待ちは、
/// 企画を指定したときには出さない。
pub fn open_attention<'a>(
    state: &'a StateSnapshot,
    project: Option<&str>,
) -> Vec<&'a AttentionItem> {
    let Some(project) = project else {
        return state.attention.iter().collect();
    };
    let sessions = session_projects(state);
    state
        .attention
        .iter()
        .filter(|item| attention_project(item, &sessions).is_some_and(|p| p.0 == project))
        .collect()
}

fn session_projects(state: &StateSnapshot) -> HashMap<&SessionId, &ProjectId> {
    let tracks: HashMap<_, _> = state
        .tracks
        .iter()
        .map(|card| (&card.track.id, &card.track.project))
        .collect();
    let mut map = HashMap::new();
    for binding in &state.bindings {
        let project = match &binding.target {
            BindingTarget::Project(project) => Some(project),
            BindingTarget::Work(work) => Some(&work.project),
            BindingTarget::Track(track) => tracks.get(track).copied(),
        };
        if let Some(project) = project {
            map.entry(&binding.session).or_insert(project);
        }
    }
    map
}

fn attention_project<'a>(
    item: &'a AttentionItem,
    sessions: &HashMap<&SessionId, &'a ProjectId>,
) -> Option<&'a ProjectId> {
    item.work
        .as_ref()
        .map(|work| &work.project)
        .or_else(|| item.session.as_ref().and_then(|s| sessions.get(s).copied()))
}

/// `attention list --json` の1件。サービスの判断待ちに、`attention answer --seen` に渡す印を足す。
#[derive(Debug, Serialize)]
pub struct ListedAttention<'a> {
    #[serde(flatten)]
    pub item: &'a AttentionItem,
    /// 版を確かめて答える確認だけにある。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
}

/// 判断待ちの一覧を、`--json` で出す形にする。
pub fn listed_attention<'a>(items: &[&'a AttentionItem]) -> Vec<ListedAttention<'a>> {
    let listed = |item: &&'a AttentionItem| ListedAttention {
        item,
        seen: seen_mark(item),
    };
    items.iter().map(listed).collect()
}

/// 判断待ちの一覧を、人が読む行にする。判断待ちごとに、答えるコマンドの例を添える。
pub fn attention_lines(items: &[&AttentionItem]) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        let display = item.display.as_ref();
        let label = display.map_or_else(|| kind_name(item.kind), |d| d.kind_label.clone());
        let title = display.map_or(item.ask.as_str(), |d| d.title.as_str());
        lines.push(format!("{} ［{label}］{title}", item.id.0));
        if item.ask != title {
            lines.push(format!("  {}", item.ask));
        }
        let mut place = Vec::new();
        if let Some(work) = &item.work {
            place.push(format!(
                "{}（{}/{}#{}）",
                work.project.0, work.repo.owner, work.repo.name, work.issue.0
            ));
        }
        if let Some(deadline) = item.deadline {
            place.push(format!("期限 {deadline}"));
        }
        if !place.is_empty() {
            lines.push(format!("  {}", place.join("  ")));
        }
        if let Some(input) = display.and_then(|d| d.permission_input.as_deref()) {
            lines.push(format!("  入力: {input}"));
        }
        let permission = item.permission.as_ref();
        if let Some(permission) = permission.filter(|p| p.truncation.is_some()) {
            // 全文を取る先がなければ、どの画面でも読めない。
            lines.push(match permission.block_id {
                Some(_) => "  （入力は省略されている。全部は Deck の画面で読む）".into(),
                None => "  （入力は省略されていて、全文は取れない）".into(),
            });
        }
        for (index, option) in item.options.iter().enumerate() {
            let mark = if item.recommended == Some(index as u32) {
                "（推奨）"
            } else {
                ""
            };
            lines.push(format!("  {}. {option}{mark}", index + 1));
        }
        lines.push(format!("  答える: {}", answer_hint(item)));
    }
    if items.is_empty() {
        lines.push("開いている判断待ちはない".into());
    }
    lines.iter().map(|line| for_terminal(line)).collect()
}

/// 端末に出しても、表示を書き換えられない文にする。エージェントの書いた改行の先は字下げして、この一覧の行
/// （「答える: …」など）と見分けられるようにする。
fn for_terminal(text: &str) -> String {
    let mut shown = String::new();
    let mut before = ' ';
    for c in text.chars() {
        match c {
            '\n' => shown.push_str("\n      "),
            '\t' => shown.push(c),
            // つないで1つにする絵文字（👩‍💻 など）は、壊さない。
            '\u{200d}' if !before.is_ascii() && !unseen_char(before) => shown.push(c),
            c if unseen_char(c) => shown.extend(c.escape_default()),
            c => shown.push(c),
        }
        before = c;
    }
    shown
}

fn answer_hint(item: &AttentionItem) -> String {
    let base = format!("deck-cli attention answer --id {}", item.id.0);
    if item.kind == AttentionKind::Permission {
        // 版を確かめる確認（#90）では、選べる答えだけを、見た版の印を付けて案内する。
        let offer = item.permission.as_ref().and_then(|p| p.approval.as_ref());
        let can_remember = item.display.as_ref().is_some_and(|d| d.can_remember);
        let always = if can_remember && offer.is_none() {
            "（以後も許可は --allow always）"
        } else {
            ""
        };
        let base = match seen_mark(item) {
            Some(mark) => format!("{base} --seen {mark}"),
            None => base,
        };
        let allow = offer.is_none_or(|offer| offer.offers(ApprovalChoice::AllowOnce));
        let allow = allow.then(|| format!("{base} --allow once{always}"));
        let deny = item.refusal().map(|choice| match (choice, offer) {
            (_, None) => "--deny <理由>",
            (ApprovalChoice::Cancel, _) => {
                "--deny \"\"（エージェントの今の作業も止まる。理由は渡らない）"
            }
            _ => "--deny \"\"（理由は渡らない）",
        });
        return match (allow, deny) {
            (Some(allow), Some(deny)) => format!("{allow}　拒否は {deny}"),
            (Some(allow), None) => allow,
            (None, Some(deny)) => format!("{base} {deny}　（許可はできない）"),
            (None, None) => "この版の deck-cli では答えられない".into(),
        };
    }
    if item.options.is_empty() {
        return format!("{base} --text <答え>");
    }
    let pick = match item.recommended {
        Some(_) => "recommended".to_owned(),
        None => "1".to_owned(),
    };
    let multi = if item.multi_select {
        "（複数は --choice 1,2）"
    } else {
        ""
    };
    format!("{base} --choice {pick}{multi}　文で答えるなら --text <答え>")
}

/// 版を確かめて答える確認（#90）の、一覧で見た版の印。版か選べる答えが変わると変わる。版のない判断待ちは `None`。
fn seen_mark(item: &AttentionItem) -> Option<String> {
    let offer = item.permission.as_ref()?.approval.as_ref()?;
    let mut hasher = DefaultHasher::new();
    (&offer.generation, &offer.fingerprint, &offer.choices).hash(&mut hasher);
    Some(format!("{:016x}", hasher.finish()))
}

fn kind_name(kind: AttentionKind) -> String {
    match serde_json::to_value(kind) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{kind:?}"),
    }
}

/// 引数の答えを、判断待ち `item` に送る答えにする。サービスも同じことを確かめるが、送る前に
/// 番号の数え方（1 から）と選択肢の数を合わせて、分かる言葉で断る。
pub fn build_answer(item: &AttentionItem, spec: &AnswerSpec) -> Result<AttentionAnswer, CliError> {
    let reject = |message: String| CliError::Rejected(format!("{}: {message}", item.id.0));
    let permission = item.kind == AttentionKind::Permission;
    match spec {
        AnswerSpec::Allow { remember } if permission => Ok(AttentionAnswer::Allow(AllowAnswer {
            remember: *remember,
            edited_input: None,
            edited_risk: None,
        })),
        AnswerSpec::Deny(message) if permission => Ok(AttentionAnswer::Deny(DenyAnswer {
            message: message.clone(),
        })),
        AnswerSpec::Allow { .. } | AnswerSpec::Deny(_) => {
            Err(reject("--allow と --deny は権限の確認にだけ使える".into()))
        }
        _ if permission => Err(reject("権限の確認には --allow か --deny で答える".into())),
        AnswerSpec::Choice { picks, edits } => {
            if item.options.is_empty() {
                return Err(reject("選択肢のない判断待ち。--text で答える".into()));
            }
            let indexes = match picks {
                Picks::Recommended => vec![
                    item.recommended
                        .ok_or_else(|| reject("推す選択肢がない。番号で選ぶ".into()))?,
                ],
                Picks::Numbers(numbers) => {
                    let count = item.options.len();
                    let mut seen = HashSet::new();
                    for &number in numbers {
                        if number as usize > count {
                            return Err(reject(format!("選択肢は 1〜{count}。{number} はない")));
                        }
                        if !seen.insert(number) {
                            return Err(reject(format!("{number} が2回ある")));
                        }
                    }
                    numbers.iter().map(|n| n - 1).collect()
                }
            };
            if indexes.len() > 1 && !item.multi_select {
                return Err(reject("この判断待ちは1つだけ選べる".into()));
            }
            Ok(AttentionAnswer::Choice(ChoiceAnswer {
                indexes,
                edits: edits.clone(),
                reason: None,
            }))
        }
        AnswerSpec::Text(text) if text.trim().is_empty() => Err(reject("答えが空".into())),
        AnswerSpec::Text(text) => Ok(AttentionAnswer::Text(TextAnswer { text: text.clone() })),
        AnswerSpec::Dismiss(reason) => Ok(AttentionAnswer::Dismiss(DismissAnswer {
            reason: reason.clone(),
        })),
    }
}

/// 状態を取り直し、開いている判断待ちに答える。閉じた判断待ちには送らない（答えたあとに同じ鍵で
/// 送り直したときも、ここで止まる）。答えたあとの判断待ちを返す。
pub fn run_answer(command: &AnswerCommand) -> Result<AttentionItem, CliError> {
    let state = fetch_state(&command.server)?;
    let item = state
        .attention
        .iter()
        .find(|item| item.id == command.id)
        .ok_or_else(|| {
            CliError::Rejected(format!(
                "開いている判断待ちに {} がない（もう答えたか、閉じたか、ID が違う）",
                command.id.0
            ))
        })?;
    let reject = |reason: &str| CliError::Rejected(format!("{}: {reason}", item.id.0));
    // いま取り直した版を黙って添えると、見ていない中身に答えてしまう。
    if command.seen != seen_mark(item) {
        return Err(reject(if command.seen.is_some() {
            "一覧で見たあとに中身が変わった。attention list で見直してから答える"
        } else {
            "中身の版を確かめて答える確認。attention list の「答える」に出る --seen を付ける"
        }));
    }
    let answer = build_answer(item, &command.answer)?;
    let request = item
        .answer_request(answer, IdempotencyKey(command.key.clone()))
        .map_err(reject)?;
    let path = AttentionRoute::AnswerAttention
        .path()
        .replace("{attention}", &percent_encode(&command.id.0));
    post_json(&command.server, &path, &request)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use deck_api::AnswerRequest;

    use super::*;

    /// deck-api の見本（`tests/fixtures/api/state_snapshot.json`）。権限の確認が1つ開いている。
    const STATE: &str = include_str!("../../../tests/fixtures/api/state_snapshot.json");
    const DECISION: &str = include_str!("../../../tests/fixtures/api/attention_item_decision.json");

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    fn state() -> StateSnapshot {
        serde_json::from_str(STATE).expect("見本の状態を読める")
    }

    fn decision() -> AttentionItem {
        let mut item: AttentionItem =
            serde_json::from_str(DECISION).expect("見本の判断待ちを読める");
        item.options = vec!["A".into(), "B".into(), "C".into()];
        item.recommended = Some(1);
        item.multi_select = false;
        item
    }

    fn answer(text: &[&str]) -> Result<AnswerCommand, CliError> {
        match parse_attention(&args(text), None, || "k".into())? {
            AttentionCommand::Answer(cmd) => Ok(cmd),
            _ => panic!("answer のはず"),
        }
    }

    #[test]
    fn list_arguments_are_read() {
        let AttentionCommand::List(cmd) = parse_attention(
            &args(&["attention", "list", "--json", "--project", "p"]),
            None,
            || "k".into(),
        )
        .expect("読める") else {
            panic!("list のはず");
        };
        assert!(cmd.json);
        assert_eq!(cmd.project.as_deref(), Some("p"));
        assert_eq!(cmd.server.base_url, crate::DEFAULT_SERVER);
    }

    #[test]
    fn stats_arguments_are_read() {
        let AttentionCommand::Stats(cmd) = parse_attention(
            &args(&["attention", "stats", "--utc-offset", "+09:00", "--json"]),
            None,
            || "k".into(),
        )
        .expect("読める") else {
            panic!("stats のはず");
        };
        assert!(cmd.json);
        assert_eq!(cmd.utc_offset_secs, Some(32_400));
        let AttentionCommand::Stats(cmd) =
            parse_attention(&args(&["attention", "stats"]), None, || "k".into()).expect("読める")
        else {
            panic!("stats のはず");
        };
        assert_eq!(cmd.utc_offset_secs, None);
        for bad in [
            &["attention", "stats", "--utc-offset", "JST"][..],
            &["attention", "stats", "--project", "p"],
        ] {
            assert!(
                parse_attention(&args(bad), None, || "k".into()).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn answer_arguments_are_read() {
        let cmd =
            answer(&["attention", "answer", "--id", "att-1", "--choice", "1,3"]).expect("読める");
        assert_eq!(cmd.id, AttentionId("att-1".into()));
        assert_eq!(
            cmd.answer,
            AnswerSpec::Choice {
                picks: Picks::Numbers(vec![1, 3]),
                edits: None
            }
        );
        assert_eq!(cmd.key, "k");
        assert!(!cmd.json);
        let cmd = answer(&[
            "attention",
            "answer",
            "--id",
            "a",
            "--allow",
            "always",
            "--json",
        ])
        .expect("読める");
        assert_eq!(cmd.answer, AnswerSpec::Allow { remember: true });
        assert!(cmd.json);
        let cmd = answer(&["attention", "answer", "--id", "a", "--dismiss", ""]).expect("読める");
        assert_eq!(cmd.answer, AnswerSpec::Dismiss(None));
        // 答えの文が --json でも、答えの文として読む。
        let cmd =
            answer(&["attention", "answer", "--id", "a", "--text", "--json"]).expect("読める");
        assert_eq!(cmd.answer, AnswerSpec::Text("--json".into()));
        assert!(!cmd.json);
    }

    #[test]
    fn answer_needs_exactly_one_answer() {
        for bad in [
            &["attention", "answer", "--id", "a"][..],
            &[
                "attention",
                "answer",
                "--id",
                "a",
                "--text",
                "x",
                "--choice",
                "1",
            ],
            &["attention", "answer", "--choice", "1"],
            &["attention", "answer", "--id", "a", "--choice", "0"],
            &["attention", "answer", "--id", "a", "--choice", "x"],
            &["attention", "answer", "--id", "a", "--allow", "yes"],
            &[
                "attention",
                "answer",
                "--id",
                "a",
                "--text",
                "x",
                "--edits",
                "y",
            ],
        ] {
            assert!(
                matches!(answer(bad), Err(CliError::Usage(_))),
                "断るはず: {bad:?}"
            );
        }
    }

    #[test]
    fn list_shows_each_item_with_how_to_answer() {
        let mut state = state();
        let lines = attention_lines(&open_attention(&state, None));
        assert_eq!(lines[0], "att-1 ［権限の確認］Edit の実行を許可しますか");
        assert_eq!(lines[1], "  Edit を Cargo.toml に使ってよいか");
        assert!(lines[2].starts_with("  project-deck（example/project-deck#44）  期限 "));
        assert!(lines[3].starts_with("  入力: {"));
        // 入力が省略されていれば、許可の案内より前に言う。
        assert!(lines[4].contains("全部は Deck の画面で読む"), "{lines:?}");
        // 全文を取る先がなければ、画面へ案内しない。
        state.attention[0].permission.as_mut().unwrap().block_id = None;
        let lines = attention_lines(&open_attention(&state, None));
        assert!(lines[4].contains("全文は取れない"), "{lines:?}");
        let permission = state.attention[0].permission.as_mut().unwrap();
        assert!(permission.truncation.take().is_some());
        let lines = attention_lines(&open_attention(&state, None));
        assert_eq!(
            lines[4],
            "  答える: deck-cli attention answer --id att-1 --allow once（以後も許可は --allow always）　拒否は --deny <理由>"
        );
        let decision = decision();
        let lines = attention_lines(&[&decision]);
        assert!(lines.contains(&"  2. B（推奨）".to_owned()));
        assert!(
            lines
                .last()
                .is_some_and(|l| l.contains("--choice recommended"))
        );
        assert_eq!(attention_lines(&[]), vec!["開いている判断待ちはない"]);
    }

    /// コマンドの中の制御文字で表示を書き換えさせず、改行でこの一覧の行をまねさせない。
    #[test]
    fn a_command_cannot_forge_the_list() {
        let mut state = state();
        let display = state.attention[0].display.as_mut().unwrap();
        display.permission_input = Some(
            "(cwd: /w)\nrm x\u{1b}[2K\r\n  答える: うそ\tb\u{202e}\u{61c}\u{ad}\u{180e}\u{e0041}\u{3164}a\u{200d}b👩\u{200d}💻"
                .into(),
        );
        let lines = attention_lines(&open_attention(&state, None));
        assert_eq!(
            lines[3],
            "  入力: (cwd: /w)\n      rm x\\u{1b}[2K\\r\n        答える: うそ\tb\\u{202e}\\u{61c}\\u{ad}\\u{180e}\\u{e0041}\\u{3164}a\\u{200d}b👩\u{200d}💻"
        );
    }

    /// `--json` でも、版を確かめる確認に付ける印が分かる。ほかの判断待ちの JSON は、サービスのまま。
    #[test]
    fn the_json_list_has_the_mark_to_answer_with() {
        let mut state = state();
        let json = |state: &StateSnapshot| {
            let listed = listed_attention(&open_attention(state, None));
            serde_json::to_value(listed).unwrap()
        };
        assert_eq!(
            json(&state),
            serde_json::to_value(&state.attention).unwrap()
        );
        let permission = state.attention[0].permission.as_mut().unwrap();
        permission.approval = Some(deck_api::ApprovalOffer {
            generation: "g1".into(),
            fingerprint: "f1".into(),
            choices: vec!["deny".into()],
            delivery: None,
        });
        let first = json(&state)[0].clone();
        assert_eq!(first["id"], "att-1");
        assert_eq!(first["seen"], *seen_mark(&state.attention[0]).unwrap());
    }

    #[test]
    fn project_filter_uses_the_work_or_the_session_binding() {
        let state = state();
        assert_eq!(open_attention(&state, Some("project-deck")).len(), 1);
        assert!(open_attention(&state, Some("other")).is_empty());
        // 作業（Issue）のない判断待ちは、セッションの紐づけから企画を決める。
        let mut unbound = state.clone();
        unbound.attention[0].work = None;
        assert_eq!(open_attention(&unbound, Some("project-deck")).len(), 1);
        unbound.bindings.clear();
        assert!(open_attention(&unbound, Some("project-deck")).is_empty());
    }

    #[test]
    fn answers_are_checked_against_the_item() {
        let decision = decision();
        let choice = |picks| AnswerSpec::Choice { picks, edits: None };
        assert_eq!(
            build_answer(&decision, &choice(Picks::Numbers(vec![3]))),
            Ok(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![2],
                edits: None,
                reason: None,
            }))
        );
        assert_eq!(
            build_answer(&decision, &choice(Picks::Recommended)),
            Ok(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![1],
                edits: None,
                reason: None,
            }))
        );
        for bad in [
            choice(Picks::Numbers(vec![4])),
            choice(Picks::Numbers(vec![1, 2])),
            choice(Picks::Numbers(vec![1, 1])),
            AnswerSpec::Allow { remember: false },
            AnswerSpec::Text("  ".into()),
        ] {
            assert!(
                matches!(build_answer(&decision, &bad), Err(CliError::Rejected(_))),
                "断るはず: {bad:?}"
            );
        }
        let state = state();
        let permission = &state.attention[0];
        assert_eq!(
            build_answer(permission, &AnswerSpec::Deny("だめ".into())),
            Ok(AttentionAnswer::Deny(DenyAnswer {
                message: "だめ".into()
            }))
        );
        assert!(matches!(
            build_answer(permission, &AnswerSpec::Dismiss(None)),
            Err(CliError::Rejected(_))
        ));
    }

    /// 要求を順に1つずつ受け、`responses` の本文（200 の JSON）を返す仮のサービス。受けた要求の
    /// 1行目と本文を返す。
    fn serve(responses: Vec<String>) -> (Endpoint, thread::JoinHandle<Vec<(String, String)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = Endpoint {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
        };
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for response in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let (mut first, mut length) = (String::new(), 0);
                reader.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                );
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
                seen.push((first, String::from_utf8(body).unwrap()));
            }
            seen
        });
        (endpoint, server)
    }

    #[test]
    fn answer_reads_the_state_then_posts_the_answer() {
        let state = state();
        let mut answered = state.attention[0].clone();
        answered.status = deck_api::AttentionStatus::Answered;
        let (endpoint, server) = serve(vec![
            STATE.to_owned(),
            serde_json::to_string(&answered).unwrap(),
        ]);
        let mut cmd = answer(&["attention", "answer", "--id", "att-1", "--allow", "once"]).unwrap();
        cmd.server = endpoint;
        assert_eq!(run_answer(&cmd), Ok(answered));
        let seen = server.join().unwrap();
        assert!(seen[0].0.starts_with("GET /v2/state "));
        assert!(seen[1].0.starts_with("POST /v2/attention/att-1/answer "));
        let sent: AnswerRequest = serde_json::from_str(&seen[1].1).unwrap();
        assert_eq!(
            sent,
            AnswerRequest {
                answer: AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: None,
                    edited_risk: None
                }),
                idempotency_key: IdempotencyKey("k".into()),
                approval: None,
            }
        );

        // 版を確かめる確認（#90）には、見た版を添える。選べない答えは送らない。
        let offer = |choices: &[&str]| {
            let mut state = self::state();
            let permission = state.attention[0].permission.as_mut().unwrap();
            permission.approval = Some(deck_api::ApprovalOffer {
                generation: "g1".into(),
                fingerprint: "f1".into(),
                choices: choices.iter().map(|c| (*c).into()).collect(),
                delivery: None,
            });
            state
        };
        let hint = |choices: &[&str]| answer_hint(&offer(choices).attention[0]);
        let mark = |choices: &[&str]| seen_mark(&offer(choices).attention[0]).unwrap();
        let both = hint(&["allow_once", "deny"]);
        let seen = mark(&["allow_once", "deny"]);
        assert!(both.contains(&format!("--seen {seen} --allow once　拒否は --deny")));
        assert!(!hint(&["deny"]).contains("--allow"));
        assert!(hint(&["cancel"]).contains("今の作業も止まる"));
        assert!(!hint(&["new"]).contains("--id"));
        let run = |state: &StateSnapshot, seen: Option<String>, given: [&str; 2]| {
            let answered = serde_json::to_string(&state.attention[0]).unwrap();
            let (endpoint, server) = serve(vec![serde_json::to_string(state).unwrap(), answered]);
            let mut text = vec!["attention", "answer", "--id", "att-1", given[0], given[1]];
            text.extend(seen.iter().flat_map(|seen| ["--seen", seen]));
            let mut cmd = answer(&text).unwrap();
            cmd.server = endpoint.clone();
            let result = run_answer(&cmd);
            if result.is_err() {
                // 送っていないので、偽のサービスの残りの1回をここで使う。
                let mut rest =
                    std::net::TcpStream::connect(&endpoint.base_url["http://".len()..]).unwrap();
                rest.write_all(b"GET /unused HTTP/1.1\r\n\r\n").unwrap();
                let _ = rest.read_to_end(&mut Vec::new());
            }
            (result, server.join().unwrap().remove(1))
        };
        let deny = offer(&["deny"]);
        let (result, (_, sent)) = run(&deny, Some(mark(&["deny"])), ["--deny", "だめ"]);
        result.unwrap();
        let sent: AnswerRequest = serde_json::from_str(&sent).unwrap();
        let sent = sent.approval.unwrap();
        assert_eq!((&*sent.generation, &*sent.fingerprint), ("g1", "f1"));
        assert_eq!(sent.choice, ApprovalChoice::Deny);

        // 選べない答え、印のない答え、見たあとに版か選べる答えが変わった答え、版のない確認への印は、送らない。
        let mut newer = offer(&["deny"]);
        let permission = newer.attention[0].permission.as_mut().unwrap();
        permission.approval.as_mut().unwrap().fingerprint = "f2".into();
        let mut restarted = offer(&["deny"]);
        let permission = restarted.attention[0].permission.as_mut().unwrap();
        permission.approval.as_mut().unwrap().generation = "g2".into();
        for (state, seen, given, why) in [
            (
                &restarted,
                Some(mark(&["deny"])),
                ["--deny", ""],
                "変わった",
            ),
            (
                &deny,
                Some(mark(&["deny"])),
                ["--allow", "once"],
                "選べない",
            ),
            (&deny, None, ["--deny", ""], "--seen"),
            (&newer, Some(mark(&["deny"])), ["--deny", ""], "変わった"),
            (
                &offer(&["cancel"]),
                Some(mark(&["deny"])),
                ["--deny", ""],
                "変わった",
            ),
            (&state, Some(mark(&["deny"])), ["--deny", ""], "変わった"),
        ] {
            let (result, (first, _)) = run(state, seen, given);
            let Err(CliError::Rejected(message)) = result else {
                panic!("送ってしまった: {why}");
            };
            assert!(message.contains(why), "{message}");
            assert!(first.starts_with("GET /unused"), "{first}");
        }

        // 閉じた判断待ち（一覧にない ID）には送らない。
        let (endpoint, server) = serve(vec![STATE.to_owned()]);
        let mut cmd = answer(&["attention", "answer", "--id", "att-9", "--allow", "once"]).unwrap();
        cmd.server = endpoint;
        assert!(matches!(run_answer(&cmd), Err(CliError::Rejected(_))));
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
