//! 「探す」の画面（その他から開く）のうち、ブラウザなしで試せる部分。
//!
//! 端末に読み込み済みの状態（[`StateSnapshot`]）だけを対象にし、API は呼ばない。対象は Track の題と
//! 番号（つないだ Issue・PR の番号）、作業（Issue）の題と番号、Track につないだ書類の題（ファイル名）。
//! 会話の本文は対象にしない。
//!
//! 照合は、全角と半角（英数字・記号・カタカナ）をそろえ、分かれた濁点・半濁点を前のかなにつなげ、
//! 大文字と小文字を区別しない。並びは、番号の一致、題の前方一致、題の部分一致の順。種類ごとに
//! まとめ、まとまりはいちばん合うものの順（同じなら Track、Issue、書類の順）に並べる。Enter で開く
//! いちばん上が、いちばん合うものになる。
//!
//! 跳ぶ先は、今ある画面の範囲に限る。Track ごとの画面はないので Track は企画のボードを開き、
//! 書類ごとの画面もないので書類はその Track の書類の一覧（企画の「書類」）を開く。

use std::collections::HashSet;

use deck_api::{Column, ProjectId, StateSnapshot, TrackCard, TrackId, TrackItem};

use crate::composer::IME_KEY_CODE;
use crate::route;
use crate::sort::SmallSort;

/// 出す件数の上限。超えた分は数だけ伝える。
pub const RESULT_LIMIT: usize = 50;

/// 見つけたものの種類。合い方が同じまとまりは、この順（Track、Issue、書類）に並べる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HitKind {
    Track,
    Issue,
    Doc,
}

impl HitKind {
    /// まとまりの見出し。
    pub fn label(self) -> &'static str {
        match self {
            HitKind::Track => "Track",
            HitKind::Issue => "Issue",
            HitKind::Doc => "書類",
        }
    }

    /// 画面の `data-ui-key` などに使う名前。
    pub fn key(self) -> &'static str {
        match self {
            HitKind::Track => "track",
            HitKind::Issue => "issue",
            HitKind::Doc => "doc",
        }
    }
}

/// 合い方。小さいほど上に出す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rank {
    /// 番号がそのまま一致した（`#123`、`123`）。
    Number,
    /// 題が探す語で始まる。
    Prefix,
    /// 題の途中に探す語がある。
    Substring,
    /// 空白で分けた語が、すべて題のどこかにある。
    Words,
}

/// 見つけたもの1件。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hit {
    pub kind: HitKind,
    pub rank: Rank,
    pub title: String,
    /// 出す番号（Issue の番号、Track につないだ最初の Issue の番号）。
    pub number: Option<u32>,
    /// 企画の名前。
    pub project: String,
    /// 列（Track と Issue）。書類にはない。
    pub column: Option<Column>,
    /// 添える1行（書類のパス）。
    pub detail: Option<String>,
    /// 押したときに開く画面。
    pub href: String,
    /// Track なら、その Track（パレットから列を移すときに使う）。
    pub track: Option<TrackId>,
}

/// 種類ごとのまとまり。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HitGroup {
    pub kind: HitKind,
    /// 出すもの（上限で切った後）。合う順。
    pub hits: Vec<Hit>,
    /// この種類で合ったものの総数（上限で切る前）。
    pub total: usize,
}

impl HitGroup {
    /// 見出しに添える数。上限で切ったときは「出している数 / 総数」。
    pub fn count_label(&self) -> String {
        let shown = self.hits.len();
        if self.total > shown {
            format!("{shown} / {} 件", self.total)
        } else {
            format!("{shown} 件")
        }
    }
}

/// 探した結果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Results {
    /// いちばん合うものの順のまとまり。出すものがない種類は入れない。
    pub groups: Vec<HitGroup>,
    /// 合ったものの総数（上限で切る前）。
    pub total: usize,
}

impl Results {
    /// 出しているものの数。
    pub fn shown(&self) -> usize {
        self.groups.iter().map(|g| g.hits.len()).sum()
    }

    /// Enter で開く、いちばん上のもの。
    pub fn first(&self) -> Option<&Hit> {
        self.groups.first().and_then(|g| g.hits.first())
    }

