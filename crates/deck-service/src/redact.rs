//! 秘密らしい文字列と個人情報の形を見つけて伏字にする（#228）。
//!
//! - 秘密の見つけ方は gitleaks の規則と同じ考えで、決まった先頭の文字（`ghp_` など）で探し、続く文字の
//!   種類と長さで確かめる。正規表現は使わない。新しい形は [`SECRETS`] に足す。
//! - 個人情報は、誤って伏せるほうを避け、形のはっきりしたものだけを見る（[`pii_ranges`]）。
//!   - 電話番号：国内の 10〜11 桁（区切りはハイフン・空白・かっこ。3つのかたまりで最後が 4 桁）、
//!     `+81` の形（`+` を逃がした `%2B81` も）、区切りのない 10〜11 桁（0 で始まり、前後が数や英字の続きでないもの）。
//!   - カード番号：13〜19 桁（4桁ずつの区切り可。区切りのないものは 14〜16 桁だけ）で、カード会社の
//!     頭の数字と桁数に合い、Luhn に通るもの。
//!   - マイナンバー：12 桁で検査用の数字が合い、直前の短い範囲に「マイナンバー」「個人番号」があるもの。
//!   - メールアドレス：noreply の宛先と、例に使う名前（example.com・.test など）、メールでない
//!     `名前@ホスト`（`.local`・`.internal`）と systemd のユニット名は伏せない。
//!
//!   秘密の形に重なる個人情報の形は、秘密の外の分だけを伏せる（URL の `user:token@host` のホストは残す）。判断待ちの
//!   画面（[`redact_attention`]）は秘密だけを伏せる（送り先などを見て許可を決められるように）。
//!   merge 前の検査（[`kind_in`]）は秘密だけを見る。テストや文書の例の番号で merge を止めないため。
//! - 見つけた値はまるごと `[伏字: <種類>]` に置き換える。原本はどこにも残さない。
//! - 何を伏せたかは [`Found`] で種類と件数だけを返す（値は返さない）。呼んだ側が journal に出す。
//!   セッションの出力では、どこから出たか（発言の文・ツールの入力・ツールの結果・途中経過。ツールは
//!   名前が分かれば添える）も添える（[`redact_events`]）。
//! - セッションの出力は、保存して配る前（[`redact_events`]）と、画面に返す前（[`redact_message`]。
//!   Claude Code の会話の記録から読んだ発言もここを通る）の2か所で伏せる。
//!
//! 秘密鍵は、頭の行（ダッシュ5つ・BEGIN・… PRIVATE KEY・ダッシュ5つ）から終わりの行までを伏せる。
//! 終わりの行がなければ、文の終わりまでを伏せる。説明の文だけは、あとの説明を残す（[`redacted_note`]）。
//!
//! 途中経過は届いた分ずつ来るので、2つの途中経過にまたがる値がある（#617）。[`DeltaTails`] が
//! セッションごとに直前の途中経過の末尾を持ち、末尾が秘密の形の頭になりうるときだけ、その末尾を次の
//! 途中経過まで差し控えてつないで伏せる。伏せた秘密の形の続きが次の途中経過の頭に出たら、それも伏せる。
//! 個人情報の形は差し控えないので、またがったものは種類と件数だけを journal に出す（値は出さない）。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;

use deck_api::attention_groups::REDACTED_HEAD;
use deck_api::{
    AttentionItem, ContentBlock, ConversationMessage, DeckEvent, DiffFile, DiffLineKind, SessionId,
    SessionState, TraceSpan, TurnId,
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
pub(crate) const PRIVATE_KEY: &str = "秘密鍵";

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

    /// 伏せたものの（種類、件数）。値は持たない。
    pub(crate) fn kinds(&self) -> impl Iterator<Item = (&'static str, u32)> + '_ {
        self.0.iter().map(|(kind, count)| (*kind, *count))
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
    format!("{REDACTED_HEAD}: {kind}]")
}

/// 伏字の表示マーカー（種類つき）。パックの置換箇所の記録に使う。
pub(crate) fn mask_text(kind: &str) -> String {
    mask(kind)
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
        // この行の後ろのほうにも、頭の行の終わりはない（1つずつ見直すと、長い行で時間がかかる）。
        search = line_end;
    }
    None
}

/// 秘密鍵の範囲。終わりの行がなければ文の終わりまで。
pub(crate) fn key_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = key_header(text, from) {
        let end = key_end(text, at);
        ranges.push(at..end);
        from = end;
    }
    ranges
}

/// `at` の頭の行から始まる秘密鍵の終わり。終わりの行がなければ文の終わり。
fn key_end(text: &str, at: usize) -> usize {
    key_footer(text, header_end(text, at)).map_or(text.len(), |footer| footer.end)
}

/// `at` から始まる頭の行の、終わりのダッシュのあと。
fn header_end(text: &str, at: usize) -> usize {
    let close = format!("{KEY_KIND}{KEY_DASHES}");
    text[at..]
        .find(&close)
        .map_or(text.len(), |found| at + found + close.len())
}

/// `from` 以降で最初の、秘密鍵の終わりの行（ダッシュ5つ・END・… PRIVATE KEY・ダッシュ5つ）。間にダッシュ5つが
/// あるものは認めない。認めると、文の途中の `-----END` や証明書の終わりの行から、続く別の鍵の頭の行までを終わりの
/// 行と読み、その鍵の中身が残る（#1542）。
fn key_footer(text: &str, from: usize) -> Option<Range<usize>> {
    let end_mark = format!("{KEY_DASHES}{KEY_END_WORD}");
    let mut search = from;
    while let Some(found) = text[search..].find(&end_mark) {
        let at = search + found;
        let name = at + end_mark.len();
        let name_end = name + text[name..].find(KEY_DASHES)?;
        if text[name..name_end].ends_with(KEY_KIND) {
            return Some(at..name_end + KEY_DASHES.len());
        }
        search = name;
    }
    None
}

/// 頭の行の1つずつから始めて読んだ秘密鍵の範囲（重なりは除かない）。前の鍵の続きとして読まれた頭の行も、
/// そこから始まる鍵として見る。途中経過の末尾だけでは、どの頭の行がどの終わりの行と組むか分からない
/// ことがあるので、多めに伏せるほうに倒す。
fn key_ranges_from_each_header(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = key_header(text, from) {
        ranges.push(at..key_end(text, at));
        from = at + KEY_DASHES.len();
    }
    ranges
}

/// トークンの形の範囲と種類。
fn token_ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    token_ranges_at(text, &[], |range| range)
}

/// トークンの形の範囲と、[`SECRETS`] の添字。
fn token_ranges_by_index(text: &str) -> Vec<(Range<usize>, usize)> {
    tokens(text, &[], |range| range)
}

/// トークンの形の範囲のうち、`trim` が返す伏せる分と、種類。`heads`（頭の順）から始まるものは、前が語の途中でも見る。
pub(crate) fn token_ranges_at(
    text: &str,
    heads: &[usize],
    trim: impl Fn(Range<usize>) -> Range<usize>,
) -> Vec<(Range<usize>, &'static str)> {
    let named = |(range, index): (_, usize)| (range, SECRETS[index].name);
    tokens(text, heads, trim).into_iter().map(named).collect()
}

fn tokens(
    text: &str,
    heads: &[usize],
    trim: impl Fn(Range<usize>) -> Range<usize>,
) -> Vec<(Range<usize>, usize)> {
    let mut ranges = Vec::new();
    for (index, secret) in SECRETS.iter().enumerate() {
        // 前に見つけたトークンの、値の文字の終わりと、伏せた分の終わり。
        let (mut end, mut done) = (0, 0);
        for (at, _) in text.match_indices(secret.prefix) {
            let value = at + secret.prefix.len();
            // 先頭の文字が前のトークンに収まるものは、同じ所で終わる。1つずつ見直すと、同じ頭が並ぶ長い文で時間が
            // かかるので、値の文字を数え直さず、前に伏せた分に最低の長さまで収まるものは見ない。
            let inside = value <= end;
            if inside && (done == end || value + secret.min <= done)
                || heads.binary_search(&at).is_err() && mid_word(&text[..at])
            {
                continue;
            }
            if !inside {
                let run = text[value..].chars().take_while(|c| (secret.chars)(*c));
                end = value + run.count();
            }
            if value + secret.min <= end {
                let range = trim(at..end);
                done = range.end;
                ranges.push((range, index));
            }
        }
    }
    ranges
}

/// `text` の頭がトークンの先頭の文字なら、トークンとみなす長さ。
pub(crate) fn token_enough(text: &str) -> Option<usize> {
    let secret = SECRETS.iter().find(|s| text.starts_with(s.prefix))?;
    Some(secret.prefix.len() + secret.min)
}

/// `before` の続きが語の途中か（トークンの頭とはみなさない）。
fn mid_word(before: &str) -> bool {
    before.ends_with(|c: char| c.is_ascii_alphanumeric()) && !after_escape(before)
}

/// `before` の終わりが逃がしの書き方か。続く文字は、語の途中ではなく頭（#829・#920・#1637）。どれも終わりから決まった
/// 長さだけを見る（数字の並ぶ長い文で、1文字ずつ呼ばれるため）。
fn after_escape(before: &str) -> bool {
    let before = before.as_bytes();
    after_escaped_char(before)
        || after_percent(before)
        || after_mail_escape(before)
        || after_terminal_code(before)
}

/// 文字で書いた改行など（`\n`・`\0`・`\u000a`・`\U0000000a`・`\x0a`・`\012`）。JSON を文字にした値や、型の違う引数の失敗の文では、
/// 改行や日本語がこの形になる。
fn after_escaped_char(before: &[u8]) -> bool {
    let hex = |mark: &[u8], digits: usize| {
        before.len().checked_sub(digits).is_some_and(|at| {
            before[..at].ends_with(mark) && before[at..].iter().all(u8::is_ascii_hexdigit)
        })
    };
    matches!(
        before,
        [
            ..,
            b'\\',
            b'n' | b'r' | b't' | b'b' | b'f' | b'a' | b'v' | b'0'
        ]
    ) || matches!(before, [.., b'\\', b'0'..=b'3', b'0'..=b'7', b'0'..=b'7'])
        || hex(b"\\u", 4)
        || hex(b"\\U", 8)
        || hex(b"\\x", 2)
}

/// URL の逃がし（`%3D`）。重ねて逃がしたもの（`%253D`）も。
fn after_percent(before: &[u8]) -> bool {
    let Some(at) = before.len().checked_sub(2) else {
        return false;
    };
    let (mut rest, code) = before.split_at(at);
    if !code.iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    for _ in 0..4 {
        let Some(outer) = rest.strip_suffix(b"25") else {
            break;
        };
        rest = outer;
    }
    rest.ends_with(b"%")
}

/// メールの逃がし（quoted-printable の `=3D` など）。`id=20` や `n=09` のような値の頭と紛れるので、`=`・`:`・改行の
/// 決まった形と、日本語などの2文字以上続くもの（`=8F=B7`）の終わりだけを見る。
fn after_mail_escape(before: &[u8]) -> bool {
    matches!(
        before,
        [.., b'=', b'3', b'D' | b'A'] | [.., b'=', b'0', b'D' | b'A']
    ) || matches!(
        before,
        [
            ..,
            b'=',
            b'8'..=b'9' | b'A'..=b'F',
            b'0'..=b'9' | b'A'..=b'F',
            b'=',
            b'8'..=b'9' | b'A' | b'B',
            b'0'..=b'9' | b'A'..=b'F',
        ]
    )
}

/// 端末の色などの逃がし：`ESC[` のあとに数字と `;` など、終わりに英字1文字（`ESC[1;32m`・`ESC[K`・`ESC[2 q`）。ESC は、
/// そのままの文字のほか、文字で書いた形（[`ends_with_esc`]）も見る。色（`[32m`）は、ESC が落ちていても見る。文字の
/// 集まりを選ぶ `ESC(B` など、ESC に続く短い形も見る。
fn after_terminal_code(before: &[u8]) -> bool {
    let Some((&last, head)) = before.split_last() else {
        return false;
    };
    if !last.is_ascii_alphanumeric() {
        return false;
    }
    // `ESC(B`・`ESC7`
    let charset = [&b"("[..], b")", b"%28", b"%29"]
        .iter()
        .find_map(|open| head.strip_suffix(*open));
    if charset.is_some_and(ends_with_esc)
        || head.ends_with(b"\x1b")
        || (terminal_short(last) && ends_with_esc(head))
    {
        return true;
    }
    if !last.is_ascii_alphabetic() {
        return false;
    }
    let middle = head.strip_suffix(b"%20").or_else(|| {
        head.split_last()
            .filter(|(b, _)| terminal_middle(**b))
            .map(|(_, head)| head)
    });
    let (open, digits) = before_terminal_params(middle.unwrap_or(head));
    // ESC と `[` を1文字にしたもの（U+009B）。
    if open.ends_with("\u{9b}".as_bytes()) {
        return true;
    }
    let Some(esc) = open
        .strip_suffix(b"[")
        .or(open.strip_suffix(b"%5B"))
        .or(open.strip_suffix(b"%5b"))
    else {
        return false;
    };
    ends_with_esc(esc) || (last == b'm' && middle.is_none() && digits)
}

/// 端末の逃がしの、数字と `;` など（URL の形に逃がした `%3B` なども）の手前までと、その中に数字があったか。
fn before_terminal_params(text: &[u8]) -> (&[u8], bool) {
    /// 数字と `;` などの長さの上限。
    const PARAMS_MAX: usize = 48;
    let (mut rest, mut digits) = (text, false);
    while text.len() - rest.len() < PARAMS_MAX {
        let (before, param) = match rest {
            [before @ .., b'%', b'3', low] if low.is_ascii_hexdigit() => (before, low),
            [before @ .., param @ b'0'..=b'?'] => (before, param),
            _ => break,
        };
        digits |= param.is_ascii_digit();
        rest = before;
    }
    (rest, digits)
}

/// 端末の逃がしの、終わりの英字の前に1つだけ入ることのある記号（`ESC[2 q`・`ESC[!p`）。鍵の頭の行や番号の頭になる
/// `-` `(` `+` は入れない。
pub(crate) fn terminal_middle(b: u8) -> bool {
    matches!(b, b' ' | b'!' | b'"' | b'#' | b'$' | b'\'' | b'*')
}

/// ESC のすぐあとの1文字だけで終わる逃がし（`ESC7`・`ESCc` など）。
pub(crate) fn terminal_short(b: u8) -> bool {
    matches!(
        b,
        b'7' | b'8' | b'c' | b'D' | b'E' | b'H' | b'M' | b'N' | b'O' | b'Z'
    )
}

/// `text` の終わりが ESC か。文字で書いた形（`\x1b`・`\u001b`・`\u{1b}`・`\033`・`\e`・`^[`・`%1B`・`␛`）も。
fn ends_with_esc(text: &[u8]) -> bool {
    const WRITTEN: [&str; 8] = [
        "\\x1b", "\\u001b", "\\u{1b}", "\\033", "\\e", "^[", "%1b", "␛",
    ];
    text.ends_with(b"\x1b")
        || WRITTEN.iter().any(|esc| {
            text.len()
                .checked_sub(esc.len())
                .is_some_and(|at| text[at..].eq_ignore_ascii_case(esc.as_bytes()))
        })
}

// ---- 個人情報の形 ----
//
// 正規表現は使わず、数字のかたまりとその区切りを読んで確かめる。誤って伏せるほうを避けるため、形が
// はっきりしたものだけを見る。全角の数字は見ない。

