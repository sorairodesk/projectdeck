//! 秘密らしい文字列を見つけて伏字にする（#228）。
//!
//! - 見つけ方は gitleaks の規則と同じ考えで、決まった先頭の文字（`ghp_` など）で探し、続く文字の種類と
//!   長さで確かめる。正規表現は使わない。新しい形は [`SECRETS`] に足す。
//! - 見つけた値はまるごと `[伏字: <種類>]` に置き換える。原本はどこにも残さない。
//! - 何を伏せたかは [`Found`] で種類と件数だけを返す（値は返さない）。呼んだ側が journal に出す。
//! - セッションの出力は、保存して配る前（[`redact_events`]）と、画面に返す前（[`redact_message`]。
//!   Claude Code の会話の記録から読んだ発言もここを通る）の2か所で伏せる。
//!
//! 秘密鍵は、頭の行（ダッシュ5つ・BEGIN・… PRIVATE KEY・ダッシュ5つ）から終わりの行までを伏せる。
//! 終わりの行がなければ、文の終わりまでを伏せる。
//!
//! 途中経過は届いた分ずつ伏せるので、2つの途中経過にまたがる値は伏せられない（#617）。いまは数える
//! だけで、[`DeltaTails`] がセッションごとに直前の途中経過の末尾を持ち、つなげたときにだけ見つかる
//! 形の種類と件数を journal に出す（値は出さない）。次の途中経過の頭を伏せるかは、数がたまってから
//! 決める。

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use deck_api::{
    AttentionItem, ContentBlock, ConversationMessage, DeckEvent, DiffFile, DiffLineKind, SessionId,
    TraceSpan, TurnId,
};

/// 秘密の形の1つ。
struct Secret {
    name: &'static str,
    prefix: &'static str,
    /// 先頭の文字のあとに、少なくともこれだけ続けば秘密とみなす。
    min: usize,
    chars: fn(char) -> bool,
}

fn alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn alnum_underscore(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn token_chars(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn upper_digit(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

/// 探す秘密の形の表。新しい形はここに足す。セッションの出力の伏字と、merge 前の検査の両方がこの表を使う。
const SECRETS: [Secret; 9] = [
    Secret {
        name: "GitHub のトークン",
        prefix: "ghp_",
        min: 36,
        chars: alnum,
    },
    Secret {
        name: "GitHub のトークン",
        prefix: "gho_",
        min: 36,
        chars: alnum,
    },
    Secret {
        name: "GitHub のトークン",
        prefix: "ghu_",
        min: 36,
        chars: alnum,
    },
    Secret {
        name: "GitHub のトークン",
        prefix: "ghs_",
        min: 36,
        chars: alnum,
    },
    Secret {
        name: "GitHub のトークン",
        prefix: "github_pat_",
        min: 22,
        chars: alnum_underscore,
    },
    Secret {
        name: "Anthropic の API キー",
        prefix: "sk-ant-",
        min: 20,
        chars: token_chars,
    },
    Secret {
        name: "AWS のアクセスキー",
        prefix: "AKIA",
        min: 16,
        chars: upper_digit,
    },
    Secret {
        name: "Slack のトークン",
        prefix: "xoxb-",
        min: 10,
        chars: token_chars,
    },
    Secret {
        name: "Slack のトークン",
        prefix: "xoxp-",
        min: 10,
        chars: token_chars,
    },
];

/// 秘密鍵の頭と終わり。この表で自分を見つけないよう、分けて持つ。
const KEY_DASHES: &str = "-----";
const KEY_BEGIN: &str = "BEGIN";
const KEY_END_WORD: &str = "END";
const KEY_KIND: &str = "PRIVATE KEY";
const PRIVATE_KEY: &str = "秘密鍵";

/// 伏せたものの種類ごとの件数。値は持たない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Found(BTreeMap<&'static str, u32>);

impl Found {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn add(&mut self, kind: &'static str) {
        *self.0.entry(kind).or_default() += 1;
    }

    pub(crate) fn merge(&mut self, other: Found) {
        for (kind, count) in other.0 {
            *self.0.entry(kind).or_default() += count;
        }
    }
}

/// 「GitHub のトークン 2 件、秘密鍵 1 件」の形。journal に出す。
impl std::fmt::Display for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (kind, count)) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("、")?;
            }
            write!(f, "{kind} {count} 件")?;
        }
        Ok(())
    }
}