    /// 上から順に並べたもの（矢印のキーで選ぶ順）。
    pub fn ordered(&self) -> impl Iterator<Item = &Hit> {
        self.groups.iter().flat_map(|g| g.hits.iter())
    }

    /// 結果の数を伝える1行（画面の `role="status"` に出す）。
    pub fn status(&self) -> String {
        let shown = self.shown();
        if self.total == 0 {
            "見つかりません。".to_owned()
        } else if self.total > shown {
            format!(
                "{} 件のうち、合うものから {shown} 件を出しています",
                self.total
            )
        } else {
            format!("{shown} 件")
        }
    }
}

/// 照合のために文字をそろえる。全角の英数字・記号と全角の空白を半角に、半角のカタカナを全角にし、
/// 分かれた濁点・半濁点（結合文字の U+3099・U+309A、単独の ゛゜、半角の ﾞﾟ）を前のかな（カタカナ・
/// ひらがな）につなげ、大文字を小文字にし、続いた空白を1つにまとめて前後の空白を落とす。
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let code = u32::from(c);
        let mapped = match code {
            0xFF01..=0xFF5E => char::from_u32(code - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            0xFF61..=0xFF9F => HALF_KANA[(code - 0xFF61) as usize],
            _ => c,
        };
        if let Some(mark) = voice_mark(mapped) {
            // つなげられないものは結合文字のまま残す（゛ と U+3099 を同じに扱う）。
            match out.chars().last().and_then(|base| voice(base, mark)) {
                Some(joined) => {
                    out.pop();
                    out.push(joined);
                }
                None => out.push(mark),
            }
            continue;
        }
        if mapped.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        out.extend(mapped.to_lowercase());
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// 半角のカタカナと記号（U+FF61〜U+FF9F）の、全角の文字。濁点と半濁点は結合文字にする。
const HALF_KANA: [char; 63] = [
    '。', '「', '」', '、', '・', 'ヲ', 'ァ', 'ィ', 'ゥ', 'ェ', 'ォ', 'ャ', 'ュ', 'ョ', 'ッ', 'ー',
    'ア', 'イ', 'ウ', 'エ', 'オ', 'カ', 'キ', 'ク', 'ケ', 'コ', 'サ', 'シ', 'ス', 'セ', 'ソ', 'タ',
    'チ', 'ツ', 'テ', 'ト', 'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ハ', 'ヒ', 'フ', 'ヘ', 'ホ', 'マ', 'ミ',
    'ム', 'メ', 'モ', 'ヤ', 'ユ', 'ヨ', 'ラ', 'リ', 'ル', 'レ', 'ロ', 'ワ', 'ン', '\u{3099}',
    '\u{309A}',
];

/// 濁点・半濁点の文字を結合文字（U+3099・U+309A）にする。ほかの文字は `None`。
fn voice_mark(c: char) -> Option<char> {
    match c {
        '\u{3099}' | '\u{309B}' => Some('\u{3099}'),
        '\u{309A}' | '\u{309C}' => Some('\u{309A}'),
        _ => None,
    }
}

/// ひらがなとカタカナの差（ぁ U+3041 と ァ U+30A1）。
const KANA_SHIFT: u32 = 0x60;
/// ひらがな（ぁ〜ゖ）の範囲。
const HIRAGANA_START: u32 = 0x3041;
const HIRAGANA_END: u32 = 0x3096;

/// かなに濁点（U+3099）か半濁点（U+309A）を付けた1文字。付けられなければ `None`。
/// ひらがなはカタカナに移して付け、ひらがなに戻す（戻した先がひらがなにない ヷ・ヺ などは `None`）。
fn voice(base: char, mark: char) -> Option<char> {
    let code = u32::from(base);
    match (mark, code) {
        ('\u{3099}', 0x309D) => Some('ゞ'),
        ('\u{3099}', 0x30FD) => Some('ヾ'),
        (_, HIRAGANA_START..=HIRAGANA_END) => {
            let katakana = char::from_u32(code + KANA_SHIFT)?;
            let voiced = u32::from(voice_katakana(katakana, mark)?) - KANA_SHIFT;
            (HIRAGANA_START..=HIRAGANA_END)
                .contains(&voiced)
                .then(|| char::from_u32(voiced))
                .flatten()
        }
        _ => voice_katakana(base, mark),
    }
}

/// カタカナに濁点か半濁点を付けた1文字。付けられなければ `None`。
fn voice_katakana(base: char, mark: char) -> Option<char> {
    let code = u32::from(base);
    let offset = match (mark, code) {
        // カ〜チ（奇数の位置）と、ツ・テ・ト（偶数の位置）。
        ('\u{3099}', 0x30AB..=0x30C1) if code % 2 == 1 => 1,
        ('\u{3099}', 0x30C4 | 0x30C6 | 0x30C8) => 1,
        ('\u{3099}', 0x30CF | 0x30D2 | 0x30D5 | 0x30D8 | 0x30DB) => 1,
        ('\u{309A}', 0x30CF | 0x30D2 | 0x30D5 | 0x30D8 | 0x30DB) => 2,
        ('\u{3099}', 0x30A6) => return Some('ヴ'),
        ('\u{3099}', 0x30EF) => return Some('ヷ'),
        ('\u{3099}', 0x30F2) => return Some('ヺ'),
        _ => return None,
    };
    char::from_u32(code + offset)
}

/// 探す語。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Query {
    /// そろえた語全体。
    text: String,
    /// 空白で分けた語。
    words: Vec<String>,
    /// 番号の語（`#123` か `123`）があるときの番号。語が1つだけなら、それが番号のとき。
    number: Option<u32>,
    /// 番号の語を除いた残りの語。番号と合わせて使う（番号が合い、残りの語がすべて題にある）。
    rest: Vec<String>,
}

