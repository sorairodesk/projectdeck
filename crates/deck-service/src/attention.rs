//! 判断待ちの画面に出す文言を作る。クライアントは組み立てず、受け取ったものを描く。
//! 保存はしないので、応答と出来事を返すところで [`decorate`] を通す。鍵らしい文字列もここで伏せる。

use deck_api::{
    ActionImpact, AttentionAnswer, AttentionDisplay, AttentionId, AttentionItem, AttentionKind,
    AttentionResolution, AttentionStatus, DiffPreview, DismissAnswer, PacketGap, PermissionRequest,
    RiskTier, delivery_reasons, delivery_states, is_held_permission,
};
use serde_json::{Map, Value};

use crate::service::{
    SUPERSEDED_REASON, answered_by_held, dot_write_editable, is_cloud_ask, is_dot_ask, is_dot_go,
    is_dot_write, is_promote, is_release_ask,
};

/// 差分の見本の片側の上限（行）。
const DIFF_MAX_LINES: usize = 40;
/// 差分の見本の片側の上限（文字）。
const DIFF_MAX_CHARS: usize = 2000;
/// 1件の権限の確認に添える差分の見本の数の上限（MultiEdit の編集の数）。
const DIFF_MAX_COUNT: usize = 3;
/// 修正した選択の要約に出す、直してほしいことの長さの上限（文字）。
const EDITS_SUMMARY_CHARS: usize = 60;

pub(crate) fn decorate(item: &mut AttentionItem) {
    item.display = Some(AttentionDisplay {
        kind_label: kind_label(item.kind).into(),
        title: title(item),
        recommendation: recommendation(item),
        permission_input: item
            .permission
            .as_ref()
            .map(|p| permission_input(&item.id, p)),
        answer_summary: (item.status != AttentionStatus::Open).then(|| answer_summary(item)),
        // dot の書き込みの承認と、版を確かめる確認（#90）は、「以後も許可」を受け付けない。
        // 保留の確認（#841）も、1回だけを許可する。
        can_remember: item.kind == AttentionKind::Permission
            && !is_dot_write(&item.id)
            && !is_held_permission(&item.id)
            && !checks_version(item),
        one_tap: one_tap(item),
        // 直して答える・起きることを見て決めるのは、まだ開いている判断待ちだけ。
        can_edit: item.status == AttentionStatus::Open && can_edit(item),
        impact: (item.status == AttentionStatus::Open)
            .then(|| impact(item))
            .flatten(),
        // 材料不足の印は、まだ答えられる判断待ちにだけ付ける（閉じたものは集計で数える）。
        missing: if item.status == AttentionStatus::Open {
            packet_gaps(item)
        } else {
            Vec::new()
        },
        // 正式パックの対象かどうかは保存先を見ないと分からない。画面に返す道で、`decorate` のあとに
        // `Service::mark_explained` が付ける。
        explained: None,
    });
    // 画面と出来事に出す前に、鍵らしい文字列を伏せる（#228）。保存したものはそのまま。
    crate::redact::redact_attention(item);
}

/// 判断パケットの機械チェック（#226）を受ける判断待ちか。
///
/// dot とクラウドのエージェントが `ask_user` で出したものだけ。`ask_user` は選択肢・推し・前提・期限を
/// どれも渡せるので、欠けていれば出し手の手落ちと言える。CLI の権限の確認・`AskUserQuestion` は推しや
/// 前提を渡す欄がなく、Deck が自分で組み立てる判断待ち（main へ進めるか、再起動の許しなど）は形が
/// 決まっているので、調べない。
pub(crate) fn packet_checked(item: &AttentionItem) -> bool {
    matches!(item.kind, AttentionKind::Decision | AttentionKind::Question)
        && (is_dot_ask(&item.id) || is_cloud_ask(&item.id))
}

/// 判断パケットで欠けているもの（[`PacketGap::ALL`] の順）。調べない判断待ちは空。
///
/// - 選択肢：選ぶ判断（`decision`）なら2つ以上。自由に答える質問（選択肢のない `question`）は、選ぶ
///   判断ではないので問わない。選択肢を出した質問は、1つだけなら選ぶ意味がないので欠けとする。
/// - 推し：選択肢があれば、推す選択肢がある（範囲の中を指す）。
/// - 前提：決める根拠になる事実や状態が、空でない。
/// - 期限：やり直せない（`irreversible`）と印の付いた判断なら、期限がある。
pub(crate) fn packet_gaps(item: &AttentionItem) -> Vec<PacketGap> {
    if !packet_checked(item) {
        return Vec::new();
    }
    let chooses = item.kind == AttentionKind::Decision || !item.options.is_empty();
    PacketGap::ALL
        .into_iter()
        .filter(|gap| match gap {
            PacketGap::Options => chooses && item.options.len() < 2,
            PacketGap::Recommendation => {
                !item.options.is_empty()
                    && item
                        .recommended
                        .is_none_or(|index| index as usize >= item.options.len())
            }
            PacketGap::Premise => item.premise.as_deref().is_none_or(|p| p.trim().is_empty()),
            PacketGap::Deadline => {
                item.risk == Some(RiskTier::Irreversible) && item.deadline.is_none()
            }
        })
        .collect()
}

/// 「修正して承認」できるか。直した答えを頼んだ相手が受け取って使えるものだけ。
///
/// - dot とクラウドのエージェントが `ask_user` で出した選択肢の問い：案を選び、直してほしいことを添える
///   （答えの知らせと `get_answers` で渡す）。
/// - 作業セッション（CLI）の権限の確認：入力を直して許可する（CLI に `updatedInput` で返す）。
/// - dot の書き込みの承認：文の欄（題・本文・指示・理由）を直して許可する（Deck が直した内容で行う）。
///
/// 「使っていいよ」の頼み、前の版の main へ進めるかの問い、Deck が聞かずに答えたものは直せない。
pub(crate) fn can_edit(item: &AttentionItem) -> bool {
    match (item.kind, &item.permission) {
        (AttentionKind::Permission, Some(permission)) if is_dot_write(&item.id) => {
            dot_write_editable(&permission.input_preview)
        }
        (AttentionKind::Permission, Some(permission)) => {
            item.session.is_some()
                && !checks_version(item)
                && !item.is_by_policy()
                && !is_held_permission(&item.id)
                && permission.truncation.is_none()
                && matches!(
                    serde_json::from_str::<Value>(&permission.input_preview),
                    Ok(Value::Object(_))
                )
        }
        (AttentionKind::Decision | AttentionKind::Question, None) => {
            !item.options.is_empty() && (is_dot_ask(&item.id) || is_cloud_ask(&item.id))
        }
        _ => false,
    }
}