fn mask(kind: &str) -> String {
    format!("[伏字: {kind}]")
}

fn key_header(text: &str, from: usize) -> Option<usize> {
    let begin = format!("{KEY_DASHES}{KEY_BEGIN}");
    let mut search = from;
    while let Some(found) = text[search..].find(&begin) {
        let at = search + found;
        let line_end = text[at..].find('\n').map_or(text.len(), |end| at + end);
        if text[at..line_end].contains(&format!("{KEY_KIND}{KEY_DASHES}")) {
            return Some(at);
        }
        search = at + begin.len();
    }
    None
}

/// 秘密鍵の範囲。終わりの行がなければ文の終わりまで。
fn key_ranges(text: &str) -> Vec<Range<usize>> {
    let end_mark = format!("{KEY_DASHES}{KEY_END_WORD}");
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = key_header(text, from) {
        let after_header = text[at..]
            .find(&format!("{KEY_KIND}{KEY_DASHES}"))
            .map_or(text.len(), |found| {
                at + found + KEY_KIND.len() + KEY_DASHES.len()
            });
        let end = text[after_header..]
            .find(&end_mark)
            .and_then(|found| {
                let end_at = after_header + found;
                let close = format!("{KEY_KIND}{KEY_DASHES}");
                text[end_at..]
                    .find(&close)
                    .map(|close_at| end_at + close_at + close.len())
            })
            .unwrap_or(text.len());
        ranges.push(at..end);
        from = end;
    }
    ranges
}

/// トークンの形の範囲と種類。
fn token_ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut ranges = Vec::new();
    for secret in &SECRETS {
        for (at, _) in text.match_indices(secret.prefix) {
            let before = text[..at].chars().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric()) {
                continue;
            }
            let start = at + secret.prefix.len();
            // 続く文字は ASCII だけなので、文字数とバイト数は同じ。
            let run = text[start..]
                .chars()
                .take_while(|c| (secret.chars)(*c))
                .count();
            if run >= secret.min {
                ranges.push((at..start + run, secret.name));
            }
        }
    }
    ranges
}

/// 文の中に秘密の形があれば、その種類を返す（値は返さない）。秘密鍵を先に見て、なければ表の順に見る。
/// merge 前の検査（`service/merge_queue/prechecks.rs`）もこの表で見る。
pub(crate) fn kind_in(text: &str) -> Option<&'static str> {
    if key_header(text, 0).is_some() {
        return Some(PRIVATE_KEY);
    }
    token_ranges(text).first().map(|(_, kind)| *kind)
}

