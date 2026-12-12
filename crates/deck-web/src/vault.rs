//! 企画の「書類」の画面（Deck の Vault）のうち、ブラウザなしで試せる部分。
//!
//! Track ごとのまとまり、フォルダの並び、開いている書類のタブ、新しい書類の名前、エディタの言語を
//! 決める。画面（`view/vault.rs`）は、ここで決めた値を出すだけにする。

use std::collections::{BTreeMap, BTreeSet};

use deck_api::{TrackId, VaultDoc, VaultFileKind, VaultList};

/// Track に入っていない書類のまとまりの名前。
pub const UNLINKED_TITLE: &str = "Track に入っていない書類";

/// 「書類」の左の欄の、Track ごとのまとまり1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocGroup {
    /// `None` は Track に入っていない書類。
    pub track: Option<TrackId>,
    pub title: String,
    /// まとまりの書類のパス（パスの順）。
    pub paths: Vec<String>,
    /// Track の link に書いてあるのに、ファイルがないパス。
    pub missing: Vec<String>,
}

/// 書類を Track ごとにまとめる。`tracks` は看板の順の（Track、題）で、そこにない Track（題が分からない
/// もの）は ID を題にしてその後ろに置く。`focus` の Track は、書類がなくても先頭に出す（カードから開いた
/// とき、そこで書類を作れるように）。Track に入っていない書類は最後にまとめる。1つの書類が複数の Track
/// に結ばれていれば、それぞれに出す。
pub fn track_groups(
    list: &VaultList,
    tracks: &[(TrackId, String)],
    focus: Option<&TrackId>,
) -> Vec<DocGroup> {
    let mut by_track: BTreeMap<&TrackId, (Vec<String>, Vec<String>)> = BTreeMap::new();
    let mut unlinked = Vec::new();
    for entry in &list.entries {
        if entry.tracks.is_empty() {
            unlinked.push(entry.path.clone());
        }
        for track in &entry.tracks {
            by_track
                .entry(track)
                .or_default()
                .0
                .push(entry.path.clone());
        }
    }
    for missing in &list.missing {
        by_track
            .entry(&missing.track)
            .or_default()
            .1
            .push(missing.path.clone());
    }
    let title_of = |id: &TrackId| {
        tracks
            .iter()
            .find(|(track, _)| track == id)
            .map_or_else(|| id.0.clone(), |(_, title)| title.clone())
    };
    let mut order: Vec<&TrackId> = Vec::new();
    if let Some(focus) = focus {
        order.push(focus);
    }
    for (track, _) in tracks {
        if by_track.contains_key(track) && !order.contains(&track) {
            order.push(track);
        }
    }
    for track in by_track.keys() {
        if !order.contains(track) {
            order.push(track);
        }
    }
    let mut groups: Vec<DocGroup> = order
        .into_iter()
        .map(|track| {
            let (paths, missing) = by_track.get(track).cloned().unwrap_or_default();
            DocGroup {
                track: Some(track.clone()),
                title: title_of(track),
                paths,
                missing,
            }
        })
        .collect();
    if !unlinked.is_empty() {
        groups.push(DocGroup {
            track: None,
            title: UNLINKED_TITLE.to_owned(),
            paths: unlinked,
            missing: Vec::new(),
        });
    }
    groups
}

/// フォルダの並びの1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// 何段目か（企画のフォルダの直下が 0）。
    pub depth: usize,
    /// 出す名前（パスの最後の部分）。
    pub name: String,
    /// フォルダなら、そのフォルダのパス。ファイルなら、ファイルのパス。
    pub path: String,
    pub folder: bool,
}

#[derive(Default)]
struct Dir<'a> {
    dirs: BTreeMap<&'a str, Dir<'a>>,
    files: BTreeSet<&'a str>,
}