/// 見ていた版を添えて答える確認か（#90）。選べる答えは、確認が持つものだけ。
fn checks_version(item: &AttentionItem) -> bool {
    item.permission
        .as_ref()
        .is_some_and(|permission| permission.approval.is_some())
}

/// 許可すると起きること。権限の確認の入力から読み取れた分だけ。読み取れなければ `None`。
fn impact(item: &AttentionItem) -> Option<ActionImpact> {
    let permission = item.permission.as_ref()?;
    if item.kind != AttentionKind::Permission || permission.truncation.is_some() {
        return None;
    }
    let Ok(Value::Object(input)) = serde_json::from_str::<Value>(&permission.input_preview) else {
        return None;
    };
    let impact = if is_dot_write(&item.id) {
        dot_write_impact(&input)
    } else {
        tool_impact(&permission.tool_name, &input)
    };
    (!impact.is_empty()).then_some(impact)
}

fn text<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// CLI のツールの入力から読み取る。
fn tool_impact(tool: &str, input: &Map<String, Value>) -> ActionImpact {
    let mut impact = ActionImpact::default();
    match tool {
        "Bash" => {
            if let Some(command) = text(input, "command") {
                impact.commands.push(command.to_owned());
                impact.destinations = command_destinations(command);
            }
        }
        "Edit" => {
            if let Some(path) = text(input, "file_path") {
                impact.files.push(path.to_owned());
                if let Some(diff) = edit_diff(path, input) {
                    impact.diffs.push(diff);
                }
            }
        }
        "MultiEdit" => {
            if let Some(path) = text(input, "file_path") {
                impact.files.push(path.to_owned());
                let edits: Vec<_> = input
                    .get("edits")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .filter_map(|edit| edit_diff(path, edit))
                    .collect();
                let more = edits.len().saturating_sub(DIFF_MAX_COUNT);
                impact.diffs = edits.into_iter().take(DIFF_MAX_COUNT).collect();
                impact.more_diffs = (more > 0).then(|| u32::try_from(more).unwrap_or(u32::MAX));
            }
        }
        "Write" => {
            if let Some(path) = text(input, "file_path") {
                impact.files.push(path.to_owned());
                if let Some(content) = text(input, "content") {
                    impact.diffs.push(diff(path, "", content));
                }
            }
        }
        "NotebookEdit" => {
            if let Some(path) = text(input, "notebook_path") {
                impact.files.push(path.to_owned());
                if let Some(source) = text(input, "new_source") {
                    impact.diffs.push(diff(path, "", source));
                }
            }
        }
        "WebFetch" => {
            if let Some(host) = text(input, "url").and_then(url_host) {
                impact.destinations.push(host);
            }
        }
        "WebSearch" => impact.destinations.push("Web 検索".into()),
        _ => {
            // MCP のツール（`mcp__<サーバー>__<ツール>`）は、そのサーバーへ送る。
            if let Some(server) = tool
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split_once("__"))
                .map(|(server, _)| server)
            {
                impact.destinations.push(format!("MCP: {server}"));
            }
        }
    }
    impact
}

/// コマンドから読み取れる外への送り先（URL のホスト、`git push`、`gh`、`ssh`・`scp`・`rsync` の
/// ホスト、パッケージの公開）。字面から読める分だけで、すべてを読み取れるとは限らない。
fn command_destinations(command: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |destination: String| {
        if !found.contains(&destination) {
            found.push(destination);
        }
    };
    for word in command.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')')) {
        if let Some(host) = url_host(word) {
            add(host);
        }
    }
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
        .filter(|word| !word.is_empty())
        .collect();
    for (index, &word) in words.iter().enumerate() {
        let rest = &words[index + 1..];
        match word {
            "git" if git_subcommand(rest) == Some("push") => {
                add("git push（リモートのリポジトリ）".into());
            }
            "gh" => add("GitHub（gh）".into()),
            "ssh" => {
                if let Some(host) = ssh_host(rest) {
                    add(format!("ssh: {host}"));
                }
            }
            "scp" | "rsync" => {
                for host in rest
                    .iter()
                    .take_while(|w| !is_separator(w))
                    .filter_map(|w| remote_host(w))
                {
                    add(format!("{word}: {host}"));
                }
            }
            "npm" | "pnpm" | "yarn" if rest.first() == Some(&"publish") => {
                add(format!("npm のレジストリ（{word} publish）"));
            }
            "cargo" if rest.first() == Some(&"publish") => add("crates.io（cargo publish）".into()),
            _ => {}
        }
    }
    found
}

/// シェルのコマンドの区切り。
fn is_separator(word: &str) -> bool {
    matches!(word, "&&" | "||" | ";" | "|" | "&")
}

/// `git` に続く語のサブコマンド。`-C <dir>`・`-c <k=v>` などの前置きの指定は飛ばす。
fn git_subcommand<'a>(rest: &[&'a str]) -> Option<&'a str> {
    let mut words = rest.iter();
    while let Some(&word) = words.next() {
        match word {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                words.next();
            }
            _ if word.starts_with('-') => {}
            _ => return Some(word),
        }
    }
    None
}

