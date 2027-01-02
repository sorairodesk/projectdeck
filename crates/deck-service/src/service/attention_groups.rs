//! 似た質問の組の記録と、答えの食い違い（#270）。
//!
//! 似ているかの見分けは、画面と同じ関数（[`deck_api::attention_groups`]）を使う。ここが持つのは2つ。
//!
//! # まとめて送った記録
//!
//! 画面が組へ同じ答えをまとめて送ったら、組・答え・外したものを1件にして残す（`POST /v2/attention/groups`）。
//! 1件ずつの答えの記録は、それぞれの判断待ちに今までどおり残る。
//!
//! # 答えの食い違い
//!
//! エージェントの質問（bot とクラウドの `ask_user`）が答えられるたびに、過去24時間に答えた似た質問と比べ、
//! 違う案を選んでいれば「どちらにそろえるか」の判断待ち（[`ANSWER_CONFLICT_PREFIX`]）を1つ開く。画面・アプリ・窓口・期限・おやすみモードの
//! どの道の答えでも同じ。
//!
//! 見ないもの：権限の確認と、Deck が自分で出した問い（同じ文で別の相手のことを聞く）、違う企画どうし
//! （全体の bot の質問は、全体の bot の質問とだけ比べ、企画の分からない質問は比べない。[`Scope`]）、同じ相手が
//! 前の答えを受け取ったあとで聞き直したもの（[`asked_again`]）、取り下げ、リスクの段階の設定の答え、
//! 正式パック（#246）の対象と出さないセッションの質問（中身をほかへ写さない）。似ていても、名指しして
//! いるもの（[`names`]）が互いに違う問いと、前提（`premise`）の `key=value` が違う問いは、別のことを聞いて
//! いると見る（[`same_question`]）。見落とすことはあるが、違う問いで聞くよりよい。
//!
//! 「違う答え」は、選んだ案の文が違い、しかも片方の選んだ案がもう片方でも選べたとき（[`compare`]）。選択肢の
//! 並びや、添えた直しの違いでは食い違いにしない。選択肢が違ってどちらの案も相手になければ、比べられない。
//! 文章の答えが、もう片方の答えに言葉を足しただけのとき（「30日」と「30日でお願いします」）も同じ。
//!
//! ## 一度だけ聞く
//!
//! 同じ組では1つしか開かない。組にあとから加わった答えは、記録に足すだけにする。「別の問い」と答えた組は、
//! 日がたっても聞かない。まとめて送ったときに画面で組から外していたものも、別の問いとして扱う。企画ごとに、24時間で
//! [`DAILY_MAX`] 件まで開き、超えた分は記録だけにする。
//!
//! ## 決まったあと
//!
//! Deck は閉じた答えを書き換えない。変わる側の質問をした bot には決まった答えを知らせ、クラウドの
//! エージェントには `get_answers` の `settled` で返す。閉じた質問から作業の指示を作るとき（`clarify.asked`）も、
//! 決まった答えを入れる（[`Service::alignment`]）。利用者が3つの案でなく文章で答えたら、その文を両方の
//! 相手に伝える（[`settled`]）。もう進んだ作業を戻すかは、頼んだ側が利用者に聞く。
//!
//! この判断待ちには期限を付けない（`hold`）。窓口とおやすみモードの線（`cloud/answer_line.rs`）には
//! 書かないので、利用者が画面で答えるまで待つ。企画の「判断待ちが多いので作業を止める」数にも入れない
//! （セッションも作業も付けず、企画は問いの文に書く）。
//!
//! # 置き場
//!
//! bot の記憶のフォルダの `attention_groups.json`。DB の形は変えない。質問は ID だけを持ち、文と答えは保存から
//! 読む。どう決まったかも持たず、食い違いの判断待ちの答えから読む。新しい [`KEPT`] 件ずつを残す。

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::attention_groups::{
    ANSWER_CONFLICT_PREFIX, AnswerConflict, AnswerConflictState, AttentionGroupLog,
    EARLIER_ANSWER_SECS, GroupAnswer, RecordGroupAnswerRequest, normalize, similar,
};
use deck_store::CoordinatorRecord;
use serde_json::{Value, json};

use super::attention_timeout::premise_key_value;
use super::*;

/// 企画ごとに、24時間で開く食い違いの判断待ちの上限。
const DAILY_MAX: usize = 5;
/// 残す記録の数（まとめて送った記録と、食い違いの記録のそれぞれ）。
const KEPT: usize = 500;
/// 比べる、閉じた判断待ちの数の上限（新しいものから）。
const LOOK_BACK: u32 = 1_000;
/// 1回の記録に入れる判断待ちの数の上限。
const GROUP_MAX: usize = 200;
/// `GET /v2/attention/groups` で返す記録の数（それぞれ、新しいものから）。
const LISTED: usize = 100;
/// 食い違いの判断待ちに出す、問いの長さの上限（文字）。
const ASK_CHARS: usize = 300;
/// 食い違いの判断待ちの本文に出す、答えと添えた直しの長さの上限（文字）。
const BODY_CHARS: usize = 1_000;
/// 選択肢と出どころに短く出す文の長さの上限（文字）。
const LABEL_CHARS: usize = 80;
/// 選択肢の3つ目。
const SEPARATE_OPTION: &str = "別の問いなのでこのまま";

/// 見つけた食い違い1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Conflict {
    found_at: Timestamp,
    /// 開いた判断待ち。上限で開かなかったものは持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attention: Option<AttentionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<ProjectId>,
    /// 前の答えの質問。先頭が並べた1件で、ほかは同じ答えのもの。
    earlier: Vec<AttentionId>,
    /// 後の答えの質問。先頭が並べた1件で、ほかは同じ答えのもの。
    later: Vec<AttentionId>,
    /// 聞いているあいだに加わった、どちらの側とも言えないもの。そろえると決まったら、これにも知らせる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    others: Vec<AttentionId>,
    /// 決まったあとに加わったものと、並べた質問より詳しいことを聞いていたもの。わざと違う答えにしたのかも
    /// しれないので、知らせない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    after: Vec<AttentionId>,
    /// 決まったことを、頼んだ先に知らせ終えたか。
    #[serde(default)]
    told: bool,
}

impl Conflict {
    fn has(&self, id: &AttentionId) -> bool {
        [&self.earlier, &self.later, &self.others, &self.after]
            .into_iter()
            .any(|side| side.contains(id))
    }
}

/// `attention_groups.json` の中身。どちらも古い順。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct GroupsFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    answers: Vec<GroupAnswer>,
    #[serde(default)]
    conflicts: Vec<Conflict>,
}

/// 組の記録。`runtime`・`inner` のあとに取り、持ったままほかのロックを取らない。
#[derive(Debug, Default)]
pub(crate) struct AttentionGroups {
    path: Option<PathBuf>,
    file: GroupsFile,
}

impl AttentionGroups {
    /// `dir`（bot の記憶のフォルダ）の `attention_groups.json` を読む。空のパスなら保存しない。読めない
    /// ファイルは `.json.bad` へ寄せて、空から始める。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("attention_groups.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!(
                    "deck-service: {} が読めないので .bad へ寄せる: {error}",
                    path.display()
                );
                if let Err(error) = fs::rename(&path, path.with_extension("json.bad")) {
                    eprintln!("deck-service: {} を寄せられない: {error}", path.display());
                }
                GroupsFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => GroupsFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                GroupsFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
        }
    }

    /// 変えて書く。
    fn change(&mut self, apply: impl FnOnce(&mut GroupsFile)) {
        apply(&mut self.file);
        self.file.version = 1;
        let over = self.file.answers.len().saturating_sub(KEPT);
        self.file.answers.drain(..over);
        let over = self.file.conflicts.len().saturating_sub(KEPT);
        self.file.conflicts.drain(..over);
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_vec_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|bytes| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, bytes)?;
                fs::rename(&tmp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} に書けない: {error}", path.display());
        }
    }
}

/// 答えを見比べる質問（bot とクラウドのエージェントの `ask_user`）への、人か Deck の答えか。
fn answered_ask(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Answered
        && !item.is_by_policy()
        && (is_dot_ask(&item.id) || is_cloud_ask(&item.id))
}