/// パスの一覧を、SMB で開いたときと同じフォルダの並びにする。各フォルダの中は、フォルダを先に、
/// それぞれ名前の順に並べる。`collapsed` に入れたフォルダの中は出さない。
pub fn tree_rows<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    collapsed: &BTreeSet<String>,
) -> Vec<TreeRow> {
    let mut root = Dir::default();
    for path in paths {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some(file) = parts.pop() else { continue };
        let mut dir = &mut root;
        for part in parts {
            dir = dir.dirs.entry(part).or_default();
        }
        dir.files.insert(file);
    }
    let mut rows = Vec::new();
    push_rows(&root, "", 0, collapsed, &mut rows);
    rows
}

fn push_rows(
    dir: &Dir<'_>,
    prefix: &str,
    depth: usize,
    collapsed: &BTreeSet<String>,
    rows: &mut Vec<TreeRow>,
) {
    for (name, child) in &dir.dirs {
        let path = format!("{prefix}{name}");
        let open = !collapsed.contains(&path);
        rows.push(TreeRow {
            depth,
            name: (*name).to_owned(),
            path: path.clone(),
            folder: true,
        });
        if open {
            push_rows(child, &format!("{path}/"), depth + 1, collapsed, rows);
        }
    }
    for name in &dir.files {
        rows.push(TreeRow {
            depth,
            name: (*name).to_owned(),
            path: format!("{prefix}{name}"),
            folder: false,
        });
    }
}

/// パスの最後の部分（ファイルの名前）。
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// エディタ（Monaco）の言語の名前。拡張子で決め、分からなければ色分けしない。
pub fn editor_language(path: &str) -> &'static str {
    let ext = file_name(path)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" => "markdown",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" | "ini" | "cfg" | "conf" => "ini",
        "rs" => "rust",
        "swift" => "swift",
        "py" => "python",
        "js" | "mjs" => "javascript",
        "ts" => "typescript",
        "css" => "css",
        "html" | "htm" => "html",
        "xml" | "svg" => "xml",
        "sh" | "bash" | "zsh" => "shell",
        "sql" => "sql",
        "csv" | "tsv" | "txt" | "log" => "plaintext",
        _ => "plaintext",
    }
}

/// 名前に使えない文字。SMB（Windows と Mac）で開けない文字も外す。
fn bad_char(c: char) -> bool {
    c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// 利用者が入れた名前から、新しい書類のパスを決める。`/` でフォルダに分けてよい。名前に使えない文字、
/// 空の部分、`.` で始まる部分（隠しファイルと `..`）は外す。本文を読み書きできる拡張子でなければ `.md` を付ける。すでに
/// あるパスと重なれば、`名前 2.md` のように番号を付ける。何も残らなければ `None`。
pub fn new_doc_path<'a>(name: &str, existing: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let existing: BTreeSet<&str> = existing.into_iter().collect();
    let parts: Vec<String> = name
        .split(['/', '\\'])
        .map(|part| part.chars().filter(|c| !bad_char(*c)).collect::<String>())
        .map(|part| part.trim().trim_start_matches('.').trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    let (file, dirs) = parts.split_last()?;
    // 本文を読み書きできる拡張子なら残し、それ以外（拡張子なしを含む）は `.md` にする。
    let (stem, ext) = match file.rsplit_once('.') {
        Some((stem, ext)) if VaultFileKind::of(file).is_text() => (stem.to_owned(), ext.to_owned()),
        _ => (file.clone(), "md".to_owned()),
    };
    let folder: String = dirs.iter().map(|d| format!("{d}/")).collect();
    let mut path = format!("{folder}{stem}.{ext}");
    let mut n = 2;
    while existing.contains(path.as_str()) {
        path = format!("{folder}{stem} {n}.{ext}");
        n += 1;
    }
    Some(path)
}

/// 新しい書類の最初の本文。Markdown なら名前を見出しにする。
pub fn new_doc_text(path: &str) -> String {
    let name = file_name(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("md") => format!("# {stem}\n\n"),
        _ => String::new(),
    }
}

/// 保存しようとしたら、他で書き換わっていた（`conflict`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// 他で書き換わったあとの版と本文。読み直せなかったときは `None`。
    pub theirs: Option<(String, String)>,
}