/// 文の中の秘密を伏字にする。何も見つからなければ `None`（文はそのまま使える）。
pub(crate) fn redact(text: &str) -> Option<(String, Found)> {
    let mut ranges: Vec<(Range<usize>, &'static str)> = key_ranges(text)
        .into_iter()
        .map(|range| (range, PRIVATE_KEY))
        .collect();
    ranges.extend(token_ranges(text));
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    let mut found = Found::default();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (range, kind) in ranges {
        // 秘密鍵の中のトークンの形など、前の範囲に含まれるものは数えない。
        if range.start < done {
            continue;
        }
        out.push_str(&text[done..range.start]);
        out.push_str(&mask(kind));
        found.add(kind);
        done = range.end;
    }
    out.push_str(&text[done..]);
    Some((out, found))
}

/// 文を伏字にした写し。何もなければそのままの写し。
pub(crate) fn redacted(text: &str) -> String {
    redact(text).map_or_else(|| text.to_string(), |(redacted, _)| redacted)
}

/// 文を伏字にして、伏せたものを `found` に足す。
pub(crate) fn redact_in_place(text: &mut String, found: &mut Found) {
    if let Some((redacted, hit)) = redact(text) {
        *text = redacted;
        found.merge(hit);
    }
}

/// 変更（diff）のファイルの行を伏字にする。秘密鍵は複数の行にまたがるので、頭の行から終わりの行まで
/// （同じファイルの、足した行どうし・消した行どうし・前後の行どうし）を伏せる。
pub(crate) fn redact_diff(files: &mut [DiffFile]) -> Found {
    let mut found = Found::default();
    for file in files {
        // 種類ごとに、秘密鍵の中にいるか。
        let mut inside: Vec<DiffLineKind> = Vec::new();
        let end_mark = format!("{KEY_DASHES}{KEY_END_WORD}");
        for hunk in &mut file.hunks {
            for line in &mut hunk.lines {
                if inside.contains(&line.kind) {
                    let closes = line.text.contains(&end_mark);
                    line.text = mask(PRIVATE_KEY);
                    if closes {
                        inside.retain(|kind| *kind != line.kind);
                    }
                    continue;
                }
                let opens = key_header(&line.text, 0).is_some() && !line.text.contains(&end_mark);
                redact_in_place(&mut line.text, &mut found);
                if opens {
                    inside.push(line.kind);
                }
            }
        }
    }
    found
}

/// 発言の本文（文・ツールの入力・ツールの結果）を伏字にする。添付と省いた区切りには文がない。
pub(crate) fn redact_message(message: &mut ConversationMessage) -> Found {
    let mut found = Found::default();
    for block in &mut message.blocks {
        match block {
            ContentBlock::Text(text) => redact_in_place(&mut text.text, &mut found),
            ContentBlock::ToolUse(tool) => redact_in_place(&mut tool.input_preview, &mut found),
            ContentBlock::ToolResult(result) => redact_in_place(&mut result.preview, &mut found),
            ContentBlock::Attachment(_) | ContentBlock::Omitted(_) => {}
        }
    }
    found
}

/// 秘密鍵の頭の行の長さの上限（`-----BEGIN OPENSSH PRIVATE KEY-----` などが収まる長さ）。
const KEY_HEADER_MAX: usize = 64;

/// 途中経過の末尾として持つ文字数。秘密の形のうちいちばん長いもの（トークンの先頭の文字と最低の長さ、
/// 秘密鍵の頭の行）ぶん。
fn tail_chars() -> usize {
    SECRETS
        .iter()
        .map(|secret| secret.prefix.len() + secret.min)
        .max()
        .unwrap_or(0)
        .max(KEY_HEADER_MAX)
}

/// 文の終わりの `chars` 文字。
fn last_chars(text: &str, chars: usize) -> &str {
    let start = text
        .char_indices()
        .rev()
        .nth(chars.saturating_sub(1))
        .map_or(0, |(at, _)| at);
    if chars == 0 { "" } else { &text[start..] }
}

/// 文の頭の `chars` 文字。
fn first_chars(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(at, _)| &text[..at])
}

/// `tail`（前の途中経過の末尾）と `head`（次の途中経過の頭）をつないだときにだけ見つかる秘密の形。
/// `tail` の中だけで見つかる形は、前の途中経過で伏せて数えたので数えない。`head` の中だけの形は、
/// 次の途中経過で伏せて数える。
fn across(tail: &str, head: &str) -> Found {
    let mut found = Found::default();
    if tail.is_empty() || head.is_empty() {
        return found;
    }
    let joined = format!("{tail}{head}");
    let cut = tail.len();
    let in_tail: Vec<usize> = token_ranges(tail)
        .into_iter()
        .map(|(range, _)| range.start)
        .collect();
    for (range, kind) in token_ranges(&joined) {
        if range.start < cut && range.end > cut && !in_tail.contains(&range.start) {
            found.add(kind);
        }
    }
    let close = format!("{KEY_KIND}{KEY_DASHES}");
    let mut from = 0;
    while let Some(at) = key_header(&joined, from) {
        let header_end = joined[at..]
            .find(&close)
            .map_or(joined.len(), |found| at + found + close.len());
        if at < cut && header_end > cut && key_header(tail, at) != Some(at) {
            found.add(PRIVATE_KEY);
        }
        from = at + KEY_DASHES.len();
    }
    found
}

/// セッションごとの、直前の途中経過の末尾（伏せる前の文）。同じターンの続きの途中経過とだけつなぐ。
/// 発言（`MessageAppended`）が届いたら、そのセッションの分を捨てる。
#[derive(Debug, Default)]
pub(crate) struct DeltaTails(HashMap<SessionId, (Option<TurnId>, String)>);

impl DeltaTails {
    /// 次の途中経過 `text`（伏せる前）を見て、前の末尾とつないだときにだけ見つかる形を返し、末尾を
    /// 持ち替える。
    fn next(&mut self, session: &SessionId, turn: &Option<TurnId>, text: &str) -> Found {
        let chars = tail_chars();
        let (found, kept) = match self.0.get(session) {
            Some((last_turn, tail)) if last_turn == turn => (
                across(tail, first_chars(text, chars)),
                last_chars(&format!("{tail}{text}"), chars).to_string(),
            ),
            _ => (Found::default(), last_chars(text, chars).to_string()),
        };
        self.0.insert(session.clone(), (turn.clone(), kept));
        found
    }

