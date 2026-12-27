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
/// 入りきらずに切ったときに添える文（#2392）。だまって欠けると、bot は全部を読んだつもりで続ける。
const MEMORY_CUT: &str = "（長いため、ここより古い記憶は省いています）\n\n";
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

    /// 記憶を末尾に足す。同じ種類と本文の項目がもうあれば足さない。足した件数を返す。
    pub fn append_memory(&self, entries: &[MemoryEntry]) -> io::Result<usize> {
        let mut text = read_or_empty(&self.memory_path())?;
        let mut known: Vec<(MemoryKind, String)> = parse_memory(&text)
            .into_iter()
            .map(|entry| (entry.kind, entry.text))
            .collect();
        if text.is_empty() {
            text.push_str("# 記憶\n\n");
        } else if !text.ends_with('\n') {
            text.push('\n');
        }
        let mut added = 0;
        for entry in entries {
            let body = one_line(&entry.text);
            if body.is_empty() || known.contains(&(entry.kind, body.clone())) {
                continue;
            }
            text.push_str(&format!(
                "- {} {}: {body}\n",
                entry.at,
                kind_name(entry.kind)
            ));
            if let Some(source) = &entry.source {
                text.push_str(&format!("  - 根拠: {}\n", one_line(source)));
            }
            known.push((entry.kind, body));
            added += 1;
        }
        if added > 0 {
            self.prepare()?;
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
        let rest = room.saturating_sub(handoff.len() + MEMORY_INTRO.len() + MEMORY_CUT.len());
        if !memory.is_empty() && rest > 0 {
            text.push_str(MEMORY_INTRO);
            // 新しい項目ほど大事なので、あふれたら古いほうを落とす。
            let kept = tail(&memory, PROMPT_MEMORY_BYTES.min(rest));
            if kept.len() < memory.len() {
                text.push_str(MEMORY_CUT);
            }
            text.push_str(kept);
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

/// 末尾の `max` バイトまで。途中の行は落とす。
fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    rest.split_once('\n').map_or(rest, |(_, rest)| rest)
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

fn parse_memory(text: &str) -> Vec<MemoryEntry> {
    let mut entries: Vec<MemoryEntry> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        if let Some(source) = line.strip_prefix("  - 根拠: ") {
            if open && let Some(entry) = entries.last_mut() {
                entry.source = Some(source.trim().to_string());
            }
            continue;
        }
        let entry = line.strip_prefix("- ").and_then(|rest| {
            let (at, rest) = rest.split_once(' ')?;
            let (kind, body) = rest.split_once(": ")?;
            Some(MemoryEntry {
                at: Timestamp::parse_rfc3339(at).ok()?,
                kind: memory_kind(kind)?,
                text: body.trim().to_string(),
                source: None,
            })
        });
        open = entry.is_some();
        entries.extend(entry);
    }
    entries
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
        assert_eq!(memory[0].text, "develop へ直接 push しない");
        assert_eq!(memory[0].source.as_deref(), Some("利用者"));
        assert_eq!(memory[1].text, "根拠: コロン: を含む");
        assert_eq!(memory[1].source, None);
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
            assert!(prompt.contains(MEMORY_CUT) && !prompt.contains("項目0 "));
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