/// 開いている書類1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocTab {
    pub path: String,
    pub kind: VaultFileKind,
    /// 開いたとき（最後に保存したとき）の版。保存のときに渡す。
    pub version: String,
    /// 開いたとき（最後に保存したとき）の本文。
    pub saved: String,
    /// エディタの今の本文。
    pub text: String,
    pub conflict: Option<Conflict>,
}

impl DocTab {
    /// 保存していない変更があるか。
    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    /// 本文を編集できる書類か（画像や PDF は開くだけ）。
    pub fn editable(&self) -> bool {
        self.kind.is_text()
    }
}

/// 前に出しているタブの、本文を除いた様子。画面は打つたびに変わる本文を見ずに、これで描き分ける。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSummary {
    pub path: String,
    pub kind: VaultFileKind,
    pub dirty: bool,
    pub conflict: Option<Conflict>,
}

impl TabSummary {
    pub fn editable(&self) -> bool {
        self.kind.is_text()
    }
}

/// 開いている書類のタブ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocTabs {
    pub tabs: Vec<DocTab>,
    /// 前に出しているタブのパス。
    pub active: Option<String>,
}

impl DocTabs {
    pub fn get(&self, path: &str) -> Option<&DocTab> {
        self.tabs.iter().find(|tab| tab.path == path)
    }

    fn get_mut(&mut self, path: &str) -> Option<&mut DocTab> {
        self.tabs.iter_mut().find(|tab| tab.path == path)
    }

    pub fn active_tab(&self) -> Option<&DocTab> {
        self.active.as_deref().and_then(|path| self.get(path))
    }

    /// 前に出しているタブの様子（本文を除く）。
    pub fn active_summary(&self) -> Option<TabSummary> {
        self.active_tab().map(|tab| TabSummary {
            path: tab.path.clone(),
            kind: tab.kind,
            dirty: tab.dirty(),
            conflict: tab.conflict.clone(),
        })
    }

    /// 読んだ書類をタブで開き、前に出す。すでに開いていれば、編集中の本文を残して前に出すだけ。
    pub fn open(&mut self, doc: &VaultDoc) {
        if self.get(&doc.path).is_none() {
            let text = doc.text.clone().unwrap_or_default();
            self.tabs.push(DocTab {
                path: doc.path.clone(),
                kind: doc.kind,
                version: doc.version.clone(),
                saved: text.clone(),
                text,
                conflict: None,
            });
        }
        self.active = Some(doc.path.clone());
    }

    /// タブを閉じる。前に出していたタブなら、隣（右、なければ左）を前に出す。
    pub fn close(&mut self, path: &str) {
        let Some(at) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        self.tabs.remove(at);
        if self.active.as_deref() == Some(path) {
            self.active = self
                .tabs
                .get(at)
                .or_else(|| at.checked_sub(1).and_then(|i| self.tabs.get(i)))
                .map(|tab| tab.path.clone());
        }
    }

    /// エディタの本文が変わった。
    pub fn edit(&mut self, path: &str, text: String) {
        if let Some(tab) = self.get_mut(path) {
            tab.text = text;
        }
    }

    /// `text` を保存できた。保存のあいだに書き足した分は、変更として残す。
    pub fn saved(&mut self, path: &str, text: &str, doc: &VaultDoc) {
        if let Some(tab) = self.get_mut(path) {
            tab.version = doc.version.clone();
            tab.saved = text.to_owned();
            tab.conflict = None;
        }
    }

    /// 保存しようとしたら他で書き換わっていた。エディタの本文はそのまま残す。
    pub fn conflicted(&mut self, path: &str, theirs: Option<&VaultDoc>) {
        if let Some(tab) = self.get_mut(path) {
            tab.conflict = Some(Conflict {
                theirs: theirs
                    .map(|doc| (doc.version.clone(), doc.text.clone().unwrap_or_default())),
            });
        }
    }