/// クラウドの質問の頭（［クラウド：Track の名前］）と、選択肢ごとの影響の一覧を外した問い。Track の名前や
/// 影響の書き方が違うだけで、別の問いに見えないように。
fn question(item: &AttentionItem) -> &str {
    let ask = item.ask.as_str();
    let ask = match is_cloud_ask(&item.id) {
        true => ask
            .strip_prefix("［クラウド：")
            .and_then(|rest| rest.split_once("］\n\n"))
            .map_or(ask, |(_, question)| question),
        false => ask,
    };
    ask.split_once(clarify::IMPACTS_HEADING)
        .map_or(ask, |(question, _)| question)
}

/// 何を選ぶかを尋ねるだけの、1文字の漢字（「どちらを使いますか」「どれを選びますか」）。
const ASKING: &str = "使選決採取進言思良";
/// 日本語を含まない問いで、名指しとみなさない英語の語。
const PLAIN_WORDS: [&str; 40] = [
    "a", "an", "and", "are", "be", "can", "do", "does", "for", "i", "in", "is", "it", "its", "may",
    "of", "ok", "okay", "on", "or", "please", "shall", "should", "that", "the", "these", "this",
    "those", "to", "use", "using", "want", "we", "what", "which", "will", "with", "would", "you",
    "your",
];