    fn forget(&mut self, session: &SessionId) {
        self.0.remove(session);
    }
}

/// エージェントの出来事（発言と途中経過）を、保存して配る前に伏字にする。伏せたら、セッションと
/// 種類と件数だけを journal に出す（値は出さない）。
///
/// 途中経過（`MessageDelta`）は届いた分ずつ伏せるので、値が2つの途中経過にまたがると伏せられない。
/// そのターンの発言が届けば、画面は途中経過を発言（伏せたもの）に置き換える。またがったものは
/// `tails` で見つけて、種類と件数だけを journal に出す（#617）。
pub(crate) fn redact_events(events: &mut [DeckEvent], tails: &mut DeltaTails) {
    for event in events {
        let (session, found, what) = match event {
            DeckEvent::MessageAppended(message) => {
                tails.forget(&message.session);
                let found = redact_message(message);
                (&message.session, found, "発言")
            }
            DeckEvent::MessageDelta(delta) => {
                let across = tails.next(&delta.session, &delta.turn_id, &delta.text);
                if !across.is_empty() {
                    eprintln!(
                        "deck-service: セッション {} の2つの途中経過の境目に秘密の形の文字列があった（伏せていない、{across}）",
                        delta.session.0
                    );
                }
                let mut found = Found::default();
                redact_in_place(&mut delta.text, &mut found);
                (&delta.session, found, "途中経過")
            }
            _ => continue,
        };
        if !found.is_empty() {
            eprintln!(
                "deck-service: セッション {} の{what}に秘密の形の文字列があったので、保存する前に伏せた（{found}）",
                session.0
            );
        }
    }
}

/// 判断待ちを、画面と出来事に出す前に伏字にする。保存したものはそのまま（許可したときに元の入力で
/// 動かすため）。伏せたら、入力を直して許可する（`can_edit`）を外す。伏せた文から直すと、伏字が
/// そのまま入力になるため。選択肢は添字で答えるので、伏せても答えは変わらない。
pub(crate) fn redact_attention(item: &mut AttentionItem) -> Found {
    let mut found = Found::default();
    redact_in_place(&mut item.ask, &mut found);
    item.options
        .iter_mut()
        .for_each(|option| redact_in_place(option, &mut found));
    if let Some(premise) = &mut item.premise {
        redact_in_place(premise, &mut found);
    }
    if let Some(permission) = &mut item.permission {
        redact_in_place(&mut permission.input_preview, &mut found);
    }
    if let Some(how) = item.reversal.as_mut().and_then(|plan| plan.how.as_mut()) {
        redact_in_place(how, &mut found);
    }
    if let Some(display) = &mut item.display {
        redact_in_place(&mut display.title, &mut found);
        for text in [
            &mut display.recommendation,
            &mut display.permission_input,
            &mut display.answer_summary,
        ]
        .into_iter()
        .flatten()
        {
            redact_in_place(text, &mut found);
        }
        if let Some(impact) = &mut display.impact {
            for text in impact
                .files
                .iter_mut()
                .chain(&mut impact.commands)
                .chain(&mut impact.destinations)
            {
                redact_in_place(text, &mut found);
            }
            for diff in &mut impact.diffs {
                redact_in_place(&mut diff.path, &mut found);
                redact_in_place(&mut diff.before, &mut found);
                redact_in_place(&mut diff.after, &mut found);
            }
        }
        if !found.is_empty() {
            display.can_edit = false;
        }
    }
    found
}