    /// 他の版を読み直し、自分の変更を捨てる。
    pub fn take_theirs(&mut self, path: &str) {
        if let Some(tab) = self.get_mut(path)
            && let Some(Conflict {
                theirs: Some((version, text)),
            }) = tab.conflict.take()
        {
            tab.version = version;
            tab.saved = text.clone();
            tab.text = text;
        }
    }

    /// 自分の本文で上書きするために、版だけを他の版に合わせる（次の保存で上書きになる）。
    pub fn keep_mine(&mut self, path: &str) -> bool {
        if let Some(tab) = self.get_mut(path)
            && let Some(Conflict {
                theirs: Some((version, _)),
            }) = tab.conflict.take()
        {
            tab.version = version;
            return true;
        }
        false
    }

    /// 保存していない変更のあるタブの数。
    pub fn dirty_count(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.dirty()).count()
    }
}

/// 書類の一覧の数。`truncated` は上限で切ったとき。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocCount {
    pub docs: usize,
    pub truncated: bool,
}

impl DocCount {
    pub fn of(list: &VaultList) -> Self {
        Self {
            docs: list.entries.len(),
            truncated: list.truncated,
        }
    }

    fn label(self) -> String {
        if self.truncated {
            format!("{} 件以上", self.docs)
        } else {
            format!("{} 件", self.docs)
        }
    }
}

/// 検索で何も当たらなかったときの文。書類がないのか、語に当たらなかったのかを分ける（#352）。
/// 一覧をまだ読めていなければ `count` は `None`。
pub fn no_hits_text(query: &str, count: Option<DocCount>) -> String {
    match count {
        Some(count) if count.docs == 0 => {
            "書類がまだないので、検索しても見つかりません。".to_owned()
        }
        Some(count) => format!(
            "「{query}」に当たる書類はありません（{}の書類を探しました）。",
            count.label()
        ),
        None => format!("「{query}」に当たる書類はありません。"),
    }
}

/// 検索で当たった数の見出し。
pub fn hits_text(hits: usize, truncated: bool) -> String {
    if truncated {
        format!("{hits} 件以上が当たりました")
    } else {
        format!("{hits} 件が当たりました")
    }
}

/// 書類を開いていないときに、右（スマホでは下）に出す文。画面の向きに関わらず読めるよう、
/// 「左から」とは書かない。書類がなければ作る道だけを出す（#344）。
pub fn idle_text(count: Option<DocCount>) -> &'static str {
    match count {
        Some(count) if count.docs == 0 => {
            "書類はまだありません。「＋ 書類を作る」から最初の書類を作れます。"
        }
        _ => "一覧から書類を選ぶか、「＋ 書類を作る」から作ってください。",
    }
}

#[cfg(test)]
mod tests {

    use deck_api::{ProjectId, Timestamp, VaultEntry, VaultMissingLink};

    use super::*;

    #[test]
    fn empty_texts_tell_no_docs_from_no_hits() {
        let none = DocCount {
            docs: 0,
            truncated: false,
        };
        let some = DocCount {
            docs: 12,
            truncated: false,
        };
        let many = DocCount {
            docs: 500,
            truncated: true,
        };
        assert_eq!(
            no_hits_text("Cargo", Some(none)),
            "書類がまだないので、検索しても見つかりません。"
        );
        assert_eq!(
            no_hits_text("Cargo", Some(some)),
            "「Cargo」に当たる書類はありません（12 件の書類を探しました）。"
        );
        assert!(no_hits_text("Cargo", Some(many)).contains("500 件以上"));
        assert_eq!(
            no_hits_text("Cargo", None),
            "「Cargo」に当たる書類はありません。"
        );
        assert_eq!(hits_text(3, false), "3 件が当たりました");
        assert!(!idle_text(Some(none)).contains("左"));
        assert!(!idle_text(Some(some)).contains("左"));
        assert!(idle_text(Some(none)).starts_with("書類はまだありません"));
    }