/// `ssh` の接続先のホスト（`user@host` の `host`）。値を取る指定（`-p 22` など）は飛ばす。
fn ssh_host(rest: &[&str]) -> Option<String> {
    let mut words = rest.iter();
    while let Some(&word) = words.next() {
        if is_separator(word) {
            return None;
        }
        if word.starts_with('-') {
            let takes_value = word.len() == 2
                && "bcDEeFIiJLlmOoPpQRSWw".contains(word.chars().nth(1).unwrap_or(' '));
            if takes_value {
                words.next();
            }
            continue;
        }
        let host = word.rsplit('@').next().unwrap_or(word);
        return (!host.is_empty()).then(|| host.to_owned());
    }
    None
}

/// `scp`・`rsync` の `[user@]host:path` の `host`。ローカルのパスと URL は `None`。
fn remote_host(word: &str) -> Option<String> {
    if word.starts_with('-') || word.contains("://") {
        return None;
    }
    let (before, _) = word.split_once(':')?;
    let host = before.rsplit('@').next()?;
    (!host.is_empty() && !host.contains('/')).then(|| host.to_owned())
}

/// `http://`・`https://` で始まる語のホスト。
fn url_host(word: &str) -> Option<String> {
    let rest = word
        .strip_prefix("https://")
        .or_else(|| word.strip_prefix("http://"))?;
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .rsplit('@')
        .next()?
        .trim();
    (!host.is_empty()).then(|| host.to_owned())
}

/// Edit と MultiEdit の1件（`old_string`・`new_string`・`replace_all`）の見本。
fn edit_diff(path: &str, edit: &Map<String, Value>) -> Option<DiffPreview> {
    let mut preview = diff(path, text(edit, "old_string")?, text(edit, "new_string")?);
    preview.replace_all = edit.get("replace_all").and_then(Value::as_bool) == Some(true);
    Some(preview)
}

/// 片側を上限で切った差分の見本。
fn diff(path: &str, before: &str, after: &str) -> DiffPreview {
    let (before, cut_before) = clip(before);
    let (after, cut_after) = clip(after);
    DiffPreview {
        path: path.to_owned(),
        before,
        after,
        cut: cut_before || cut_after,
        replace_all: false,
    }
}

/// [`DIFF_MAX_LINES`] 行・[`DIFF_MAX_CHARS`] 文字までにする。切ったら `true`。
fn clip(text: &str) -> (String, bool) {
    let mut out = String::new();
    let mut cut = false;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index >= DIFF_MAX_LINES {
            cut = true;
            break;
        }
        let room = DIFF_MAX_CHARS - out.chars().count();
        if line.chars().count() > room {
            out.extend(line.chars().take(room));
            cut = true;
            break;
        }
        out.push_str(line);
    }
    (out, cut)
}

/// dot の書き込みの内容（`op` を持つ JSON）から読み取る。Track を作る・動かすのは Deck の中だけ。
fn dot_write_impact(input: &Map<String, Value>) -> ActionImpact {
    let repo = |value: Option<&Value>| {
        let repo = value?;
        Some(format!(
            "{}/{}",
            repo.get("owner")?.as_str()?,
            repo.get("name")?.as_str()?
        ))
    };
    let mut impact = ActionImpact::default();
    match text(input, "op") {
        Some("start_session") => {
            let work = input.get("work");
            let target = repo(work.and_then(|w| w.get("repo")))
                .zip(work.and_then(|w| w.get("issue")).and_then(Value::as_u64))
                .map_or_else(String::new, |(repo, issue)| format!("（{repo}#{issue}）"));
            impact
                .destinations
                .push(format!("新しい作業セッションを起こす{target}"));
        }
        Some("send_message") => {
            if let Some(session) = text(input, "session") {
                impact
                    .destinations
                    .push(format!("作業セッション {session} に送る"));
            }
        }
        Some("create_issue") => {
            let target = repo(input.get("repo")).unwrap_or_else(|| "企画のリポジトリ".into());
            impact
                .destinations
                .push(format!("GitHub の {target} に Issue を作る"));
        }
        Some("report_deck_issue") => {
            let target = repo(input.get("repo")).unwrap_or_else(|| "Deck のリポジトリ".into());
            impact.destinations.push(format!(
                "GitHub の {target} に Issue を作る（だれでも読める場所。消しても通知や控えは残る）"
            ));
        }
        Some("review_idea") => {
            let count = input
                .get("issues")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            impact
                .destinations
                .push(format!("GitHub の Issue {count} 件に精査のコメントを書く"));
        }
        Some("enqueue_pr") => {
            let pr = input.get("pr");
            let target = repo(pr.and_then(|p| p.get("repo")))
                .zip(pr.and_then(|p| p.get("number")).and_then(Value::as_u64))
                .map_or_else(|| "PR".into(), |(repo, number)| format!("{repo}#{number}"));
            impact.destinations.push(format!(
                "GitHub の {target} を、マージキューの merge 先に merge する"
            ));
        }
        _ => {}
    }
    impact
}

/// 選択肢を1つ押すだけで答えてよいか（画面は数秒持ってから送り、そのあいだだけ取り消せる）。
/// 1つ選択の決めてほしいこと・質問で、答えが権限や以後の許しにならないものだけ。権限の確認、
/// dot の書き込みの承認、「使っていいよ」の頼み（印を立てると以後は承認を待たずに進める）、
/// main への PR を作るかの問い（#252）、前の版の main へ進めるかの問いは、画面で確かめてから送る。
fn one_tap(item: &AttentionItem) -> bool {
    matches!(item.kind, AttentionKind::Decision | AttentionKind::Question)
        && !item.multi_select
        && !item.options.is_empty()
        && item.permission.is_none()
        && !is_dot_write(&item.id)
        && !is_dot_go(&item.id)
        && !is_promote(&item.id)
        && !is_release_ask(&item.id)
}

fn kind_label(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Permission => "権限の確認",
        AttentionKind::Decision => "決めてほしいこと",
        AttentionKind::Question => "質問",
        AttentionKind::ReviewRequest => "レビューの依頼",
        AttentionKind::Blocked => "止まっている",
    }
}