const PHONE: &str = "電話番号";
const CARD: &str = "カード番号";
const MY_NUMBER: &str = "マイナンバー";
const EMAIL: &str = "メールアドレス";

/// 個人情報の形の種類（秘密の形と重なれば、秘密のほうを数える）。
pub(crate) fn personal(kind: &str) -> bool {
    matches!(kind, PHONE | CARD | MY_NUMBER | EMAIL)
}

/// マイナンバーの直前に、この語のどれかがこの文字数のうちにあるときだけ伏せる。
const MY_NUMBER_WORDS: [&str; 2] = ["マイナンバー", "個人番号"];
const MY_NUMBER_WORD_WITHIN: usize = 20;

/// 前後にこの文字と数字が続けば、長い数（日付・版・小数・識別子など）の一部とみなす。空白は含めない
/// （「03-1234-5678 090-…」のように、空白で並んだ別の数は別のものとして見る）。`wide` なら `,` と
/// `/` も含める。区切りのない数は CSV の隣の列や分数の一部かもしれないが、区切りのある形は形そのもの
/// が手がかりになるので、`,` `/` の隣でも見る。
fn joins_numbers(c: char, wide: bool) -> bool {
    matches!(c, '-' | '.' | ':' | '_') || (wide && matches!(c, ',' | '/'))
}