    fn entry(path: &str, tracks: &[&str]) -> VaultEntry {
        VaultEntry {
            path: path.into(),
            kind: VaultFileKind::Markdown,
            size: 1,
            modified_at: Timestamp::from_unix_secs(0).unwrap(),
            tracks: tracks.iter().map(|t| TrackId((*t).into())).collect(),
        }
    }

    fn doc(path: &str, version: &str, text: &str) -> VaultDoc {
        VaultDoc {
            path: path.into(),
            kind: VaultFileKind::Markdown,
            size: text.len() as u32,
            modified_at: Timestamp::from_unix_secs(0).unwrap(),
            version: version.into(),
            text: Some(text.into()),
            tracks: Vec::new(),
        }
    }

    fn id(text: &str) -> TrackId {
        TrackId(text.into())
    }

    #[test]
    fn documents_are_grouped_by_track_in_board_order() {
        let list = VaultList {
            project: ProjectId("p".into()),
            entries: vec![
                entry("a.md", &["t2"]),
                entry("b.md", &["t1", "t2"]),
                entry("c.md", &[]),
                entry("d.md", &["t9"]),
            ],
            missing: vec![VaultMissingLink {
                track: id("t1"),
                path: "gone.md".into(),
            }],
            truncated: false,
        };
        let tracks = vec![
            (id("t1"), "一".to_owned()),
            (id("t2"), "二".to_owned()),
            (id("t3"), "三".to_owned()),
        ];
        let groups = track_groups(&list, &tracks, None);
        type Shape<'a> = (Option<&'a str>, &'a str, Vec<&'a str>, Vec<&'a str>);
        let shape: Vec<Shape> = groups
            .iter()
            .map(|g| {
                (
                    g.track.as_ref().map(|t| t.0.as_str()),
                    g.title.as_str(),
                    g.paths.iter().map(String::as_str).collect(),
                    g.missing.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some("t1"), "一", vec!["b.md"], vec!["gone.md"]),
                (Some("t2"), "二", vec!["a.md", "b.md"], vec![]),
                (Some("t9"), "t9", vec!["d.md"], vec![]),
                (None, UNLINKED_TITLE, vec!["c.md"], vec![]),
            ]
        );

        // カードから開いた Track は、書類がなくても先頭に出す。
        let focused = track_groups(&list, &tracks, Some(&id("t3")));
        assert_eq!(focused[0].track, Some(id("t3")));
        assert_eq!(focused[0].title, "三");
        assert!(focused[0].paths.is_empty());
        assert_eq!(focused.len(), 5);
        let focused = track_groups(&list, &tracks, Some(&id("t2")));
        assert_eq!(focused[0].track, Some(id("t2")));
        assert_eq!(focused.len(), 4);
    }

    #[test]
    fn folders_come_first_and_can_be_folded() {
        let paths = ["z.md", "notes/b.md", "notes/a/x.md", "a.md", "img/p.png"];
        let rows = tree_rows(paths, &BTreeSet::new());
        let shape: Vec<(usize, &str, bool)> = rows
            .iter()
            .map(|r| (r.depth, r.path.as_str(), r.folder))
            .collect();
        assert_eq!(
            shape,
            vec![
                (0, "img", true),
                (1, "img/p.png", false),
                (0, "notes", true),
                (1, "notes/a", true),
                (2, "notes/a/x.md", false),
                (1, "notes/b.md", false),
                (0, "a.md", false),
                (0, "z.md", false),
            ]
        );
        assert_eq!(rows[4].name, "x.md");
        let folded = tree_rows(paths, &BTreeSet::from(["notes".to_owned()]));
        let names: Vec<&str> = folded.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(names, ["img", "img/p.png", "notes", "a.md", "z.md"]);
    }