/// 語が番号（`#123` か `123`）なら、その番号。
fn as_number(word: &str) -> Option<u32> {
    let digits = word.strip_prefix('#').unwrap_or(word);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

impl Query {
    fn parse(raw: &str) -> Option<Self> {
        let text = normalize(raw);
        if text.is_empty() {
            return None;
        }
        let words: Vec<String> = text.split(' ').map(str::to_owned).collect();
        // 最初の番号の語を番号として使い、残りの語と合わせる。
        let (number, rest) = match words.iter().position(|w| as_number(w).is_some()) {
            Some(at) => {
                let mut rest = words.clone();
                let word = rest.remove(at);
                (as_number(&word), rest)
            }
            None => (None, Vec::new()),
        };
        Some(Self {
            text,
            words,
            number,
            rest,
        })
    }

    /// 題（そろえたもの）と番号の合い方。合わなければ `None`。番号と残りの語の両方が合えば番号の
    /// 一致にし、そうでなければ語全体を題と照らす（題に数字が書いてあるものも拾う）。
    fn rank(&self, title: &str, numbers: &[u32]) -> Option<Rank> {
        if self.number.is_some_and(|n| numbers.contains(&n))
            && self.rest.iter().all(|w| title.contains(w.as_str()))
        {
            return Some(Rank::Number);
        }
        if title.starts_with(&self.text) {
            return Some(Rank::Prefix);
        }
        if title.contains(&self.text) {
            return Some(Rank::Substring);
        }
        (self.words.len() > 1 && self.words.iter().all(|w| title.contains(w.as_str())))
            .then_some(Rank::Words)
    }
}

/// 書類のパスから出す題（最後の名前から拡張子を除いたもの）。
pub fn doc_title(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// Track に出す番号と、照合に使う番号（つないだ Issue と PR）。
fn track_numbers(card: &TrackCard) -> (Option<u32>, Vec<u32>) {
    let linked: Vec<u32> = card
        .track
        .links
        .iter()
        .filter_map(|link| link.item.github())
        .map(|item| item.number().0)
        .collect();
    let shown = card
        .display
        .issue
        .as_ref()
        .map(|issue| issue.number.0)
        .or_else(|| {
            card.track.links.iter().find_map(|link| match &link.item {
                TrackItem::Issue(item) => Some(item.number().0),
                _ => None,
            })
        });
    let mut numbers = linked;
    numbers.extend(shown);
    (shown, numbers)
}

/// 端末にある状態から探す。語が空なら何も返さない。上限（`limit`）を超えた分は総数にだけ数える。
pub fn search(snapshot: &StateSnapshot, raw: &str, limit: usize) -> Results {
    let Some(query) = Query::parse(raw) else {
        return Results::default();
    };
    let project_name = |id: &ProjectId| {
        snapshot
            .projects
            .iter()
            .find(|p| &p.id == id)
            .map_or_else(|| id.0.clone(), |p| p.name.clone())
    };
    // （合い方、種類、元の並び）で並べる。
    let mut found: Vec<(usize, Hit)> = Vec::new();

    for card in &snapshot.tracks {
        let (number, numbers) = track_numbers(card);
        if let Some(rank) = query.rank(&normalize(&card.track.title), &numbers) {
            found.push((
                found.len(),
                Hit {
                    kind: HitKind::Track,
                    rank,
                    title: card.track.title.clone(),
                    number,
                    project: project_name(&card.track.project),
                    column: Some(card.track.column),
                    detail: None,
                    href: route::works_href(&card.track.project),
                    track: Some(card.track.id.clone()),
                },
            ));
        }
    }

    for work in &snapshot.works {
        let number = work.work.issue.0;
        if let Some(rank) = query.rank(&normalize(&work.title), &[number]) {
            found.push((
                found.len(),
                Hit {
                    kind: HitKind::Issue,
                    rank,
                    title: work.title.clone(),
                    number: Some(number),
                    project: project_name(&work.work.project),
                    column: Some(work.column),
                    detail: Some(format!("{}/{}", work.work.repo.owner, work.work.repo.name)),
                    href: route::work_href(&work.work),
                    track: None,
                },
            ));
        }
    }

    // 1つの書類が複数の Track に入っていれば、最初の Track の書類として1件だけ出す。
    let mut seen_docs: HashSet<(&ProjectId, &str)> = HashSet::new();
    for card in &snapshot.tracks {
        for link in &card.track.links {
            let TrackItem::Doc(doc) = &link.item else {
                continue;
            };
            if !seen_docs.insert((&card.track.project, doc.path.as_str())) {
                continue;
            }
            let title = doc_title(&doc.path);
            if let Some(rank) = query.rank(&normalize(title), &[]) {
                found.push((
                    found.len(),
                    Hit {
                        kind: HitKind::Doc,
                        rank,
                        title: title.to_owned(),
                        number: None,
                        project: project_name(&card.track.project),
                        column: None,
                        detail: Some(doc.path.clone()),
                        href: route::docs_href(&card.track.project, Some(&card.track.id)),
                        track: None,
                    },
                ));
            }
        }
    }

    let total = found.len();
    let kind_total = |kind: HitKind| found.iter().filter(|(_, hit)| hit.kind == kind).count();
    let totals = [
        (HitKind::Track, kind_total(HitKind::Track)),
        (HitKind::Issue, kind_total(HitKind::Issue)),
        (HitKind::Doc, kind_total(HitKind::Doc)),
    ];
    // 合う順に上限まで残し、種類ごとにまとめる（まとまりの中も合う順）。
    found.small_sort_by_key(|(order, hit)| (hit.rank, hit.kind, *order));
    found.truncate(limit);
    let mut groups: Vec<HitGroup> = Vec::new();
    for (_, hit) in found {
        let kind = hit.kind;
        match groups.iter_mut().find(|group| group.kind == kind) {
            Some(group) => group.hits.push(hit),
            None => groups.push(HitGroup {
                kind,
                hits: vec![hit],
                total: totals
                    .iter()
                    .find(|(k, _)| *k == kind)
                    .map_or(0, |(_, n)| *n),
            }),
        }
    }
    // まとまりは、いちばん合うものの順（同じなら種類の順）。並べ終えた順なので、最初の1件が最良。
    groups.small_sort_by_key(|group| (group.hits.first().map(|hit| hit.rank), group.kind));
    Results { groups, total }
}

/// 入力欄で押されたキーでする操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// 選んでいるものを開く（Enter）。
    Open,
    /// 選ぶものを1つ下へ（↓）。
    Next,
    /// 選ぶものを1つ上へ（↑）。
    Prev,
    /// 何もしない（ふつうの入力）。
    None,
}

/// 押されたキー（`KeyboardEvent.key`）を操作にする。変換中のキー（`isComposing`、または
/// [`IME_KEY_CODE`] の付いたキー）は入力として扱う。
pub fn key_action(key: &str, composing: bool, key_code: u32) -> KeyAction {
    if composing || key_code == IME_KEY_CODE {
        return KeyAction::None;
    }
    match key {
        "Enter" => KeyAction::Open,
        "ArrowDown" => KeyAction::Next,
        "ArrowUp" => KeyAction::Prev,
        _ => KeyAction::None,
    }
}

/// 選んでいる位置を動かす。端で止める。`len` が 0 なら 0。
pub fn step(selected: usize, len: usize, action: KeyAction) -> usize {
    let last = len.saturating_sub(1);
    match action {
        KeyAction::Next => (selected + 1).min(last),
        KeyAction::Prev => selected.saturating_sub(1).min(last),
        KeyAction::Open | KeyAction::None => selected.min(last),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        CardIssue, DocItem, GitHubItem, IssueNumber, LinkOrigin, ProjectSummary, RepoRef, Rev,
        Timestamp, Track, TrackId, TrackLink, WorkRef, WorkSummary,
    };

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_000).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn project(id: &str, name: &str) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId(id.into()),
            name: name.into(),
            column: Column::InProgress,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }
    }

    fn work(issue: u32, title: &str) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: title.into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            pr: None,
            updated_at: None,
        }
    }

    fn track(id: &str, title: &str, links: Vec<TrackItem>) -> TrackCard {
        track_in("p", id, title, links)
    }

    fn track_in(project: &str, id: &str, title: &str, links: Vec<TrackItem>) -> TrackCard {
        TrackCard::unobserved(Track {
            id: TrackId(id.into()),
            project: ProjectId(project.into()),
            title: title.into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: links
                .into_iter()
                .map(|item| TrackLink {
                    item,
                    origin: LinkOrigin::Manual,
                })
                .collect(),
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        })
    }

    fn issue(number: u32) -> TrackItem {
        TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(number)))
    }

    fn doc(path: &str) -> TrackItem {
        TrackItem::Doc(DocItem { path: path.into() })
    }

    fn snapshot(tracks: Vec<TrackCard>, works: Vec<WorkSummary>) -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(),
            projects: vec![project("p", "企画P")],
            works,
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            tracks,
            dot_approvals: vec![],
            idea_issue_settings: vec![],
            merge_queue: vec![],
            pr_reviews: vec![],
            said: vec![],
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
        }
    }

    fn titles(results: &Results) -> Vec<(HitKind, &str)> {
        results
            .ordered()
            .map(|h| (h.kind, h.title.as_str()))
            .collect()
    }

    #[test]
    fn normalizes_width_case_and_spaces() {
        assert_eq!(normalize("ＡＢＣ　１２３"), "abc 123");
        assert_eq!(normalize("  Deck   Web "), "deck web");
        assert_eq!(normalize("＃７９"), "#79");
        assert_eq!(normalize("ﾃﾞｯｷ"), "デッキ");
        assert_eq!(normalize("ﾊﾟﾈﾙとﾊﾞｰ"), "パネルとバー");
        assert_eq!(normalize("ｳﾞｧ"), "ヴァ");
        assert_eq!(normalize("ｶｰﾄﾞ｢A｣"), "カード「a」");
        assert_eq!(normalize("ﾞ"), "\u{3099}");
        assert_eq!(normalize("　"), "");
    }

    #[test]
    fn joins_separate_voicing_marks_to_the_kana_before() {
        // 結合文字の濁点・半濁点（macOS のファイル名などで分かれて届く）。
        assert_eq!(normalize("テ\u{3099}サ\u{3099}イン"), "デザイン");
        assert_eq!(normalize("か\u{3099}"), "が");
        assert_eq!(normalize("ハ\u{309A}ネル"), "パネル");
        assert_eq!(normalize("は\u{309A}"), "ぱ");
        assert_eq!(normalize("う\u{3099}"), "ゔ");
        // 単独の ゛゜ も同じにつなげる。
        assert_eq!(normalize("カ゛ソ゛ウ"), "ガゾウ");
        assert_eq!(normalize("ほ゜"), "ぽ");
        // 繰り返しの記号。
        assert_eq!(normalize("ヽ\u{3099}"), "ヾ");
        assert_eq!(normalize("ゝ゛"), "ゞ");
        // つなげられないものは結合文字のまま残す（ひらがなにない ヷ も）。
        assert_eq!(normalize("あ\u{3099}"), "あ\u{3099}");
        assert_eq!(normalize("わ゛"), "わ\u{3099}");
        assert_eq!(normalize("ワ゛"), "ヷ");
        // 分かれた形でも、つながった題に合う。
        let state = snapshot(vec![track("t1", "デザインを直す", vec![])], vec![]);
        assert_eq!(
            search(&state, "テ\u{3099}サ\u{3099}イン", RESULT_LIMIT).total,
            1
        );
    }

    #[test]
    fn reads_numbers_with_or_without_hash() {
        assert_eq!(Query::parse("#123").unwrap().number, Some(123));
        assert_eq!(Query::parse("１２３").unwrap().number, Some(123));
        assert_eq!(Query::parse("＃１２").unwrap().number, Some(12));
        assert_eq!(Query::parse("#").unwrap().number, None);
        assert_eq!(Query::parse("12a").unwrap().number, None);
        assert!(Query::parse("  ").is_none());
        let mixed = Query::parse("検索 ＃７９ 画面").unwrap();
        assert_eq!(mixed.number, Some(79));
        assert_eq!(mixed.rest, ["検索", "画面"]);
    }

    #[test]
    fn takes_the_doc_title_from_the_file_name() {
        assert_eq!(doc_title("notes/設計メモ.md"), "設計メモ");
        assert_eq!(doc_title("README"), "README");
        assert_eq!(doc_title("a/.hidden"), ".hidden");
        assert_eq!(doc_title("a/b.tar.gz"), "b.tar");
    }

    #[test]
    fn empty_query_finds_nothing() {
        let state = snapshot(vec![track("t1", "検索", vec![])], vec![]);
        assert_eq!(search(&state, "", RESULT_LIMIT), Results::default());
        assert_eq!(search(&state, "　 ", RESULT_LIMIT).total, 0);
    }

    #[test]
    fn ranks_number_then_prefix_then_substring_within_a_kind() {
        let state = snapshot(
            vec![],
            vec![
                work(5, "画面を 12 にする"),
                work(7, "12 の画面"),
                work(12, "別の話"),
                work(3, "関係ない"),
            ],
        );
        let found = search(&state, "12", RESULT_LIMIT);
        assert_eq!(found.total, 3);
        let ranks: Vec<_> = found.ordered().map(|h| (h.number, h.rank)).collect();
        assert_eq!(
            ranks,
            [
                (Some(12), Rank::Number),
                (Some(7), Rank::Prefix),
                (Some(5), Rank::Substring)
            ]
        );
        assert_eq!(found.first().unwrap().href, "#/reading/p/o/r/12");
        // `#` 付きでも番号として合う。
        assert_eq!(search(&state, "#12", RESULT_LIMIT).total, 1);
    }

    #[test]
    fn matches_across_width_and_case_and_all_words() {
        let state = snapshot(
            vec![track("t1", "Deck の ﾃﾞｻﾞｲﾝ を直す", vec![])],
            vec![work(1, "WEB の検索")],
        );
        assert_eq!(search(&state, "デザイン", RESULT_LIMIT).total, 1);
        assert_eq!(search(&state, "ｗｅｂ", RESULT_LIMIT).total, 1);
        let words = search(&state, "deck 直す", RESULT_LIMIT);
        assert_eq!(words.total, 1);
        assert_eq!(words.first().unwrap().rank, Rank::Words);
        assert_eq!(search(&state, "deck 無い", RESULT_LIMIT).total, 0);
    }

    #[test]
    fn groups_by_kind_and_jumps_to_each_screen() {
        let mut with_issue = track("t1", "検索の画面", vec![issue(79), doc("docs/検索の案.md")]);
        with_issue.display.issue = Some(CardIssue {
            number: IssueNumber(79),
            work: None,
            url: "https://github.com/o/r/issues/79".into(),
        });
        let other = track("t2", "別の Track", vec![doc("docs/検索の案.md")]);
        let state = snapshot(vec![with_issue, other], vec![work(80, "検索を速くする")]);
        let found = search(&state, "検索", RESULT_LIMIT);
        assert_eq!(
            titles(&found),
            [
                (HitKind::Track, "検索の画面"),
                (HitKind::Issue, "検索を速くする"),
                (HitKind::Doc, "検索の案"),
            ]
        );
        let track_hit = &found.groups[0].hits[0];
        assert_eq!(track_hit.number, Some(79));
        assert_eq!(track_hit.project, "企画P");
        assert_eq!(track_hit.href, "#/projects/p");
        let doc_hit = &found.groups[2].hits[0];
        assert_eq!(doc_hit.detail.as_deref(), Some("docs/検索の案.md"));
        assert_eq!(doc_hit.href, "#/projects/p/docs/tracks/t1");
        // Track の番号（つないだ Issue）でも合う。
        let by_number = search(&state, "#79", RESULT_LIMIT);
        assert_eq!(titles(&by_number), [(HitKind::Track, "検索の画面")]);
        assert_eq!(by_number.first().unwrap().rank, Rank::Number);
    }

    #[test]
    fn puts_the_group_with_the_best_match_first() {
        // Issue #12 は番号の一致、書類は前方一致、Track は部分一致。種類の順ではなく合う順に並べ、
        // Enter で開くいちばん上を Issue #12 にする。
        let state = snapshot(
            vec![track("t1", "v12 の版", vec![doc("docs/12月の案.md")])],
            vec![work(12, "別の話")],
        );
        let found = search(&state, "12", RESULT_LIMIT);
        assert_eq!(
            titles(&found),
            [
                (HitKind::Issue, "別の話"),
                (HitKind::Doc, "12月の案"),
                (HitKind::Track, "v12 の版"),
            ]
        );
        assert_eq!(found.first().unwrap().number, Some(12));
        assert_eq!(found.first().unwrap().rank, Rank::Number);
        // 合い方が同じなら種類の順。
        let state = snapshot(
            vec![track("t1", "12 の Track", vec![])],
            vec![work(1, "12 の Issue")],
        );
        let found = search(&state, "12", RESULT_LIMIT);
        assert_eq!(found.first().unwrap().kind, HitKind::Track);
    }

    #[test]
    fn number_with_words_needs_both() {
        let mut first = track("t1", "検索の画面", vec![issue(79)]);
        first.display.issue = Some(CardIssue {
            number: IssueNumber(79),
            work: None,
            url: "https://github.com/o/r/issues/79".into(),
        });
        let other = track("t2", "別の画面", vec![issue(79)]);
        let state = snapshot(
            vec![first, other],
            vec![work(79, "検索を速くする"), work(80, "79 件を出す検索")],
        );
        let found = search(&state, "#79 検索", RESULT_LIMIT);
        assert_eq!(
            titles(&found),
            [
                (HitKind::Track, "検索の画面"),
                (HitKind::Issue, "検索を速くする"),
            ]
        );
        assert!(found.ordered().all(|hit| hit.rank == Rank::Number));
        // 語の順が逆でも、`#` がなくても同じ。番号の合わないものは、題に語がすべてあれば拾う。
        let found = search(&state, "検索 79", RESULT_LIMIT);
        assert_eq!(
            found
                .ordered()
                .map(|hit| (hit.number, hit.rank))
                .collect::<Vec<_>>(),
            [
                (Some(79), Rank::Number),
                (Some(79), Rank::Number),
                (Some(80), Rank::Words),
            ]
        );
        assert_eq!(search(&state, "#79 無い語", RESULT_LIMIT).total, 0);
    }

    #[test]
    fn same_doc_path_in_two_projects_is_two_results() {
        let mut state = snapshot(
            vec![
                track_in("p", "t1", "一", vec![doc("docs/設計.md")]),
                track_in("q", "t2", "二", vec![doc("docs/設計.md")]),
                track_in("q", "t3", "三", vec![doc("docs/設計.md")]),
            ],
            vec![],
        );
        state.projects.push(project("q", "企画Q"));
        let found = search(&state, "設計", RESULT_LIMIT);
        let docs: Vec<_> = found
            .ordered()
            .map(|hit| (hit.project.as_str(), hit.href.as_str()))
            .collect();
        assert_eq!(
            docs,
            [
                ("企画P", "#/projects/p/docs/tracks/t1"),
                ("企画Q", "#/projects/q/docs/tracks/t2"),
            ]
        );
    }

    #[test]
    fn encodes_project_ids_in_the_links() {
        let mut state = snapshot(
            vec![track_in("a/b#c", "t/1", "題", vec![doc("x/題の書類.md")])],
            vec![],
        );
        state.projects.push(project("a/b#c", "企画A"));
        let found = search(&state, "題", RESULT_LIMIT);
        let hrefs: Vec<_> = found.ordered().map(|hit| hit.href.as_str()).collect();
        assert_eq!(
            hrefs,
            [
                "#/projects/a%2Fb%23c",
                "#/projects/a%2Fb%23c/docs/tracks/t%2F1",
            ]
        );
        assert!(found.ordered().all(|hit| hit.project == "企画A"));
    }

    #[test]
    fn limit_zero_shows_nothing_but_counts() {
        let state = snapshot(vec![track("t1", "検索", vec![])], vec![work(1, "検索")]);
        let found = search(&state, "検索", 0);
        assert_eq!(found.total, 2);
        assert_eq!(found.shown(), 0);
        assert!(found.groups.is_empty());
        assert!(found.first().is_none());
        assert_eq!(
            found.status(),
            "2 件のうち、合うものから 0 件を出しています"
        );
    }

    #[test]
    fn tells_the_counts() {
        let state = snapshot(vec![track("t1", "検索", vec![])], vec![work(1, "検索")]);
        assert_eq!(search(&state, "検索", RESULT_LIMIT).status(), "2 件");
        assert_eq!(
            search(&state, "無い", RESULT_LIMIT).status(),
            "見つかりません。"
        );
    }

    #[test]
    fn track_number_falls_back_to_the_first_linked_issue() {
        let state = snapshot(vec![track("t1", "題", vec![doc("a.md"), issue(9)])], vec![]);
        let found = search(&state, "9", RESULT_LIMIT);
        assert_eq!(found.first().unwrap().number, Some(9));
    }

    #[test]
    fn caps_the_results_keeping_the_best_and_counts_the_rest() {
        let mut works: Vec<WorkSummary> = (1..=60).map(|n| work(n, &format!("題 x{n}"))).collect();
        works.push(work(100, "x で始まる"));
        let state = snapshot(vec![track("t1", "x の Track", vec![])], works);
        let found = search(&state, "x", 5);
        assert_eq!(found.total, 62);
        assert_eq!(found.shown(), 5);
        // 種類ごとの総数も持つ。切ったまとまりは「出している数 / 総数」。
        assert_eq!(found.groups[0].count_label(), "1 件");
        assert_eq!(found.groups[1].total, 61);
        assert_eq!(found.groups[1].count_label(), "4 / 61 件");
        // 前方一致の2件は、部分一致より先に残る。並びは種類ごと。
        assert_eq!(
            titles(&found)[..2],
            [
                (HitKind::Track, "x の Track"),
                (HitKind::Issue, "x で始まる")
            ]
        );
    }

    #[test]
    fn keys_open_and_move_but_not_while_composing() {
        assert_eq!(key_action("Enter", false, 13), KeyAction::Open);
        assert_eq!(key_action("Enter", true, 13), KeyAction::None);
        assert_eq!(key_action("Enter", false, IME_KEY_CODE), KeyAction::None);
        assert_eq!(key_action("ArrowDown", false, 40), KeyAction::Next);
        assert_eq!(key_action("ArrowUp", false, 38), KeyAction::Prev);
        assert_eq!(key_action("a", false, 65), KeyAction::None);
        assert_eq!(step(0, 3, KeyAction::Next), 1);
        assert_eq!(step(2, 3, KeyAction::Next), 2);
        assert_eq!(step(0, 3, KeyAction::Prev), 0);
        assert_eq!(step(5, 3, KeyAction::Open), 2);
        assert_eq!(step(0, 0, KeyAction::Next), 0);
    }
}
