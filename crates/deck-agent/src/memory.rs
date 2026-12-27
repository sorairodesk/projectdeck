//! 統括 dot の記憶と引き継ぎの Markdown。Obsidian で開いて読め、手で直してもよい。
//!
//! dot 1つのフォルダ（[`DotFiles`]）の中身は次のとおり。
//!
//! | 名前 | 中身 |
//! | --- | --- |
//! | `memory.md` | 記憶。1項目が `- <時刻> <種類>: <本文>` の1行で、根拠があれば次の行に `  - 根拠: …` |
//! | `handoffs/<世代>-<時刻>.md` | 引き継ぎ。見出し（`## 目的` など）ごとの箇条書き |
//! | `system-prompt.md` | 起動のたびに作り直す、役割の説明・記憶・直前の引き継ぎ |
//! | `work/` | セッションの作業フォルダ（空） |
//!
//! 書き換えは一時ファイルを書いてから名前を変える。読めない行は読み飛ばす。

use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use deck_api::{CoordinatorId, Handoff, MemoryEntry, MemoryKind, Timestamp};

/// システムプロンプトに入れる記憶と引き継ぎの上限（バイト）。起動の引数は1つで 128 KiB を超えられない。
const PROMPT_MEMORY_BYTES: usize = 56 * 1024;
const PROMPT_HANDOFF_BYTES: usize = 32 * 1024;
/// 指示と合わせた全体の上限。
const PROMPT_BYTES: usize = 96 * 1024;
const MEMORY_INTRO: &str = "\n\n## あなたの記憶（memory.md）\n\n過去の会話から保存した記録です。上の決まりと食い違うときは上を優先し、利用者の今の指示と食い違うときは利用者に確かめてください。\n\n";
/// 記憶を省いたときに書く件数の文のために空けておく分（[`fit_memory`]）。
const MEMORY_CUT_ROOM: usize = 512;
/// 項目の次の行に書く根拠の頭。
const SOURCE_LINE: &str = "  - 根拠: ";
/// 入りきらずに切ったときに添える文（#2392）。だまって欠けると、bot は全部を読んだつもりで続ける。
const HANDOFF_CUT: &str =
    "\n\n（長いため、引き継ぎはここで切れています。この後ろの中身は渡っていません）\n";

const KINDS: [(MemoryKind, &str); 4] = [
    (MemoryKind::Rule, "rule"),
    (MemoryKind::Decision, "decision"),
    (MemoryKind::Lesson, "lesson"),
    (MemoryKind::Fact, "fact"),
];

/// 引き継ぎの見出しと欄。
const SECTIONS: [&str; 9] = [
    "目的",
    "決定事項",
    "終わったこと",
    "残り",
    "変更",
    "検証",
    "方針",
    "未確認",
    REJECTED,
];
/// 省ける欄（#987）の見出し。中身がなければ見出しごと書かない。最後に置くのは、長すぎる引き継ぎを
/// プロンプトで切るときに、ほかの欄を先に残すため。前の版は、知らない見出しとして読み飛ばす。
const REJECTED: &str = "見送った案とわけ";

fn fields(handoff: &Handoff) -> [&Vec<String>; 9] {
    [
        &handoff.purpose,
        &handoff.decided,
        &handoff.done,
        &handoff.open,
        &handoff.changes,
        &handoff.verification,
        &handoff.policies,
        &handoff.unknowns,
        &handoff.rejected,
    ]
}

fn fields_mut(handoff: &mut Handoff) -> [&mut Vec<String>; 9] {
    [
        &mut handoff.purpose,
        &mut handoff.decided,
        &mut handoff.done,
        &mut handoff.open,
        &mut handoff.changes,
        &mut handoff.verification,
        &mut handoff.policies,
        &mut handoff.unknowns,
        &mut handoff.rejected,
    ]
}

/// 中身のない引き継ぎ。
pub(crate) fn empty_handoff(at: Timestamp) -> Handoff {
    Handoff {
        at,
        purpose: Vec::new(),
        decided: Vec::new(),
        done: Vec::new(),
        open: Vec::new(),
        changes: Vec::new(),
        verification: Vec::new(),
        policies: Vec::new(),
        unknowns: Vec::new(),
        rejected: Vec::new(),
    }
}