    #[test]
    fn new_names_are_cleaned_and_kept_unique() {
        let existing = ["メモ.md", "メモ 2.md", "docs/a.txt"];
        assert_eq!(new_doc_path("メモ", existing).as_deref(), Some("メモ 3.md"));
        assert_eq!(
            new_doc_path(" 議事録/12月 ", existing).as_deref(),
            Some("議事録/12月.md")
        );
        assert_eq!(
            new_doc_path("docs/a.txt", existing).as_deref(),
            Some("docs/a 2.txt")
        );
        assert_eq!(
            new_doc_path("../.secret/a:b?.md", existing).as_deref(),
            Some("secret/ab.md")
        );
        assert_eq!(
            new_doc_path("v1.2 案", existing).as_deref(),
            Some("v1.2 案.md")
        );
        assert_eq!(
            new_doc_path("報告.final", existing).as_deref(),
            Some("報告.final.md")
        );
        assert_eq!(new_doc_path(" / .. / ", existing), None);
        assert_eq!(new_doc_text("a/議事録.md"), "# 議事録\n\n");
        assert_eq!(new_doc_text("a.txt"), "");
    }

    #[test]
    fn languages_follow_the_extension() {
        assert_eq!(editor_language("a/b.MD"), "markdown");
        assert_eq!(editor_language("x.rs"), "rust");
        assert_eq!(editor_language("Makefile"), "plaintext");
        assert_eq!(editor_language("notes.d/readme"), "plaintext");
        assert_eq!(file_name("a/b/c.md"), "c.md");
    }

    #[test]
    fn tabs_keep_edits_and_conflicts() {
        let mut tabs = DocTabs::default();
        tabs.open(&doc("a.md", "v1", "あ"));
        tabs.open(&doc("b.md", "w1", "い"));
        assert_eq!(tabs.active.as_deref(), Some("b.md"));
        tabs.edit("a.md", "あいう".into());
        // 開き直しても、編集中の本文は消えない。
        tabs.open(&doc("a.md", "v9", "別"));
        let a = tabs.active_tab().unwrap();
        assert_eq!((a.text.as_str(), a.version.as_str()), ("あいう", "v1"));
        assert!(a.dirty());
        assert_eq!(tabs.dirty_count(), 1);
        let summary = tabs.active_summary().unwrap();
        assert_eq!((summary.path.as_str(), summary.dirty), ("a.md", true));
        assert!(summary.editable());

        // 他で書き換わっていた：本文は残し、選べるようにする。
        tabs.conflicted("a.md", Some(&doc("a.md", "v2", "他")));
        assert_eq!(tabs.get("a.md").unwrap().text, "あいう");
        assert!(tabs.keep_mine("a.md"));
        let a = tabs.get("a.md").unwrap();
        assert_eq!((a.version.as_str(), a.conflict.is_none()), ("v2", true));
        tabs.saved("a.md", "あいう", &doc("a.md", "v3", "あいう"));
        assert!(!tabs.get("a.md").unwrap().dirty());

        tabs.edit("a.md", "x".into());
        tabs.conflicted("a.md", Some(&doc("a.md", "v4", "他の")));
        tabs.take_theirs("a.md");
        let a = tabs.get("a.md").unwrap();
        assert_eq!((a.text.as_str(), a.version.as_str()), ("他の", "v4"));
        assert!(!a.dirty());

        // 読み直せなかった衝突では、上書きにできない。
        tabs.conflicted("a.md", None);
        assert!(!tabs.keep_mine("a.md"));

        tabs.close("a.md");
        assert_eq!(tabs.active.as_deref(), Some("b.md"));
        tabs.open(&doc("c.md", "x", ""));
        tabs.active = Some("b.md".into());
        tabs.close("b.md");
        assert_eq!(tabs.active.as_deref(), Some("c.md"));
        tabs.close("c.md");
        assert_eq!(tabs.active, None);
    }
}