fn is_kanji(c: char) -> bool {
    matches!(c, '々' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn is_katakana(c: char) -> bool {
    matches!(c, 'ァ'..='ヺ' | 'ー')
}

/// 問いが名指ししているもの：英字と数字の語、カタカナの続き、漢字の続き、かぎ括弧の中。日本語を含まない
/// 問いでは、どの問いにも出る語（[`PLAIN_WORDS`]）を除く。
fn names(question: &str) -> BTreeSet<String> {
    // 全角の英数字と記号は半角にそろえる。
    let question: String = question
        .chars()
        .map(|c| match c {
            '！'..='～' => char::from_u32(u32::from(c) - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect();
    let japanese = question
        .chars()
        .any(|c| !c.is_ascii() && c.is_alphanumeric());
    let runs = |of: fn(char) -> bool| {
        question
            .split(move |c: char| !of(c))
            .filter(|run| !run.is_empty())
    };
    let words = runs(|c| c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|word| japanese || !PLAIN_WORDS.contains(&word.as_str()));
    let quoted = question
        .split(['「', '『'])
        .skip(1)
        .filter_map(|rest| rest.split(['」', '』']).next())
        .map(normalize)
        .filter(|name| !name.is_empty());
    let japanese_runs = runs(is_katakana)
        .chain(runs(is_kanji))
        .filter(|run| !(run.chars().count() == 1 && ASKING.contains(run)))
        .map(str::to_owned);
    words.chain(quoted).chain(japanese_runs).collect()
}

/// `name` が、もう片方の問いの名前 `others` の言い方の違いで説明できるか。漢字とカタカナの語は、相手の語の
/// 一部か、相手の語をつないだもの（「検索機能」と「検索の機能」）でもよい。
fn covered(name: &str, others: &BTreeSet<String>) -> bool {
    let loose = |name: &str| name.chars().all(|c| is_kanji(c) || is_katakana(c));
    if others.contains(name) {
        return true;
    }
    if !loose(name) {
        return false;
    }
    let mut parts: Vec<&String> = others.iter().filter(|other| loose(other)).collect();
    if parts.iter().any(|other| other.contains(name)) {
        return true;
    }
    // 長い語から順に抜いて、何も残らなければつないだもの。
    parts.sort_unstable_by_key(|part| std::cmp::Reverse(part.len()));
    let rest = parts.into_iter().fold(name.to_owned(), |rest, part| {
        rest.replace(part.as_str(), " ")
    });
    rest.trim().is_empty()
}

/// 尋ねている文（「〜か。」「〜？」）だけを取り出す。なければ全部。
fn asking(question: &str) -> String {
    let asks = |sentence: &&str| {
        let end = sentence.trim_end_matches(|c: char| c.is_whitespace() || c == '。' || c == '*');
        end.ends_with(['か', '？', '?'])
    };
    let found: String = question
        .split_inclusive(['。', '？', '?', '\n'])
        .filter(asks)
        .collect();
    if found.is_empty() {
        question.to_owned()
    } else {
        found
    }
}

/// 許しを求める問い（「〜してよいですか」、「はい／いいえ」で答える問い）か。案のどれかを選ぶ問いは含まない。
fn asks_permission(item: &AttentionItem) -> bool {
    const CHOOSING: [&str; 4] = ["どちら", "どっち", "どれ", "いずれ"];
    const PERMIT: [&str; 7] = [
        "てよい",
        "ていい",
        "ても",
        "でよい",
        "でいい",
        "問題な",
        "問題あり",
    ];
    let has = |words: &[&str]| {
        let asking = asking(question(item));
        words.iter().any(|word| asking.contains(word))
    };
    let yes_no = || {
        let options = item.options.iter().map(|option| normalize(option));
        options.into_iter().any(|option| {
            option.starts_with("はい") || option.starts_with("いいえ") || option == "yes"
        })
    };
    !has(&CHOOSING) && (has(&PERMIT) || yes_no())
}

/// 2つの問いの、名前と指す語を見る範囲。案を選ぶ問いで、尋ねている文だけで何のことか分かる（名前が2つ以上ある）
/// なら、背景の文は見ない（同じ問いに、それぞれの事情を添えているだけのため）。「警告を無視して merge して
/// よいですか」のような許しを求める問い（[`asks_permission`]）と、「直しますか」のように短い問いは、事情ごとに
/// 答えが変わるので、背景も見る。
fn focus(a: &AttentionItem, b: &AttentionItem) -> (String, String) {
    let clear = |item: &AttentionItem, asking: &str| {
        let names = names(asking);
        !asks_permission(item) && names.iter().filter(|name| name.chars().count() > 1).count() > 1
    };
    let (asking_a, asking_b) = (asking(question(a)), asking(question(b)));
    if clear(a, &asking_a) && clear(b, &asking_b) {
        (asking_a, asking_b)
    } else {
        (question(a).to_owned(), question(b).to_owned())
    }
}

/// `from` が名指ししているものが、すべて `to` にもあるか。
fn within(from: &BTreeSet<String>, to: &BTreeSet<String>) -> bool {
    from.iter().all(|name| covered(name, to))
}

/// 片方だけが詳しいのでもなく、同じものを名指ししているか（同じ問いのうち）。
fn same_names(a: &AttentionItem, b: &AttentionItem) -> bool {
    let (a, b) = focus(a, b);
    let (a, b) = (names(&a), names(&b));
    within(&a, &b) && within(&b, &a)
}

/// 打ち消しの問い（「〜しないようにしますか」）か。同じ「はい」でも、逆の意味になる。尋ねている文だけを見て、
/// 「〜で問題ないですか」のような決まった尋ね方は除く。
fn negated(question: &str) -> bool {
    const PLAIN: [&str; 9] = [
        "問題ない",
        "問題ありません",
        "構わない",
        "構いません",
        "かまわない",
        "かまいません",
        "ではない",
        "じゃない",
        "ではありません",
    ];
    let rest = PLAIN
        .iter()
        .fold(asking(question), |rest, word| rest.replace(word, ""));
    rest.contains("ない") || rest.contains("ません")
}

/// 聞いた相手ごとに指すものが違う問い（「この PR を入れてよいですか」「どう進めますか」）か。文が同じでも、
/// 別のことを聞いている。
fn points_at_its_own(question: &str) -> bool {
    const POINTING: [&str; 16] = [
        "この",
        "その",
        "今の",
        "今回",
        "上の",
        "上記",
        "以下の",
        "次の",
        "どう進め",
        "どう対応",
        "this pr",
        "this pull request",
        "this change",
        "this plan",
        "this approach",
        "these changes",
    ];
    // 指していても、だれが聞いても同じもの。
    const SHARED: [&str; 8] = [
        "そのまま",
        "ここの",
        "そこの",
        "どこの",
        "この企画",
        "このプロジェクト",
        "このリポジトリ",
        "このアプリ",
    ];
    let question = SHARED
        .iter()
        .fold(question.to_ascii_lowercase(), |rest, word| {
            rest.replace(word, "")
        });
    POINTING.iter().any(|word| question.contains(word))
}

/// 同じことを聞いているか。画面の組と同じ見分けに、名指ししているものと前提の確かめを足す。画面は
/// 「似ている」と見せるだけだが、ここは判断待ちを開くので、「PR 1 を入れるか」と「PR 2 を入れるか」の
/// ような並びを食い違いにしない。互いに相手にない名前があれば別の問いで、片方だけが詳しく書いているのは、
/// 同じ問いのうちとする。
fn same_question(a: &AttentionItem, b: &AttentionItem) -> bool {
    let bare = |item: &AttentionItem| AttentionItem {
        ask: question(item).to_owned(),
        ..item.clone()
    };
    let (a, b) = (bare(a), bare(b));
    let (focus_a, focus_b) = focus(&a, &b);
    if points_at_its_own(&focus_a) || points_at_its_own(&focus_b) {
        return false;
    }
    if similar(&a, &b).is_none() {
        return false;
    }
    let (names_a, names_b) = (names(&focus_a), names(&focus_b));
    if !within(&names_a, &names_b) && !within(&names_b, &names_a) {
        return false;
    }
    if negated(&a.ask) != negated(&b.ask) {
        return false;
    }
    let premise = |item: &AttentionItem| {
        let premise = item.premise.as_deref()?;
        premise_key_value(premise).map(|(key, value)| (key.to_owned(), value.to_owned()))
    };
    match (premise(&a), premise(&b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// 2つの答えの見比べ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compared {
    Same,
    Different,
    /// 選択肢が違い、どちらの案も相手では選べなかった。または、文章の答えが相手の答えに言葉を足しただけ。
    Unclear,
}

/// 答えの文を、空白・Markdown の囲み・終わりの句点を除いて小文字にしたもの（ほかの記号は意味があるので残す）。
fn flat(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '*' | '`'))
        .collect::<String>()
        .trim_end_matches(['。', '.', '！', '!'])
        .to_lowercase()
}

/// `long` が `short` に言葉を足しただけの答えか（「30日」と「30日でお願いします」、「OK」と「OK です」）。
/// 数字や英字が続くだけのもの（「10」と「100」、「1」と「1.5」）と、打ち消しや理由が続くもの（「YAML ではなく
/// TOML に」「30日は長いので7日」）は別の答え。
fn extends(long: &str, short: &str) -> bool {
    const TURNING: [&str; 12] = [
        "なく",
        "ない",
        "ません",
        "以外",
        "やめ",
        "ので",
        "から",
        "より",
        "待っ",
        "だめ",
        "ダメ",
        "ただし",
    ];
    let Some(rest) = long.strip_prefix(short).filter(|_| !short.is_empty()) else {
        return false;
    };
    rest.chars()
        .next()
        .is_some_and(|next| !next.is_ascii() || matches!(next, ',' | '('))
        && rest != "な"
        && !TURNING.iter().any(|word| rest.contains(word))
}

/// 似た質問への2つの答えを、案の文で比べる。
fn compare(a: &AttentionItem, b: &AttentionItem) -> Compared {
    // 記号だけが違う選択肢（「C」と「C++」）があるときは、記号を残した文で比べる。
    let collapses = |item: &AttentionItem| {
        let keys: BTreeSet<String> = item.options.iter().map(|o| normalize(o)).collect();
        keys.len() != item.options.len() || keys.contains("")
    };
    let exact = collapses(a) || collapses(b);
    let key = |text: &str| match exact {
        true => text.split_whitespace().collect::<String>(),
        false => normalize(text),
    };
    let picked = |item: &AttentionItem| -> Option<BTreeSet<String>> {
        match item.answer.as_ref()? {
            AttentionAnswer::Choice(choice) => choice
                .indexes
                .iter()
                .map(|index| item.options.get(*index as usize).map(|o| key(o)))
                .collect(),
            // 選択肢のある問いに文章で答えたものは、案の文と同じかだけを見る。
            AttentionAnswer::Text(text) if !item.options.is_empty() => {
                Some(BTreeSet::from([key(&text.text)]))
            }
            AttentionAnswer::Text(text) => Some(BTreeSet::from([flat(&text.text)])),
            _ => None,
        }
    };
    // 答えの文（1つだけ選んだか、文章で答えたとき）と、文章か。
    let said = |item: &AttentionItem| match item.answer.as_ref()? {
        AttentionAnswer::Choice(choice) => match choice.indexes.as_slice() {
            [index] => Some((flat(item.options.get(*index as usize)?), false)),
            _ => None,
        },
        AttentionAnswer::Text(text) => Some((flat(&text.text), true)),
        _ => None,
    };
    let offered = |item: &AttentionItem| -> BTreeSet<String> {
        item.options.iter().map(|o| key(o)).collect()
    };
    let (Some(picked_a), Some(picked_b)) = (picked(a), picked(b)) else {
        return Compared::Unclear;
    };
    let (offered_a, offered_b) = (offered(a), offered(b));
    let added = match (said(a), said(b)) {
        (Some((a, wrote_a)), Some((b, wrote_b))) => {
            (wrote_a && extends(&a, &b)) || (wrote_b && extends(&b, &a))
        }
        _ => false,
    };
    if picked_a == picked_b {
        Compared::Same
    } else if added {
        Compared::Unclear
    } else if (offered_a.is_empty() && offered_b.is_empty())
        || picked_a.is_subset(&offered_b)
        || picked_b.is_subset(&offered_a)
    {
        Compared::Different
    } else {
        Compared::Unclear
    }
}

/// 1行にして、上限で切る。
fn clip(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// 答えの全文（鍵らしい文字列は伏せる）。相手に伝えるのはこれで、途中で切らない。
fn answer_text(item: &AttentionItem) -> String {
    let text = match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => choice
            .indexes
            .iter()
            .filter_map(|index| item.options.get(*index as usize))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("、"),
        Some(AttentionAnswer::Text(text)) => text.text.clone(),
        _ => String::new(),
    };
    crate::redact::redacted(text.trim())
}

/// 選んだ案に添えた、直してほしいこと（全文）。
fn answer_edits(item: &AttentionItem) -> Option<String> {
    match &item.answer {
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            edits: Some(edits), ..
        })) if !edits.trim().is_empty() => Some(crate::redact::redacted(edits.trim())),
        _ => None,
    }
}

/// 判断待ちに出す答え。1行にして上限で切り、文に差し込むので、かぎ括弧は中で閉じない形に替える。`other`
/// （もう片方の答え）と上限まで同じなら、違いの出る所から出す。
fn shown_text(text: &str, other: &str, max: usize) -> String {
    let line = |text: &str| clip(text, usize::MAX);
    let (text, other) = (line(text), line(other));
    let mut cut = clip(&text, max);
    if text != other && cut == clip(&other, max) {
        let same = text
            .chars()
            .zip(other.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let rest: String = text.chars().skip(same.saturating_sub(10)).collect();
        cut = format!("…{}", clip(&rest, max));
    }
    cut.replace('「', "『").replace('」', "』")
}

/// どの範囲の質問か。同じ範囲のものだけを比べる。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    Project(ProjectId),
    /// 全体の bot。
    Global,
    /// 企画が分からない（しまった Track や、記録のない bot）。ほかの企画の答えを混ぜないよう、比べない。
    Unknown,
}

impl Scope {
    fn project(&self) -> Option<ProjectId> {
        match self {
            Self::Project(id) => Some(id.clone()),
            Self::Global | Self::Unknown => None,
        }
    }
}

/// 質問の出どころ。
struct Source {
    scope: Scope,
    /// 問いの文に出す名前。
    label: String,
}

fn source(item: &AttentionItem, state: &StoredState, dots: &[CoordinatorRecord]) -> Source {
    let name = |id: &ProjectId| {
        let found = state.projects.iter().find(|p| &p.id == id);
        found.map_or_else(|| id.0.clone(), |p| p.name.clone())
    };
    if let Some(dot) = dot_questions::asker(&item.id) {
        let scope = match dots.iter().find(|record| record.id == dot) {
            Some(record) => match &record.project {
                Some(id) => Scope::Project(id.clone()),
                None => Scope::Global,
            },
            None => Scope::Unknown,
        };
        let label = match &scope {
            Scope::Project(id) => format!("{} の bot", name(id)),
            Scope::Global => "全体の bot".into(),
            Scope::Unknown => "bot".into(),
        };
        return Source { scope, label };
    }
    let track = attention_stale::cloud_asker(&item.id)
        .and_then(|id| state.tracks.iter().find(|track| track.id == id));
    let project = track
        .map(|track| track.project.clone())
        .or_else(|| item.work.as_ref().map(|work| work.project.clone()));
    let of = project
        .as_ref()
        .map_or_else(String::new, |id| format!("{} の", name(id)));
    let title = track.map_or_else(String::new, |track| {
        format!("「{}」", clip(&track.title, LABEL_CHARS))
    });
    Source {
        scope: project.map_or(Scope::Unknown, Scope::Project),
        label: format!("{of}クラウドの作業{title}"),
    }
}

/// 質問をした相手（bot か、クラウドの Track）。
fn asker(item: &AttentionItem) -> Option<String> {
    if let Some(dot) = dot_questions::asker(&item.id) {
        return Some(format!("bot:{}", dot.0));
    }
    let track = is_cloud_ask(&item.id).then(|| attention_stale::cloud_asker(&item.id));
    track.flatten().map(|track| format!("track:{}", track.0))
}

/// `later` は、`earlier` と同じ相手が、その答えの出たあとで聞いたものか。どちらの答えも知っているので、
/// 答えが変わっても食い違いではない（考えが進んだだけ）。同時に開いていた2つの質問は、これに当たらない。
fn asked_again(earlier: &AttentionItem, later: &AttentionItem) -> bool {
    earlier.id != later.id
        && earlier.resolved_at.is_some_and(|at| at <= later.created_at)
        && asker(earlier).is_some_and(|by| asker(later) == Some(by))
}

/// 答えた時刻（`utc_offset_secs` の時間帯の「月/日 時:分」）。
fn clock_label(at: Timestamp, utc_offset_secs: i32) -> String {
    let local = Timestamp::from_unix_secs(at.unix_secs() + i64::from(utc_offset_secs));
    let text = local.unwrap_or(at).to_string();
    match (text.get(5..7), text.get(8..10), text.get(11..16)) {
        (Some(month), Some(day), Some(time)) => format!("{month}/{day} {time}"),
        _ => text,
    }
}

/// 食い違いの判断待ちに並べる、1つの質問と答え。
struct Shown<'a> {
    item: &'a AttentionItem,
    source: String,
    /// だれが答えたか。
    who: String,
    /// 答えた時刻。
    at: String,
}

impl Shown<'_> {
    fn lines(&self, head: &str, other: &AttentionItem) -> String {
        let edits = answer_edits(self.item).map_or_else(String::new, |edits| {
            format!("\n添えた直し：{}", clip(&edits, BODY_CHARS))
        });
        format!(
            "**{head}：**「{}」{edits}\n{}、{}（{} の質問）\n> {}",
            shown_text(&answer_text(self.item), &answer_text(other), BODY_CHARS),
            self.at,
            self.who,
            self.source,
            clip(&crate::redact::redacted(question(self.item)), ASK_CHARS),
        )
    }
}