fn title(item: &AttentionItem) -> String {
    match (item.kind, &item.permission) {
        (AttentionKind::Permission, Some(permission))
            if permission.approval.is_some()
                && let Some(title) = codex_title(&permission.tool_name) =>
        {
            title.into()
        }
        // dot の書き込みの承認と保留の確認は、何をするかを `ask` が述べる。
        (AttentionKind::Permission, Some(permission))
            if !is_dot_write(&item.id) && !is_held_permission(&item.id) =>
        {
            format!("{} の実行を許可しますか", permission.tool_name)
        }
        _ => item.ask.clone(),
    }
}

/// Codex の確認の題。知らない種類は、ツールの名前で聞く。
fn codex_title(tool: &str) -> Option<&'static str> {
    match tool {
        "commandExecution" => Some("コマンドを実行してよいですか"),
        "fileChange" => Some("ファイルを変更してよいですか"),
        _ => None,
    }
}

fn recommendation(item: &AttentionItem) -> Option<String> {
    let label = item.options.get(item.recommended? as usize)?;
    Some(match item.options.len() - 1 {
        0 => format!("推奨：{label}"),
        others => format!("推奨：{label}（ほか{others}案）"),
    })
}

/// 入力が文字列1つだけの JSON（Bash の `command` など）なら、その値を出す。ほかはそのまま。
fn permission_input(id: &AttentionId, permission: &PermissionRequest) -> String {
    let raw = &permission.input_preview;
    if permission.truncation.is_some() {
        return raw.clone();
    }
    let fields = serde_json::from_str::<Map<String, Value>>(raw).ok();
    // 公開の場所に出す文は、利用者が全文を読めるように、改行したままの文で出す。
    if is_dot_write(id)
        && let Some(fields) = &fields
        && text(fields, "op") == Some("report_deck_issue")
        && let (Some(title), Some(body)) = (text(fields, "title"), text(fields, "body"))
    {
        return format!("題：{title}\n\n{body}");
    }
    if let Some(fields) = fields
        && fields.len() == 1
        && let Some(serde_json::Value::String(only)) = fields.into_values().next()
    {
        return only;
    }
    raw.clone()
}

/// 閉じた判断待ちの答えの要約。期限で Deck が閉じたものと、前提が変わって失効させたものは、
/// 利用者の答えと取り違えないようにそう書く。
fn answer_summary(item: &AttentionItem) -> String {
    // リスクの段階の設定で Deck が答えたものは、利用者の答えと取り違えないようにそう書く。
    if item.is_by_policy() {
        let verb = match item.answer {
            Some(AttentionAnswer::Deny(_)) => "拒否",
            _ => "許可",
        };
        if answered_by_held(item) {
            return match verb {
                "許可" => "許可（保留のときの答え）".into(),
                _ => "拒否（保留中）".into(),
            };
        }
        return match item.risk {
            Some(risk) => format!("{verb}（自動・{}）", risk.label()),
            None => format!("{verb}（自動）"),
        };
    }
    let sent = delivery_note(item);
    match (item.resolution, sent) {
        (Some(AttentionResolution::Superseded), _) => superseded_summary(item),
        (Some(AttentionResolution::Expired), None) => {
            format!("{}（期限切れで既定）", answered(item))
        }
        (Some(AttentionResolution::Expired), Some(sent)) => {
            format!("{}（期限切れで既定。{sent}）", answered(item))
        }
        (None, None) => answered(item),
        (None, Some(sent)) => format!("{}（{sent}）", answered(item)),
    }
}

/// 確定した答えが、Codex に届いたか（#90）。送達のない判断待ち（Claude の確認など）は `None`。
///
/// 許可のときだけ、実行したかもしれないことを言う。`unknown` と知らない値は、届いたとも届いていないとも言わない。
fn delivery_note(item: &AttentionItem) -> Option<&'static str> {
    use delivery_reasons as why;
    let approval = item.permission.as_ref()?.approval.as_ref()?;
    let delivery = approval.delivery.as_ref()?;
    let allowed = matches!(item.answer, Some(AttentionAnswer::Allow(_)));
    let by_allow = |yes, no| if allowed { yes } else { no };
    Some(
        match (delivery.state.as_str(), delivery.reason.as_deref()) {
            (delivery_states::PENDING, _) => {
                by_allow("Codex に渡している途中", "Codex に伝えている途中")
            }
            (delivery_states::WRITTEN, _) => {
                by_allow("Codex に渡した。実行したかは別", "Codex に伝えた")
            }
            (
                delivery_states::NOT_SENT,
                Some(why::DEADLINE_AT_ASSEMBLY | why::DEADLINE_AT_WRITER),
            ) => by_allow(
                "渡す前に期限が過ぎたので、渡していない",
                "伝える前に期限が過ぎた",
            ),
            (
                delivery_states::NOT_SENT,
                Some(why::CANCEL_UNREPRESENTABLE | why::DECLINE_UNREPRESENTABLE),
            ) if !allowed => "作業を止めることで断った",
            (delivery_states::NOT_SENT, Some(why::STORE_ERROR)) => by_allow(
                "Deck の記録に失敗したので、渡さずに断った",
                "Deck の記録に失敗したので、伝えていない",
            ),
            (delivery_states::NOT_SENT, _) => by_allow(
                "渡す前に確認が終わったか作業が止まったので、渡していない",
                "伝える前に確認が終わったか作業が止まった",
            ),
            _ => by_allow(
                "渡ったか分からない。操作が途中まで行われた可能性がある",
                "伝わったか分からない（許可は送っていない）",
            ),
        },
    )
}

/// 失効させた判断待ちの要約。Deck が理由を残して閉じたもの（#798）は、その理由を出す。
fn superseded_summary(item: &AttentionItem) -> String {
    match &item.answer {
        Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some(reason),
        })) if reason != SUPERSEDED_REASON => format!("失効（{reason}）"),
        _ => "失効（前提が変わった）".into(),
    }
}