/// `at` の前が、数か英字の続き（`at` からの数は単独ではない）。
fn number_before(text: &str, at: usize, wide: bool) -> bool {
    let mut back = text[..at].chars().rev();
    match back.next() {
        // `\n` や色の逃がしの終わりは、続きではない。
        Some(c) if c.is_ascii_alphanumeric() || c == '_' => !after_escape(&text[..at]),
        Some(c) if joins_numbers(c, wide) => back.next().is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}

/// `at` のあとが、数か英字の続き。
fn number_after(text: &str, at: usize, wide: bool) -> bool {
    let mut ahead = text[at..].chars();
    match ahead.next() {
        Some(c) if c.is_ascii_alphanumeric() || c == '_' => true,
        Some(c) if joins_numbers(c, wide) => ahead.next().is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}

/// `at` の前が、ちょうど4桁の数と区切り（空白かハイフン）。4桁ずつ並んだ数の途中から読み始めないため。
fn group_before(text: &str, at: usize) -> bool {
    let Some(sep) = text[..at]
        .chars()
        .next_back()
        .filter(|c| card_separator(*c))
    else {
        return false;
    };
    let before = &text[..at - sep.len_utf8()];
    let digits = before.bytes().rev().take_while(u8::is_ascii_digit).count();
    digits == 4
}

/// 区切ったかたまりの頭から `k` 個を取るとき、続くかたまりが4桁で、取った分もみな4桁（4桁の数の
/// 並びの途中で切ることになる）。続くかたまりが有効期限（`12/28`）などなら切ってよい。
fn cuts_a_run(groups: &[Group], k: usize) -> bool {
    groups.get(k).is_some_and(|next| {
        next.digits.len() == 4 && groups[..k].iter().all(|g| g.digits.len() == 4)
    })
}

/// 電話番号の桁の区切り（ハイフン・空白・かっこ。全角のかっこと、ハイフンに似た `‐` `－` `−` も。
/// 2文字まで）。
fn phone_separator(c: char) -> bool {
    matches!(c, '-' | ' ' | '(' | ')' | '（' | '）' | '‐' | '－' | '−')
}

/// カード番号とマイナンバーの桁の区切り（ハイフンか空白の1文字）。
fn card_separator(c: char) -> bool {
    matches!(c, '-' | ' ')
}

/// 数字のかたまりの1つ。
struct Group {
    digits: Range<usize>,
}

/// `at`（数字）から、数字のかたまりを区切りでつないだ列として、`max` 個まで読む。区切りは
/// `sep` に当たる文字が `sep_len` 文字までで、そのあとに数字がなければ区切りは含めない。
fn read_groups(
    text: &str,
    at: usize,
    sep: fn(char) -> bool,
    sep_len: usize,
    max: usize,
) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut pos = at;
    while groups.len() < max {
        let digits = text[pos..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            break;
        }
        groups.push(Group {
            digits: pos..pos + digits,
        });
        pos += digits;
        let mut next = pos;
        for c in text[pos..].chars().take(sep_len) {
            if !sep(c) {
                break;
            }
            next += c.len_utf8();
        }
        if next == pos || !text[next..].starts_with(|c: char| c.is_ascii_digit()) {
            break;
        }
        pos = next;
    }
    groups
}

fn digits_of(text: &str, groups: &[Group]) -> String {
    groups.iter().map(|g| &text[g.digits.clone()]).collect()
}

fn lens(groups: &[Group]) -> Vec<usize> {
    groups.iter().map(|g| g.digits.len()).collect()
}

/// 国内の番号の長さ。10桁（固定電話など。2桁めが 0 でない）か、11桁の 050・070・080・090。
fn national_number(digits: &str) -> bool {
    let bytes = digits.as_bytes();
    if bytes.first() != Some(&b'0') || bytes.get(1) == Some(&b'0') {
        return false;
    }
    match digits.len() {
        10 => true,
        11 => matches!(&digits[..3], "050" | "070" | "080" | "090"),
        _ => false,
    }
}

/// 1ずつ増える並び（プログラムでよく使う `0123456789`）。
fn counting_digits(digits: &str) -> bool {
    digits
        .as_bytes()
        .windows(2)
        .all(|pair| pair[1] == b'0' + (pair[0] - b'0' + 1) % 10)
}

/// 3つのかたまりの電話番号の形（市外局番 2〜5桁・1〜4桁・4桁）。
fn phone_groups(lens: &[usize]) -> bool {
    matches!(lens, [a, b, 4] if (2..=5).contains(a) && (1..=4).contains(b))
}

/// `from`（数字）から読む電話番号の終わり。`start` は範囲の頭（かっこや `+81` から始まるときは
/// その位置）。`head` は国内の形にするときに頭に付ける数字。区切った形（`03-1234-5678`・
/// `(03)1234-5678`・`090 1234 5678`）か、`undelimited` なら区切りのない 10〜11 桁も見る。
fn phone_from(
    text: &str,
    start: usize,
    from: usize,
    head: &str,
    undelimited: bool,
) -> Option<usize> {
    let groups = read_groups(text, from, phone_separator, 2, 3);
    let candidates: &[usize] = if undelimited { &[3, 1] } else { &[3] };
    candidates.iter().find_map(|&k| {
        let groups = groups.get(..k)?;
        let end = groups.last()?.digits.end;
        let digits = format!("{head}{}", digits_of(text, groups));
        let shape = if k == 1 {
            !number_before(text, start, true)
                && !number_after(text, end, true)
                && !counting_digits(&digits)
        } else {
            let mut lens = lens(groups);
            lens[0] += head.len();
            phone_groups(&lens) && !number_after(text, end, false)
        };
        (shape && national_number(&digits)).then_some(end)
    })
}

/// `at`（`(` か `（`）から始まる、市外局番をかっこに入れた電話番号の終わり。
fn phone_paren_at(text: &str, at: usize) -> Option<usize> {
    let from = at + text[at..].chars().next()?.len_utf8();
    phone_from(text, at, from, "", false)
}

/// `text` の頭が `+81` なら、その長さと、`+` が逃がしてあるか（`%2B81`・`%252B81`・`\u002B81`・`\x2B81`）。
fn country_code(text: &str) -> Option<(usize, bool)> {
    let after_plus = if let Some(rest) = text.strip_prefix('+') {
        rest
    } else if let Some(mut rest) = text.strip_prefix('%') {
        for _ in 0..4 {
            rest = rest.strip_prefix("25").unwrap_or(rest);
        }
        rest.strip_prefix("2B").or(rest.strip_prefix("2b"))?
    } else {
        ["\\u002B", "\\u002b", "\\x2B", "\\x2b"]
            .iter()
            .find_map(|plus| text.strip_prefix(plus))?
    };
    let rest = after_plus.strip_prefix("81")?;
    Some((text.len() - rest.len(), !text.starts_with('+')))
}

/// `at`（`+81` の `+` か、その逃がし）から始まる国際の形の電話番号の終わり。頭の 0 をかっこに入れた `+81 (0)3-…` も
/// 見る。`+` が逃がしてあれば、`81` のあとの空白も逃がした形（`%20`・`+`）を見る。
fn phone_abroad_at(text: &str, at: usize) -> Option<usize> {
    let (len, escaped) = country_code(&text[at..])?;
    let mut from = at + len;
    let skip = |text: &str, from: &mut usize, what: &[&str]| {
        if let Some(found) = what.iter().find(|w| text[*from..].starts_with(**w)) {
            *from += found.len();
        }
    };
    let spaces: &[&str] = if escaped {
        &["-", " ", "%20", "+"]
    } else {
        &["-", " "]
    };
    skip(text, &mut from, spaces);
    skip(text, &mut from, &["(0)", "（0）"]);
    skip(text, &mut from, &["-", " "]);
    if !text[from..].starts_with(|c: char| c.is_ascii_digit() && c != '0') {
        return None;
    }
    phone_from(text, at, from, "0", true)
}

/// Luhn の検査に通る。
fn luhn(digits: &str) -> bool {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 1 {
                if d * 2 > 9 { d * 2 - 9 } else { d * 2 }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// カード会社の番号の頭と桁数（Visa・Mastercard・American Express・JCB・Diners・Discover・
/// UnionPay）。ミリ秒の時刻（1 で始まる 13 桁）や、4桁の数の並びの多くを避ける。
fn card_issuer(digits: &str) -> bool {
    let head = |n: usize| -> u32 { digits.get(..n).and_then(|h| h.parse().ok()).unwrap_or(0) };
    let len = digits.len();
    match head(2) {
        40..=49 => matches!(len, 13 | 16 | 19),
        51..=55 => len == 16,
        22..=27 => (2221..=2720).contains(&head(4)) && len == 16,
        34 | 37 => len == 15,
        35 => (3528..=3589).contains(&head(4)) && (16..=19).contains(&len),
        30 | 36 | 38 | 39 => len == 14,
        60 | 64 | 65 => {
            (head(4) == 6011 || (644..=649).contains(&head(3)) || head(2) == 65)
                && (16..=19).contains(&len)
        }
        62 => (16..=19).contains(&len),
        _ => false,
    }
}

/// カード番号のかたまりの形。4桁ずつ（最後だけ 1〜4 桁）、4-6-5・4-6-4。
fn card_groups(lens: &[usize]) -> bool {
    match lens {
        [4, 6, 5] | [4, 6, 4] => true,
        [first, .., last] => {
            *first == 4
                && lens[..lens.len() - 1].iter().all(|&len| len == 4)
                && (1..=4).contains(last)
        }
        _ => false,
    }
}

/// `at` から始まるカード番号の終わり。カード会社の頭の数字と桁数に合い、Luhn に通るもの。区切りの
/// ない形は 14〜16 桁だけ（13・17〜19 桁の ID やバーコードの数が多いため）。区切った形は、4桁の数の
/// 並びや hexdump の途中から始めたり途中で切ったりしない。あとに有効期限などが続くときは、その前まで。
fn card_at(text: &str, at: usize) -> Option<usize> {
    let groups = read_groups(text, at, card_separator, 1, 6);
    let check = |groups: &[Group]| {
        let digits = digits_of(text, groups);
        card_issuer(&digits) && luhn(&digits)
    };
    if groups.len() > 1 && groups[0].digits.len() == 4 {
        if group_before(text, at) {
            return None;
        }
        return (2..=groups.len().min(5)).rev().find_map(|k| {
            let taken = &groups[..k];
            let end = taken.last()?.digits.end;
            (!cuts_a_run(&groups, k)
                && card_groups(&lens(taken))
                && check(taken)
                && !number_after(text, end, false))
            .then_some(end)
        });
    }
    let end = groups.first()?.digits.end;
    ((14..=16).contains(&(end - at))
        && !number_before(text, at, true)
        && !number_after(text, end, true)
        && check(&groups[..1]))
    .then_some(end)
}

/// マイナンバーの検査用の数字（12 桁め）が合う。
fn my_number_check(digits: &str) -> bool {
    let d: Vec<u32> = digits.bytes().map(|b| u32::from(b - b'0')).collect();
    if d.len() != 12 {
        return false;
    }
    let sum: u32 = (1..=11)
        .map(|n| {
            let weight = if n <= 6 { n + 1 } else { n - 5 };
            d[11 - n as usize] * weight
        })
        .sum();
    let rest = sum % 11;
    let check = if rest <= 1 { 0 } else { 11 - rest };
    d[11] == check
}

/// `at` の直前の短い範囲に、マイナンバーを指す語がある。
fn my_number_word_before(text: &str, at: usize) -> bool {
    let before = last_chars(&text[..at], MY_NUMBER_WORD_WITHIN);
    MY_NUMBER_WORDS.iter().any(|word| before.contains(word))
}

/// `at` から始まるマイナンバーの終わり。12 桁（4桁ずつ区切ってもよい）で検査用の数字が合い、直前に
/// 「マイナンバー」「個人番号」があるものだけ。
fn my_number_at(text: &str, at: usize) -> Option<usize> {
    let groups = read_groups(text, at, card_separator, 1, 4);
    let k = if groups.first()?.digits.len() == 12 {
        1
    } else {
        3
    };
    let taken = groups.get(..k)?;
    let end = taken.last()?.digits.end;
    let wide = k == 1;
    (matches!(lens(taken).as_slice(), [12] | [4, 4, 4])
        && !cuts_a_run(&groups, k)
        && my_number_check(&digits_of(text, taken))
        && !number_before(text, at, wide)
        && !number_after(text, end, wide)
        && my_number_word_before(text, at))
    .then_some(end)
}

fn email_local(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn email_label(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// 伏せない宛先。noreply（GitHub の `users.noreply.github.com` を含む）、例に使う名前
/// （example.com・.test・.invalid など。RFC 2606・6761）、メールでない `名前@ホスト`（社内の名前の
/// `.local`・`.internal` など）と systemd のユニット（`user@1000.service` など）。
fn email_kept(local: &str, domain: &str) -> bool {
    let local = local.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    let noreply = ["noreply", "no-reply", "no_reply"]
        .iter()
        .any(|word| local.starts_with(word))
        || domain.ends_with("noreply.github.com");
    let tld = domain.rsplit('.').next().unwrap_or("");
    let example = ["example.com", "example.org", "example.net"]
        .iter()
        .any(|name| domain == *name || domain.ends_with(&format!(".{name}")))
        || matches!(tld, "test" | "invalid" | "example" | "localhost");
    let host = matches!(tld, "local" | "internal" | "lan" | "localdomain");
    let unit = matches!(
        tld,
        "service"
            | "socket"
            | "timer"
            | "target"
            | "mount"
            | "path"
            | "slice"
            | "scope"
            | "device"
            | "swap"
    );
    noreply || example || host || unit
}

/// メールアドレスの範囲。`ローカル部@ラベル.ラベル…`（最後のラベルは英字 2 文字以上）。URL の中の
/// `://user@host`、git の `git@github.com:owner/repo`、画像の `icon@2x.png` は見ない。
fn email_ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut ranges = Vec::new();
    for (at, _) in text.match_indices('@') {
        let local_len = text[..at]
            .chars()
            .rev()
            .take_while(|c| email_local(*c))
            .count();
        let mut start = at - local_len;
        while text[start..at].starts_with('.') {
            start += 1;
        }
        if start == at || text[..start].ends_with("//") {
            continue;
        }
        let mut end = at + 1;
        let mut labels = 0;
        loop {
            let label = text[end..].chars().take_while(|c| email_label(*c)).count();
            if label == 0 || text[end..].starts_with('-') {
                break;
            }
            end += label;
            labels += 1;
            let after = &text[end..];
            if after.starts_with('.') && after[1..].starts_with(email_label) {
                end += 1;
            } else {
                break;
            }
        }
        if labels < 2 {
            continue;
        }
        let domain = &text[at + 1..end];
        let tld = domain.rsplit('.').next().unwrap_or("");
        let first = domain.split('.').next().unwrap_or("");
        let scale = first.len() > 1
            && first.ends_with('x')
            && first[..first.len() - 1].bytes().all(|b| b.is_ascii_digit());
        let after = &text[end..];
        // `host:path`（scp の形）。コロンのあとが ASCII のパスの文字のときだけ。
        let scp = after.starts_with(':')
            && after[1..].starts_with(|c: char| {
                c.is_ascii_alphanumeric() || matches!(c, '/' | '~' | '.' | '_')
            });
        if tld.len() < 2
            || !tld.bytes().all(|b| b.is_ascii_alphabetic())
            || scale
            || scp
            || after.starts_with('@')
            || email_kept(&text[start..at], domain)
        {
            continue;
        }
        ranges.push((start..end, EMAIL));
    }
    ranges
}

/// 個人情報の形の範囲と種類（メールアドレス・電話番号・カード番号・マイナンバー）。
fn pii_ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut ranges = email_ranges(text);
    let mut prev_digit = false;
    for (at, c) in text.char_indices() {
        // 数字で終わる逃がし（`%20`・`\u53f7`）のあとの数字は、そこから始まる数としても見る。
        let digit_start = c.is_ascii_digit() && (!prev_digit || after_escape(&text[..at]));
        prev_digit = c.is_ascii_digit();
        let found = if digit_start {
            if number_before(text, at, false) {
                continue;
            }
            my_number_at(text, at)
                .map(|end| (end, MY_NUMBER))
                .or_else(|| card_at(text, at).map(|end| (end, CARD)))
                .or_else(|| phone_from(text, at, at, "", true).map(|end| (end, PHONE)))
        } else if matches!(c, '(' | '（')
            && text[at + c.len_utf8()..].starts_with('0')
            && !number_before(text, at, false)
        {
            phone_paren_at(text, at).map(|end| (end, PHONE))
        } else if matches!(c, '+' | '%' | '\\')
            && country_code(&text[at..]).is_some()
            && !number_before(text, at, false)
        {
            phone_abroad_at(text, at).map(|end| (end, PHONE))
        } else {
            None
        };
        if let Some((end, kind)) = found {
            ranges.push((at..end, kind));
        }
    }
    ranges
}

/// 範囲を頭の順に並べ、重なるものを1つにまとめる。種類は前のもの（同じ頭なら長いほう）、終わりは遠いほう。前のもの
/// だけを残すと、番号とメールが `%20` などを挟んでつながるとき、メールの後ろが残る（#1637）。
fn without_overlaps(
    mut ranges: Vec<(Range<usize>, &'static str)>,
) -> Vec<(Range<usize>, &'static str)> {
    ranges.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    let mut kept: Vec<(Range<usize>, &'static str)> = Vec::new();
    for (range, kind) in ranges {
        match kept.last_mut() {
            Some((last, _)) if range.start < last.end => last.end = last.end.max(range.end),
            _ => kept.push((range, kind)),
        }
    }
    kept
}

/// 個人情報の形の範囲と種類（重なりは除かない）。URL の `user:token@host` だけは、メールアドレスと数えず、ホストを残す
/// （[`url_user`]）。`secrets` は、同じ文の秘密の範囲。
pub(crate) fn personal_shapes(
    text: &str,
    secrets: &[(Range<usize>, &'static str)],
) -> Vec<(Range<usize>, &'static str)> {
    let secrets = without_overlaps(secrets.to_vec());
    let mut shapes = pii_ranges(text);
    shapes.retain(|(range, kind)| {
        *kind != EMAIL
            || !secrets_in(&secrets, range).any(|secret| {
                text[secret.end..].starts_with('@') && url_user(&text[..secret.start])
            })
    });
    shapes
}

/// `secrets`（頭の順に並び、重なりがない）のうち、`range` に重なるもの。
fn secrets_in<'a>(
    secrets: &'a [(Range<usize>, &'static str)],
    range: &Range<usize>,
) -> impl Iterator<Item = &'a Range<usize>> {
    let (start, end) = (range.start, range.end);
    let first = secrets.partition_point(|(secret, _)| secret.end <= start);
    secrets[first..]
        .iter()
        .map(|(secret, _)| secret)
        .take_while(move |secret| secret.start < end)
}

/// `personal` のうち、`secrets`（頭の順に並び、重なりがない）の外の分。鍵に逃がしや `-` を挟んでメールがつながると、
/// 鍵までが1つの名前に見えるので、重なるものをまるごと除くとメールが残る（#1637）。
fn outside_secrets(
    personal: Vec<(Range<usize>, &'static str)>,
    secrets: &[(Range<usize>, &'static str)],
) -> Vec<(Range<usize>, &'static str)> {
    let mut outside = Vec::new();
    for (range, kind) in personal {
        let mut from = range.start;
        for secret in secrets_in(secrets, &range) {
            if from < secret.start {
                outside.push((from..secret.start, kind));
            }
            from = secret.end;
        }
        if from < range.end {
            outside.push((from..range.end, kind));
        }
    }
    outside
}

/// 見つけた形を合わせて、伏せる範囲にする。どれかの形に入る文字は、どれも伏せる（ほかの形に重なるからと捨てると、
/// はみ出た分が残る。#1637）。種類は、秘密の分は秘密、ほかは前から始まるもの。頭の順で、重なりはない。
pub(crate) fn combined(
    secrets: Vec<(Range<usize>, &'static str)>,
    personal: Vec<(Range<usize>, &'static str)>,
) -> Vec<(Range<usize>, &'static str)> {
    let mut shapes = without_overlaps(secrets);
    shapes.extend(outside_secrets(personal, &shapes));
    without_overlaps(shapes)
}

/// `before` のすぐあとが、URL の `//` と `@` の間（名前か、`名前:` のあと）か。`//` と `:` は、逃がした形も見る。
pub(crate) fn url_user(before: &str) -> bool {
    /// 名前の長さの上限（`//` も含む）。
    const NAME_MAX: usize = 64;
    let before = last_chars(before, NAME_MAX);
    let named = [":", "%3A", "%3a"]
        .iter()
        .find_map(|colon| before.strip_suffix(colon));
    ["//", "%2F%2F", "%2f%2f", "\\/\\/"].iter().any(|slashes| {
        before.ends_with(slashes)
            || named
                .and_then(|named| named.rsplit_once(slashes))
                .is_some_and(|(_, name)| name.chars().all(|c| email_local(c) && c != '%'))
    })
}

/// 秘密（秘密鍵とトークン）の範囲と種類（重なりは除かない）。
fn secret_shapes(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut secrets: Vec<(Range<usize>, &'static str)> = key_ranges(text)
        .into_iter()
        .map(|range| (range, PRIVATE_KEY))
        .collect();
    secrets.extend(token_ranges(text));
    secrets
}

/// 伏せる形の範囲と種類を、重なりをまとめて頭の順に返す（[`combined`]）。
fn shape_ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let secrets = secret_shapes(text);
    let personal = personal_shapes(text, &secrets);
    combined(secrets, personal)
}

/// 文の中に秘密の形があれば、その種類を返す（値は返さない）。秘密鍵を先に見て、なければ表の順に見る。
/// merge 前の検査（`service/merge_queue/prechecks.rs`）もこの表で見る。個人情報の形は見ない（テストや
/// 文書の例の番号で merge を止めないため）。
pub(crate) fn kind_in(text: &str) -> Option<&'static str> {
    if key_header(text, 0).is_some() {
        return Some(PRIVATE_KEY);
    }
    token_ranges(text).first().map(|(_, kind)| *kind)
}

/// 文の中の秘密と個人情報の形を伏字にする。何も見つからなければ `None`（文はそのまま使える）。
pub(crate) fn redact(text: &str) -> Option<(String, Found)> {
    replace_ranges(text, shape_ranges(text))
}

/// 文の中の秘密だけを伏字にする（個人情報の形は残す）。
fn redact_secrets(text: &str) -> Option<(String, Found)> {
    let ranges = shape_ranges(text)
        .into_iter()
        .filter(|(_, kind)| !personal(kind))
        .collect();
    replace_ranges(text, ranges)
}

/// 重なりのない範囲（頭の順）を伏字に置き換える。
fn replace_ranges(
    text: &str,
    ranges: Vec<(Range<usize>, &'static str)>,
) -> Option<(String, Found)> {
    if ranges.is_empty() {
        return None;
    }
    let mut found = Found::default();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (range, kind) in ranges {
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

/// 説明の文（レビューの理由など）を伏字にした写し。[`redacted`] と違い、秘密鍵の終わりの行がなければ、頭の行と、
/// そのあとの鍵の中身らしい所（[`without_key_body`]）だけを伏せる。頭の行の形に触れただけの文で、そのあとに書いた
/// 説明まで消さないため。
pub(crate) fn redacted_note(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    // 終わりの行のない頭の行のあとか。そのあとに終わりの行はない。
    let mut open = false;
    loop {
        let header = key_header(rest, 0).map(|at| (at, header_end(rest, at)));
        let plain = redacted(&rest[..header.map_or(rest.len(), |(at, _)| at)]);
        out.push_str(&match open {
            true => without_key_body(&plain),
            false => plain,
        });
        let Some((at, after)) = header else {
            return out;
        };
        out.push_str(&mask(PRIVATE_KEY));
        open = open || key_footer(rest, after).is_none();
        rest = match open {
            true => &rest[after..],
            false => &rest[key_end(rest, at)..],
        };
    }
}

/// 鍵の中身とみなす、続いた文字の最短。
const KEY_BODY_MIN: usize = 16;
/// 頭の行か鍵の中身のすぐ次の行なら、これだけ続けば中身とみなす。
const KEY_BODY_NEXT_MIN: usize = 8;

/// 頭の行のあとの文 `text` の、鍵の中身らしい所を伏せた写し。base64 の文字の並びで、大文字・小文字・数字がそろうものを中身とみなす。道のり・
/// URL・コミットの SHA は、どれかがそろわないので残る。中身の最後の行が [`KEY_BODY_NEXT_MIN`] 文字より短いと、その切れ端は残る。
fn without_key_body(text: &str) -> String {
    let body = |c: char| c.is_ascii_alphanumeric() || "+/=-_%".contains(c);
    let count = |run: &str, kind: fn(&char) -> bool| run.chars().filter(kind).count();
    let looks_like_body = |run: &str, next: bool| {
        let digits = count(run, char::is_ascii_digit);
        let lower = count(run, char::is_ascii_lowercase);
        // 文の頭の大文字は数えない。
        let upper = count(run.get(1..).unwrap_or(""), char::is_ascii_uppercase);
        if next && run.len() >= KEY_BODY_NEXT_MIN {
            return upper > 0 || (digits > 0 && lower > 0);
        }
        // 鍵なら数字は6文字に1つほどある。長い道のりに数字が1つ混ざっただけのものは残す。
        run.len() >= KEY_BODY_MIN && lower > 0 && upper > 0 && digits > run.len() / 24
    };
    let mut out = String::new();
    let mut rest = text;
    // 頭の行の次の行は、中身の続きと同じに見る（改行は、文字で書いた `\\n` のこともある）。
    let mut next = rest.trim_start_matches(' ').starts_with(['\r', '\n', '\\']);
    while let Some(start) = rest.find(body) {
        let gap = &rest[..start];
        let mut end = start;
        // JSON の `\/` は、`/` と同じに読む。
        while let Some(c) = rest[end..].chars().next() {
            if !body(c) && !rest[end..].starts_with("\\/") {
                break;
            }
            end += c.len_utf8();
        }
        let run = &rest[start..end];
        next = next && !gap.chars().any(char::is_alphanumeric);
        next = looks_like_body(run, next);
        out.push_str(gap);
        match next {
            true => out.push_str(&mask(PRIVATE_KEY)),
            false => out.push_str(run),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// 文の秘密だけを伏字にして、伏せたものを `found` に足す。
fn redact_secrets_in_place(text: &mut String, found: &mut Found) {
    if let Some((redacted, hit)) = redact_secrets(text) {
        *text = redacted;
        found.merge(hit);
    }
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
                    let closes = line.text.contains(&end_mark) && !opens_key(&line.text);
                    line.text = mask(PRIVATE_KEY);
                    if closes {
                        inside.retain(|kind| *kind != line.kind);
                    }
                    continue;
                }
                let opens = opens_key(&line.text);
                redact_in_place(&mut line.text, &mut found);
                if opens {
                    inside.push(line.kind);
                }
            }
        }
    }
    found
}

/// ファイルの行を、頭から順に伏字にする。秘密鍵は、頭の行から終わりの行まで全部伏せる。行の数は変えない
/// （行の番号がずれないように、つないだ文には掛けない）。一部だけを見せるときも、鍵の途中から始まらないよう、
/// 切り出す前に全部の行に掛ける。
pub(crate) fn redact_lines(lines: &mut [String]) {
    let end_mark = format!("{KEY_DASHES}{KEY_END_WORD}");
    let mut inside = false;
    let mut found = Found::default();
    for line in lines {
        let before = inside;
        inside = opens_key(line) || (before && !line.contains(&end_mark));
        if before {
            *line = mask(PRIVATE_KEY);
        } else {
            redact_in_place(line, &mut found);
        }
    }
}

/// この行の終わりで、秘密鍵の中にいるか（頭の行があり、そのあとに終わりの行がない）。終わりの行と次の頭の
/// 行が、1行につながっていることもある。
fn opens_key(line: &str) -> bool {
    let end_mark = format!("{KEY_DASHES}{KEY_END_WORD}");
    let from = line.rfind(&end_mark).map_or(0, |at| at + end_mark.len());
    key_header(line, from).is_some()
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
/// 秘密鍵の頭の行）ぶん。個人情報の形（区切りを入れたカード番号は 23 文字、マイナンバーは指す語を
/// 入れて 34 文字まで）もこれに収まる。メールアドレスはこれより長いと、境目にまたがっても数えない。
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

/// `tail`（もう出した文の末尾）と `head`（これから出す文の頭）をつないだときにだけ見つかる個人情報の形の
/// うち、`tail` から始まるもの（もう出した分があり、差し控えもしないので伏せられない）。秘密の形は、
/// `tail` から始まっても続きを伏せるので、ここでは数えない。`head` から始まる形は、つないだ文の中で
/// 伏せるので数えない。`tail` の中だけで見つかる形は、前の回に（伏せたか、境目にまたがったとして）
/// 数えたので数えない。`tail` の終わりまでの個人情報の形が `head` に続いたときは、続きが伏せられずに出る
/// ので数える。ただし前の途中経過（`tail` の `fresh` から先）の中にまるごとあった形だけ（そこで伏せたので）。
/// それより前から始まる形は、境目にまたがった形か続きとして、もう数えてある。`(` だけがもう出た `(03)…` は、番号を
/// `head` の中で全部伏せるので数えない。
fn across(tail: &str, head: &str, fresh: usize) -> Found {
    let mut found = Found::default();
    if tail.is_empty() || head.is_empty() {
        return found;
    }
    let joined = format!("{tail}{head}");
    let cut = tail.len();
    let shapes = |text: &str| {
        let secrets = without_overlaps(secret_shapes(text));
        outside_secrets(personal_shapes(text, &secrets), &secrets)
    };
    let in_tail = shapes(tail);
    let (ahead, across): (Vec<_>, Vec<_>) = shapes(&joined)
        .into_iter()
        .filter(|(range, _)| range.end > cut)
        .partition(|(range, _)| range.start >= cut);
    let ahead = without_overlaps(ahead);
    for (range, kind) in without_overlaps(across) {
        let hidden = |(next, _): &(Range<usize>, _)| next.start == cut && next.end >= range.end;
        let mark = !tail[range.start..].contains(char::is_alphanumeric);
        if mark && ahead.first().is_some_and(hidden) {
            continue;
        }
        let alone = in_tail
            .iter()
            .filter(|(known, same)| known.start == range.start && *same == kind)
            .max_by_key(|(known, _)| known.end);
        match alone {
            None => found.add(kind),
            // 前の途中経過で終わりまで伏せた個人情報の形が、次の途中経過に続いた。
            Some((known, _)) if known.start >= fresh && known.end == cut => found.add(kind),
            Some(_) => {}
        }
    }
    found
}

/// 出した途中経過の終わりまで続いていた秘密の形。届いた分だけを伏せたので、次の途中経過がその続きで
/// 始まれば、続きも伏せる（伏字はもう出したので、続きは出さずに落とす）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// [`SECRETS`] の添字。値の文字が続いている。
    Token(usize),
    /// 秘密鍵の頭の行のあと、終わりの行がまだない。
    Key,
}

impl Open {
    fn kind(self) -> &'static str {
        match self {
            Open::Token(index) => SECRETS[index].name,
            Open::Key => PRIVATE_KEY,
        }
    }

    /// 次の途中経過 `text` の頭のうち、この形の続きとして落とすバイト数と、そこで形が閉じたか。
    /// `before` は出した（か落とした）文の末尾（伏せる前）で、秘密鍵の終わりの行が境目で割れたときに使う。
    fn dropped(self, before: &str, text: &str) -> (usize, bool) {
        match self {
            // 値の文字は ASCII だけなので、見つけた位置は文字の切れ目。
            Open::Token(index) => text
                .find(|c| !(SECRETS[index].chars)(c))
                .map_or((text.len(), false), |at| (at, true)),
            Open::Key => {
                let joined = format!("{before}{text}");
                // 終わりの行がまるごと前にあれば、それはこの鍵のものではない（前の鍵の分）。
                std::iter::successors(key_footer(&joined, 0), |footer| {
                    key_footer(&joined, footer.end)
                })
                .find(|footer| footer.end > before.len())
                .map(|footer| (footer.end - before.len(), true))
                .unwrap_or((text.len(), false))
            }
        }
    }
}

/// 秘密の形の範囲（重なりは除かない。秘密鍵は頭の行の1つずつから読む）。`Some(添字)` は [`SECRETS`] の
/// トークン、`None` は秘密鍵。
fn secret_ranges(text: &str) -> Vec<(Range<usize>, Option<usize>)> {
    let mut ranges: Vec<(Range<usize>, Option<usize>)> = key_ranges_from_each_header(text)
        .into_iter()
        .map(|range| (range, None))
        .collect();
    ranges.extend(
        token_ranges_by_index(text)
            .into_iter()
            .map(|(range, index)| (range, Some(index))),
    );
    ranges
}

fn secret_name(shape: Option<usize>) -> &'static str {
    shape.map_or(PRIVATE_KEY, |index| SECRETS[index].name)
}

/// `text` の終わり（`end`）まで続いている秘密の形。秘密鍵を先に見て、終わりの行が途中で割れていれば
/// （`-----END` だけ届いた）まだ閉じていないとみなす。トークンは、いちばん前から始まるもの（中に別の
/// 先頭の文字があっても、外側の形の文字が続く）。
fn open_at(text: &str, end: usize, secrets: &[(Range<usize>, Option<usize>)]) -> Option<Open> {
    let reaching = || secrets.iter().filter(|(range, _)| range.end == end);
    let key_open = reaching().any(|(range, shape)| {
        let key = &text[range.clone()];
        shape.is_none() && key_footer(key, header_end(key, 0)).is_none()
    });
    if key_open {
        return Some(Open::Key);
    }
    reaching()
        .filter_map(|(range, shape)| shape.map(|index| (range.start, index)))
        .min()
        .map(|(_, index)| Open::Token(index))
}

/// `text` の `at` から終わりまでが、文字が足されれば秘密の形（トークンか秘密鍵の頭の行）になりうる。
/// トークンは、前が英数字でなく、先頭の文字の途中か、先頭の文字のあとに最低の長さに足りない値の文字が
/// 続くもの。秘密鍵は、頭の行の初め（ダッシュ5つと BEGIN）の途中か、それで始まり改行がなく
/// [`KEY_HEADER_MAX`] 文字までのもの。個人情報の形は見ない（差し控えない）。
fn could_start(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    if rest.is_empty() {
        return false;
    }
    let token = !mid_word(&text[..at])
        && SECRETS.iter().any(|secret| {
            if rest.len() < secret.prefix.len() {
                secret.prefix.starts_with(rest)
            } else {
                rest.strip_prefix(secret.prefix)
                    .is_some_and(|run| run.len() < secret.min && run.chars().all(secret.chars))
            }
        });
    let begin = format!("{KEY_DASHES}{KEY_BEGIN}");
    let key = if rest.len() < begin.len() {
        begin.starts_with(rest)
    } else {
        rest.starts_with(&begin) && !rest.contains('\n') && rest.chars().count() <= KEY_HEADER_MAX
    };
    token || key
}

/// `text` のうち差し控える分の頭（`from` より後で、終わりの [`tail_chars`] 文字の中の、いちばん前の
/// [`could_start`] の位置）。なければ `None`。
fn hold_from(text: &str, from: usize) -> Option<usize> {
    let window = text.len() - last_chars(text, tail_chars()).len();
    let start = from.max(window);
    text[start..]
        .char_indices()
        .map(|(at, _)| start + at)
        .find(|&at| could_start(text, at))
}

/// 1つのセッションの、直前の途中経過のようす。
struct Tail {
    turn: TurnId,
    /// 出した（か、伏せた形の続きとして落とした）文の末尾（伏せる前）。
    text: String,
    /// 差し控えて、まだ出していない文（伏せる前）。秘密の形の頭になりうる末尾だけ。
    held: String,
    /// 出した文の終わりまで続いていた形（差し控えた文があるときはない）。
    open: Option<Open>,
    /// `open` の続きを、もう数えた。
    counted: bool,
    /// `text` のうち、直前の途中経過で出した分が始まる位置（それより前は、もっと前の途中経過の分）。
    fresh: usize,
}

/// 2つの途中経過の境目で見つけたもの（値は持たない）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Seam {
    /// 出した文から始まって、つないだときにだけ形がそろった個人情報の形（続きも含む）。もう出した分が
    /// あるので、伏せられない。
    split: Found,
    /// 差し控えた末尾と次の途中経過にまたがったので、出す前に伏せたもの。
    held: Found,
    /// 前に伏せた（か、出した文から始まった）秘密の形の続きが次の途中経過の頭に出たので、伏せたもの。
    rest: Found,
}

impl Seam {
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.split.is_empty() && self.held.is_empty() && self.rest.is_empty()
    }

    /// journal に出す行。種類と件数だけで、値は入れない。
    fn lines(&self, session: &SessionId) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.split.is_empty() {
            lines.push(format!(
                "deck-service: セッション {} の2つの途中経過の境目に秘密か個人情報の形の文字列があった（伏せていない。境目にまたがった形 {}）",
                session.0, self.split
            ));
        }
        let mut parts = Vec::new();
        if !self.held.is_empty() {
            parts.push(format!("差し控えて伏せた形 {}", self.held));
        }
        if !self.rest.is_empty() {
            parts.push(format!("伏せた形の続き {}", self.rest));
        }
        if !parts.is_empty() {
            lines.push(format!(
                "deck-service: セッション {} の2つの途中経過の境目に秘密か個人情報の形の文字列があったので、出す前に伏せた（{}）",
                session.0,
                parts.join("、")
            ));
        }
        lines
    }
}

/// セッションごとの、直前の途中経過のようす（#617）。同じターンの続きの途中経過とだけつなぐ（ターンの
/// 分からない途中経過はつながない）。
///
/// - 途中経過の末尾が秘密の形の頭になりうるとき（[`could_start`]）だけ、その末尾を出さずに差し控え、
///   次の途中経過の頭につないで探し、伏せてから出す。なりえない末尾は差し控えない。
/// - 出した途中経過の終わりまで伏せた秘密の形が続いていたら、次の途中経過の頭の続きも落とす。出した文の
///   末尾から始まる秘密の形も、これから出す分は伏せる。どの頭の行がどの終わりの行と組むか末尾だけでは
///   分からない秘密鍵は、頭の行の1つずつから読んで、多めに伏せるほうに倒す。
/// - 出した文から始まってまたがった個人情報の形は伏せられないので、数えて journal に出す。
/// - 秘密鍵の頭の行が [`KEY_HEADER_MAX`] 文字より長いと差し控えきれず、またがったときに伏せられない
///   ことがある。
///
/// 発言（`MessageAppended`）が届いたとき、セッションがターンの外に出たとき、ターンが変わったとき、
/// ターンの分からない途中経過が来たときに、そのセッションの分を捨てる。差し控えた文は出さずに捨てる
/// （発言はまるごと伏せて届く）。伏せる前の文を持つので、`Debug` でも中身は出さない。
///
/// 伏せた記録の行に出どころを書くため、セッションごとに、最近のツールの呼び出しの名前（`tool_use_id` →
/// 名前）も持つ。ツールの結果の発言には名前がないため。セッションがターンの外に出たときに捨てる。
#[derive(Default)]
pub(crate) struct DeltaTails {
    tails: HashMap<SessionId, Tail>,
    tools: HashMap<SessionId, VecDeque<(String, String)>>,
}

/// セッションごとに覚えておくツールの呼び出しの数。
const TOOL_NAMES_KEPT: usize = 64;

impl std::fmt::Debug for DeltaTails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeltaTails({} sessions)", self.tails.len())
    }
}

impl DeltaTails {
    /// 次の途中経過 `text`（伏せる前）を、前の途中経過とつないで伏せ、出す分に置き換える。境目で
    /// 見つけたものと、この途中経過の中だけで伏せたものを返す。
    fn pass(
        &mut self,
        session: &SessionId,
        turn: &Option<TurnId>,
        text: &mut String,
    ) -> (Seam, Found) {
        let mut found = Found::default();
        let Some(turn) = turn else {
            self.tails.remove(session);
            redact_in_place(text, &mut found);
            return (Seam::default(), found);
        };
        let prev = self.tails.remove(session).filter(|tail| tail.turn == *turn);
        if text.is_empty() {
            if let Some(prev) = prev {
                self.tails.insert(session.clone(), prev);
            }
            return (Seam::default(), found);
        }
        let (before, held, open, counted, fresh) = prev.map_or_else(
            || (String::new(), String::new(), None, false, 0),
            |tail| (tail.text, tail.held, tail.open, tail.counted, tail.fresh),
        );
        let mut seam = Seam::default();

        // 前に伏せた形の続きを落とす。
        let (dropped, closed) = open.map_or((0, true), |open| open.dropped(&before, text));
        let stays = !closed;
        if let Some(open) = open
            && dropped > 0
            && !counted
        {
            seam.rest.add(open.kind());
        }

        // 出した文の末尾・差し控えた文・この途中経過をつなぐ。`cut` より前はもう出した。
        let mut joined = before;
        joined.push_str(&text[..dropped]);
        let cut = joined.len();
        joined.push_str(&held);
        let held_end = joined.len();
        joined.push_str(&text[dropped..]);
        seam.split = across(
            &joined[..cut],
            first_chars(&joined[cut..], tail_chars()),
            fresh,
        );

        // 秘密の形は、`cut` より前から始まっていても、`cut` から後ろの分を伏せる（続き）。
        let secrets = secret_ranges(&joined);
        let mut masks: Vec<(Range<usize>, &'static str, usize)> = secrets
            .iter()
            .filter(|(range, _)| range.end > cut)
            .map(|(range, shape)| {
                (
                    range.start.max(cut)..range.end,
                    secret_name(*shape),
                    range.start,
                )
            })
            .collect();
        // 秘密の形の頭になりうる末尾を差し控える。
        let secret_end = masks
            .iter()
            .map(|(range, ..)| range.end)
            .max()
            .unwrap_or(cut);
        let hold = hold_from(&joined, secret_end).unwrap_or(joined.len());
        // 個人情報の形は `cut` から始まるものだけで、秘密の形の外の分。もう出した分から始まる形とまとめる前に選ぶ
        // （まとめてからだと、つながった次の番号まで伏せなくなる）。差し控える分にかかれば、その手前までを伏せる
        // （差し控えた分は、次の途中経過とつないでまた探す）。
        let shapes = secrets
            .iter()
            .map(|(range, shape)| (range.clone(), secret_name(*shape)))
            .collect();
        let shapes = without_overlaps(shapes);
        for (range, kind) in outside_secrets(personal_shapes(&joined, &shapes), &shapes) {
            if range.start >= cut && range.start < hold {
                masks.push((range.start..range.end.min(hold), kind, range.start));
            }
        }
        // 重なる範囲は1つの伏字にまとめ、頭の形の種類で1回だけ数える。
        masks.sort_by_key(|(range, ..)| (range.start, std::cmp::Reverse(range.end)));
        let mut merged: Vec<(Range<usize>, &'static str, usize)> = Vec::new();
        for (range, kind, origin) in masks {
            match merged.last_mut() {
                Some((last, ..)) if range.start < last.end => last.end = last.end.max(range.end),
                _ => merged.push((range, kind, origin)),
            }
        }
        let mut out = String::with_capacity(hold.saturating_sub(cut));
        let mut done = cut;
        for (range, kind, origin) in merged {
            out.push_str(&joined[done..range.start]);
            out.push_str(&mask(kind));
            if origin < cut {
                seam.rest.add(kind);
            } else if origin < held_end {
                seam.held.add(kind);
            } else {
                found.add(kind);
            }
            done = range.end;
        }
        out.push_str(&joined[done..hold]);
        *text = out;

        let held = joined[hold..].to_string();
        let (open, counted) = if open.is_some() && stays {
            (open, true)
        } else if held.is_empty() {
            (open_at(&joined, hold, &secrets), false)
        } else {
            (None, false)
        };
        let kept = last_chars(&joined[..hold], tail_chars()).to_string();
        let fresh = kept.len().saturating_sub(hold - cut);
        self.tails.insert(
            session.clone(),
            Tail {
                turn: turn.clone(),
                text: kept,
                held,
                open,
                counted,
                fresh,
            },
        );
        (seam, found)
    }

    /// 途中経過の末尾を捨てる（発言が届いたとき）。
    fn forget_tail(&mut self, session: &SessionId) {
        self.tails.remove(session);
    }

    /// セッションの分をみな捨てる（ターンの外に出たとき）。
    fn forget(&mut self, session: &SessionId) {
        self.tails.remove(session);
        self.tools.remove(session);
    }

    /// ツールの呼び出しの名前を覚える。古いものから捨てる。
    fn remember_tool(&mut self, session: &SessionId, id: &str, name: &str) {
        let names = self.tools.entry(session.clone()).or_default();
        names.retain(|(known, _)| known != id);
        if names.len() == TOOL_NAMES_KEPT {
            names.pop_front();
        }
        names.push_back((id.to_string(), name.to_string()));
    }

    fn tool_name(&self, session: &SessionId, id: &str) -> Option<&str> {
        self.tools
            .get(session)?
            .iter()
            .rev()
            .find(|(known, _)| known == id)
            .map(|(_, name)| name.as_str())
    }
}

/// 発言の本文を、ブロックごとに伏字にして、伏せたものを出どころ（文・ツールの入力・ツールの結果。
/// ツールの名前が分かれば添える）ごとに返す。ツールの呼び出しの名前は `tails` に覚える。
fn redact_message_by_source(
    message: &mut ConversationMessage,
    tails: &mut DeltaTails,
) -> Vec<(String, Found)> {
    let mut sources: Vec<(String, Found)> = Vec::new();
    for block in &mut message.blocks {
        let mut found = Found::default();
        let source = match block {
            ContentBlock::Text(text) => {
                redact_in_place(&mut text.text, &mut found);
                "発言の文".to_string()
            }
            ContentBlock::ToolUse(tool) => {
                tails.remember_tool(&message.session, &tool.tool_use_id, &tool.name);
                redact_in_place(&mut tool.input_preview, &mut found);
                format!("ツール {} の入力", redacted(&tool.name))
            }
            ContentBlock::ToolResult(result) => {
                redact_in_place(&mut result.preview, &mut found);
                tails
                    .tool_name(&message.session, &result.tool_use_id)
                    .map_or_else(
                        || "ツールの結果".to_string(),
                        |name| format!("ツール {} の結果", redacted(name)),
                    )
            }
            ContentBlock::Attachment(_) | ContentBlock::Omitted(_) => continue,
        };
        if found.is_empty() {
            continue;
        }
        match sources.iter_mut().find(|(known, _)| *known == source) {
            Some((_, known)) => known.merge(found),
            None => sources.push((source, found)),
        }
    }
    sources
}

/// 伏せたことを journal に出す1行。セッションと出どころと、種類と件数だけで、値は入れない。
fn redacted_line(session: &SessionId, source: &str, found: &Found) -> String {
    format!(
        "deck-service: セッション {} の{source}に秘密か個人情報の形の文字列があったので、保存する前に伏せた（{found}）",
        session.0
    )
}

/// エージェントの出来事（発言と途中経過）を、保存して配る前に伏字にする。伏せたら、セッションと
/// 出どころ（発言の文・ツールの入力・ツールの結果・途中経過。ツールは名前が分かれば添える）と、種類と
/// 件数だけを journal に出す（値は出さない）。
///
/// 途中経過（`MessageDelta`）は、`tails` で前の途中経過とつないで伏せる。秘密の形の頭になりうる末尾は
/// 次の途中経過まで差し控え、伏せた秘密の形の続きは落とす（#617）。もう出した文から始まってまたがった
/// 形は伏せられないので、種類と件数だけを journal に出す。そのターンの発言が届けば、画面は途中経過を
/// 発言（伏せたもの）に置き換える。
pub(crate) fn redact_events(events: &mut [DeckEvent], tails: &mut DeltaTails) {
    for line in redact_events_lines(events, tails) {
        eprintln!("{line}");
    }
}

/// [`redact_events`] の本体。journal に出す行を返す。
fn redact_events_lines(events: &mut [DeckEvent], tails: &mut DeltaTails) -> Vec<String> {
    let mut lines = Vec::new();
    for event in events {
        match event {
            DeckEvent::MessageAppended(message) => {
                tails.forget_tail(&message.session);
                for (source, found) in redact_message_by_source(message, tails) {
                    lines.push(redacted_line(&message.session, &source, &found));
                }
            }
            DeckEvent::MessageDelta(delta) => {
                let (seam, found) = tails.pass(&delta.session, &delta.turn_id, &mut delta.text);
                lines.extend(seam.lines(&delta.session));
                if !found.is_empty() {
                    lines.push(redacted_line(&delta.session, "途中経過", &found));
                }
            }
            DeckEvent::SessionUpdated(session)
                if !matches!(
                    session.state,
                    SessionState::Working
                        | SessionState::WaitingPermission
                        | SessionState::WaitingInput
                        | SessionState::Queued
                ) =>
            {
                tails.forget(&session.id);
            }
            _ => {}
        }
    }
    lines
}

/// 判断待ちを、画面と出来事に出す前に秘密だけ伏字にする（個人情報の形は伏せない。許可する前に、送り先の
/// メールアドレスなどを見て決められるように）。保存したものはそのまま（許可したときに元の入力で
/// 動かすため）。伏せたら、入力を直して許可する（`can_edit`）を外す。伏せた文から直すと、伏字が
/// そのまま入力になるため。選択肢は添字で答えるので、伏せても答えは変わらない。
pub(crate) fn redact_attention(item: &mut AttentionItem) -> Found {
    let mut found = Found::default();
    redact_secrets_in_place(&mut item.ask, &mut found);
    item.options
        .iter_mut()
        .for_each(|option| redact_secrets_in_place(option, &mut found));
    if let Some(premise) = &mut item.premise {
        redact_secrets_in_place(premise, &mut found);
    }
    if let Some(permission) = &mut item.permission {
        redact_secrets_in_place(&mut permission.input_preview, &mut found);
    }
    if let Some(how) = item.reversal.as_mut().and_then(|plan| plan.how.as_mut()) {
        redact_secrets_in_place(how, &mut found);
    }
    if let Some(display) = &mut item.display {
        redact_secrets_in_place(&mut display.title, &mut found);
        for text in [
            &mut display.recommendation,
            &mut display.permission_input,
            &mut display.answer_summary,
        ]
        .into_iter()
        .flatten()
        {
            redact_secrets_in_place(text, &mut found);
        }
        if let Some(impact) = &mut display.impact {
            for text in impact
                .files
                .iter_mut()
                .chain(&mut impact.commands)
                .chain(&mut impact.destinations)
            {
                redact_secrets_in_place(text, &mut found);
            }
            for diff in &mut impact.diffs {
                redact_secrets_in_place(&mut diff.path, &mut found);
                redact_secrets_in_place(&mut diff.before, &mut found);
                redact_secrets_in_place(&mut diff.after, &mut found);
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

    /// 文字で書いた改行の直後は語の頭とみなす。語の途中にある形は、今までどおり伏せない。
    #[test]
    fn a_token_after_an_escaped_newline_is_hidden() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        for before in [
            "A\\n",
            "A\\r\\n",
            "\\t",
            "\\u000a",
            "あ\\u000A",
            "\\b",
            "\\f",
            "\\0",
        ] {
            let hidden = redacted(&format!("{before}{token}"));
            assert_eq!(hidden, format!("{before}[伏字: GitHub のトークン]"));
        }
        for before in ["n", "A", "u000a", "\\x"] {
            let text = format!("{before}{token}");
            assert_eq!(redacted(&text), text);
        }
    }

    /// 鍵や番号の直前に来る、語の続きではない書き方：端末の色など、URL の逃がし、文字で書いた改行など。
    const ESCAPES: [&str; 65] = [
        "\u{1b}[32m",
        "\u{1b}[1;38;2;255;100;0m",
        "\u{1b}[m",
        "\u{1b}[K",
        "\u{1b}[0K",
        "\u{1b}[?25h",
        "\u{1b}(B",
        "\u{1b}7",
        "\u{9b}32m",
        "[32m",
        "語[0;1m",
        "\\x1b[32m",
        "\\x1B[m",
        "\\u001b[1;32m",
        "\\u001B[K",
        "\\u{1b}[K",
        "\\033[0K",
        "\\e[K",
        "^[[32m",
        "^[[K",
        "␛[K",
        "%1B%5B32m",
        "%1b[K",
        "token%3D",
        "a%3d",
        "a%253D",
        "a%25253D",
        "q=%20",
        "x%0A",
        "A\\n",
        "A\\r\\n",
        "a\\t",
        "\\0",
        "\\u000a",
        "番\\u53f7",
        "\\x0a",
        "\\x3D",
        "\\012",
        // `;` や `?` まで逃がした URL と、終わりの英字の前に空白の入る形（#1637）。
        "%1B%5B1%3B32m",
        "%1b%5b1%3b38%3b2%3b255%3b100%3b0m",
        "%5B1%3B32m",
        "%1B%5B%3F25h",
        "%1B%5B2%20q",
        "%1B%28B",
        "\u{1b}[2 q",
        "\u{1b}[!p",
        "\u{9b}2 q",
        "\\x1b[2 q",
        // 文字で書いた1文字と、文字で書いた ESC に続く短い形。
        "\\a",
        "\\v",
        "\\U0001f600",
        "あ\\U0001F4DE",
        "\\^[7",
        "^[8",
        "\\0337",
        "\\x1b7",
        "\\u001bc",
        "\\e8",
        "%1B7",
        // メールの逃がし。
        "=3D",
        "token=3D",
        "a=0A",
        "=0D=0A",
        "=3A",
        "=E5=8F=B7",
    ];

    /// 語の途中の書き方。逃がしに似ていても、形がそろわなければ語の続き。
    const WORDS: [&str; 34] = [
        "m",
        "32m",
        "ESC32m",
        "[m",
        "[K",
        "[32K",
        "[;m",
        "3D",
        "%3",
        "%G1",
        "a%x3D",
        "x1b",
        "\\x3",
        "u000a",
        "%5B%3Bm",
        "%5B32K",
        "1%3B32m",
        "[2 q",
        "[2 m",
        "%5B2%20m",
        "\u{1b}[2  q",
        "\\c",
        "\\V",
        "\\U1f600",
        "\\U0001f60",
        "U0001f600",
        "\\ex",
        "\\0339",
        "=3",
        "=3d",
        "=1A",
        "=20",
        "=B7",
        "=3D=B7",
    ];

    #[test]
    fn a_token_after_an_escape_is_hidden() {
        let token = github_token();
        for before in ESCAPES {
            let text = format!("{before}{token} 後");
            let hidden = format!("{before}[伏字: GitHub のトークン] 後");
            assert_eq!(redacted(&text), hidden, "{before:?}");
            assert_eq!(kind_in(&text), Some("GitHub のトークン"), "{before:?}");
            // 途中経過が短く分かれて届いても、逃がしの途中で割れても同じ。
            for size in [1, 2, 3, 5, 7, 20] {
                let (out, ..) = stream(&chunks(&text, size));
                assert_eq!(out, hidden, "{before:?} {size}");
            }
        }
        for before in WORDS {
            let text = format!("{before}{token} 後");
            assert_eq!(redacted(&text), text, "{before:?}");
        }
    }

    #[test]
    fn a_number_after_an_escape_is_hidden() {
        for (number, kind) in [
            ("090-1234-5678", PHONE),
            ("09012345678", PHONE),
            ("+81 90-1234-5678", PHONE),
            ("(03)1234-5678", PHONE),
            ("4111 1111 1111 1111", CARD),
            ("4111111111111111", CARD),
        ] {
            for before in ESCAPES {
                let text = format!("{before}{number} 後");
                assert_eq!(
                    redacted(&text),
                    format!("{before}[伏字: {kind}] 後"),
                    "{before:?} {number}"
                );
            }
            // かっこのあとの数字は、かっこの前が何でも番号の頭として見る（前から）。
            for before in WORDS.iter().filter(|_| !number.starts_with('(')) {
                let text = format!("{before}{number} 後");
                assert_eq!(kinds(&text), "", "{before:?} {number}");
            }
        }
    }

    /// `+` を逃がした国際の形の電話番号（#1637）。
    #[test]
    fn a_phone_number_with_an_escaped_plus_is_hidden() {
        for text in [
            "%2B81-90-1234-5678",
            "%2b81-3-1234-5678",
            "%2B819012345678",
            "%252B81-90-1234-5678",
            "%2B81%2090-1234-5678",
            "%2B81+90-1234-5678",
            "%2B81 (0)90-1234-5678",
            "\\u002B81 90-1234-5678",
            "\\u002b819012345678",
            "\\x2B81-90-1234-5678",
        ] {
            for before in ["", "tel=", "番号", "a%3D", "\\n"] {
                assert_eq!(
                    redacted(&format!("{before}{text}&b=1")),
                    format!("{before}[伏字: 電話番号]&b=1"),
                    "{before:?} {text}"
                );
            }
        }
        for text in [
            "2B81-90-1234-5678",
            "%2C81-90-1234-5678",
            "%2B82-90-1234-5678",
            "a%2B81-90-1234-5678",
            "%2B81-90-1234-56789",
            "%2B81%2B90-1234-5678",
            "u002B81-90-1234-5678",
            "\\u002B1-90-1234-5678",
            "+81+90-1234-5678",
            "x=%2B8190",
        ] {
            assert_eq!(kinds(text), "", "{text}");
        }
    }

    /// 番号とメールが重なったら、遠いほうの終わりまでを、前のものの種類で1つに伏せる（#1637）。
    #[test]
    fn overlapping_personal_information_is_hidden_to_its_end() {
        for (text, hidden) in [
            (
                "電話(03)1234-5678%0Ataro@corp.co.jp です",
                "電話[伏字: 電話番号] です",
            ),
            ("+81 90-1234-5678%20taro@corp.co.jp", "[伏字: 電話番号]"),
            ("%2B81 90-1234-5678%20taro@corp.co.jp", "[伏字: 電話番号]"),
            (
                "4111 1111 1111 1111%2Ctaro@corp.co.jp 後",
                "[伏字: カード番号] 後",
            ),
            // 重ならないものは、別々のまま。
            (
                "(03)1234-5678 taro@corp.co.jp",
                "[伏字: 電話番号] [伏字: メールアドレス]",
            ),
            (
                "(03)1234-5678\\ttaro@corp.co.jp",
                "[伏字: 電話番号]\\[伏字: メールアドレス]",
            ),
            // 伏せない宛先は、番号とつながっていても残す。
            (
                "(03)1234-5678%0Ataro@example.com",
                "[伏字: 電話番号]%0Ataro@example.com",
            ),
        ] {
            assert_eq!(redacted(text), hidden, "{text}");
            let (out, _, found) = stream(&[text]);
            assert_eq!(out, hidden, "{text}");
            assert_eq!(
                found.kinds().map(|(_, count)| count).sum::<u32>() as usize,
                hidden.matches("[伏字").count(),
                "{text}"
            );
        }
        let token = github_token();
        assert_eq!(
            redacted(&format!("https://{token}@github.com/o/r.git")),
            "https://[伏字: GitHub のトークン]@github.com/o/r.git",
            "秘密に重なる個人情報の形は、今までどおり秘密だけを伏せる"
        );
    }

    /// 鍵につながった個人情報は、鍵の外の分を伏せる（#1637）。URL の `鍵@ホスト` は、鍵だけを伏せる。
    #[test]
    fn personal_information_joined_to_a_secret_is_hidden_outside_it() {
        let token = github_token();
        let (key, mail) = ("[伏字: GitHub のトークン]", "[伏字: メールアドレス]");
        for (text, hidden) in [
            ("=3DKEY%20taro.y@corp.co.jp", "={mail}{key}{mail}"),
            ("=KEY%20taro.y@corp.co.jp", "={key}{mail}"),
            (
                "%1B%5B1%3B32mKEY%0Ataro.y@corp.co.jp 後",
                "{mail}{key}{mail} 後",
            ),
            ("\\aKEY-taro.y@corp.co.jp", "\\{mail}{key}{mail}"),
            ("\\vKEY%2Ctaro.y@corp.co.jp", "\\{mail}{key}{mail}"),
            (
                "\u{1b}[2 qKEY%20taro.y@corp.co.jp",
                "\u{1b}[2 {mail}{key}{mail}",
            ),
            (
                "taro%0AKEY%0AKEY%0Ajiro@corp.co.jp",
                "{mail}{key}{mail}{key}{mail}",
            ),
            // 前が URL でなければ、ホストも伏せる（鍵に、メールの名前がつながったのかもしれない）。
            ("=3DKEY@corp.co.jp", "={mail}{key}{mail}"),
            ("tel:KEY@corp.co.jp", "tel:{key}{mail}"),
            // URL なら、ホストを残す。
            ("https://KEY@github.com/o", "https://{key}@github.com/o"),
            (
                "https://o-x:KEY@github.com/o",
                "https://o-x:{key}@github.com/o",
            ),
            (
                "https:\\/\\/o:KEY@github.com",
                "https:\\/\\/o:{key}@github.com",
            ),
            (
                "u=https%3A%2F%2Fo%3AKEY@github.com",
                "u=https%3A%2F%2Fo%3A{key}@github.com",
            ),
            ("u=%2f%2fKEY@github.com", "u=%2f%2f{key}@github.com"),
        ] {
            let text = text.replace("KEY", &token);
            let hidden = hidden.replace("{key}", key).replace("{mail}", mail);
            assert_eq!(redacted(&text), hidden, "{text}");
            assert_eq!(stream(&[&text]).0, hidden, "{text}");
        }
        // 鍵の区切りに見える `-` から始まる番号が、鍵の終わりより先まで続くもの。
        let slack = ["xoxb-", "a1b2c3d4e5fg"].concat();
        assert_eq!(
            redacted(&format!("{slack}-090 1234 5678 後")),
            "[伏字: Slack のトークン][伏字: 電話番号] 後"
        );
        // 鍵と個人情報が何千も並んでも、手間取らない。
        let began = std::time::Instant::now();
        let many = format!("{token} taro@corp.co.jp ").repeat(4_000);
        assert!(!redacted(&many).contains("taro"));
        let took = began.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    /// もう出した分にかかる個人情報の形があっても、これから出す分から始まる形は伏せる（#1637）。
    #[test]
    fn personal_information_after_the_seam_is_hidden_even_if_another_crosses_it() {
        let phone = "[伏字: 電話番号]";
        for (parts, hidden, split) in [
            // メールは `8642%0A…` から始まる。もう出した分があるので、番号だけを伏せて、メールは数える。
            (
                ["(03)5791-8642%0A", "090-1357-2468@docomo.ne.jp"],
                "{p}%0A{p}@docomo.ne.jp",
                "メールアドレス 1 件",
            ),
            (
                ["(03)5791-8642%20", "08013572468@docomo.ne.jp です"],
                "{p}%20{p}@docomo.ne.jp です",
                "メールアドレス 1 件",
            ),
            // `(` だけが先に出ていても、番号の数字は全部伏せるので、境目の数には入れない。
            (["tel=3D(", "03)5791-8642"], "tel=3D({p}", ""),
            (["\\a(", "03)5791-8642"], "\\a({p}", ""),
            (["\u{1b}[2 q(", "03)5791-8642"], "\u{1b}[2 q({p}", ""),
            (["電話 (", "03)5791-8642 後"], "電話 ({p} 後", ""),
            // 名前がもう出ていれば、あとのホストが別のメールの名前として伏せられても数える。
            (
                ["taro@", "corp.co%0Ajiro@corp.co.jp"],
                "taro@[伏字: メールアドレス]",
                "メールアドレス 1 件",
            ),
            // 数字がもう出ていれば、今までどおり残りを出して数える。
            (
                ["電話 (03", ")5791-8642"],
                "電話 (03)5791-8642",
                "電話番号 1 件",
            ),
        ] {
            let (out, seam, _) = stream(&parts);
            assert_eq!(out, hidden.replace("{p}", phone), "{parts:?}");
            assert_eq!(seam.split.to_string(), split, "{parts:?}");
        }
        // もう伏せた番号につながったメールがまたがったら、メールとして数える。
        for parts in [
            ["(03)5791-8642%0Ata", "ro@corp.co.jp"],
            ["090-1357-2468@corp", ".co.jp"],
        ] {
            let (_, seam, _) = stream(&parts);
            assert_eq!(seam.split.to_string(), "メールアドレス 1 件", "{parts:?}");
        }
    }

    /// 逃がしに似た形が並ぶ長い文でも、長さの2乗の時間はかからない。
    #[test]
    fn long_texts_of_escapes_are_quick() {
        let began = std::time::Instant::now();
        for part in [
            "1",
            "%25",
            "25",
            "%3B",
            "%2B81",
            "1;",
            "\u{1b}[1;",
            "\u{1b}[2 ",
            "\\0337",
            "\\U0001f600",
            "=E5",
            "=3D1",
            "%1B%5B1%3B32m",
            "%2525252B81-90-1234-5678",
            "(03)1234-5678%20a@corp.jp",
            "%1B%5B1%3B32mghp_",
        ] {
            let text = part.repeat(60_000 / part.len());
            let _ = redact(&text);
            // 終わりに英字が来るたびに、前を読み直す形。
            let _ = redact(&format!("{text}mghp_").repeat(2));
        }
        let took = began.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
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

    /// 説明の文では、終わりの行がなくても、あとの説明を残す。鍵の中身は残さない。
    #[test]
    fn a_note_about_a_key_header_keeps_what_follows() {
        let header = format!("{KEY_DASHES}{KEY_BEGIN} {KEY_KIND}{KEY_DASHES}");
        assert_eq!(
            redacted_note(&format!(
                "表に `{header}` がない。直すのは a.rs。\n再現: cargo test"
            )),
            "表に `[伏字: 秘密鍵]` がない。直すのは a.rs。\n再現: cargo test"
        );
        let body = "MIIEowIBAAKCAQEA/+x9".repeat(3);
        let token = github_token();
        for text in [
            format!("{header}\n{body}\n{body}\nここで切れた。{token}"),
            format!("+{header}\n+Proc-Type: 4,ENCRYPTED\n+\n+{body}\nここで切れた。{token}"),
            format!("{header}\\n{body}\\n{header} ここで切れた。{token}"),
        ] {
            let note = redacted_note(&text);
            assert!(!note.contains("MIIEow") && !note.contains(&token), "{note}");
            assert!(
                !note.contains(KEY_BEGIN) && note.contains("ここで切れた"),
                "{note}"
            );
        }
        // 狭い折り返し、`/` の別の書き方、base64url でも、中身は残さない。
        let body = "MIIEowIBAAKCAQEAx9Yz7Qk/3Rv+Tn5bWc8LpJ2h/G6sDf4Ua0eXmN1oViZrHtCy";
        let wrapped = |width: usize| {
            let bytes = body.as_bytes().chunks(width);
            let lines: Vec<&str> = bytes.map(|b| std::str::from_utf8(b).unwrap()).collect();
            lines.join("\n")
        };
        for body in [
            wrapped(16),
            wrapped(20),
            wrapped(23),
            body.replace('/', "\\/"),
            body.replace('/', "%2F"),
            body.replace('/', "_").replace('+', "-"),
        ] {
            let note = redacted_note(&format!("{header}\n{body}\nここで切れた。"));
            let left = note
                .replace(&mask(PRIVATE_KEY), "")
                .replace("ここで切れた。", "");
            // 最後の行の、短い切れ端だけは残りうる。
            assert!(left.trim().len() < KEY_BODY_NEXT_MIN, "{body}: {left}");
        }
        // 道のり・URL・SHA・ふつうの英文は残す。
        for text in [
            "crates/deck-service/src/service/merge_queue/review.rs:314 を直す",
            "apps/apple/DeckKit/Sources/DeckKit/Networking/ApiV2Client.swift を直す",
            "https://github.com/sorairodesk/projectdeck/pull/1532 と同じ",
            "4431fcb4eb9b2931bb2bc12347dd34c10e5c6688 で入った",
            "The header alone is masked. Something else follows: a_long_test_name_in_snake_case",
        ] {
            let note = redacted_note(&format!("`{header}` のあと。{text}"));
            assert!(note.ends_with(text), "{note}");
        }
        let anthropic = format!("sk-ant-api03-{}", "abc-DEF_".repeat(4));
        let note = redacted_note(&format!("{header} {anthropic} 終"));
        assert_eq!(note, "[伏字: 秘密鍵] [伏字: Anthropic の API キー] 終");
        // 頭の行がいくつあっても落ちない。
        assert!(!redacted_note(&header.repeat(5000)).contains(KEY_BEGIN));
        // 終わりの行があれば、間をすべて伏せる。
        let whole = format!("前 {} 後 {header} 終", key(&["MIIE", "ab"]));
        assert_eq!(
            redacted_note(&whole),
            "前 [伏字: 秘密鍵] 後 [伏字: 秘密鍵] 終"
        );
        assert_eq!(redacted_note("ふつうの文"), "ふつうの文");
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

    fn turn(name: &str) -> Option<TurnId> {
        Some(TurnId(name.into()))
    }

    /// 途中経過を1つ通して、出す文と、境目で見つけたものと、その中だけで伏せたものを返す。
    fn pass(
        tails: &mut DeltaTails,
        session: &SessionId,
        turn: &Option<TurnId>,
        text: &str,
    ) -> (String, Seam, Found) {
        let mut text = text.to_string();
        let (seam, found) = tails.pass(session, turn, &mut text);
        (text, seam, found)
    }

    /// 同じセッション・同じターンの途中経過をつぎつぎに通して、出した文をつないだものと、境目で
    /// 見つけたもの・伏せたものの合計を返す。
    fn stream<S: AsRef<str>>(pieces: &[S]) -> (String, Seam, Found) {
        let s = SessionId("s1".into());
        let t = turn("t1");
        let mut tails = DeltaTails::default();
        let mut out = String::new();
        let mut total = Seam::default();
        let mut found = Found::default();
        for piece in pieces {
            let (text, seam, hit) = pass(&mut tails, &s, &t, piece.as_ref());
            out.push_str(&text);
            total.split.merge(seam.split);
            total.held.merge(seam.held);
            total.rest.merge(seam.rest);
            found.merge(hit);
        }
        (out, total, found)
    }

    /// 文字の切れ目で `size` 文字ずつに分ける。
    fn chunks(text: &str, size: usize) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        chars
            .chunks(size)
            .map(|piece| piece.iter().collect())
            .collect()
    }

    /// 2つの途中経過にまたがる秘密の形は、末尾を差し控えて、つないでから伏せる（#617）。
    #[test]
    fn a_secret_split_across_two_deltas_is_hidden() {
        let token = github_token();
        let s = SessionId("s1".into());
        let t = turn("t1");
        // 値の途中で割れたとき、先頭の文字そのものが割れたとき、先頭の文字のすぐあと、最後の1文字の前。
        for at in [10, 2, 4, token.len() - 1] {
            let (left, right) = token.split_at(at);
            let mut tails = DeltaTails::default();
            let (first, seam, _) = pass(&mut tails, &s, &t, &format!("鍵は{left}"));
            assert_eq!(first, "鍵は", "{at}: 頭になりうる末尾は出さない");
            assert!(seam.is_empty());
            let (second, seam, found) = pass(&mut tails, &s, &t, &format!("{right}です"));
            assert_eq!(second, "[伏字: GitHub のトークン]です", "{at}");
            assert_eq!(seam.held.to_string(), "GitHub のトークン 1 件", "{at}");
            assert!(seam.split.is_empty() && seam.rest.is_empty() && found.is_empty());
        }

        // 日本語のすぐ横で割れたとき（前の途中経過は何も差し控えない）。次の途中経過の中だけで伏せる。
        let (out, seam, found) = stream(&["鍵は".to_string(), format!("{token}です")]);
        assert_eq!(out, "鍵は[伏字: GitHub のトークン]です");
        assert!(seam.is_empty());
        assert_eq!(found.to_string(), "GitHub のトークン 1 件");
    }

    /// 3つ以上の短い途中経過に分かれても、そろったところで1回だけ伏せて数える。
    #[test]
    fn a_secret_split_across_many_short_deltas_is_hidden_once() {
        let token = github_token();
        let text = format!("鍵は {token} おわり");
        // 文字で書いた改行の直後（コードの `printf` など）も、語の頭として差し控える。
        let escaped = format!("printf 'A\\n{token}' おわり");
        for size in [1, 3, 5, 7] {
            let (out, _, _) = stream(&chunks(&escaped, size));
            assert_eq!(
                out, "printf 'A\\n[伏字: GitHub のトークン]' おわり",
                "{size}"
            );
            let (out, seam, found) = stream(&chunks(&text, size));
            assert_eq!(out, "鍵は [伏字: GitHub のトークン] おわり", "{size}");
            assert_eq!(seam.held.to_string(), "GitHub のトークン 1 件", "{size}");
            assert!(seam.split.is_empty() && seam.rest.is_empty() && found.is_empty());
        }
    }

    /// 長い秘密鍵が3つ以上の途中経過にまたがっても、頭の行を差し控えて伏せ、本体と終わりの行は落とす。
    #[test]
    fn a_long_private_key_over_many_deltas_is_hidden() {
        let body = [
            "MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn",
            "/ygWyF8PbnGy0AHB7MaKkqRWw9w",
        ];
        let text = format!("見て\n{}\nおわり", key(&body));
        for size in [3, 7, 16] {
            let (out, seam, found) = stream(&chunks(&text, size));
            assert_eq!(out, "見て\n[伏字: 秘密鍵]\nおわり", "{size}");
            assert!(!out.contains("MIIE"));
            assert_eq!(seam.held.to_string(), "秘密鍵 1 件", "{size}");
            assert_eq!(seam.rest.to_string(), "秘密鍵 1 件", "{size}");
            assert!(seam.split.is_empty() && found.is_empty(), "{size}");
        }
        // 頭の行が1つの途中経過に収まると、その中で伏せ、続く本体と終わりの行を落とす。
        let lines = [
            format!("見て\n{KEY_DASHES}{KEY_BEGIN} RSA {KEY_KIND}{KEY_DASHES}"),
            "\nMIIEpAIBAAKCAQEA".to_string(),
            "more body\n-----".to_string(),
            format!("{KEY_END_WORD} RSA {KEY_KIND}{KEY_DASHES}\nおわり"),
            "次の文".to_string(),
        ];
        let (out, seam, found) = stream(&lines);
        assert_eq!(out, "見て\n[伏字: 秘密鍵]\nおわり次の文");
        assert_eq!(seam.rest.to_string(), "秘密鍵 1 件");
        assert_eq!(found.to_string(), "秘密鍵 1 件");
        assert!(seam.split.is_empty() && seam.held.is_empty());
    }

    /// どこで2つや3つに割れても、秘密の値は出ない。
    #[test]
    fn no_split_point_lets_a_secret_out() {
        let token = github_token();
        let aws = format!("{}{}", "AKIA", "ABCDEFGHIJ123456");
        let anthropic = format!("{}{}", "sk-ant-", "api03-Abc_def-GHI_jkl-MNO");
        let text = format!(
            "前 {token} 中\n{}\n後 {aws}。--- {anthropic}",
            key(&["MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn"])
        );
        let values = [&token[4..], "MIIEpAIB", &aws[4..], &anthropic[7..]];
        let cuts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        let whole = redacted(&text);
        for &a in &cuts {
            let (out, _, _) = stream(&[&text[..a], &text[a..]]);
            assert_eq!(out, whole, "{a}");
            for value in values {
                assert!(!out.contains(value), "{a}: {out}");
            }
        }
        for &a in &cuts {
            for &b in cuts.iter().filter(|&&b| b > a) {
                let (out, _, _) = stream(&[&text[..a], &text[a..b], &text[b..]]);
                assert_eq!(out, whole, "{a} {b}");
                for value in values {
                    assert!(!out.contains(value), "{a} {b}: {out}");
                }
            }
        }
    }

    /// まれな割れ方でも値を出さない。出した文の中の別の頭の行、伏せた個人情報の形の中の先頭の文字、
    /// 別の先頭の文字を中に持つトークン、1つの途中経過に鍵の頭の行が2つあるとき。
    #[test]
    fn unusual_splits_do_not_let_a_secret_out() {
        let key = key(&["MIIEBODYSECRET"]);
        let body = "abcdefghijklmnopqrstuvwxyz0123456789";
        for pieces in [
            vec![
                format!(
                    "{KEY_DASHES}{KEY_BEGIN} x{} {KEY_DASHES}{KEY_BEGIN} RSA PRIV",
                    "y".repeat(49)
                ),
                format!(
                    "ATE KEY{KEY_DASHES}\nMIIEBODYSECRET\n{KEY_DASHES}{KEY_END_WORD} RSA {KEY_KIND}{KEY_DASHES}\nok"
                ),
            ],
            vec![format!("Run: {KEY_DASHES}{KEY_BEGIN} a@b.co "), key.clone()],
            vec![
                format!("{KEY_DASHES}{KEY_BEGIN} {} ", github_token()),
                key.clone(),
            ],
            vec!["mail a@b.gh".to_string(), format!("p_{body} end")],
            vec!["mail a@b.sk".to_string(), format!("-ant-api03-{body} end")],
            vec![
                format!("x {}1234567890-{}0123456789ABCDEF", "xoxb-", "AKIA"),
                "-abcdefSECRET end".to_string(),
            ],
            vec![
                format!(
                    "x {}ABCDEFGHIJKLMNOPQRSTUV_{}",
                    "github_pat_",
                    github_token()
                ),
                "_SECRET end".to_string(),
            ],
            vec![
                format!(
                    ".{KEY_DASHES}{KEY_BEGIN} OPENSSH {KEY_KIND}{KEY_DASHES}\n{KEY_DASHES}{KEY_BEGIN} CERTIFICATE{KEY_DASHES}\nMIIBCERT\n{KEY_DASHES}{KEY_END_WORD} CERTIFICATE"
                ),
                format!(
                    "{KEY_DASHES} {KEY_DASHES}{KEY_BEGIN} OPENSSH {KEY_KIND}{KEY_DASHES}, {KEY_DASHES}{KEY_END_WORD}\n-----B"
                ),
                format!("EGIN RSA {KEY_KIND}{KEY_DASHES}\nMIIEBODYSE"),
                format!("CRET\n{KEY_DASHES}{KEY_END_WORD} RSA {KEY_KIND}{KEY_DASHES}\n終"),
            ],
        ] {
            let (out, _, _) = stream(&pieces);
            for value in ["BODYSECRET", &body[..20], "SECRET", &github_token()[4..]] {
                assert!(!out.contains(value), "{pieces:?}: {out}");
            }
        }
    }

    /// 頭の行のあとに、終わりの行の頭だけや、証明書の終わりの行があっても、続く別の鍵の頭の行を「終わり」と
    /// 読まない（#1542）。どこで割れて届いても同じ。
    #[test]
    fn the_header_of_the_next_key_is_not_a_footer() {
        let header = format!("{KEY_DASHES}{KEY_BEGIN} {KEY_KIND}{KEY_DASHES}");
        let mark = format!("{KEY_DASHES}{KEY_END_WORD}");
        let certificate = format!("{mark} CERTIFICATE{KEY_DASHES}");
        let key = key(&["MIIEBODYSECRET"]);
        for text in [
            format!("{header} の形。`{mark}` で終わる。\n{key}\n後"),
            format!("{header} の形。`{mark}` で終わる。{key}\n後"),
            format!("{header}\n{mark}\n{key}\n後"),
            format!("{header}\nMIIBCERT\n{certificate}\n{key}\n後"),
            format!("{header}\\n{certificate}\\n{key}\n後"),
        ] {
            for out in [redacted(&text), redacted_note(&text)] {
                assert!(!out.contains("SECRET"), "{text}\n→ {out}");
                assert!(out.ends_with("\n後"), "{text}\n→ {out}");
            }
            for (at, _) in text.char_indices() {
                let (out, _, _) = stream(&[&text[..at], &text[at..]]);
                assert!(!out.contains("SECRET"), "{at}: {text}\n→ {out}");
            }
        }
    }

    /// 終わりの行の名前が変わっていても、終わりの行と読む。鍵を探す正規表現やひな形に触れた文で、あとの文まで
    /// 消さず、数字の入った名前の鍵の、短い行も残さない。
    #[test]
    fn a_footer_may_have_any_name() {
        for name in [
            "",
            "ED25519 ",
            "ML-DSA-65 ",
            "[A-Z ]*",
            "{kind} ",
            "\u{1b}[0m RSA ",
        ] {
            let text = format!(
                "前 {KEY_DASHES}{KEY_BEGIN} {name}{KEY_KIND}{KEY_DASHES}\nMIIE\nab12\n\
                 {KEY_DASHES}{KEY_END_WORD} {name}{KEY_KIND}{KEY_DASHES} 後"
            );
            assert_eq!(redacted(&text), "前 [伏字: 秘密鍵] 後", "{name}");
            assert_eq!(redacted_note(&text), "前 [伏字: 秘密鍵] 後", "{name}");
        }
    }

    /// 乱数で選んだ形を区切りでつなぎ、乱数の位置で割っても、まとめて伏せたときに出ない値は出ない。
    #[test]
    fn random_splits_do_not_let_a_secret_out() {
        let token = github_token();
        let pieces = [
            token.clone(),
            format!("{}{}", "AKIA", "ABCDEFGHIJ123456"),
            format!("{}{}", "sk-ant-", "api03-Abc_def-GHI_jkl-MNO"),
            format!("{}{}", "xoxb-", "123456789012-abcdefXYZ"),
            format!("{}{}", "github_pat_", "ABCDEFGHIJKLMNOPQRSTUV_xyzSECRET"),
            key(&["MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn"]),
            key(&["QQQQBODYQQQQ"]),
            format!("{KEY_DASHES}{KEY_BEGIN} OPENSSH {KEY_KIND}{KEY_DASHES}"),
            format!("{KEY_DASHES}{KEY_END_WORD} OPENSSH {KEY_KIND}{KEY_DASHES}"),
            format!(
                "{KEY_DASHES}{KEY_BEGIN} CERTIFICATE{KEY_DASHES}\nMIIBCERT\n{KEY_DASHES}{KEY_END_WORD} CERTIFICATE{KEY_DASHES}"
            ),
            format!("{KEY_DASHES}{KEY_END_WORD}"),
            "mail a@b.co".to_string(),
            "090-1234-5678".to_string(),
            "日本語".to_string(),
            "word".to_string(),
            "gh".to_string(),
            "sk".to_string(),
            "xo".to_string(),
            "-".to_string(),
            "é".to_string(),
        ];
        let values = [
            "a1B2c3D4e5",
            "MIIEpAIB",
            "QQQQBODY",
            "ABCDEFGHIJ1",
            "Abc_def-GHI",
            "abcdefXYZ",
            "xyzSECRET",
        ];
        let separators = [" ", "\n", "。", ", ", "\u{1b}[32m", "%3D", "\\n"];
        let mut seed = 0x9876_5432_1abc_def0_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..1 + next(6) {
                text.push_str(&pieces[next(pieces.len())]);
                text.push_str(separators[next(separators.len())]);
            }
            text.push_str("\n終");
            let cuts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            let mut points: Vec<usize> = (0..1 + next(5)).map(|_| cuts[next(cuts.len())]).collect();
            points.extend([0, text.len()]);
            points.sort_unstable();
            points.dedup();
            let parts: Vec<&str> = points.windows(2).map(|w| &text[w[0]..w[1]]).collect();
            let (out, _, _) = stream(&parts);
            let whole = redacted(&text);
            for value in values {
                assert!(
                    !out.contains(value) || whole.contains(value),
                    "{parts:?}: {out}"
                );
            }
        }
    }

    /// 秘密の形の頭になりえない末尾は差し控えない。個人情報の形も差し控えない。
    #[test]
    fn plain_text_is_not_withheld() {
        let s = SessionId("s1".into());
        let t = turn("t1");
        for text in [
            "これはふつうの文です。",
            "see the docs",
            "use go",
            "AWS",
            "電話は 090-12",
            "宛先は taro@co",
            "a-b",
            "見出し\n",
        ] {
            let mut tails = DeltaTails::default();
            let (out, seam, _) = pass(&mut tails, &s, &t, text);
            assert_eq!(out, text);
            assert!(seam.is_empty());
            assert!(tails.tails[&s].held.is_empty(), "{text}");
        }
    }

    /// 差し控えた末尾は、次の途中経過の頭について出る（秘密の形にならなければそのまま）。
    #[test]
    fn withheld_text_comes_back_at_the_head_of_the_next_delta() {
        for (pieces, held, want) in [
            (&["使うのは gh", "とgo"][..], "gh", "使うのは ghとgo"),
            (&["use git", " now"][..], "git", "use git now"),
            (&["区切り\n---", "\n次"][..], "---", "区切り\n---\n次"),
            (
                &["鍵 sk-a", "nt-short です"][..],
                "sk-a",
                "鍵 sk-ant-short です",
            ),
            (&["AKIA", "1234 は短い"][..], "AKIA", "AKIA1234 は短い"),
        ] {
            let s = SessionId("s1".into());
            let t = turn("t1");
            let mut tails = DeltaTails::default();
            let (first, _, _) = pass(&mut tails, &s, &t, pieces[0]);
            assert_eq!(tails.tails[&s].held, held, "{pieces:?}");
            let (second, seam, found) = pass(&mut tails, &s, &t, pieces[1]);
            assert_eq!(format!("{first}{second}"), want);
            assert!(seam.is_empty() && found.is_empty(), "{pieces:?}");
        }

        // 伏せたトークンのすぐあとの記号を差し控えたら、次の途中経過の英数字はトークンの続きとみなさない。
        let token = github_token();
        let (out, seam, _) = stream(&[format!("鍵は {token}-"), "abc".to_string()]);
        assert_eq!(out, "鍵は [伏字: GitHub のトークン]-abc");
        assert!(seam.rest.is_empty());
    }

    /// ターンの外・ターンの分からない途中経過・別のターン・発言が届いたときは、差し控えた分を出さずに
    /// 捨てる。別のセッションとはつながない。
    #[test]
    fn withheld_text_is_dropped_outside_the_turn_and_not_joined_across_sessions() {
        let token = github_token();
        let (left, right) = token.split_at(10);
        let s = SessionId("s1".into());
        let t = turn("t1");

        let mut tails = DeltaTails::default();
        pass(&mut tails, &s, &t, left);
        let (out, _, _) = pass(&mut tails, &s, &turn("t2"), right);
        assert_eq!(out, right, "別のターン：差し控えた分は出さない");

        let mut tails = DeltaTails::default();
        pass(&mut tails, &s, &t, left);
        let (out, _, _) = pass(&mut tails, &s, &None, right);
        assert_eq!(out, right, "ターンが分からない");
        assert!(tails.tails.is_empty());
        let (out, _, _) = pass(&mut tails, &s, &None, left);
        assert_eq!(out, left, "ターンが分からなければ差し控えない");
        assert!(tails.tails.is_empty());

        let mut tails = DeltaTails::default();
        pass(&mut tails, &s, &t, left);
        let s2 = SessionId("s2".into());
        let (out, seam, _) = pass(&mut tails, &s2, &t, right);
        assert_eq!(out, right, "別のセッション");
        assert!(seam.is_empty());
        assert_eq!(tails.tails[&s].held, left);

        tails.forget(&s);
        assert!(!tails.tails.contains_key(&s), "ターンの外に出た");
        let (out, _, _) = pass(&mut tails, &s, &t, right);
        assert_eq!(out, right);
        assert!(across("", right, 0).is_empty());
    }

    /// 前に伏せた秘密の形の続きが次の途中経過の頭に出たら、続きも伏せて（落として）1回だけ数える。
    #[test]
    fn the_rest_of_a_hidden_secret_in_the_next_delta_is_hidden_once() {
        // 先頭の文字のあとが最低の長さより長いトークン。前半だけで伏せ、後半は落とす。
        let long = format!("{}{}", "github_pat_", "A1b2".repeat(20));
        let (left, right) = long.split_at(40);
        let (out, seam, found) = stream(&[
            format!("鍵は {left}"),
            right[..20].to_string(),
            format!("{} です", &right[20..]),
        ]);
        assert_eq!(out, "鍵は [伏字: GitHub のトークン] です");
        assert_eq!(seam.rest.to_string(), "GitHub のトークン 1 件");
        assert_eq!(found.to_string(), "GitHub のトークン 1 件");
        assert!(seam.split.is_empty() && seam.held.is_empty());

        // 続きでない文が来たら落とさず、数えない。
        let token = github_token();
        let (out, seam, _) = stream(&[format!("鍵は {token}"), " です".to_string()]);
        assert_eq!(out, "鍵は [伏字: GitHub のトークン] です");
        assert!(seam.is_empty());
    }

    /// 前の途中経過が末尾より長くても、末尾だけを持ち、差し控えた分とつないで伏せる。
    #[test]
    fn a_long_previous_delta_is_cut_to_its_tail() {
        let token = github_token();
        let (left, right) = token.split_at(20);
        let s = SessionId("s1".into());
        let t = turn("t1");
        let mut tails = DeltaTails::default();
        let lead = "前置き。".repeat(100);
        let (out, _, _) = pass(&mut tails, &s, &t, &format!("{lead}{left}"));
        assert_eq!(out, lead);
        assert_eq!(tails.tails[&s].text.chars().count(), tail_chars());
        assert_eq!(tails.tails[&s].held, left);
        let (out, seam, _) = pass(&mut tails, &s, &t, right);
        assert_eq!(out, "[伏字: GitHub のトークン]");
        assert_eq!(seam.held.to_string(), "GitHub のトークン 1 件");
    }

    /// redact_events は途中経過を差し控えて伏せ、発言が届いたときに捨てる。journal の行は種類と件数だけで、
    /// 値は入らない。差し控えた文は `Debug` にも出ない。
    #[test]
    fn redact_events_withholds_per_session_and_forgets_on_a_message() {
        let token = github_token();
        let (left, right) = token.split_at(10);
        let mut tails = DeltaTails::default();
        let mut first = vec![delta("s1", "t1", left)];
        assert!(redact_events_lines(&mut first, &mut tails).is_empty());
        assert!(!serde_json::to_string(&first).unwrap().contains(left));
        assert!(!format!("{tails:?}").contains(left));

        let mut second = vec![delta("s1", "t1", &format!("{right} です"))];
        let lines = redact_events_lines(&mut second, &mut tails);
        assert_eq!(
            lines,
            [
                "deck-service: セッション s1 の2つの途中経過の境目に秘密か個人情報の形の文字列があったので、出す前に伏せた（差し控えて伏せた形 GitHub のトークン 1 件）"
            ]
        );
        let text = serde_json::to_string(&second).unwrap();
        assert!(!text.contains(right), "{text}");
        assert!(text.contains("[伏字: GitHub のトークン] です"), "{text}");

        // 出した文から始まってまたがった個人情報の形は、伏せていないと数える。
        let mut events = vec![
            delta("s1", "t1", "電話は 090-12"),
            delta("s1", "t1", "34-5678"),
        ];
        let lines = redact_events_lines(&mut events, &mut tails);
        assert_eq!(
            lines,
            [
                "deck-service: セッション s1 の2つの途中経過の境目に秘密か個人情報の形の文字列があった（伏せていない。境目にまたがった形 電話番号 1 件）"
            ]
        );
        assert!(lines.iter().all(|line| !line.contains("5678")));

        let mut held = vec![delta("s1", "t1", "次は gh")];
        redact_events_lines(&mut held, &mut tails);
        assert!(!tails.tails[&SessionId("s1".into())].held.is_empty());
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
        assert!(tails.tails.is_empty());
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

    /// 伏せた種類と件数（何もなければ空）。
    fn kinds(text: &str) -> String {
        redact(text).map_or_else(String::new, |(_, found)| found.to_string())
    }

    #[test]
    fn phone_numbers_in_their_usual_shapes_are_hidden() {
        for text in [
            "電話は 090-1234-5678 です",
            "03-1234-5678",
            "045-123-4567",
            "0123-45-6789",
            "(03)1234-5678",
            "03(1234)5678",
            "090 1234 5678",
            "+81 90-1234-5678",
            "+81-3-1234-5678",
            "+819012345678",
            "09012345678",
            "0312345678",
            "TEL:03-1234-5678",
            "番号09012345678までお願いします",
        ] {
            assert_eq!(kinds(text), "電話番号 1 件", "{text}");
        }
        assert_eq!(
            redacted("電話は 090-1234-5678 です"),
            "電話は [伏字: 電話番号] です"
        );
        assert_eq!(
            redacted("代表 03-1234-5678 携帯 090-1234-5678"),
            "代表 [伏字: 電話番号] 携帯 [伏字: 電話番号]"
        );
        assert_eq!(
            redacted("03-1234-5678 090-1234-5678"),
            "[伏字: 電話番号] [伏字: 電話番号]",
            "空白で並んだ別の番号は別々に見る"
        );
    }

    #[test]
    fn phone_like_digits_that_are_part_of_something_else_are_kept() {
        for text in [
            "090-1234-56789",
            "1-090-1234-5678",
            "a09012345678",
            "09012345678b",
            "090123456789",
            "0012345678",
            "0120-123-456",
            "2026-12-14",
            "v1.0312345678",
            "0x0901234567",
            "const PHONE_LIKE: u64 = 090_1234_5678;",
            "let id = 0901234567_u64;",
            "550e8400-e29b-41d4-a716-446655440000",
            "03-12345678",
            "090",
        ] {
            assert_eq!(kinds(text), "", "{text}");
        }
    }

    #[test]
    fn card_numbers_that_pass_luhn_are_hidden() {
        for text in [
            "4111 1111 1111 1111",
            "4111-1111-1111-1111",
            "カードは4111111111111111です",
            "378282246310005",
            "3782 822463 10005",
            "5555555555554444",
            "4111 1111 1111 1111,12/28",
        ] {
            assert_eq!(kinds(text), "カード番号 1 件", "{text}");
        }
        assert_eq!(
            redacted("4111111111111111 2026"),
            "[伏字: カード番号] 2026",
            "あとに続く別の数は残す"
        );
    }

    #[test]
    fn card_like_digits_that_fail_the_checks_are_kept() {
        for text in [
            "4111 1111 1111 1112",
            "1800000000002",
            "x4111111111111111",
            "4111111111111111.5",
            "411111111111",
        ] {
            assert_eq!(kinds(text), "", "{text}");
        }
    }

    #[test]
    fn my_number_is_hidden_only_with_its_word_and_check_digit() {
        assert_eq!(
            redacted("マイナンバー：123456789018"),
            "マイナンバー：[伏字: マイナンバー]"
        );
        assert_eq!(kinds("個人番号は 1234 5678 9018 です"), "マイナンバー 1 件");
        assert_eq!(kinds("マイナンバー：1234-5678-9018"), "マイナンバー 1 件");
        assert_eq!(kinds("123456789018"), "", "指す語がなければ伏せない");
        assert_eq!(
            kinds("マイナンバー：123456789019"),
            "",
            "検査用の数字が違う"
        );
        assert_eq!(
            kinds(&format!("マイナンバー{}123456789018", "。".repeat(30))),
            "",
            "指す語が遠い"
        );
    }

    #[test]
    fn mail_addresses_are_hidden_except_noreply_and_examples() {
        assert_eq!(
            redacted("連絡は taro.yamada@corp.co.jp まで"),
            "連絡は [伏字: メールアドレス] まで"
        );
        assert_eq!(
            redacted("宛先はtaro@corp.co.jpです。"),
            "宛先は[伏字: メールアドレス]です。"
        );
        assert_eq!(
            redacted("Author: Taro <taro+deck@mail.corp.jp>."),
            "Author: Taro <[伏字: メールアドレス]>."
        );
        assert_eq!(kinds("mailto:hanako@corp.jp"), "メールアドレス 1 件");
        for text in [
            "noreply@anthropic.com",
            "no-reply@corp.jp",
            "12345+bot@users.noreply.github.com",
            "someone@example.com",
            "a@mail.example.org",
            "a@b.test",
            "a@x.invalid",
            "git@github.com:sorairodesk/projectdeck.git",
            "icon@2x.png",
            "lodash@4.17.21",
            "https://user@host.corp.jp/path",
            "@types/node",
            "name@localhost",
        ] {
            assert_eq!(kinds(text), "", "{text}");
        }
    }

    #[test]
    fn merge_prechecks_do_not_look_at_personal_information() {
        assert_eq!(
            kind_in("090-1234-5678 taro@corp.co.jp 4111111111111111"),
            None
        );
    }

    #[test]
    fn redaction_lines_name_the_session_and_the_tool_without_values() {
        let message = |seq, blocks: Vec<ContentBlock>| {
            DeckEvent::MessageAppended(ConversationMessage {
                session: SessionId("s1".into()),
                seq,
                role: MessageRole::Assistant,
                blocks,
                at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
                turn_id: None,
                uuid: None,
                parent_uuid: None,
                parent_tool_use_id: None,
                attachments: Vec::new(),
            })
        };
        let result = |id: &str, preview: &str| {
            ContentBlock::ToolResult(ToolResultBlock {
                block_id: deck_api::BlockId(format!("r-{id}")),
                tool_use_id: id.into(),
                is_error: false,
                preview: preview.into(),
                truncation: None,
            })
        };
        let mut events = vec![
            message(
                1,
                vec![
                    ContentBlock::Text(TextBlock {
                        text: "taro@corp.co.jp に送る".into(),
                    }),
                    ContentBlock::ToolUse(deck_api::ToolUseBlock {
                        block_id: deck_api::BlockId("u1".into()),
                        tool_use_id: "t1".into(),
                        name: "Bash".into(),
                        input_preview: "git log --author=taro@corp.co.jp".into(),
                        truncation: None,
                    }),
                ],
            ),
            message(
                2,
                vec![
                    result("t1", "Author: <taro@corp.co.jp> TEL 090-1234-5678"),
                    result("t9", "090-1234-5678"),
                ],
            ),
        ];
        let lines = redact_events_lines(&mut events, &mut DeltaTails::default());
        assert_eq!(
            lines,
            [
                "deck-service: セッション s1 の発言の文に秘密か個人情報の形の文字列があったので、保存する前に伏せた（メールアドレス 1 件）",
                "deck-service: セッション s1 のツール Bash の入力に秘密か個人情報の形の文字列があったので、保存する前に伏せた（メールアドレス 1 件）",
                "deck-service: セッション s1 のツール Bash の結果に秘密か個人情報の形の文字列があったので、保存する前に伏せた（メールアドレス 1 件、電話番号 1 件）",
                "deck-service: セッション s1 のツールの結果に秘密か個人情報の形の文字列があったので、保存する前に伏せた（電話番号 1 件）",
            ]
        );
        let text = serde_json::to_string(&events).unwrap();
        assert!(
            !text.contains("taro@") && !text.contains("1234-5678"),
            "{text}"
        );

        let mut tails = DeltaTails::default();
        let mut delta_events = vec![delta("s2", "t1", "電話は 090-1234-5678")];
        assert_eq!(
            redact_events_lines(&mut delta_events, &mut tails),
            [
                "deck-service: セッション s2 の途中経過に秘密か個人情報の形の文字列があったので、保存する前に伏せた（電話番号 1 件）"
            ]
        );
    }

    #[test]
    fn tool_names_are_forgotten_when_the_session_leaves_its_turn() {
        let mut tails = DeltaTails::default();
        let s = SessionId("s1".into());
        tails.remember_tool(&s, "t1", "Bash");
        assert_eq!(tails.tool_name(&s, "t1"), Some("Bash"));
        for i in 0..TOOL_NAMES_KEPT {
            tails.remember_tool(&s, &format!("x{i}"), "Read");
        }
        assert_eq!(tails.tool_name(&s, "t1"), None, "古いものから捨てる");
        tails.forget(&s);
        assert!(tails.tools.is_empty());
    }

    #[test]
    fn personal_information_split_across_two_deltas_is_counted() {
        for (pieces, want) in [
            (["電話は 090-12", "34-5678 です"], "電話番号 1 件"),
            (["宛先は taro@co", "rp.co.jp です"], "メールアドレス 1 件"),
        ] {
            let (out, seam, found) = stream(&pieces);
            assert_eq!(out, pieces.concat(), "出した分があるので伏せられない");
            assert_eq!(seam.split.to_string(), want);
            assert!(seam.held.is_empty() && seam.rest.is_empty() && found.is_empty());
        }

        let (out, seam, found) = stream(&["マイナンバーは ", "123456789018 です"]);
        assert_eq!(
            out, "マイナンバーは [伏字: マイナンバー] です",
            "指す語が前の途中経過にあっても、つないで伏せる"
        );
        assert!(seam.is_empty());
        assert_eq!(found.to_string(), "マイナンバー 1 件");

        let (out, seam, found) = stream(&["電話は ", "090-1234-5678 です"]);
        assert_eq!(out, "電話は [伏字: 電話番号] です");
        assert!(
            seam.is_empty(),
            "次の途中経過だけで伏せられるものは境目で数えない"
        );
        assert_eq!(found.to_string(), "電話番号 1 件");
    }

    #[test]
    fn a_token_in_a_url_is_counted_as_a_token_not_a_mail_address() {
        let text = format!(
            "https://x-access-token:{}@github.com/o/r.git",
            github_token()
        );
        assert_eq!(kinds(&text), "GitHub のトークン 1 件");
        assert!(!redacted(&text).contains("ghp_"));
    }

    #[test]
    fn lists_of_numbers_ids_and_non_mail_names_are_kept() {
        for text in [
            "ports 3000 3001 3002 3003",
            "00000000: 3031 3233 3435 3637 3839 3031 3233 3435",
            "4111 1111 1111 1111 1111",
            "4222222222222",
            "trace_id=4111111111111111111",
            "const DIGITS: &str = \"0123456789\";",
            "user@1000.service",
            "getty@tty1.service",
            "[root@web01.corp.local ~]#",
            "taro@web01.prod.internal",
        ] {
            assert_eq!(kinds(text), "", "{text}");
        }
    }

    #[test]
    fn grouped_numbers_next_to_commas_slashes_and_full_width_marks_are_hidden() {
        for (text, want) in [
            ("001,090-1234-5678,taro", "電話番号 1 件"),
            ("山田,090-1234-5678,35", "電話番号 1 件"),
            ("携帯 090-1234-5678/080-1234-5678", "電話番号 2 件"),
            ("電話（03）1234-5678", "電話番号 1 件"),
            ("03（1234）5678", "電話番号 1 件"),
            ("+81 (0)3-1234-5678", "電話番号 1 件"),
            ("+81 (0)90-1234-5678", "電話番号 1 件"),
            ("090‐1234‐5678", "電話番号 1 件"),
            ("taro@corp.co.jp:よろしく", "メールアドレス 1 件"),
        ] {
            assert_eq!(kinds(text), want, "{text}");
        }
        assert_eq!(
            kinds("001,09012345678,taro"),
            "",
            "区切りのない数は CSV の隣では見ない"
        );
    }

    #[test]
    fn attention_keeps_personal_information_visible_and_editable() {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": "a1",
            "kind": "permission",
            "status": "open",
            "ask": "taro@corp.co.jp に送ってよいか",
            "session": "s1",
            "permission": {
                "request_id": "r1",
                "tool_name": "Bash",
                "input_preview": "{\"command\":\"mail taro@corp.co.jp\"}"
            },
            "created_at": "2026-12-14T00:00:00Z"
        }))
        .unwrap();
        crate::attention::decorate(&mut item);
        assert!(item.ask.contains("taro@corp.co.jp"), "{}", item.ask);
        assert!(item.display.unwrap().can_edit);
    }

    #[test]
    fn overlapping_shapes_and_continued_mail_are_counted_once_across_deltas() {
        assert_eq!(
            across("電話(03)12", "34-5678 です", 0).to_string(),
            "電話番号 1 件"
        );
        assert_eq!(
            across("連絡 taro@corp.co", ".jp です", 0).to_string(),
            "メールアドレス 1 件",
            "前の途中経過で伏せたアドレスの続きが出る"
        );
        assert_eq!(across("連絡 taro@corp.co.jp", " です", 0).to_string(), "");
    }

    #[test]
    fn a_continued_mail_address_is_counted_once_over_many_short_deltas() {
        for parts in [
            &["連絡 taro@corp.co", "m", ".jp"][..],
            &["連絡 taro", "@", "corp", ".co", ".jp"][..],
        ] {
            let (_, seam, _) = stream(parts);
            assert_eq!(seam.split.to_string(), "メールアドレス 1 件", "{parts:?}");
        }
    }

    #[test]
    fn card_and_my_numbers_followed_by_other_numbers_are_still_hidden() {
        for (text, want) in [
            ("4111 1111 1111 1111 12/28", "カード番号 1 件"),
            ("4111-1111-1111-1111 12/28 123", "カード番号 1 件"),
            ("3782 822463 10005 1228", "カード番号 1 件"),
            ("2026-12-14 4111 1111 1111 1111", "カード番号 1 件"),
            ("No.1 4111 1111 1111 1111", "カード番号 1 件"),
            ("合計 3 4111 1111 1111 1111", "カード番号 1 件"),
            ("マイナンバー 1234 5678 9018 12/28", "マイナンバー 1 件"),
            ("(03)1234−5678", "電話番号 1 件"),
        ] {
            assert_eq!(kinds(text), want, "{text}");
        }
        assert_eq!(
            redacted("4111 1111 1111 1111 12/28"),
            "[伏字: カード番号] 12/28"
        );
    }
}