/// 食い違いの判断待ち。`more` は、並べたもののほかに前と同じ答えだった質問の数。
fn conflict_item(
    id: AttentionId,
    now: Timestamp,
    earlier: &Shown<'_>,
    later: &Shown<'_>,
    more: usize,
) -> AttentionItem {
    let more = match more {
        0 => String::new(),
        n => format!("\n\nほかに {n} 件の似た質問も、前と同じ答えです。"),
    };
    let label = |item, other| {
        let (text, other) = (answer_text(item), answer_text(other));
        shown_text(&text, &other, LABEL_CHARS)
    };
    AttentionItem {
        id,
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "似た質問に、違う答えが出ています。どちらにそろえますか。\n\n{}{more}\n\n{}\n\n\
             そろえると、答えが変わる側の質問をしたエージェントに、決まった答えを知らせます\
             （クラウドの作業には、次に答えを読みに来たときに伝わります）。文章で答えると、両方に伝えます。\
             閉じた答えの記録は書き換えず、もう進んだ作業も自動では戻しません。",
            earlier.lines("前の答え", later.item),
            later.lines("後の答え", earlier.item),
        ),
        options: vec![
            format!("前の答え「{}」にそろえる", label(earlier.item, later.item)),
            format!("後の答え「{}」にそろえる", label(later.item, earlier.item)),
            SEPARATE_OPTION.into(),
        ],
        multi_select: false,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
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

/// 決まった答えを、質問をした bot に知らせる文。
fn settled_notice(asked: &AttentionItem, settled: &Settled) -> String {
    let edits = settled.edits.as_ref().map_or_else(String::new, |edits| {
        format!("\n決まった答えに添えて直してほしいこと: {edits}")
    });
    format!(
        "［Deck からの答えの知らせ］あなたの質問と似た質問に違う答えが出ていたので、Deck が利用者に、どちらに\
         そろえるかを聞きました。利用者は、下の「決まった答え」のとおりに決めました。\n\
         質問: {}\nあなたが受け取った答え: 「{}」\n決まった答え: 「{}」{edits}\n\
         この先は、決まった答えに合わせて進めてください。もう進めた作業は、自分の判断で戻さないでください。\
         戻す必要があれば、何をどう戻すかを書いて ask_user で利用者に聞いてください。",
        clip(question(asked), ASK_CHARS),
        answer_text(asked),
        settled.answer,
    )
}

/// 食い違いの今の状態。開いたはずの判断待ちが保存にないもの（開く直前に落ちた）は `None`。
fn state_of(inner: &Inner, conflict: &Conflict) -> Option<AnswerConflictState> {
    let Some(id) = &conflict.attention else {
        return Some(AnswerConflictState::OverLimit);
    };
    let item = inner.store.attention(id).ok()?;
    Some(match (item.status, &item.answer) {
        (AttentionStatus::Open, _) => AnswerConflictState::Open,
        (_, Some(AttentionAnswer::Choice(choice))) => match choice.indexes.as_slice() {
            [0] => AnswerConflictState::KeepEarlier,
            [1] => AnswerConflictState::KeepLater,
            _ => AnswerConflictState::Separate,
        },
        (_, Some(AttentionAnswer::Text(_))) => AnswerConflictState::Written,
        _ => AnswerConflictState::Dismissed,
    })
}

/// 食い違いを決めた時刻。まだ決まっていなければ、見つけた時刻。
fn settled_at(inner: &Inner, conflict: &Conflict) -> Timestamp {
    let card = conflict.attention.as_ref();
    card.and_then(|id| inner.store.attention(id).ok()?.resolved_at)
        .unwrap_or(conflict.found_at)
}

/// 食い違いの決まり方のうち、質問をした相手に伝えるもの。
struct Settled {
    answer: String,
    edits: Option<String>,
    /// 伝える相手の質問。
    changed: Vec<AttentionId>,
    decided_at: Option<Timestamp>,
}

/// 利用者がどう決めたか。まだ決まっていないものと、だれにも伝えることのないもの（「別の問い」、答えずに
/// 閉じた）は `None`。
///
/// そろえると決めたら、答えが変わる側と、聞いているあいだに加わったものに伝える。文章で答えたときは、
/// どちらの側にも関わるので、全部の相手に伝える。
fn settled(inner: &Inner, conflict: &Conflict) -> Option<Settled> {
    let read = |id: &AttentionId| inner.store.attention(id).ok();
    let card = read(conflict.attention.as_ref()?)?;
    let none = Vec::new();
    let (decided, [one, two]) = match state_of(inner, conflict)? {
        AnswerConflictState::KeepEarlier => {
            (read(conflict.earlier.first()?)?, [&conflict.later, &none])
        }
        AnswerConflictState::KeepLater => {
            (read(conflict.later.first()?)?, [&conflict.earlier, &none])
        }
        AnswerConflictState::Written => (card.clone(), [&conflict.earlier, &conflict.later]),
        _ => return None,
    };
    let changed = one.iter().chain(two).chain(&conflict.others);
    Some(Settled {
        answer: answer_text(&decided),
        edits: answer_edits(&decided),
        changed: changed.cloned().collect(),
        decided_at: card.resolved_at,
    })
}

impl Service {
    /// 答えが閉じたあとに呼ぶ。エージェントの質問なら食い違いを確かめ、食い違いの判断待ちなら決まったことを
    /// 知らせる。答えはもう閉じているので、失敗しても答えの結果は変えない。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn follow_answer_groups(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) {
        if answered_ask(item)
            && let Err(error) = self.find_answer_conflict(item)
        {
            eprintln!(
                "deck-service: {} の答えの食い違いを確かめられない: {error}",
                item.id
            );
        }
        self.tell_settled_conflicts(runtime);
    }

    /// 閉じたばかりの `later` が、前の似た質問の答えと食い違っていれば、判断待ちを開くか、記録に足す。
    fn find_answer_conflict(&self, later: &AttentionItem) -> Result<(), StoreError> {
        let now = self.clock.now();
        let Some(answered_at) = later.resolved_at else {
            return Ok(());
        };
        // `runtime` のロックを持っているので、`date` を待たない（#2355）。
        let offset = self.last_utc_offset();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let dots = inner.store.coordinators()?;
        let hidden = self.hidden_ids(&state);
        let shown = |item: &AttentionItem| {
            item.session
                .as_ref()
                .is_none_or(|session| !hidden.contains(session))
        };
        let from = source(later, &state, &dots);
        if from.scope == Scope::Unknown {
            return Ok(());
        }
        // 比べうる前の答え。新しい順に返る。
        let recent: Vec<AttentionItem> = inner
            .store
            .closed_attention_by_policy(false, LOOK_BACK)?
            .into_iter()
            .filter(|item| {
                item.id != later.id
                    && answered_ask(item)
                    && item.resolved_at.is_some_and(|at| {
                        (0..=EARLIER_ANSWER_SECS).contains(&at.secs_until(answered_at))
                    })
                    && same_question(item, later)
                    && source(item, &state, &dots).scope == from.scope
            })
            .collect();
        let mut earlier: Vec<AttentionItem> = recent
            .iter()
            .filter(|item| {
                // 前の質問を出し直したものは、答えが変わっても食い違いではない。
                later.replaces.as_ref() != Some(&item.id)
                    && item.replaces.as_ref() != Some(&later.id)
                    && compare(item, later) == Compared::Different
                    // 聞き直しで答えが新しくなったものは、新しいほうだけを比べる。
                    && !recent.iter().chain([later]).any(|next| asked_again(item, next))
            })
            .cloned()
            .collect();
        if !shown(later) {
            return Ok(());
        }
        earlier.retain(shown);
        // 正式パックの対象は、見せた内容ごと記録する約束なので、中身をほかの判断待ちに写さない。
        let explained = self.explained_among(&inner, earlier.iter().chain([later]))?;
        if explained.contains(&later.id) {
            return Ok(());
        }
        earlier.retain(|item| !explained.contains(&item.id) && !self.told_apart(later, item));
        let project = from.scope.project();
        if self.join_conflict(&inner, now, &project, later, &earlier) {
            return Ok(());
        }
        let Some(newest) = earlier.first() else {
            return Ok(());
        };
        let alike: Vec<AttentionId> = earlier
            .iter()
            .filter(|item| compare(item, newest) == Compared::Same)
            .map(|item| item.id.clone())
            .collect();
        let opened_today = lock(&self.attention_groups)
            .file
            .conflicts
            .iter()
            .filter(|c| {
                c.attention.is_some()
                    && c.project == project
                    && c.found_at.secs_until(now) < EARLIER_ANSWER_SECS
            })
            .count();
        let id = (opened_today < DAILY_MAX)
            .then(|| AttentionId(format!("{ANSWER_CONFLICT_PREFIX}{}", later.id.0)));
        let record = Conflict {
            found_at: now,
            attention: id.clone(),
            project,
            earlier: alike.clone(),
            later: vec![later.id.clone()],
            others: Vec::new(),
            after: Vec::new(),
            told: false,
        };
        // 先に記録を書く。判断待ちだけが残ると、答えても知らせる先が分からず、同じ組でまた開いてしまう。
        // 記録だけが残ったものは、判断待ちが保存にないので数えない（`state_of`）。
        lock(&self.attention_groups).change(|file| file.conflicts.push(record));
        let Some(id) = id else {
            return Ok(());
        };
        let show = |item, from: Source| self.shown_answer(item, from.label, offset);
        let item = conflict_item(
            id.clone(),
            now,
            &show(newest, source(newest, &state, &dots)),
            &show(later, from),
            alike.len() - 1,
        );
        let opened = self.record(&mut inner, now, DeckEvent::AttentionOpened(item));
        if opened.is_err() {
            lock(&self.attention_groups)
                .change(|file| file.conflicts.retain(|c| c.attention.as_ref() != Some(&id)));
        }
        opened
    }

    fn shown_answer<'a>(
        &self,
        item: &'a AttentionItem,
        source: String,
        utc_offset_secs: i32,
    ) -> Shown<'a> {
        let who = if item.resolution == Some(AttentionResolution::Expired) {
            "期限が来て Deck が推す案を選んだ".into()
        } else if self.decided_overnight(&item.id) {
            "おやすみモードで Deck が推す案を選んだ".into()
        } else if let Some(via) = self.answered_via(&item.id) {
            format!("窓口の {} が利用者の答えとして届けた", via.agent)
        } else {
            "利用者が答えた".into()
        };
        Shown {
            item,
            source,
            who,
            at: clock_label(item.resolved_at.unwrap_or(item.created_at), utc_offset_secs),
        }
    }

    /// `items` のうち、正式パックの対象（#246）のもの。
    fn explained_among<'a>(
        &self,
        inner: &Inner,
        items: impl Iterator<Item = &'a AttentionItem>,
    ) -> Result<HashSet<AttentionId>, StoreError> {
        let mut items: Vec<AttentionItem> = items.cloned().collect();
        items.iter_mut().for_each(crate::attention::decorate);
        self.mark_explained_in(inner, &mut items)?;
        Ok(items
            .into_iter()
            .filter(|item| {
                item.display
                    .as_ref()
                    .is_some_and(|display| display.explained == Some(true))
            })
            .map(|item| item.id)
            .collect())
    }

    /// 利用者が画面で組から外して、別々に答えたものどうしか。
    fn told_apart(&self, a: &AttentionItem, b: &AttentionItem) -> bool {
        let groups = lock(&self.attention_groups);
        groups.file.answers.iter().any(|group| {
            let excluded = |id: &AttentionId| group.excluded.contains(id);
            let together = |id: &AttentionId| &group.first == id || group.sent.contains(id);
            (excluded(&a.id) && together(&b.id)) || (excluded(&b.id) && together(&a.id))
        })
    }

    /// もう聞いた組なら、`later` を記録に足して `true`。`earlier` は、`later` と食い違う前の答え（新しい順）。
    ///
    /// 同じ企画の記録だけを見る。開いている判断待ちには、並べた質問と同じものを聞いた問いの答えを、食い違って
    /// いなくても足す（決まったことを、その相手にも知らせるため）。閉じたものは、`earlier` のどれかが入っているか、並べた質問が
    /// `later`・`earlier` のいちばん新しいもののどちらとも同じ問いなら、同じ組とみなす。ただし「別の問い」と
    /// 答えたものか、決めて24時間のうちのものだけ（そろえると決めたあと日がたって、また食い違ったら聞く）。
    /// 上限で聞かなかったものは、まだ聞いていない。
    fn join_conflict(
        &self,
        inner: &Inner,
        now: Timestamp,
        project: &Option<ProjectId>,
        later: &AttentionItem,
        earlier: &[AttentionItem],
    ) -> bool {
        let records = lock(&self.attention_groups).file.conflicts.clone();
        let asked = |id: Option<&AttentionId>| id.and_then(|id| inner.store.attention(id).ok());
        let found = records.iter().enumerate().rev().find_map(|(at, record)| {
            record.attention.as_ref()?;
            if &record.project != project {
                return None;
            }
            let state = state_of(inner, record)?;
            let open = state == AnswerConflictState::Open;
            let lasting = open
                || state == AnswerConflictState::Separate
                || settled_at(inner, record).secs_until(now) <= EARLIER_ANSWER_SECS;
            if !lasting {
                return None;
            }
            let sides = (asked(record.earlier.first()), asked(record.later.first()));
            let shown = || [&sides.0, &sides.1].into_iter().flatten();
            let same = |item: &AttentionItem| {
                shown().any(|asked| same_question(asked, item))
                    && !shown().any(|asked| self.told_apart(asked, item))
            };
            // 一段詳しい問いにわざと違う答えを返したのかもしれないので、並べた質問と同じものを名指ししている
            // ときだけ、決まったことを知らせる側に入れる。
            let tell = open && same(later) && shown().any(|asked| same_names(asked, later));
            let joins = tell
                || earlier.iter().any(|item| record.has(&item.id))
                || (same(later) && earlier.first().is_some_and(same));
            joins.then_some((at, tell, sides))
        });
        let Some((at, tell, sides)) = found else {
            return false;
        };
        let matches = |side: &Option<AttentionItem>| {
            side.as_ref()
                .is_some_and(|item| compare(item, later) == Compared::Same)
        };
        lock(&self.attention_groups).change(|file| {
            let record = &mut file.conflicts[at];
            let side = if !tell {
                &mut record.after
            } else if matches(&sides.1) {
                &mut record.later
            } else if matches(&sides.0) {
                &mut record.earlier
            } else {
                &mut record.others
            };
            side.push(later.id.clone());
        });
        true
    }

    /// 答えの出た食い違いを、質問をした bot に知らせる。ここへ来る前に落ちたものも、次に呼ばれたときに
    /// 知らせる。bot がターンの途中なら、ふつうの答えの知らせと同じ列で待つ（その間に落ちると消えるのも同じ）。
    fn tell_settled_conflicts(&self, runtime: &mut dyn AgentRuntime) {
        let waiting: Vec<Conflict> = lock(&self.attention_groups)
            .file
            .conflicts
            .iter()
            .filter(|c| !c.told && c.attention.is_some())
            .cloned()
            .collect();
        for conflict in waiting {
            let notices: Vec<(CoordinatorId, AttentionItem, String)> = {
                let inner = lock(&self.inner);
                let Some(state) = state_of(&inner, &conflict) else {
                    continue;
                };
                if state == AnswerConflictState::Open {
                    continue;
                }
                settled(&inner, &conflict).map_or_else(Vec::new, |settled| {
                    let told = |id: &AttentionId| {
                        let dot = dot_questions::asker(id)?;
                        let asked = inner.store.attention(id).ok()?;
                        let text = settled_notice(&asked, &settled);
                        Some((dot, asked, text))
                    };
                    settled.changed.iter().filter_map(told).collect()
                })
            };
            for (dot, asked, text) in notices {
                let repos = self.repos_of_attention(&asked);
                self.queue_dot_answer(runtime, &dot, repos, text);
            }
            lock(&self.attention_groups).change(|file| {
                for record in &mut file.conflicts {
                    if record.attention == conflict.attention {
                        record.told = true;
                    }
                }
            });
        }
    }

    /// クラウドの質問 `id` の答えが、似た質問とそろえて変わっていれば、決まった答え（`get_answers` の
    /// `settled`）。
    pub(super) fn settled_answer(&self, inner: &Inner, id: &AttentionId) -> Option<Value> {
        let settled = self.settled_for(inner, id)?;
        Some(json!({
            "answer": settled.answer,
            "edits": settled.edits,
            "decided_at": settled.decided_at,
        }))
    }

    /// 質問 `id` の答えが、似た質問とそろえて変わっていれば、決まった答え。
    fn settled_for(&self, inner: &Inner, id: &AttentionId) -> Option<Settled> {
        let groups = lock(&self.attention_groups);
        groups.file.conflicts.iter().rev().find_map(|conflict| {
            if !conflict.has(id) {
                return None;
            }
            settled(inner, conflict).filter(|settled| settled.changed.contains(id))
        })
    }

    /// 答えの出た質問 `id` を作業の指示に入れるときに、もとの答えのほかに見るもの（`clarify.rs`）。
    pub(super) fn alignment(&self, inner: &Inner, id: &AttentionId) -> Option<clarify::Alignment> {
        if let Some(settled) = self.settled_for(inner, id) {
            return Some(clarify::Alignment::Settled {
                answer: settled.answer,
                edits: settled.edits,
            });
        }
        let groups = lock(&self.attention_groups);
        let asking = groups.file.conflicts.iter().any(|conflict| {
            // `after` のものには、決まったことを伝えない。
            conflict.has(id)
                && !conflict.after.contains(id)
                && state_of(inner, conflict) == Some(AnswerConflictState::Open)
        });
        asking.then_some(clarify::Alignment::Asking)
    }

    /// `POST /v2/attention/groups`：組にまとめて送った答えを、1件の記録に残す。
    pub fn record_group_answer(
        &self,
        request: RecordGroupAnswerRequest,
    ) -> Result<GroupAnswer, ApiError> {
        let print = Self::fingerprint(AttentionRoute::RecordAttentionGroup, "", &request);
        let key = request.idempotency_key.clone();
        // `once` は、書き込みが1つずつ進むことを前提にする（同じ鍵が重なると2件残る）。
        let _writes = lock(&self.runtime);
        let (response, _) = self.once(&key, print, || {
            let parts = [
                &request.sent,
                &request.failed,
                &request.skipped,
                &request.excluded,
            ];
            if request.sent.is_empty() {
                return Err(invalid("sent に、同じ答えが届いた判断待ちを1件以上入れる"));
            }
            let ids: Vec<&AttentionId> = [&request.first]
                .into_iter()
                .chain(parts.into_iter().flatten())
                .collect();
            if ids.len() > GROUP_MAX {
                return Err(invalid(format!("判断待ちは合わせて {GROUP_MAX} 件まで")));
            }
            if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
                return Err(invalid("同じ判断待ちを2回書かない"));
            }
            let answer = {
                let inner = lock(&self.inner);
                for id in &ids {
                    inner.store.attention(id)?;
                }
                let first = inner.store.attention(&request.first)?;
                first
                    .answer
                    .filter(|_| first.status == AttentionStatus::Answered)
                    .ok_or_else(|| conflict("first にまだ答えていない"))?
            };
            let record = GroupAnswer {
                recorded_at: self.clock.now(),
                first: request.first,
                answer,
                sent: request.sent,
                failed: request.failed,
                skipped: request.skipped,
                excluded: request.excluded,
            };
            lock(&self.attention_groups).change(|file| file.answers.push(record.clone()));
            Ok((record, Vec::new()))
        })?;
        Ok(response)
    }

    /// `GET /v2/attention/groups`：まとめて送った答えと食い違いの記録を、新しい順に。出さないセッションの
    /// 質問が入ったものは除く。
    pub fn attention_group_log(&self) -> Result<AttentionGroupLog, ApiError> {
        let file = lock(&self.attention_groups).file.clone();
        let inner = lock(&self.inner);
        let hidden = self.hidden_ids(&inner.store.state()?);
        let visible = |id: &AttentionId| {
            inner.store.attention(id).is_ok_and(|item| {
                item.session
                    .as_ref()
                    .is_none_or(|session| !hidden.contains(session))
            })
        };
        Ok(AttentionGroupLog {
            answers: file
                .answers
                .into_iter()
                .rev()
                .filter(|group| {
                    let others = [&group.sent, &group.failed, &group.skipped, &group.excluded];
                    visible(&group.first) && others.into_iter().flatten().all(&visible)
                })
                .take(LISTED)
                .collect(),
            conflicts: file
                .conflicts
                .into_iter()
                .rev()
                .filter(|conflict| {
                    let sides = [
                        &conflict.earlier,
                        &conflict.later,
                        &conflict.others,
                        &conflict.after,
                    ];
                    sides.into_iter().flatten().all(&visible)
                })
                .filter_map(|conflict| {
                    Some(AnswerConflict {
                        state: state_of(&inner, &conflict)?,
                        found_at: conflict.found_at,
                        attention: conflict.attention,
                        project: conflict.project,
                        earlier: conflict.earlier,
                        later: conflict.later,
                        others: conflict.others,
                        after: conflict.after,
                    })
                })
                .take(LISTED)
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, ask: &str, options: &[&str]) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: match options {
                [] => AttentionKind::Question,
                _ => AttentionKind::Decision,
            },
            status: AttentionStatus::Open,
            ask: ask.into(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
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

    fn chose(mut item: AttentionItem, indexes: &[u32]) -> AttentionItem {
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: indexes.to_vec(),
            edits: None,
            reason: None,
        }));
        item
    }

    fn wrote(mut item: AttentionItem, text: &str) -> AttentionItem {
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Text(TextAnswer { text: text.into() }));
        item
    }

    fn dot(ask: &str, options: &[&str]) -> AttentionItem {
        item("dot-ask:project-p:1", ask, options)
    }

    #[test]
    fn questions_that_name_other_things_are_not_the_same() {
        let yes = ["はい", "いいえ"];
        let same = |a: &str, b: &str| same_question(&dot(a, &yes), &dot(b, &yes));
        assert!(same(
            "設定ファイルは YAML にしますか？",
            "設定ファイルを **YAML** にしますか"
        ));
        // 片方だけが詳しいのは、同じ問い。
        assert!(same(
            "API のベース URL を変えますか",
            "API のベース URL を v2 に変えますか"
        ));
        assert!(!same("PR #12 を入れますか", "PR #13 を入れますか"));
        assert!(!same(
            "設定ファイルは YAML にしますか？",
            "設定ファイルは TOML にしますか？"
        ));
        assert!(!same(
            "Track「検索」を始めてよいですか",
            "Track「通知」を始めてよいですか"
        ));
        // 対象だけが違う問い。
        for (a, b) in [
            (
                "検索機能を削除してよいですか",
                "通知機能を削除してよいですか",
            ),
            (
                "検索機能を削除してよいですか",
                "通知の機能を削除してよいですか",
            ),
            ("本番に反映してよいですか", "検証に反映してよいですか"),
            (
                "ダークモードを既定にしますか",
                "ライトモードを既定にしますか",
            ),
            ("キャッシュを有効にしますか", "キャッシュを無効にしますか"),
            ("古い画面を消してよいですか", "新しい画面を消してよいですか"),
            ("一覧を左に置きますか", "一覧を右に置きますか"),
            ("ＰＲ１２を入れますか", "ＰＲ１３を入れますか"),
            (
                "失敗したら自動で再起動するようにしますか",
                "失敗しても自動で再起動しないようにしますか",
            ),
            // 尋ねている文だけでは何のことか分からなければ、背景も見る。
            (
                "PR #12 の CI が落ちました。直しますか？",
                "PR #34 の CI が落ちました。直しますか？",
            ),
            (
                "PR #12 の CI で警告が出ています。警告を無視して merge してよいですか？",
                "PR #34 の CI で警告が出ています。警告を無視して merge してよいですか？",
            ),
            (
                "検索のテストが不安定です。テストを一時的に無効にしてよいですか？",
                "同期のテストが不安定です。テストを一時的に無効にしてよいですか？",
            ),
            // 聞いた相手ごとに、指すものが違う。
            (
                "この方針で進めてよいですか？",
                "この方針で進めてよいですか？",
            ),
            (
                "この PR をマージしてよいですか？",
                "この PR をマージしてよいですか？",
            ),
            (
                "テストが落ちました。どう進めますか？",
                "テストが落ちました。どう進めますか？",
            ),
        ] {
            assert!(!same(a, b), "{a} / {b}");
            assert!(!same(b, a), "{b} / {a}");
        }
        // 言い方だけが違う問い。
        for (a, b) in [
            (
                "検索機能を削除してよいですか",
                "検索の機能を削除してよいですか",
            ),
            ("検索機能を削除してよいですか", "検索を削除してよいですか"),
            ("設定の形はどれを使いますか", "設定の形式はどれを選びますか"),
            (
                "ダークモードを既定にしますか",
                "ダークモードを既定にしてよいですか",
            ),
            (
                "検索機能を削除してよいですか",
                "検索機能を削除しても問題ないですか",
            ),
            (
                "設定ファイルは YAML と TOML のどちらにしますか",
                "設定ファイルは YAML と TOML のどちらにしますか？\n今は設定がないので、どちらでも移行は要りません。",
            ),
            (
                "添付の上限は 10MB 以下にしますか",
                "添付の上限は 10MB 以下にしますか",
            ),
            (
                "ここの表示は日本語にしますか",
                "ここの表示は日本語にしますか",
            ),
            // 背景の文の違い。
            (
                "Track #12 で読み込みを作っています。設定ファイルは YAML と TOML のどちらにしますか？",
                "Track #34 で書き出しを作っています。設定ファイルは YAML と TOML のどちらにしますか？ この PR で決めたいです。",
            ),
        ] {
            assert!(same(a, b), "{a} / {b}");
            assert!(same(b, a), "{b} / {a}");
        }
        // 日本語のない問い。
        assert!(same(
            "Should the config file use YAML or TOML?",
            "Should this config file use TOML or YAML?"
        ));
        assert!(!same("Merge pull request 12?", "Merge pull request 13?"));
        assert!(!same(
            "Should we delete the search feature?",
            "Should we delete the notification feature?"
        ));
    }

    #[test]
    fn the_background_matters_only_when_asking_for_permission() {
        let options = |choosing: bool| match choosing {
            true => ["YAML", "TOML"],
            false => ["はい", "いいえ"],
        };
        for (choosing, ask) in [
            // 案を選ぶ問いは、背景だけが違っても同じ問い。
            (true, "設定ファイルの形式はどうしますか？"),
            (true, "設定ファイルは YAML か TOML にしますか？"),
            (true, "設定ファイルは YAML と TOML のいずれにしますか？"),
            (true, "設定ファイルは YAML と TOML のどちらにしますか？"),
            // 許しを求める問いは、背景が違えば別の問い。
            (false, "どの警告も無視して merge してよいですか？"),
            (false, "何もせずに古いブランチを消しても問題ないですか？"),
            (false, "テストの期待値を更新しますか？"),
        ] {
            let with = |background: &str| dot(&format!("{background}{ask}"), &options(choosing));
            let (a, b) = (with("読み込みは #12 です。"), with("書き出しは #34 です。"));
            assert!(similar(&a, &b).is_some(), "{ask}");
            assert_eq!(same_question(&a, &b), choosing, "{ask}");
            assert!(same_question(&a, &with("")), "{ask}");
        }
    }

    #[test]
    fn a_premise_of_another_key_or_value_is_another_question() {
        let ask = "設定ファイルの形はどうしますか";
        let with = |premise: Option<&str>| {
            let mut item = dot(ask, &["YAML", "TOML"]);
            item.premise = premise.map(str::to_owned);
            item
        };
        let same = |a, b| same_question(&with(a), &with(b));
        assert!(same(Some("pr/1=abc"), Some("pr/1=abc")));
        assert!(same(Some("pr/1=abc"), None));
        assert!(same(Some("main の先頭が abc"), Some("設定はまだ1つだけ")));
        assert!(!same(Some("pr/1=abc"), Some("pr/1=def")));
        assert!(!same(Some("pr/1=abc"), Some("pr/2=abc")));
    }

    #[test]
    fn a_cloud_question_is_read_without_its_track_and_impacts() {
        let cloud = |title: &str, tail: &str| {
            item(
                "cloud-ask:t1:1",
                &format!("［クラウド：{title}］\n\n設定ファイルの形はどうしますか{tail}"),
                &["YAML", "TOML"],
            )
        };
        let impacts = "\n\n選択肢ごとの影響:\n- 「YAML」 ファイル `config.yaml`";
        let a = cloud("API の整理 #12", impacts);
        let b = cloud("Web の見た目 #34", "");
        assert_eq!(question(&a), "設定ファイルの形はどうしますか");
        assert!(same_question(&a, &b));
        assert!(same_question(
            &a,
            &dot("設定ファイルの形はどうしますか？", &["TOML", "YAML"])
        ));
    }

    #[test]
    fn answers_are_compared_by_the_text_of_the_option() {
        let ab = || dot("どちら？", &["YAML", "TOML"]);
        let ba = || dot("どちら？", &["toml", "**YAML**"]);
        assert_eq!(
            compare(&chose(ab(), &[0]), &chose(ba(), &[1])),
            Compared::Same
        );
        assert_eq!(
            compare(&chose(ab(), &[0]), &chose(ba(), &[0])),
            Compared::Different
        );
        // 選択肢が違っても、片方の案がもう片方でも選べたなら比べられる。どちらも選べなければ分からない。
        let json = || dot("どちら？", &["YAML", "JSON"]);
        assert_eq!(
            compare(&chose(ab(), &[0]), &chose(json(), &[1])),
            Compared::Different
        );
        assert_eq!(
            compare(&chose(ab(), &[1]), &chose(json(), &[1])),
            Compared::Unclear
        );
        // 記号だけが違う選択肢は、別の案。
        let c = || dot("どちら？", &["C", "C++"]);
        assert_eq!(
            compare(&chose(c(), &[0]), &chose(c(), &[1])),
            Compared::Different
        );
        // 添えた直しの違いは、同じ案のうち。
        let mut edited = chose(ab(), &[0]);
        if let Some(AttentionAnswer::Choice(choice)) = &mut edited.answer {
            choice.edits = Some("字下げは2つ".into());
        }
        assert_eq!(compare(&edited, &chose(ab(), &[0])), Compared::Same);
        // 複数選ぶ問いは、選んだ組で比べる。
        assert_eq!(
            compare(&chose(ab(), &[0, 1]), &chose(ba(), &[1, 0])),
            Compared::Same
        );
        assert_eq!(
            compare(&chose(ab(), &[0, 1]), &chose(ba(), &[0])),
            Compared::Different
        );
        // 選択肢のある問いへの文章の答え。
        assert_eq!(
            compare(&wrote(ab(), "yaml"), &chose(ab(), &[0])),
            Compared::Same
        );
        assert_eq!(
            compare(&wrote(ab(), "どちらも使わない"), &chose(ab(), &[0])),
            Compared::Different
        );
        assert_eq!(compare(&ab(), &chose(ab(), &[0])), Compared::Unclear);
    }

    #[test]
    fn free_answers_keep_their_symbols() {
        let free = |text: &str| wrote(dot("版はいくつにしますか", &[]), text);
        assert_eq!(compare(&free("1.0"), &free(" 1.0。\n")), Compared::Same);
        assert_eq!(compare(&free("1.0"), &free("10")), Compared::Different);
        assert_eq!(compare(&free("-1"), &free("1")), Compared::Different);
        assert_eq!(compare(&free("10"), &free("100")), Compared::Different);
        assert_eq!(compare(&free("1"), &free("1.5")), Compared::Different);
    }

    #[test]
    fn an_answer_with_words_added_is_not_a_different_one() {
        let free = |text: &str| wrote(dot("ログは何日残しますか", &[]), text);
        for (short, long) in [
            ("30日", "30日でお願いします"),
            ("はい", "はい、お願いします"),
            ("OK", "ok です"),
            ("8080", "8080 番"),
        ] {
            assert_eq!(compare(&free(short), &free(long)), Compared::Unclear);
            assert_eq!(compare(&free(long), &free(short)), Compared::Unclear);
        }
        // 打ち消しや理由が続けば、違う答え。
        for (short, long) in [
            ("30日", "30日は長いので7日"),
            ("する", "するな"),
            ("消す", "消すのは待って"),
            ("YAML", "YAML ではなく TOML にして"),
        ] {
            assert_eq!(compare(&free(short), &free(long)), Compared::Different);
        }
        // 選択肢のある問いに、文章で答えたとき。
        let ab = || dot("どちら？", &["YAML", "TOML"]);
        let polite = wrote(ab(), "yaml でお願いします");
        assert_eq!(compare(&polite, &chose(ab(), &[0])), Compared::Unclear);
        assert_eq!(compare(&polite, &chose(ab(), &[1])), Compared::Different);
    }

    #[test]
    fn the_ask_quotes_long_and_secret_text_safely() {
        let now = Timestamp::from_unix_secs(1_796_000_000).unwrap();
        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let long = wrote(
            dot(&format!("鍵 {secret} を\n\n使いますか"), &[]),
            &format!("「{}」\n- と {secret}", "長い".repeat(100)),
        );
        let show = |item| Shown {
            item,
            source: "見本 の bot".into(),
            who: "利用者が答えた".into(),
            at: clock_label(now, 9 * 3600),
        };
        let made = conflict_item(AttentionId("x".into()), now, &show(&long), &show(&long), 2);
        assert!(!made.ask.contains(secret), "{}", made.ask);
        assert!(!made.ask.contains("\n- と"), "{}", made.ask);
        // 引用の外に出す。
        assert!(made.ask.contains("\n\nほかに 2 件"), "{}", made.ask);
        assert!(
            made.options
                .iter()
                .all(|option| option.chars().count() < LABEL_CHARS + 20)
        );
        assert_eq!(made.options.iter().collect::<HashSet<_>>().len(), 3);
        // 2026-11-30T00:53:20Z。
        assert_eq!(clock_label(now, 9 * 3600), "11/30 09:53");
        assert_eq!(clock_label(now, -3600), "11/29 23:53");
    }

    #[test]
    fn long_answers_are_shown_where_they_differ() {
        let head = "古い形式の設定ファイルを読み込む処理は残す。".repeat(5);
        let (a, b) = (format!("{head}両方読む"), format!("{head}移行だけする"));
        let (short_a, short_b) = (shown_text(&a, &b, 80), shown_text(&b, &a, 80));
        assert!(
            short_a.starts_with('…') && short_a.ends_with("両方読む"),
            "{short_a}"
        );
        assert!(short_b.ends_with("移行だけする"), "{short_b}");
        // 上限までに違いがあれば、頭から出す。
        assert!(shown_text(&a, "別の答え", 80).starts_with("古い形式"));
        assert_eq!(shown_text("「A」", "B", 80), "『A』");
        // 相手に伝える文は切らない。
        assert_eq!(answer_text(&wrote(dot("？", &[]), &a)), a);
    }

    #[test]
    fn an_unreadable_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attention_groups.json");
        fs::write(&path, "{").unwrap();
        let mut groups = AttentionGroups::open(dir.path());
        assert_eq!(groups.file, GroupsFile::default());
        assert!(dir.path().join("attention_groups.json.bad").is_file());
        groups.change(|file| {
            for n in 0..=KEPT {
                file.conflicts.push(Conflict {
                    found_at: Timestamp::from_unix_secs(n as i64).unwrap(),
                    attention: None,
                    project: None,
                    earlier: Vec::new(),
                    later: Vec::new(),
                    others: Vec::new(),
                    after: Vec::new(),
                    told: false,
                });
            }
        });
        let again = AttentionGroups::open(dir.path());
        assert_eq!(again.file, groups.file);
        assert_eq!(again.file.conflicts.len(), KEPT);
        assert_eq!(again.file.conflicts[0].found_at.unix_secs(), 1);
    }

    #[test]
    fn the_conflict_check_uses_the_last_read_time_zone_instead_of_waiting_for_date() {
        let home = tempfile::tempdir().unwrap();
        let service = crate::service::checkpoints::tests::service(home.path());
        // 読み直す間隔をとうに過ぎた時間帯。
        let long_ago = Timestamp::from_unix_secs(0).unwrap();
        lock(&service.attention_digest).set_read_offset(long_ago, 9 * 3600);
        let mut answered = item("dot-ask:project-p:1", "進めますか", &["はい", "いいえ"]);
        answered.resolved_at = Some(service.clock.now());
        service.find_answer_conflict(&answered).unwrap();
        assert_eq!(
            lock(&service.attention_digest).read_offset_at(),
            Some(long_ago),
            "ロックの中で読み直さない"
        );
    }
}