fn answered(item: &AttentionItem) -> String {
    match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => {
            let picked = choice
                .indexes
                .iter()
                .filter_map(|&index| item.options.get(index as usize))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("、");
            match choice.edits.as_deref().map(str::trim) {
                Some(edits) if !edits.is_empty() => {
                    let line = edits.lines().next().unwrap_or("").trim();
                    let mut short: String = line.chars().take(EDITS_SUMMARY_CHARS).collect();
                    if line.chars().count() > EDITS_SUMMARY_CHARS || edits.lines().nth(1).is_some()
                    {
                        short.push('…');
                    }
                    format!("{picked}（修正：{short}）")
                }
                _ => picked,
            }
        }
        Some(AttentionAnswer::Text(text)) => text.text.clone(),
        Some(AttentionAnswer::Allow(allow)) if allow.edited_input.is_some() => {
            match allow.edited_risk {
                // 直して段階が下がったときは、実際に行った段階を添える。
                Some(risk) => format!("許可（修正して・{}）", risk.label()),
                None => "許可（修正して）".into(),
            }
        }
        Some(AttentionAnswer::Allow(allow)) if allow.remember => "許可（以後も）".into(),
        Some(AttentionAnswer::Allow(_)) => "許可".into(),
        Some(AttentionAnswer::Deny(deny)) if deny.message.is_empty() => "拒否".into(),
        Some(AttentionAnswer::Deny(deny)) => format!("拒否：{}", deny.message),
        Some(AttentionAnswer::Dismiss(_)) => "取り下げ".into(),
        None if item.status == AttentionStatus::Dismissed => "取り下げ".into(),
        None => "回答済み".into(),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AllowAnswer, AttentionId, ChoiceAnswer, DenyAnswer, DismissAnswer, TextAnswer, Timestamp,
        Truncation,
    };

    use super::*;

    fn item(kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind,
            status: AttentionStatus::Open,
            ask: "どれにするか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: true,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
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
        }
    }

    fn permission(input: &str, truncation: Option<Truncation>) -> AttentionItem {
        let mut item = item(AttentionKind::Permission);
        item.options = Vec::new();
        item.permission = Some(PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: input.into(),
            truncation,
            blocked_path: None,
            cwd: None,
            approval: None,
        });
        item
    }

    /// 版を確かめる確認（#90）は、「以後も許可」も、入力を直した許可も受け付けない。
    #[test]
    fn an_approval_with_a_version_offers_neither_remember_nor_edit() {
        let mut ask = permission(r#"{"command":"ls"}"#, None);
        ask.session = Some(deck_api::SessionId("s".into()));
        let shown = display(ask.clone());
        assert!(shown.can_remember && shown.can_edit);
        ask.permission.as_mut().unwrap().approval = Some(deck_api::ApprovalOffer {
            generation: "g".into(),
            fingerprint: "f".into(),
            choices: vec!["allow_once".into(), "deny".into()],
            delivery: None,
        });
        let shown = display(ask);
        assert!(!shown.can_remember && !shown.can_edit);
    }

    fn display(mut item: AttentionItem) -> AttentionDisplay {
        decorate(&mut item);
        item.display.unwrap()
    }

    /// Codex の確認。
    fn versioned(tool: &str) -> AttentionItem {
        let mut item = permission("ls", None);
        let permission = item.permission.as_mut().unwrap();
        permission.tool_name = tool.into();
        permission.approval = Some(deck_api::ApprovalOffer {
            generation: "g".into(),
            fingerprint: "f".into(),
            choices: vec!["allow_once".into(), "deny".into()],
            delivery: None,
        });
        item
    }

    fn allow() -> AttentionAnswer {
        AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        })
    }

    fn deny() -> AttentionAnswer {
        AttentionAnswer::Deny(DenyAnswer {
            message: String::new(),
        })
    }

    #[test]
    fn a_codex_confirmation_asks_in_plain_words() {
        let title = |tool| display(versioned(tool)).title;
        assert_eq!(title("commandExecution"), "コマンドを実行してよいですか");
        assert_eq!(title("fileChange"), "ファイルを変更してよいですか");
        assert_eq!(title("newKind"), "newKind の実行を許可しますか");
        // 版のない確認の題は、同じ名前のツールでも変えない。
        let mut plain = versioned("fileChange");
        plain.permission.as_mut().unwrap().approval = None;
        assert_eq!(display(plain).title, "fileChange の実行を許可しますか");
    }

    /// 答えの要約に、Codex に届いたかを添える。許可と、ほかの答えと、期限切れで文を分ける。
    #[test]
    fn the_summary_says_whether_codex_got_the_answer() {
        let summary = |answer: AttentionAnswer, resolution, delivery: Option<(&str, &str)>| {
            let mut item = versioned("commandExecution");
            item.status = AttentionStatus::Answered;
            item.answer = Some(answer);
            item.resolution = resolution;
            let offer = item.permission.as_mut().unwrap().approval.as_mut().unwrap();
            offer.delivery = delivery.map(|(state, reason)| deck_api::ApprovalDelivery {
                state: state.into(),
                reason: (!reason.is_empty()).then(|| reason.into()),
            });
            display(item).answer_summary.unwrap()
        };
        let stopped = (
            "渡す前に確認が終わったか作業が止まったので、渡していない",
            "伝える前に確認が終わったか作業が止まった",
        );
        let late = (
            "渡す前に期限が過ぎたので、渡していない",
            "伝える前に期限が過ぎた",
        );
        let lost = (
            "渡ったか分からない。操作が途中まで行われた可能性がある",
            "伝わったか分からない（許可は送っていない）",
        );
        for (state, reason, (allowed, refused)) in [
            (
                "pending",
                "",
                ("Codex に渡している途中", "Codex に伝えている途中"),
            ),
            (
                "written",
                "",
                ("Codex に渡した。実行したかは別", "Codex に伝えた"),
            ),
            ("not_sent", "deadline_at_assembly", late),
            ("not_sent", "deadline_at_writer", late),
            (
                "not_sent",
                "cancel_unrepresentable",
                (stopped.0, "作業を止めることで断った"),
            ),
            (
                "not_sent",
                "decline_unrepresentable",
                (stopped.0, "作業を止めることで断った"),
            ),
            (
                "not_sent",
                "store_error",
                (
                    "Deck の記録に失敗したので、渡さずに断った",
                    "Deck の記録に失敗したので、伝えていない",
                ),
            ),
            ("not_sent", "writer_rejected", stopped),
            ("not_sent", "entry_error:stale_generation", stopped),
            ("not_sent", "", stopped),
            ("unknown", "delivery_uncertain", lost),
            ("unknown", "service_stopped", lost),
            ("something_new", "deadline_at_writer", lost),
        ] {
            let of = |answer, resolution| summary(answer, resolution, Some((state, reason)));
            assert_eq!(of(allow(), None), format!("許可（{allowed}）"), "{reason}");
            assert_eq!(of(deny(), None), format!("拒否（{refused}）"), "{reason}");
            assert_eq!(
                of(deny(), Some(AttentionResolution::Expired)),
                format!("拒否（期限切れで既定。{refused}）")
            );
        }
        // 送達のない確認（Claude）と、答える前に閉じた確認は、今までどおり。
        let superseded = Some(AttentionResolution::Superseded);
        for (answer, resolution, want) in [
            (allow(), None, "許可"),
            (deny(), None, "拒否"),
            (
                deny(),
                Some(AttentionResolution::Expired),
                "拒否（期限切れで既定）",
            ),
            (deny(), superseded, "失効（前提が変わった）"),
        ] {
            assert_eq!(summary(answer, resolution, None), want);
        }
    }

    #[test]
    fn permission_title_names_the_tool_and_shows_a_single_string_input() {
        let shown = display(permission(r#"{"command":"ls -l"}"#, None));
        assert_eq!(shown.kind_label, "権限の確認");
        assert_eq!(shown.title, "Bash の実行を許可しますか");
        assert_eq!(shown.permission_input.as_deref(), Some("ls -l"));
        assert_eq!(shown.answer_summary, None);

        for raw in [r#"{"a":"x","b":"y"}"#, r#"{"a":1}"#, "ls"] {
            let shown = display(permission(raw, None));
            assert_eq!(shown.permission_input.as_deref(), Some(raw));
        }
        let cut = Truncation {
            shown_chars: 15,
            total_bytes: 40,
        };
        let shown = display(permission(r#"{"command":"ls"}"#, Some(cut)));
        assert_eq!(
            shown.permission_input.as_deref(),
            Some(r#"{"command":"ls"}"#)
        );
    }

    fn impact_of(tool: &str, input: &str) -> Option<ActionImpact> {
        let mut item = permission(input, None);
        item.session = Some(deck_api::SessionId("s".into()));
        item.permission.as_mut().unwrap().tool_name = tool.into();
        display(item).impact
    }

    #[test]
    fn permission_impact_reads_files_commands_destinations_and_diffs() {
        let edit = impact_of(
            "Edit",
            r#"{"file_path":"src/a.rs","old_string":"a","new_string":"b"}"#,
        )
        .unwrap();
        assert_eq!(edit.files, ["src/a.rs"]);
        assert_eq!(
            edit.diffs,
            [DiffPreview {
                path: "src/a.rs".into(),
                before: "a".into(),
                after: "b".into(),
                cut: false,
                replace_all: false,
            }]
        );
        let write = impact_of("Write", r#"{"file_path":"n.md","content":"x"}"#).unwrap();
        assert_eq!(write.diffs[0].before, "", "新しく書くファイルは前がない");
        let bash = impact_of(
            "Bash",
            r#"{"command":"curl -s https://api.example.com/v1 && gh pr create"}"#,
        )
        .unwrap();
        assert_eq!(bash.destinations, ["api.example.com", "GitHub（gh）"]);
        let fetch = impact_of("WebFetch", r#"{"url":"https://docs.rs/x"}"#).unwrap();
        assert_eq!(fetch.destinations, ["docs.rs"]);
        let mcp = impact_of("mcp__slack__post", r#"{"text":"x"}"#).unwrap();
        assert_eq!(mcp.destinations, ["MCP: slack"]);
        assert_eq!(impact_of("Read", r#"{"file_path":"a"}"#), None);
        assert_eq!(impact_of("Bash", "ls"), None, "JSON でない入力は読まない");
    }

    #[test]
    fn command_destinations_read_remote_hosts_and_publishing() {
        let cases = [
            (
                "git -C ../x push origin main",
                vec!["git push（リモートのリポジトリ）"],
            ),
            ("git status", vec![]),
            (
                "ssh -p 2222 deploy@prod.example.com uptime",
                vec!["ssh: prod.example.com"],
            ),
            (
                "scp a.txt me@host1:/tmp/ && rsync -av ./dist/ host2:www/",
                vec!["scp: host1", "rsync: host2"],
            ),
            ("rsync -av ./a ./b", vec![]),
            (
                "npm publish --access public",
                vec!["npm のレジストリ（npm publish）"],
            ),
            (
                "cargo publish -p deck-api",
                vec!["crates.io（cargo publish）"],
            ),
            ("npm install", vec![]),
        ];
        for (command, expected) in cases {
            assert_eq!(command_destinations(command), expected, "{command}");
        }
    }

    #[test]
    fn multi_edit_counts_the_edits_it_leaves_out_and_shows_replace_all() {
        let edits: Vec<_> = (0..DIFF_MAX_COUNT + 2)
            .map(|n| serde_json::json!({ "old_string": format!("a{n}"), "new_string": "b", "replace_all": n == 0 }))
            .collect();
        let input = serde_json::json!({ "file_path": "a.rs", "edits": edits }).to_string();
        let shown = impact_of("MultiEdit", &input).unwrap();
        assert_eq!(shown.diffs.len(), DIFF_MAX_COUNT);
        assert_eq!(shown.more_diffs, Some(2));
        assert!(shown.diffs[0].replace_all);
        assert!(!shown.diffs[1].replace_all);
        let few = serde_json::json!({ "file_path": "a.rs", "edits": [edits[1]] }).to_string();
        assert_eq!(impact_of("MultiEdit", &few).unwrap().more_diffs, None);
        let all = r#"{"file_path":"a","old_string":"x","new_string":"y","replace_all":true}"#;
        assert!(impact_of("Edit", all).unwrap().diffs[0].replace_all);
    }

    #[test]
    fn closed_items_are_not_offered_for_editing_or_impact() {
        let mut item = permission(r#"{"command":"git push"}"#, None);
        item.session = Some(deck_api::SessionId("s".into()));
        assert!(display(item.clone()).can_edit);
        assert!(display(item.clone()).impact.is_some());
        item.status = AttentionStatus::Answered;
        let shown = display(item);
        assert!(!shown.can_edit);
        assert_eq!(shown.impact, None);
    }

    #[test]
    fn diff_previews_are_bounded() {
        let long = "行\n".repeat(100);
        let input = serde_json::json!({ "file_path": "a", "content": long }).to_string();
        let shown = impact_of("Write", &input).unwrap();
        assert!(shown.diffs[0].cut);
        assert_eq!(shown.diffs[0].after.lines().count(), DIFF_MAX_LINES);
        let wide = "あ".repeat(DIFF_MAX_CHARS + 10);
        let input = serde_json::json!({ "file_path": "a", "content": wide }).to_string();
        let shown = impact_of("Write", &input).unwrap();
        assert!(shown.diffs[0].cut);
        assert_eq!(shown.diffs[0].after.chars().count(), DIFF_MAX_CHARS);
    }

    #[test]
    fn only_asks_the_asker_can_take_and_cli_permissions_can_be_edited() {
        let mut cli = permission(r#"{"command":"ls"}"#, None);
        assert!(
            !display(cli.clone()).can_edit,
            "セッションのないものは直せない"
        );
        cli.session = Some(deck_api::SessionId("s".into()));
        assert!(display(cli.clone()).can_edit);
        cli.permission.as_mut().unwrap().truncation = Some(Truncation {
            shown_chars: 1,
            total_bytes: 9,
        });
        assert!(!display(cli).can_edit, "省いた入力は直せない");

        let mut ask = item(AttentionKind::Decision);
        assert!(!display(ask.clone()).can_edit);
        for id in ["dot-ask:c:1", "cloud-ask:t:1"] {
            ask.id = AttentionId(id.into());
            assert!(display(ask.clone()).can_edit, "{id}");
        }
        for id in ["dot-go:c1:1-2", "merge-queue-promote:p"] {
            ask.id = AttentionId(id.into());
            assert!(!display(ask.clone()).can_edit, "{id}");
        }
        let mut write = permission(r#"{"op":"create_issue","title":"t","body":"b"}"#, None);
        write.id = AttentionId("dot-write:1".into());
        assert!(display(write.clone()).can_edit);
        write.permission.as_mut().unwrap().input_preview = r#"{"op":"enqueue_pr","pr":{}}"#.into();
        assert!(!display(write).can_edit, "直せる文のない書き込み");
    }

    #[test]
    fn dot_write_approval_is_titled_by_its_ask_and_is_never_remembered() {
        let mut item = permission("{}", None);
        assert!(display(item.clone()).can_remember);
        item.id = AttentionId("dot-write:1".into());
        let shown = display(item);
        assert_eq!(shown.title, "どれにするか");
        assert!(!shown.can_remember);
        assert!(!display(super::tests::item(AttentionKind::Decision)).can_remember);
    }

    #[test]
    fn recommendation_counts_the_other_options() {
        let mut item = item(AttentionKind::Decision);
        assert_eq!(display(item.clone()).recommendation, None);
        item.recommended = Some(1);
        assert_eq!(
            display(item.clone()).recommendation.as_deref(),
            Some("推奨：B（ほか1案）")
        );
        assert_eq!(display(item.clone()).title, "どれにするか");
        item.options = vec!["A".into()];
        item.recommended = Some(0);
        assert_eq!(display(item).recommendation.as_deref(), Some("推奨：A"));
    }

    #[test]
    fn only_single_choice_decisions_and_questions_answer_in_one_tap() {
        let mut item = item(AttentionKind::Decision);
        item.multi_select = false;
        assert!(display(item.clone()).one_tap);
        let mut question = item.clone();
        question.kind = AttentionKind::Question;
        assert!(display(question.clone()).one_tap);
        question.options.clear();
        assert!(!display(question).one_tap, "選択肢のない質問は文章で答える");
        let mut multi = item.clone();
        multi.multi_select = true;
        assert!(!display(multi).one_tap);
        for kind in [AttentionKind::ReviewRequest, AttentionKind::Blocked] {
            let mut other = item.clone();
            other.kind = kind;
            assert!(!display(other).one_tap, "{kind:?}");
        }
        // 「使っていいよ」の頼み（2択の決めてほしいこと）は、以後の許しを与えるので確かめてから送る。
        for id in ["dot-go:c1:1-2", "dot-write:1", "merge-queue-promote:p"] {
            let mut special = item.clone();
            special.id = AttentionId(id.into());
            assert!(!display(special).one_tap, "{id}");
        }
        let mut with_permission = permission("{}", None);
        assert!(!display(with_permission.clone()).one_tap);
        with_permission.kind = AttentionKind::Decision;
        with_permission.options = vec!["A".into(), "B".into()];
        with_permission.multi_select = false;
        assert!(
            !display(with_permission).one_tap,
            "権限の中身を持つものは除く"
        );
    }

    #[test]
    fn answer_summary_of_closed_items() {
        let summary = |status, answer| {
            let mut item = item(AttentionKind::Decision);
            item.status = status;
            item.answer = answer;
            display(item).answer_summary.unwrap()
        };
        let answered = |answer| summary(AttentionStatus::Answered, Some(answer));
        assert_eq!(
            answered(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 1],
                edits: None,
                reason: None,
            })),
            "A、B"
        );
        assert_eq!(
            answered(AttentionAnswer::Text(TextAnswer { text: "x".into() })),
            "x"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer {
                remember: true,
                edited_input: None,
                edited_risk: None,
            })),
            "許可（以後も）"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            })),
            "許可"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: Some("{}".into()),
                edited_risk: None,
            })),
            "許可（修正して）"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: Some("{}".into()),
                edited_risk: Some(deck_api::RiskTier::Read),
            })),
            "許可（修正して・読み取り）"
        );
        assert_eq!(
            answered(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0],
                edits: Some(format!("{}\n2行目", "直".repeat(70))),
                reason: None,
            })),
            format!("A（修正：{}…）", "直".repeat(60))
        );
        assert_eq!(
            answered(AttentionAnswer::Deny(DenyAnswer {
                message: String::new()
            })),
            "拒否"
        );
        assert_eq!(
            answered(AttentionAnswer::Deny(DenyAnswer {
                message: "別の方法で".into()
            })),
            "拒否：別の方法で"
        );
        assert_eq!(
            summary(
                AttentionStatus::Dismissed,
                Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
            ),
            "取り下げ"
        );
        assert_eq!(summary(AttentionStatus::Dismissed, None), "取り下げ");
        assert_eq!(summary(AttentionStatus::Answered, None), "回答済み");
    }

    #[test]
    fn answer_summary_tells_expired_and_superseded_apart() {
        let mut item = item(AttentionKind::Decision);
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }));
        item.resolution = Some(AttentionResolution::Expired);
        assert_eq!(
            display(item.clone()).answer_summary.as_deref(),
            Some("B（期限切れで既定）")
        );
        item.status = AttentionStatus::Dismissed;
        item.answer = Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }));
        item.resolution = Some(AttentionResolution::Superseded);
        assert_eq!(
            display(item.clone()).answer_summary.as_deref(),
            Some("失効（前提が変わった）")
        );
        // Deck が理由を残して閉じたものは、その理由を出す（#798）。
        let mut because = |reason: &str| {
            item.answer = Some(AttentionAnswer::Dismiss(DismissAnswer {
                reason: Some(reason.into()),
            }));
            display(item.clone()).answer_summary.unwrap()
        };
        assert_eq!(because(SUPERSEDED_REASON), "失効（前提が変わった）");
        assert_eq!(because("止まりが解けた"), "失効（止まりが解けた）");
    }

    #[test]
    fn answer_summary_tells_policy_answers_apart() {
        let mut item = permission("{}", None);
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        }));
        item.risk = Some(deck_api::RiskTier::Read);
        item.by_policy = Some(true);
        assert_eq!(
            display(item.clone()).answer_summary.as_deref(),
            Some("許可（自動・読み取り）")
        );
        item.answer = Some(AttentionAnswer::Deny(DenyAnswer {
            message: "断る".into(),
        }));
        assert_eq!(
            display(item).answer_summary.as_deref(),
            Some("拒否（自動・読み取り）")
        );
    }

    fn ask(kind: AttentionKind) -> AttentionItem {
        let mut item = item(kind);
        item.id = AttentionId("dot-ask:p:20261201T000000Z".into());
        item.multi_select = false;
        item.recommended = Some(0);
        item.premise = Some("branch=main".into());
        item
    }

    #[test]
    fn complete_packet_has_no_gaps() {
        let item = ask(AttentionKind::Decision);
        assert!(packet_gaps(&item).is_empty());
        assert!(display(item).missing.is_empty());
    }

    #[test]
    fn missing_recommendation_and_premise_are_marked() {
        let mut item = ask(AttentionKind::Decision);
        item.recommended = None;
        item.premise = Some("  ".into());
        assert_eq!(
            display(item).missing,
            vec![PacketGap::Recommendation, PacketGap::Premise]
        );
    }

    #[test]
    fn recommendation_out_of_range_counts_as_missing() {
        let mut item = ask(AttentionKind::Decision);
        item.recommended = Some(5);
        assert_eq!(packet_gaps(&item), vec![PacketGap::Recommendation]);
    }

    #[test]
    fn decision_with_one_option_lacks_options() {
        let mut item = ask(AttentionKind::Decision);
        item.options = vec!["A".into()];
        assert_eq!(packet_gaps(&item), vec![PacketGap::Options]);
    }

    #[test]
    fn free_text_question_needs_only_premise() {
        let mut item = ask(AttentionKind::Question);
        item.options = Vec::new();
        item.recommended = None;
        assert!(packet_gaps(&item).is_empty());
        item.premise = None;
        assert_eq!(packet_gaps(&item), vec![PacketGap::Premise]);
    }

    #[test]
    fn irreversible_without_deadline_lacks_deadline() {
        let mut item = ask(AttentionKind::Decision);
        item.risk = Some(RiskTier::Irreversible);
        assert_eq!(packet_gaps(&item), vec![PacketGap::Deadline]);
        item.deadline = Some(Timestamp::from_unix_secs(3600).unwrap());
        assert!(packet_gaps(&item).is_empty());
        item.risk = Some(RiskTier::ReversibleWrite);
        item.deadline = None;
        assert!(packet_gaps(&item).is_empty());
    }

    #[test]
    fn cloud_asks_are_checked_too() {
        let mut item = ask(AttentionKind::Decision);
        item.id = AttentionId("cloud-ask:t:1".into());
        item.premise = None;
        assert_eq!(packet_gaps(&item), vec![PacketGap::Premise]);
    }

    #[test]
    fn deck_built_decisions_are_not_checked() {
        let mut item = ask(AttentionKind::Decision);
        item.premise = None;
        item.recommended = None;
        for id in ["dot-go:p:1", "restart-perm:s", "a"] {
            item.id = AttentionId(id.into());
            assert!(packet_gaps(&item).is_empty(), "{id}");
        }
    }

    #[test]
    fn closed_asks_carry_no_marks() {
        let mut item = ask(AttentionKind::Decision);
        item.premise = None;
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        }));
        assert!(display(item.clone()).missing.is_empty());
        assert_eq!(packet_gaps(&item), vec![PacketGap::Premise]);
    }
}