pub fn memory_kind(name: &str) -> Option<MemoryKind> {
    KINDS
        .iter()
        .find(|(_, text)| *text == name)
        .map(|(kind, _)| *kind)
}

fn kind_name(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Rule => "rule",
        MemoryKind::Decision => "decision",
        MemoryKind::Lesson => "lesson",
        MemoryKind::Fact => "fact",
    }
}

/// 1行にする。箇条書きの項目が複数の行に割れると読み戻せないため。
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// dot の ID をフォルダ名にする。パスの区切りになる文字などは `%XX` にするので、ID が違えば名前も違う。
pub fn dot_dir_name(id: &CoordinatorId) -> String {
    let mut name = String::new();
    for (index, byte) in id.0.bytes().enumerate() {
        let plain =
            byte.is_ascii_alphanumeric() || b"-_".contains(&byte) || (byte == b'.' && index > 0);
        if plain {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name
}

/// dot 1つの記憶のフォルダ。
#[derive(Debug, Clone)]
pub struct DotFiles {
    root: PathBuf,
}

impl DotFiles {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn work_dir(&self) -> PathBuf {
        self.root.join("work")
    }

    pub fn memory_path(&self) -> PathBuf {
        self.root.join("memory.md")
    }

    fn handoff_dir(&self) -> PathBuf {
        self.root.join("handoffs")
    }

    pub fn prepare(&self) -> io::Result<()> {
        fs::create_dir_all(self.work_dir())?;
        fs::create_dir_all(self.handoff_dir())
    }

    /// 記憶の項目。古い順（ファイルの順）。
    pub fn memory(&self) -> io::Result<Vec<MemoryEntry>> {
        Ok(parse_memory(&read_or_empty(&self.memory_path())?))
    }

    /// 記憶を末尾に足し、足した件数を返す。同じ種類と本文の項目がもうあれば、数は増やさず末尾へ移す
    /// （言い直したことは新しいものとして残す。起動の指示に入りきらないときは、古いほうから省くため）。
    pub fn append_memory(&self, entries: &[MemoryEntry]) -> io::Result<usize> {
        let mut text = read_or_empty(&self.memory_path())?;
        if text.is_empty() {
            text.push_str("# 記憶\n\n");
        } else if !text.ends_with('\n') {
            text.push('\n');
        }
        let mut items: Vec<(String, Option<MemoryEntry>)> = blocks(&text)
            .into_iter()
            .map(|block| (block.text.to_string(), block.entry))
            .collect();
        let mut changed = false;
        let mut added = 0;
        for entry in entries {
            let mut entry = MemoryEntry {
                text: one_line(&entry.text),
                source: entry.source.as_deref().map(one_line),
                ..entry.clone()
            };
            if entry.text.is_empty() {
                continue;
            }
            let same = items.iter().position(|(_, known)| {
                let known = known.as_ref();
                known.is_some_and(|known| known.kind == entry.kind && known.text == entry.text)
            });
            let mut follows = String::new();
            match same {
                Some(same) if same + 1 == items.len() => continue,
                Some(same) => {
                    let (text, before) = items.remove(same);
                    follows = hand_written_follows(&text);
                    // 後ろの空行は、元の場所の区切りとして残す。
                    let end = text.trim_end().len() + 1;
                    if let (Some(blank), Some(above)) = (text.get(end..), same.checked_sub(1)) {
                        items[above].0.push_str(blank);
                    }
                    entry.source = entry.source.or_else(|| before?.source);
                }
                None => added += 1,
            }
            let mut line = format!("- {} {}: {}\n", entry.at, kind_name(entry.kind), entry.text);
            if let Some(source) = &entry.source {
                line.push_str(&format!("{SOURCE_LINE}{source}\n"));
            }
            line.push_str(&follows);
            items.push((line, Some(entry)));
            changed = true;
        }
        if changed {
            self.prepare()?;
            let text: String = items.into_iter().map(|(text, _)| text).collect();
            write_atomic(&self.memory_path(), &text)?;
        }
        Ok(added)
    }

    /// 引き継ぎを書き、ファイル名を返す。
    pub fn write_handoff(&self, generation: u32, handoff: &Handoff) -> io::Result<String> {
        let stamp = handoff.at.to_string().replace(':', "");
        let name = format!("{generation:04}-{stamp}.md");
        let mut text = format!(
            "# 引き継ぎ（第{generation}世代の終わり）\n\n日時: {}\n",
            handoff.at
        );
        for (title, items) in SECTIONS.iter().zip(fields(handoff)) {
            if *title == REJECTED && items.is_empty() {
                continue;
            }
            text.push_str(&format!("\n## {title}\n\n"));
            for item in items {
                text.push_str(&format!("- {}\n", one_line(item)));
            }
        }
        self.prepare()?;
        write_atomic(&self.handoff_dir().join(&name), &text)?;
        Ok(name)
    }

    /// [`DotFiles::write_handoff`] が返した名前の引き継ぎ。ファイルがなければ `None`。
    pub fn read_handoff(&self, name: &str) -> io::Result<Option<Handoff>> {
        // 名前は保存先から来るので、フォルダの外を指すものは読まない。
        if name.contains(['/', '\\']) || name.starts_with('.') {
            return Ok(None);
        }
        match fs::read_to_string(self.handoff_dir().join(name)) {
            Ok(text) => Ok(parse_handoff(&text)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// 起動のシステムプロンプトを作り直し、そのパスを返す。
    pub fn write_system_prompt(
        &self,
        instructions: &str,
        last_handoff: Option<&str>,
    ) -> io::Result<PathBuf> {
        let room = PROMPT_BYTES.saturating_sub(instructions.len());
        // 引き継ぎの分を先に取り、余りを記憶に回す。逆にすると、記憶が育つほど引き継ぎの後ろの欄が切れる。
        let mut handoff = String::new();
        if let Some(name) = last_handoff {
            // 名前は保存先から来るので、フォルダの外を指すものは読まない（read_handoff と同じ検査）。
            let body = if name.contains(['/', '\\']) || name.starts_with('.') {
                String::new()
            } else {
                read_or_empty(&self.handoff_dir().join(name))?
            };
            if !body.is_empty() {
                handoff.push_str("\n\n## 前のセッションからの引き継ぎ\n\n");
                let max = PROMPT_HANDOFF_BYTES.min(room.saturating_sub(handoff.len()));
                push_head(&mut handoff, &body, max);
            }
        }
        let mut text = instructions.to_string();
        let memory = read_or_empty(&self.memory_path())?;
        let rest = room.saturating_sub(handoff.len() + MEMORY_INTRO.len());
        if !memory.is_empty() && rest > MEMORY_CUT_ROOM {
            text.push_str(MEMORY_INTRO);
            text.push_str(&fit_memory(&memory, PROMPT_MEMORY_BYTES.min(rest)));
        }
        text.push_str(&handoff);
        self.prepare()?;
        let path = self.root.join("system-prompt.md");
        write_atomic(&path, head(&text, PROMPT_BYTES))?;
        Ok(path)
    }
}

/// `text` を `max` バイトまで `out` に足す。入りきらなければ行の区切りで切り、切れたことを書く。
fn push_head(out: &mut String, text: &str, max: usize) {
    if text.len() <= max {
        out.push_str(text);
        return;
    }
    let kept = head(text, max.saturating_sub(HANDOFF_CUT.len()));
    // 1行がとても長いときは、行ごと落とさず途中で切る。
    let end = kept.rfind('\n').filter(|end| *end > kept.len() / 2);
    out.push_str(kept[..end.unwrap_or(kept.len())].trim_end());
    out.push_str(HANDOFF_CUT);
}

fn head(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn read_or_empty(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut file = fs::File::create(&temp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temp, path)
}

/// 記憶の1項目の行。根拠は次の行にあるので、ここでは読まない。
fn parse_entry(line: &str) -> Option<MemoryEntry> {
    let (at, rest) = line.strip_prefix("- ")?.split_once(' ')?;
    let (kind, body) = rest.split_once(": ")?;
    Some(MemoryEntry {
        at: Timestamp::parse_rfc3339(at).ok()?,
        kind: memory_kind(kind)?,
        text: body.trim().to_string(),
        source: None,
    })
}

/// `memory.md` の1まとまり：項目か手で書いた1行と、それに続く字下げの行（根拠など）。後ろの空行も含む。つなぐと元の文に戻る。
struct Block<'a> {
    text: &'a str,
    /// 手で書いた行なら `None`。
    entry: Option<MemoryEntry>,
}

impl Block<'_> {
    /// 残す順（小さいほうが先）。利用者が決めたことを、ほかより先に残す。
    fn rank(&self) -> usize {
        match self.entry.as_ref().map(|entry| entry.kind) {
            None | Some(MemoryKind::Rule) => 0,
            Some(MemoryKind::Decision) => 1,
            Some(MemoryKind::Lesson | MemoryKind::Fact) => 2,
        }
    }
}

fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut found: Vec<Block> = Vec::new();
    let mut start = 0;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let from = end;
        end += line.len();
        // 字下げの行は、手で足した続き（例外など）も含めて、上の項目のもの。
        let follows = line.trim().is_empty() || line.starts_with([' ', '\t']);
        if let Some(last) = found.last_mut().filter(|_| follows) {
            last.text = &text[start..end];
            if let (Some(entry), Some(source)) = (&mut last.entry, line.strip_prefix(SOURCE_LINE)) {
                entry.source = Some(source.trim().to_string());
            }
            continue;
        }
        start = from;
        found.push(Block {
            text: &text[start..end],
            entry: parse_entry(line),
        });
    }
    found
}

/// 項目に手で足した、字下げの続きの行。項目の根拠として読んだ行（最後の根拠の行）と、後ろの空行は除く。
fn hand_written_follows(block: &str) -> String {
    let mut lines: Vec<&str> = block.trim_end().lines().skip(1).collect();
    if let Some(source) = lines.iter().rposition(|line| line.starts_with(SOURCE_LINE)) {
        lines.remove(source);
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// 記憶を `max` バイトに収める。利用者の決まり、判断、ほかの順に、新しいものから残し、並びは変えない。
/// 省いたら、件数を頭に書く。
fn fit_memory(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let blocks = blocks(text);
    let mut left = max.saturating_sub(MEMORY_CUT_ROOM);
    let mut keep = vec![false; blocks.len()];
    let mut cut = [0; 3];
    for (rank, cut) in cut.iter_mut().enumerate() {
        for (index, block) in blocks.iter().enumerate().rev() {
            if block.rank() != rank {
                continue;
            }
            if block.text.len() <= left {
                left -= block.text.len();
                keep[index] = true;
            } else {
                *cut += 1;
            }
        }
    }
    let [rules, decisions, others] = cut;
    let mut out = format!(
        "（長いため、記憶を {} 件省いています。決まり（手で書いた行も含む） {rules} 件、判断 {decisions} 件、ほか {others} 件です。決まり、判断、ほかの順に、新しいものから残しています）\n\n",
        rules + decisions + others
    );
    for (block, _) in blocks.iter().zip(keep).filter(|(_, keep)| *keep) {
        out.push_str(block.text);
    }
    out
}

fn parse_memory(text: &str) -> Vec<MemoryEntry> {
    let blocks = blocks(text).into_iter();
    blocks.filter_map(|block| block.entry).collect()
}

fn parse_handoff(text: &str) -> Option<Handoff> {
    let at = text
        .lines()
        .find_map(|line| line.strip_prefix("日時: "))
        .and_then(|at| Timestamp::parse_rfc3339(at.trim()).ok())?;
    let mut handoff = empty_handoff(at);
    let mut section = None;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            section = SECTIONS.iter().position(|known| *known == title.trim());
        } else if let (Some(index), Some(item)) = (section, line.strip_prefix("- ")) {
            fields_mut(&mut handoff)[index].push(item.to_string());
        }
    }
    Some(handoff)
}

/// 見送った案だけの引き継ぎでは続きができないので、中身に数えない。
pub(crate) fn handoff_has_content(handoff: &Handoff) -> bool {
    SECTIONS
        .iter()
        .zip(fields(handoff))
        .any(|(title, items)| *title != REJECTED && !items.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn entry(kind: MemoryKind, text: &str, source: Option<&str>) -> MemoryEntry {
        MemoryEntry {
            at: at("2026-12-02T00:00:00Z"),
            kind,
            text: text.into(),
            source: source.map(String::from),
        }
    }

    #[test]
    fn memory_round_trips_and_skips_duplicates() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path().join("global"));
        assert!(files.memory().unwrap().is_empty());
        let rule = entry(
            MemoryKind::Rule,
            "develop へ直接\npush しない",
            Some("利用者"),
        );
        let fact = entry(MemoryKind::Fact, "根拠: コロン: を含む", None);
        assert_eq!(files.append_memory(&[rule.clone(), fact]).unwrap(), 2);
        assert_eq!(files.append_memory(std::slice::from_ref(&rule)).unwrap(), 0);

        // 別の値で開き直しても読める（サービスの再起動）。
        let memory = DotFiles::new(files.root()).memory().unwrap();
        assert_eq!(memory.len(), 2);
        assert_eq!(memory[0].text, "根拠: コロン: を含む");
        assert_eq!(memory[0].source, None);
        // 言い直したので、末尾へ移っている（#2455）。
        assert_eq!(memory[1].text, "develop へ直接 push しない");
        assert_eq!(memory[1].source.as_deref(), Some("利用者"));
    }

    #[test]
    fn hand_edited_memory_keeps_unknown_lines() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        fs::write(files.memory_path(), "# 記憶\n\n手で書いたメモ").unwrap();
        files
            .append_memory(&[entry(MemoryKind::Lesson, "x", None)])
            .unwrap();
        let text = fs::read_to_string(files.memory_path()).unwrap();
        assert!(text.contains("手で書いたメモ\n- "), "{text}");
        assert_eq!(files.memory().unwrap().len(), 1);
    }

    #[test]
    fn handoff_round_trips_and_goes_into_the_prompt() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let mut handoff = empty_handoff(at("2026-12-02T01:02:03Z"));
        handoff.purpose.push("段1".into());
        handoff.verification.push("cargo test は通った".into());
        let name = files.write_handoff(2, &handoff).unwrap();
        assert_eq!(name, "0002-2026-12-02T010203Z.md");
        assert_eq!(files.read_handoff(&name).unwrap(), Some(handoff));
        assert_eq!(files.read_handoff("../memory.md").unwrap(), None);

        files
            .append_memory(&[entry(MemoryKind::Rule, "覚えること", None)])
            .unwrap();
        let prompt = files.write_system_prompt("指示", Some(&name)).unwrap();
        let prompt = fs::read_to_string(prompt).unwrap();
        for part in ["指示", "覚えること", "cargo test は通った"] {
            assert!(prompt.contains(part), "{prompt}");
        }
    }

    /// 前の版（#987 より前）の [`parse_handoff`] の写し。知っている見出しは8つ。
    fn sections_read_by_the_previous_version(text: &str) -> Vec<(&str, Vec<&str>)> {
        const KNOWN: [&str; 8] = [
            "目的",
            "決定事項",
            "終わったこと",
            "残り",
            "変更",
            "検証",
            "方針",
            "未確認",
        ];
        let mut read: Vec<_> = KNOWN.map(|title| (title, Vec::new())).into();
        let mut section = None;
        for line in text.lines() {
            if let Some(title) = line.strip_prefix("## ") {
                section = KNOWN.iter().position(|known| *known == title.trim());
            } else if let (Some(index), Some(item)) = (section, line.strip_prefix("- ")) {
                read[index].1.push(item);
            }
        }
        read
    }

    /// 見送った案（#987）は省ける。省けば前の版と同じ中身を書き、書いても前の版はほかの欄を読める。
    #[test]
    fn rejected_ideas_are_optional_and_the_previous_version_still_reads_the_rest() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let mut handoff = empty_handoff(at("2026-12-02T01:02:03Z"));
        for (index, items) in fields_mut(&mut handoff).into_iter().take(8).enumerate() {
            items.push(format!("項目{index}"));
        }
        // 前の版が書くもの。見送った案がなければ、この版も同じものを書く。
        let old = "# 引き継ぎ（第1世代の終わり）\n\n日時: 2026-12-02T01:02:03Z\n\n\
                   ## 目的\n\n- 項目0\n\n## 決定事項\n\n- 項目1\n\n## 終わったこと\n\n- 項目2\n\n\
                   ## 残り\n\n- 項目3\n\n## 変更\n\n- 項目4\n\n## 検証\n\n- 項目5\n\n\
                   ## 方針\n\n- 項目6\n\n## 未確認\n\n- 項目7\n";
        assert_eq!(parse_handoff(old), Some(handoff.clone()));
        let name = files.write_handoff(1, &handoff).unwrap();
        let read = |name: &str| fs::read_to_string(files.handoff_dir().join(name)).unwrap();
        assert_eq!(read(&name), old);

        handoff.rejected = vec!["列を足す：前の版が\n読めない".into()];
        let name = files.write_handoff(2, &handoff).unwrap();
        handoff.rejected = vec!["列を足す：前の版が 読めない".into()];
        assert_eq!(files.read_handoff(&name).unwrap(), Some(handoff));
        assert_eq!(
            sections_read_by_the_previous_version(&read(&name)),
            sections_read_by_the_previous_version(old)
        );

        // 見送った案だけでは、続きができる引き継ぎにならない。
        let mut only = empty_handoff(at("2026-12-02T01:02:03Z"));
        only.rejected.push("案：わけ".into());
        assert!(!handoff_has_content(&only));
    }

    #[test]
    fn prompt_is_capped_and_keeps_the_newest_memory() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let entries: Vec<_> = (0..3000)
            .map(|i| {
                entry(
                    MemoryKind::Fact,
                    &format!("項目{i} {}", "あ".repeat(40)),
                    None,
                )
            })
            .collect();
        files.append_memory(&entries).unwrap();
        let prompt = files.write_system_prompt("指示", None).unwrap();
        let prompt = fs::read_to_string(prompt).unwrap();
        assert!(prompt.len() <= PROMPT_BYTES);
        assert!(prompt.contains("項目2999 ") && !prompt.contains("項目0 "));
    }

    /// 記憶が上限まで育っても、上限までの引き継ぎは最後の欄まで入る。縮むのは記憶の古いほう（#2392）。
    #[test]
    fn a_full_memory_does_not_cut_the_handoff() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let facts: Vec<_> = (0..3000)
            .map(|i| {
                let text = format!("項目{i} {}", "あ".repeat(40));
                entry(MemoryKind::Fact, &text, None)
            })
            .collect();
        files.append_memory(&facts).unwrap();
        // bot への指示の本文は 35 KB ほどある。
        let instructions = "指示\n".repeat(36 * 1024 / 7);
        for bytes in [9 * 1024, PROMPT_HANDOFF_BYTES - 1024] {
            let mut handoff = empty_handoff(at("2026-12-02T01:02:03Z"));
            handoff.done.push("済".repeat(bytes / 3));
            handoff.unknowns.push("まだ見ていない所".into());
            handoff.rejected.push("最後の案：わけ".into());
            let name = files.write_handoff(1, &handoff).unwrap();
            let prompt = files
                .write_system_prompt(&instructions, Some(&name))
                .unwrap();
            let prompt = fs::read_to_string(prompt).unwrap();
            assert!(prompt.len() <= PROMPT_BYTES, "{}", prompt.len());
            assert!(prompt.starts_with(&instructions));
            for part in ["まだ見ていない所", "- 最後の案：わけ\n", "項目2999 "] {
                assert!(prompt.contains(part), "{bytes}: {part}");
            }
            assert!(!prompt.contains(HANDOFF_CUT), "{bytes}");
            assert!(prompt.contains("件省いています") && !prompt.contains("項目0 "));
        }
    }

    /// 上限を超えた引き継ぎは行の区切りで切り、切れたことを書く（#2392）。
    #[test]
    fn a_cut_handoff_says_so() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let mut handoff = empty_handoff(at("2026-12-02T01:02:03Z"));
        handoff.done = (0..2000)
            .map(|i| format!("済{i} {}", "あ".repeat(20)))
            .collect();
        handoff.unknowns.push("まだ見ていない所".into());
        let name = files.write_handoff(1, &handoff).unwrap();
        // 指示が長くて全体の上限が先に来るときも、切れたことは残る。
        for instructions in ["指示".into(), "指".repeat((PROMPT_BYTES - 4096) / 3)] {
            let prompt = files
                .write_system_prompt(&instructions, Some(&name))
                .unwrap();
            let prompt = fs::read_to_string(prompt).unwrap();
            assert!(prompt.len() <= PROMPT_BYTES);
            assert!(prompt.contains("- 済0 ") && !prompt.contains("まだ見ていない所"));
            let kept = prompt.strip_suffix(HANDOFF_CUT).expect("切れたと書く");
            assert!(kept.ends_with(&"あ".repeat(20)), "行の途中で切らない");
        }
        // 1行がとても長いときは、その行ごと落とさず、途中まで残す。
        let mut handoff = empty_handoff(at("2026-12-02T01:02:03Z"));
        handoff.done.push("長".repeat(PROMPT_HANDOFF_BYTES));
        let name = files.write_handoff(2, &handoff).unwrap();
        let prompt = files.write_system_prompt("指示", Some(&name)).unwrap();
        let prompt = fs::read_to_string(prompt).unwrap();
        let kept = prompt.strip_suffix(HANDOFF_CUT).expect("切れたと書く");
        assert!(kept.ends_with(&"長".repeat(10_000)));
    }

    /// 入りきらないときは、利用者の決まり（と手で書いた行）、判断、ほかの順に残し、省いた件数を書く（#2455）。
    #[test]
    fn what_the_user_decided_outlives_the_rest_of_the_memory() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        fs::write(files.memory_path(), "# 記憶\n\n手で書いた決まり\n").unwrap();
        let mut entries = vec![
            entry(
                MemoryKind::Rule,
                &format!("{} 最初の決まり", "い".repeat(80)),
                Some("利用者の発言"),
            ),
            entry(
                MemoryKind::Decision,
                &format!("{} 最初の判断", "う".repeat(80)),
                None,
            ),
        ];
        entries.extend((0..1000).map(|i| {
            let kind = [MemoryKind::Fact, MemoryKind::Lesson][i % 2];
            entry(kind, &format!("項目{i} {}", "あ".repeat(40)), None)
        }));
        files.append_memory(&entries).unwrap();
        let prompt = || {
            let path = files.write_system_prompt("指示", None).unwrap();
            fs::read_to_string(path).unwrap()
        };
        let text = prompt();
        assert!(text.len() <= MEMORY_INTRO.len() + PROMPT_MEMORY_BYTES + "指示".len());
        for part in [
            "手で書いた決まり\n",
            " 最初の決まり\n  - 根拠: 利用者の発言\n",
            " 最初の判断\n",
            "項目999 ",
        ] {
            assert!(text.contains(part), "{part}");
        }
        let kept = text.matches("項目").count();
        let cut = 1000 - kept;
        let note = format!(
            "記憶を {cut} 件省いています。決まり（手で書いた行も含む） 0 件、判断 0 件、ほか {cut} 件"
        );
        assert!(cut > 0 && text.contains(&note), "{note}");
        // 残したものの並びは、ファイルのまま。
        assert!(text.find("最初の決まり") < text.find("最初の判断"));
        assert!(text.find("項目998 ") < text.find("項目999 "));

        // 決まりだけで入りきらなければ、判断から先を全部省いてから、決まりの古いほうを省く。
        let rules: Vec<_> = (0..600)
            .map(|i| {
                let text = format!("決まり{i} {}", "い".repeat(40));
                entry(MemoryKind::Rule, &text, None)
            })
            .collect();
        files.append_memory(&rules).unwrap();
        let text = prompt();
        assert!(text.contains("決まり599 ") && !text.contains("最初の判断"));
        assert!(!text.contains("最初の決まり") && !text.contains("項目"));
        assert!(text.contains("判断 1 件、ほか 1000 件"));
    }

    /// 手で足した字下げの続きは、項目と一緒に移り、一緒に省かれる。前の決まりの続きにならない（#2455）。
    #[test]
    fn hand_written_follow_up_lines_stay_with_their_entry() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let rule = |text: &str| entry(MemoryKind::Rule, text, Some("利用者"));
        files
            .append_memory(&[rule("一つ目"), rule("二つ目"), rule("三つ目")])
            .unwrap();
        let text = fs::read_to_string(files.memory_path()).unwrap();
        let line = "二つ目\n  - 根拠: 利用者\n";
        let text = text.replace(line, &format!("{line}  - 例外: main だけ\n\t続き\n\n"));
        fs::write(files.memory_path(), &text).unwrap();

        files.append_memory(&[rule("二つ目")]).unwrap();
        let moved = fs::read_to_string(files.memory_path()).unwrap();
        assert!(moved.contains("一つ目\n  - 根拠: 利用者\n\n- "), "{moved}");
        let last = format!("{line}  - 例外: main だけ\n\t続き\n");
        assert!(moved.ends_with(&last), "{moved}");

        // 項目を省くときは、続きも省く。
        let long = "あ".repeat(400);
        let text = format!("- 2026-12-02T00:00:00Z fact: {long}\n  - 例外: 残らない\n");
        let all = format!("{text}{}", "- 2026-12-02T00:00:00Z rule: 短い\n".repeat(2));
        let kept = fit_memory(&all, MEMORY_CUT_ROOM + 200);
        assert!(
            kept.contains("記憶を 1 件") && !kept.contains("例外"),
            "{kept}"
        );
    }

    /// 省かれた決まりを言い直すと、末尾へ移り、次の指示に入る。数は増えず、ほかの行は変わらない（#2455）。
    #[test]
    fn saying_it_again_moves_the_entry_to_the_end() {
        let dir = TempDir::new();
        let files = DotFiles::new(dir.path());
        let long = "い".repeat(80);
        let words = format!("{long} 最初の決まり");
        let first = entry(MemoryKind::Rule, &words, Some("利用者"));
        let mut entries = vec![first.clone()];
        entries.extend((0..1000).map(|i| {
            let text = format!("決まり{i} {}", "い".repeat(40));
            entry(MemoryKind::Rule, &text, None)
        }));
        files.append_memory(&entries).unwrap();
        fs::write(
            files.memory_path(),
            fs::read_to_string(files.memory_path()).unwrap() + "\n手で書いた行\n",
        )
        .unwrap();
        let prompt = || {
            let path = files.write_system_prompt("指示", None).unwrap();
            fs::read_to_string(path).unwrap()
        };
        assert!(!prompt().contains("最初の決まり"));

        let again = MemoryEntry {
            at: at("2026-12-09T00:00:00Z"),
            source: None,
            ..first
        };
        assert_eq!(
            files.append_memory(std::slice::from_ref(&again)).unwrap(),
            0
        );
        let text = fs::read_to_string(files.memory_path()).unwrap();
        assert!(text.starts_with("# 記憶\n\n- 2026-12-02T00:00:00Z rule: 決まり0 "));
        // 根拠は、新しく言わなければ前のものを残す。
        let last =
            format!("手で書いた行\n- 2026-12-09T00:00:00Z rule: {words}\n  - 根拠: 利用者\n");
        assert!(text.ends_with(&last));
        assert_eq!(files.memory().unwrap().len(), 1001);
        assert!(prompt().contains("最初の決まり"));

        // もう末尾にあるなら、書き直さない。
        files
            .append_memory(&[entry(MemoryKind::Rule, &words, None)])
            .unwrap();
        assert_eq!(fs::read_to_string(files.memory_path()).unwrap(), text);
    }

    #[test]
    fn dir_names_are_safe_and_distinct() {
        let name = |id: &str| dot_dir_name(&CoordinatorId(id.into()));
        assert_eq!(name("global"), "global");
        assert_eq!(name("project-PD-DEV-0001"), "project-PD-DEV-0001");
        assert_eq!(name("project-a/../b"), "project-a%2F..%2Fb");
        assert_eq!(name(".."), "%2E.");
        assert_ne!(name("a/b"), name("a%2Fb"));
    }
}