/// 実行の記録のスパン（名前と失敗の説明）を、保存する前に伏字にする。
pub(crate) fn redact_spans(spans: &mut [TraceSpan]) -> Found {
    let mut found = Found::default();
    for span in spans {
        redact_in_place(&mut span.name, &mut found);
        if let Some(error) = &mut span.error {
            redact_in_place(error, &mut found);
        }
        if let Some(class) = span.detail.as_mut().and_then(|d| d.error_class.as_mut()) {
            redact_in_place(class, &mut found);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use deck_api::{
        DiffFileStatus, DiffHunk, DiffLine, MessageDelta, MessageRole, SessionId, TextBlock,
        Timestamp, ToolResultBlock,
    };

    use super::*;

    /// テストの偽の値は、マージキューの差し戻しに掛からないよう実行時に組み立てる。
    fn github_token() -> String {
        format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
    }

    fn key(body: &[&str]) -> String {
        let mut lines = vec![format!(
            "{KEY_DASHES}{KEY_BEGIN} RSA {KEY_KIND}{KEY_DASHES}"
        )];
        lines.extend(body.iter().map(|line| line.to_string()));
        lines.push(format!(
            "{KEY_DASHES}{KEY_END_WORD} RSA {KEY_KIND}{KEY_DASHES}"
        ));
        lines.join("\n")
    }

    #[test]
    fn attention_text_is_hidden_and_cannot_be_edited_from_the_hidden_copy() {
        let token = github_token();
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": "a1",
            "kind": "permission",
            "status": "open",
            "ask": format!("実行してよいか {token}"),
            "options": [format!("はい {token}"), "いいえ"],
            "premise": format!("前提 {token}"),
            "permission": {
                "request_id": "r1",
                "tool_name": "Bash",
                "input_preview": format!("{{\"command\":\"export T={token}\"}}")
            },
            "created_at": "2026-12-14T00:00:00Z"
        }))
        .unwrap();
        crate::attention::decorate(&mut item);
        let json = serde_json::to_string(&item).unwrap();
        assert!(!json.contains(&token), "どこにも元の値が出ない: {json}");
        assert!(item.ask.contains("[伏字: GitHub のトークン]"));
        assert_eq!(
            item.options[1], "いいえ",
            "伏せるものがない選択肢はそのまま"
        );
        assert!(
            !item.display.unwrap().can_edit,
            "伏せた入力からは直させない"
        );
    }

    #[test]
    fn span_names_and_errors_are_hidden() {
        let token = github_token();
        let mut spans: Vec<TraceSpan> = vec![
            serde_json::from_value(serde_json::json!({
                "session": "s1",
                "span_id": "t1",
                "kind": "tool",
                "name": format!("mcp__x__{token}"),
                "status": "error",
                "started_at": "2026-12-14T00:00:00Z",
                "started_ms": 0,
                "error": format!("認証に失敗 {token}"),
                "detail": { "error_class": "ShellError" }
            }))
            .unwrap(),
        ];
        let found = redact_spans(&mut spans);
        assert_eq!(found.to_string(), "GitHub のトークン 2 件");
        assert_eq!(
            spans[0].error.as_deref(),
            Some("認証に失敗 [伏字: GitHub のトークン]")
        );
        assert_eq!(spans[0].name, "mcp__x__[伏字: GitHub のトークン]");
        assert_eq!(
            spans[0].detail.as_ref().unwrap().error_class.as_deref(),
            Some("ShellError")
        );
    }

    #[test]
    fn kind_in_names_the_first_shape_without_the_value() {
        assert_eq!(
            kind_in(&format!("x={}", github_token())),
            Some("GitHub のトークン")
        );
        assert_eq!(
            kind_in(&key(&["abc"])),
            Some(PRIVATE_KEY),
            "秘密鍵を先に見る"
        );
        assert_eq!(kind_in("ghp_short"), None, "短いものは違う");
        assert_eq!(
            kind_in(&format!("x{}", github_token())),
            None,
            "前が英数字なら違う"
        );
    }

    #[test]
    fn tokens_are_replaced_whole_and_counted_without_their_value() {
        let token = github_token();
        let aws = format!("{}{}", "AKIA", "ABCDEFGHIJKLMNOP");
        let text = format!("export GH_TOKEN={token}\naws={aws} と {token}");
        let (redacted, found) = redact(&text).unwrap();
        assert_eq!(
            redacted,
            "export GH_TOKEN=[伏字: GitHub のトークン]\naws=[伏字: AWS のアクセスキー] と [伏字: GitHub のトークン]"
        );
        assert_eq!(
            found.to_string(),
            "AWS のアクセスキー 1 件、GitHub のトークン 2 件"
        );
        assert!(!format!("{found:?}").contains(&token), "値は持たない");
    }

    #[test]
    fn short_or_embedded_lookalikes_are_left_as_they_are() {
        assert_eq!(redact("ghp_short と書いた"), None);
        assert_eq!(redact(&format!("x{}", github_token())), None, "前が英数字");
        assert_eq!(redact("日本語だけの文"), None);
    }

    #[test]
    fn a_private_key_is_hidden_from_its_header_to_its_footer() {
        let text = format!("前\n{}\n後", key(&["MIIEowIBAAKCAQEA", "abcdef"]));
        let (redacted, found) = redact(&text).unwrap();
        assert_eq!(redacted, "前\n[伏字: 秘密鍵]\n後");
        assert_eq!(found.to_string(), "秘密鍵 1 件");
        let open = format!("{KEY_DASHES}{KEY_BEGIN} {KEY_KIND}{KEY_DASHES}\nMIIE");
        assert_eq!(
            redact(&open).unwrap().0,
            "[伏字: 秘密鍵]",
            "終わりがなければ最後まで"
        );
    }

    fn line(kind: DiffLineKind, text: &str) -> DiffLine {
        DiffLine {
            kind,
            old_line: None,
            new_line: None,
            text: text.into(),
            cut: false,
            cr: false,
        }
    }

    #[test]
    fn diff_lines_inside_a_key_are_hidden_and_other_lines_are_kept() {
        let key = key(&["MIIEowIBAAKCAQEA", "abcdef"]);
        let mut lines: Vec<DiffLine> = key
            .lines()
            .map(|text| line(DiffLineKind::Added, text))
            .collect();
        lines.insert(0, line(DiffLineKind::Context, "fn main() {}"));
        lines.push(line(
            DiffLineKind::Removed,
            &format!("token = \"{}\"", github_token()),
        ));
        lines.push(line(DiffLineKind::Added, "ふつうの行"));
        let mut files = vec![DiffFile {
            path: "a.txt".into(),
            old_path: None,
            status: DiffFileStatus::Modified,
            binary: false,
            additions: 5,
            deletions: 1,
            hunks: vec![DiffHunk {
                header: "@@".into(),
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 1,
                lines,
            }],
            truncated: false,
        }];
        let found = redact_diff(&mut files);
        let texts: Vec<&str> = files[0].hunks[0]
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(
            texts,
            [
                "fn main() {}",
                "[伏字: 秘密鍵]",
                "[伏字: 秘密鍵]",
                "[伏字: 秘密鍵]",
                "[伏字: 秘密鍵]",
                "token = \"[伏字: GitHub のトークン]\"",
                "ふつうの行",
            ]
        );
        assert_eq!(found.to_string(), "GitHub のトークン 1 件、秘密鍵 1 件");
    }

    #[test]
    fn message_blocks_and_deltas_are_hidden_before_they_are_kept() {
        let token = github_token();
        let session = SessionId("s1".into());
        let message = ConversationMessage {
            session: session.clone(),
            seq: 1,
            role: MessageRole::Assistant,
            blocks: vec![
                ContentBlock::Text(TextBlock {
                    text: format!("鍵は {token} です"),
                }),
                ContentBlock::ToolResult(ToolResultBlock {
                    block_id: deck_api::BlockId("b1".into()),
                    tool_use_id: "t1".into(),
                    is_error: false,
                    preview: format!("GH_TOKEN={token}"),
                    truncation: None,
                }),
            ],
            at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
            attachments: Vec::new(),
        };
        let mut events = vec![
            DeckEvent::MessageAppended(message),
            DeckEvent::MessageDelta(MessageDelta {
                session,
                turn_id: None,
                text: format!("{token} を使う"),
            }),
        ];
        redact_events(&mut events, &mut DeltaTails::default());
        let text = serde_json::to_string(&events).unwrap();
        assert!(!text.contains(&token), "値は残らない: {text}");
        assert_eq!(text.matches("[伏字: GitHub のトークン]").count(), 3);
    }

    fn delta(session: &str, turn: &str, text: &str) -> DeckEvent {
        DeckEvent::MessageDelta(MessageDelta {
            session: SessionId(session.into()),
            turn_id: Some(TurnId(turn.into())),
            text: text.into(),
        })
    }

    /// 2つの途中経過にまたがる形は、つないだときにだけ数える（#617）。
    #[test]
    fn a_secret_split_across_two_deltas_is_counted() {
        let token = github_token();
        let (left, right) = token.split_at(10);
        let mut tails = DeltaTails::default();
        let s = SessionId("s1".into());
        let t = Some(TurnId("t1".into()));
        assert!(tails.next(&s, &t, &format!("鍵は {left}")).is_empty());
        let found = tails.next(&s, &t, &format!("{right} です"));
        assert_eq!(found.to_string(), "GitHub のトークン 1 件");

        // 秘密鍵の頭の行がまたがるとき。
        let header = format!("{KEY_DASHES}{KEY_BEGIN} RSA {KEY_KIND}{KEY_DASHES}");
        let (left, right) = header.split_at(14);
        let mut tails = DeltaTails::default();
        tails.next(&s, &t, &format!("見て\n{left}"));
        let found = tails.next(&s, &t, &format!("{right}\nMIIE"));
        assert_eq!(found.to_string(), "秘密鍵 1 件");
    }

    /// 3つ以上の短い途中経過に分かれても、そろったところで1回だけ数える。
    #[test]
    fn a_secret_split_across_many_short_deltas_is_counted_once() {
        let token = github_token();
        let mut tails = DeltaTails::default();
        let s = SessionId("s1".into());
        let t = Some(TurnId("t1".into()));
        let mut total = Found::default();
        for piece in token.as_bytes().chunks(5) {
            total.merge(tails.next(&s, &t, std::str::from_utf8(piece).unwrap()));
        }
        total.merge(tails.next(&s, &t, " おわり"));
        assert_eq!(total.to_string(), "GitHub のトークン 1 件");
    }

    /// 片方の途中経過の中だけにある形（そこで伏せて数える）、別のターン、別のセッションはつながない。
    #[test]
    fn only_a_secret_found_by_joining_is_counted() {
        let token = github_token();
        let s = SessionId("s1".into());
        let t = Some(TurnId("t1".into()));
        let mut tails = DeltaTails::default();
        tails.next(&s, &t, &format!("鍵は {token}"));
        assert!(
            tails.next(&s, &t, "abc です").is_empty(),
            "前の途中経過の中だけ"
        );
        assert!(
            tails.next(&s, &t, &format!(" {token}")).is_empty(),
            "次の途中経過の中だけ"
        );

        let (left, right) = token.split_at(10);
        let mut tails = DeltaTails::default();
        tails.next(&s, &t, left);
        assert!(
            tails.next(&s, &Some(TurnId("t2".into())), right).is_empty(),
            "別のターン"
        );
        let mut tails = DeltaTails::default();
        tails.next(&s, &t, left);
        assert!(
            tails.next(&SessionId("s2".into()), &t, right).is_empty(),
            "別のセッション"
        );
        assert!(across("", right).is_empty());
    }

    /// redact_events は途中経過の末尾を持ち、発言が届いたら捨てる。伏せ方は変えない。
    #[test]
    fn redact_events_keeps_tails_per_session_and_forgets_them_on_a_message() {
        let token = github_token();
        let (left, right) = token.split_at(10);
        let mut tails = DeltaTails::default();
        let mut first = vec![delta("s1", "t1", left)];
        redact_events(&mut first, &mut tails);
        assert!(tails.0.contains_key(&SessionId("s1".into())));
        let mut second = vec![delta("s1", "t1", right)];
        redact_events(&mut second, &mut tails);
        // またがった値は、今回は伏せない（数えるだけ）。
        let text = serde_json::to_string(&second).unwrap();
        assert!(text.contains(right), "{text}");
        assert!(!tails.0[&SessionId("s1".into())].1.is_empty());

        let message = ConversationMessage {
            session: SessionId("s1".into()),
            seq: 1,
            role: MessageRole::Assistant,
            blocks: Vec::new(),
            at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
            attachments: Vec::new(),
        };
        redact_events(&mut [DeckEvent::MessageAppended(message)], &mut tails);
        assert!(tails.0.is_empty());
    }

    #[test]
    fn the_tail_is_as_long_as_the_longest_shape_and_cut_on_char_boundaries() {
        assert_eq!(tail_chars(), KEY_HEADER_MAX.max(4 + 36));
        assert_eq!(last_chars("あいうえお", 2), "えお");
        assert_eq!(last_chars("あい", 5), "あい");
        assert_eq!(last_chars("あい", 0), "");
        assert_eq!(first_chars("あいうえお", 2), "あい");
        assert_eq!(first_chars("あい", 5), "あい");
    }
}
