//! 画面の部品の木（アクセシビリティの木）を、伏せた行の一覧にする。
//!
//! 木は、ページがいくらでも大きくできる。枠（iframe）の木は順に1つずつ読んで手放し、部品の数と文字の合計が
//! 上限を超えたら、そこで読むのをやめる。

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::text::{Edge, clip, cut, hide, hide_words, tidy};

/// 部品の名前と、地の文の1行の、見せる長さの上限。
pub const NAME_MAX: usize = 160;
pub const LINE_MAX: usize = 400;
/// 伏せる前に読む、1つの文の長さの上限（とても長い文で手間取らない）。
pub const READ_MAX: usize = 8_000;
/// 1回に読む、部品の数と文字の合計の上限。
const NODES_MAX: usize = 20_000;
const CHARS_MAX: usize = 300_000;
/// 木をたどる深さの上限（深すぎるページで、Deck のスタックを使い切らない）。
const DEPTH_MAX: usize = 300;
/// 部品の名前と比べる、伏せた秘密の切れ端の数の上限。
const SCRAPS_MAX: usize = 500;
/// 切れ端の一部だけが伏字になった名前で、切れ端がこのバイト数以上続けて残っていれば、残ったとみなす。
const LEFT_MIN: usize = 6;

/// 一覧の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub depth: usize,
    pub text: String,
    /// 部品の `backendDOMNodeId`。
    pub node: Option<i64>,
    /// 押せる・入れられるもの。
    pub acts: bool,
}

/// 1つの枠の木（要る欄だけ）。
pub struct Tree(Vec<Node>);

struct Node {
    role: String,
    name: String,
    /// 名前の前後に空白があったか。
    spaced: (bool, bool),
    value: String,
    states: String,
    ignored: bool,
    backend: Option<i64>,
    children: Vec<usize>,
}

impl Tree {
    /// `Accessibility.getFullAXTree` の返事から作る。
    pub fn new(answer: &Value) -> Self {
        let nodes = answer["nodes"].as_array().map_or(&[][..], Vec::as_slice);
        let ids: HashMap<&str, usize> = nodes
            .iter()
            .enumerate()
            .filter_map(|(at, node)| Some((node["nodeId"].as_str()?, at)))
            .collect();
        Self(nodes.iter().map(|node| Node::new(node, &ids)).collect())
    }
}

impl Node {
    fn new(node: &Value, ids: &HashMap<&str, usize>) -> Self {
        let name = node["name"]["value"].as_str().unwrap_or("");
        let mut states = String::new();
        for state in node["properties"].as_array().into_iter().flatten() {
            let on = &state["value"]["value"];
            let key = state["name"].as_str().unwrap_or("");
            let told = ["disabled", "checked", "expanded", "selected", "pressed"];
            if !told.contains(&key) {
                continue;
            }
            if on == true || on == "true" {
                states.push_str(&format!(" {key}"));
            } else if on == "mixed" {
                states.push_str(&format!(" {key}=mixed"));
            }
        }
        let value = match &node["value"]["value"] {
            Value::String(text) => clip(&tidy(text), READ_MAX),
            // `slider` や `progress` の値。
            Value::Number(number) => number.to_string(),
            _ => String::new(),
        };
        Self {
            role: node["role"]["value"].as_str().unwrap_or("").to_owned(),
            name: clip(&tidy(name), READ_MAX),
            spaced: (
                name.starts_with(char::is_whitespace),
                name.ends_with(char::is_whitespace),
            ),
            value,
            states,
            ignored: node["ignored"].as_bool().unwrap_or(false),
            backend: node["backendDOMNodeId"].as_i64(),
            children: node["childIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| ids.get(id.as_str()?).copied())
                .collect(),
        }
    }
}

/// 行にする前の部品。
struct Item {
    depth: usize,
    /// 中身の文から名前を作る、いちばん近い部品（`items` の番号）。
    owner: Option<usize>,
    kind: Kind,
}

enum Kind {
    /// 地の文。`shown` が `false` なら、囲む部品の名前か値にもう出ている。
    Text {
        text: String,
        edge: Edge,
        shown: bool,
    },
    Part {
        role: String,
        name: String,
        value: String,
        states: String,
        node: Option<i64>,
        acts: bool,
    },
}

/// 押せる・入れられる部品の役割。
const ACTS: [&str; 23] = [
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "switch",
    "combobox",
    "listbox",
    "option",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "treeitem",
    "slider",
    "spinbutton",
    "DisclosureTriangle",
    "ComboBoxSelect",
    "Date",
    "DateTime",
    "InputTime",
    "ColorWell",
];

/// [`ACTS`] のほかで、中身の文から名前を作る役割。
const NAMED_BY_TEXT: [&str; 9] = [
    "heading",
    "row",
    "cell",
    "gridcell",
    "columnheader",
    "rowheader",
    "tooltip",
    "LayoutTableRow",
    "LayoutTableCell",
];

/// 文の途中に入り、前後がつながって見える役割。
const JOINED: [&str; 14] = [
    "none",
    "generic",
    "strong",
    "emphasis",
    "code",
    "mark",
    "superscript",
    "subscript",
    "insertion",
    "deletion",
    "time",
    "Abbr",
    "LabelText",
    "image",
];

/// 前後の文と分かれて見える役割。ここにも [`JOINED`]・[`ACTS`] にもないものは、改行と同じに扱う（知らない役割で
/// 割れた秘密も、つなげて読む）。
const APART: [&str; 42] = [
    "RootWebArea",
    "Iframe",
    "IframePresentational",
    "paragraph",
    "heading",
    "list",
    "listitem",
    "DescriptionList",
    "table",
    "grid",
    "treegrid",
    "rowgroup",
    "row",
    "cell",
    "gridcell",
    "columnheader",
    "rowheader",
    "caption",
    "LayoutTable",
    "LayoutTableRow",
    "LayoutTableCell",
    "article",
    "region",
    "Section",
    "main",
    "navigation",
    "banner",
    "contentinfo",
    "complementary",
    "search",
    "form",
    "dialog",
    "alertdialog",
    "alert",
    "blockquote",
    "figure",
    "Pre",
    "separator",
    "tablist",
    "tabpanel",
    "menu",
    "menubar",
];

/// 行にしない役割。
const SILENT: [&str; 7] = [
    "none",
    "generic",
    "InlineTextBox",
    "RootWebArea",
    "LineBreak",
    "paragraph",
    "LayoutTable",
];

/// `top` の画面の行。`frame` は、部品の番号から、その枠の中の木を読む。
pub fn lines(top: &Tree, frame: &dyn Fn(i64) -> Option<Tree>) -> Vec<Line> {
    let mut walk = Walk {
        frame,
        items: Vec::new(),
        edge: Edge::Apart,
        nodes: 0,
        chars: 0,
        cut: false,
    };
    walk.tree(top, 0, 0);
    let mut lines = render(&walk.items);
    if walk.cut {
        lines.push(Line {
            depth: 0,
            text: "（部品が多すぎるか深すぎるので、読むのを途中でやめた。ここにない部品がある）"
                .into(),
            node: None,
            acts: false,
        });
    }
    lines
}

struct Walk<'a> {
    frame: &'a dyn Fn(i64) -> Option<Tree>,
    items: Vec<Item>,
    /// 前の文からここまでの境目。
    edge: Edge,
    nodes: usize,
    chars: usize,
    /// 上限で、読むのをやめた。
    cut: bool,
}

impl Walk<'_> {
    /// `tree` を頭からたどる。`level` は木の深さ、`depth` は行の深さ。
    fn tree(&mut self, tree: &Tree, level: usize, depth: usize) {
        if !tree.0.is_empty() {
            self.edge = Edge::Apart;
            self.node(tree, 0, level, depth, None);
            self.edge = Edge::Apart;
        }
    }

    fn passed(&mut self, edge: Edge) {
        self.edge = self.edge.max(edge);
    }

    fn node(&mut self, tree: &Tree, at: usize, level: usize, depth: usize, owner: Option<usize>) {
        if level > DEPTH_MAX || self.nodes >= NODES_MAX || self.chars >= CHARS_MAX {
            self.cut = true;
            return;
        }
        let node = &tree.0[at];
        let role = node.role.as_str();
        self.nodes += 1;
        self.chars += node.name.len().max(node.value.len()) / 2;
        if role == "StaticText" {
            self.text(node, depth, owner);
            return;
        }
        // 箇条書きの「•」は、行ごとに出しても役に立たない。
        if role == "ListMarker" {
            return;
        }
        let acts = ACTS.contains(&role);
        let edge = if node.ignored || JOINED.contains(&role) {
            Edge::Joined
        } else if APART.contains(&role) {
            Edge::Apart
        } else if acts {
            Edge::Control
        } else {
            Edge::Line
        };
        self.passed(edge);
        // 枠の木は、使い終わったらすぐ手放す。
        let inner = node.backend.filter(|_| !node.ignored).and_then(self.frame);
        let quiet = node.ignored
            || SILENT.contains(&role)
            || !acts && node.name.is_empty() && role != "listitem" && role != "Iframe";
        let (mut depth, mut owner) = (depth, owner);
        if !quiet {
            let mut states = node.states.clone();
            if role == "Iframe" && inner.is_none() {
                states.push_str("（中は見られない）");
            }
            self.items.push(Item {
                depth,
                owner,
                kind: Kind::Part {
                    role: node.role.clone(),
                    name: node.name.clone(),
                    value: node.value.clone(),
                    states,
                    node: node.backend,
                    acts,
                },
            });
            depth += 1;
            if acts || NAMED_BY_TEXT.contains(&role) {
                owner = Some(self.items.len() - 1);
            } else if !node.name.is_empty() {
                owner = None;
            }
        }
        for child in &node.children {
            self.node(tree, *child, level + 1, depth, owner);
        }
        if let Some(inner) = inner {
            self.tree(&inner, level + 1, depth);
        }
        self.passed(edge);
    }

    fn text(&mut self, node: &Node, depth: usize, owner: Option<usize>) {
        if node.ignored {
            return;
        }
        if node.name.is_empty() {
            // 空白だけの文も、前後を分けている。
            if node.spaced.0 {
                self.passed(Edge::Apart);
            }
            return;
        }
        if node.spaced.0 {
            self.passed(Edge::Apart);
        }
        let told = owner.is_some_and(|owner| match &self.items[owner].kind {
            Kind::Part { name, value, .. } => {
                name.contains(&node.name) || value.contains(&node.name)
            }
            Kind::Text { .. } => false,
        });
        self.items.push(Item {
            depth,
            owner,
            kind: Kind::Text {
                text: node.name.clone(),
                edge: self.edge,
                shown: !told,
            },
        });
        self.edge = if node.spaced.1 {
            Edge::Apart
        } else {
            Edge::Joined
        };
    }
}

fn bare(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `shown`（部品の名前や値 `raw` を伏せたもの）に、切れ端 `secrets` が残っているか。どちらも空白を除いて比べる。
///
/// 切れ端の中の番号や、隣のメールや別の鍵だけが先に伏字になると、切れ端の全体とは一致しなくなる。`raw` に切れ端が
/// あったときは、その一部が残っていないかも見る（#2501）。
fn left_in<'a>(raw: &str, shown: &str, mut secrets: impl Iterator<Item = &'a String>) -> bool {
    let mut parts = None;
    secrets.any(|secret| {
        shown.contains(secret.as_str())
            || raw.contains(secret.as_str()) && {
                let parts = parts.get_or_insert_with(|| {
                    shown.as_bytes().windows(LEFT_MIN).collect::<HashSet<_>>()
                });
                let mut windows = secret.as_bytes().windows(LEFT_MIN);
                windows.any(|part| parts.contains(part))
            }
    })
}

/// 伏せて、行にする。
fn render(items: &[Item]) -> Vec<Line> {
    let texts: Vec<(usize, (Edge, &str))> = items
        .iter()
        .enumerate()
        .filter_map(|(at, item)| match &item.kind {
            Kind::Text { text, edge, .. } => Some((at, (*edge, text.as_str()))),
            Kind::Part { .. } => None,
        })
        .collect();
    let pieces: Vec<(Edge, &str)> = texts.iter().map(|(_, piece)| *piece).collect();
    let mut hidden = HashMap::new();
    // 部品の名前は中身の文から作られるので、割れた秘密の切れ端が残る。囲む部品の名前からは短い切れ端も、
    // ほかの部品の名前からは（ふつうの語と紛れない）鍵らしい切れ端だけを探す。
    let mut inside: HashMap<usize, Vec<String>> = HashMap::new();
    let mut scraps = HashSet::new();
    for ((at, _), text) in texts.iter().zip(hide(&pieces)) {
        let Some(text) = text else { continue };
        for secret in &text.secrets {
            let secret = bare(secret);
            let mut owner = items[*at].owner;
            while let Some(part) = owner {
                inside.entry(part).or_default().push(secret.clone());
                owner = items[part].owner;
            }
            let key = secret.len() >= 12
                || secret.len() >= 6 && secret.contains(|c: char| c.is_ascii_digit());
            if key && scraps.len() < SCRAPS_MAX {
                scraps.insert(secret);
            }
        }
        hidden.insert(*at, text.text);
    }
    let mut out = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let (text, node, acts) = match &item.kind {
            Kind::Text { shown: false, .. } => continue,
            Kind::Text { text, .. } => {
                let text = hidden.get(&at).unwrap_or(text);
                if text.trim().is_empty() {
                    continue;
                }
                (cut(text, LINE_MAX), None, false)
            }
            Kind::Part {
                role,
                name,
                value,
                states,
                node,
                acts,
            } => {
                let clean = |text: &str| {
                    // 切れ端は端末の逃がしを落とした文から取るので、比べる元の文も落とす。
                    let raw = bare(&cut(text, READ_MAX));
                    let text = hide_words(text.split(' '));
                    let secrets = inside.get(&at).into_iter().flatten().chain(&scraps);
                    if left_in(&raw, &bare(&text), secrets) {
                        "[伏字]".to_owned()
                    } else {
                        cut(&text, NAME_MAX)
                    }
                };
                let mut text = role.clone();
                if !name.is_empty() {
                    text.push_str(&format!(" \"{}\"", clean(name)));
                }
                if !value.is_empty() {
                    text.push_str(&format!(" =\"{}\"", clean(value)));
                }
                text.push_str(states);
                (text, *node, *acts)
            }
        };
        out.push(Line {
            depth: item.depth,
            text,
            node,
            acts,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use serde_json::json;

    use super::*;

    const KEY: [&str; 2] = ["ghp_a1B2", "c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"];

    /// `(番号, 役割, 名前, 子)` から、CDP の返す形の木を作る。
    fn tree(nodes: &[(i64, &str, &str, &[i64])]) -> Tree {
        let nodes: Vec<Value> = nodes
            .iter()
            .map(|(id, role, name, children)| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name},
                    "childIds": children.iter().map(ToString::to_string).collect::<Vec<_>>(),
                })
            })
            .collect();
        Tree::new(&json!({ "nodes": nodes }))
    }

    fn texts(tree: &Tree) -> Vec<String> {
        told(&lines(tree, &|_| None))
    }

    fn told(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| format!("{}{}", " ".repeat(line.depth), line.text))
            .collect()
    }

    #[test]
    fn the_list_is_short() {
        let tree = tree(&[
            (1, "RootWebArea", "題", &[2, 5, 7]),
            (2, "generic", "", &[3]),
            (3, "button", "保存 する", &[4]),
            (4, "StaticText", "保存 する", &[]),
            (5, "paragraph", "", &[6]),
            (6, "StaticText", "地の\n文", &[]),
            (7, "Iframe", "", &[]),
        ]);
        let inner = |node| {
            (node == 7).then(|| self::tree(&[(1, "RootWebArea", "", &[9]), (9, "link", "中", &[])]))
        };
        assert_eq!(
            told(&lines(&tree, &inner)),
            ["button \"保存 する\"", "地の 文", "Iframe", " link \"中\""]
        );
        assert_eq!(texts(&tree)[2], "Iframe（中は見られない）");
    }

    /// 題や囲みの名前と同じ文も、消さない。
    #[test]
    fn a_text_is_dropped_only_when_shown() {
        let tree = tree(&[
            (1, "RootWebArea", "数 5 - Saved", &[2, 3, 5, 8]),
            (2, "StaticText", "Saved", &[]),
            (3, "region", "残り 12 件", &[4]),
            (4, "StaticText", "12", &[]),
            (5, "generic", "合計 7", &[6]),
            (6, "StaticText", "7", &[]),
            (8, "link", "残り 3", &[9]),
            (9, "StaticText", "3", &[]),
        ]);
        assert_eq!(
            texts(&tree),
            [
                "Saved",
                "region \"残り 12 件\"",
                " 12",
                "7",
                "link \"残り 3\""
            ]
        );
    }

    #[test]
    fn values_and_states_are_shown() {
        let node = |id: &str, role: &str, value: Value, state: Value| {
            json!({
                "nodeId": id, "role": {"value": role}, "name": {"value": "n"},
                "value": {"value": value}, "childIds": [],
                "properties": [{"name": "checked", "value": {"value": state}}],
            })
        };
        let tree = Tree::new(&json!({"nodes": [
            {"nodeId": "0", "role": {"value": "RootWebArea"}, "childIds": ["1", "2", "3"]},
            node("1", "slider", json!(40), Value::Null),
            node("2", "checkbox", Value::Null, json!("mixed")),
            node("3", "textbox", json!("値"), json!("true")),
        ]}));
        assert_eq!(
            texts(&tree),
            [
                "slider \"n\" =\"40\"",
                "checkbox \"n\" checked=mixed",
                "textbox \"n\" =\"値\" checked"
            ]
        );
    }

    /// 要素の境目で割れた鍵：`<b>` で割ったもの、前に別の語があるもの、後ろ半分がリンクのもの。
    #[test]
    fn a_secret_split_by_elements_is_hidden() {
        let around = tree(&[
            (1, "RootWebArea", "", &[2, 3, 4, 6, 8, 9]),
            (2, "StaticText", "前の文 ", &[]),
            (3, "StaticText", "token", &[]),
            (4, "generic", "", &[5]),
            (5, "StaticText", KEY[0], &[]),
            (6, "link", KEY[1], &[7]),
            (7, "StaticText", KEY[1], &[]),
            (8, "heading", "見出し", &[]),
            (9, "textbox", KEY[1], &[]),
        ]);
        let shown = texts(&around);
        assert_eq!(
            shown,
            [
                "前の文",
                "token",
                "[伏字: GitHub のトークン]",
                "link \"[伏字]\"",
                "heading \"見出し\"",
                "textbox \"[伏字]\""
            ]
        );
    }

    /// 名前の中で空白の入った鍵、改行・知らない役割・表の行で割れた鍵。
    #[test]
    fn a_secret_in_a_name_or_across_lines_is_hidden() {
        let name = format!("鍵 {} {}", KEY[0], KEY[1]);
        let begin = ["-----BEGIN", " PRIVATE KEY-----"].concat();
        let tree = tree(&[
            (1, "RootWebArea", "", &[2, 3, 4, 5, 6, 8, 9, 10, 20]),
            (2, "button", &name, &[]),
            (3, "StaticText", KEY[0], &[]),
            (4, "LineBreak", "\n", &[]),
            (5, "StaticText", KEY[1], &[]),
            (6, "paragraph", "", &[]),
            (8, "StaticText", KEY[0], &[]),
            (9, "Mystery", "", &[11]),
            (11, "StaticText", KEY[1], &[]),
            (10, "row", &begin, &[12]),
            (12, "cell", &begin, &[13]),
            (13, "StaticText", &begin, &[]),
            (20, "row", "MIIEvQIBADANBgkqhkiG x", &[22]),
            (22, "cell", "MIIEvQIBADANBgkqhkiG", &[23]),
            (23, "StaticText", "MIIEvQIBADANBgkqhkiG", &[]),
        ]);
        let all = texts(&tree).join("\n");
        for part in ["ghp_", "c3D4", "BEGIN", "MIIE"] {
            assert!(!all.contains(part), "{part}: {all}");
        }
        assert!(all.contains("button \"鍵 [伏字: "), "{all}");
    }

    /// 1つの部品の名前に入った鍵は、切る前に伏せる。
    #[test]
    fn a_secret_at_the_cut_is_hidden() {
        for before in [NAME_MAX - 6, READ_MAX - 6] {
            let name = format!("{} {}", "あ".repeat(before), KEY.concat());
            let shown = texts(&tree(&[
                (1, "RootWebArea", "", &[2]),
                (2, "button", &name, &[]),
            ]));
            assert!(!shown[0].contains("ghp"), "{shown:?}");
        }
    }

    /// 割れた秘密の切れ端の中や隣が、先に番号・メール・別の鍵として伏字になる名前でも、残りを出さない（#2501）。
    #[test]
    fn the_rest_of_a_partly_hidden_scrap_is_not_shown() {
        // Slack の形の後ろ半分には、電話番号に見える数の並びがある。
        let head = ["xox", "b-1234567890"].concat();
        let tail = "-0987654321-AbCdEfGhIjKlMnOpQrStUvWx";
        // 秘密鍵の中身の行は `/` を含むので、後ろだけがメールアドレスの名前に見える。
        let begin = ["-----BEGIN", " PRIVATE KEY-----"].concat();
        let body = "MIIEvQIBADANBgkq/hkiG9w0BAQEFAASC";
        let other = KEY.concat();
        for (first, second, name) in [
            (head.as_str(), tail, format!("{tail} 090-1234-5678")),
            (&begin, body, format!("{body}@corp.jp")),
            (&head, tail, format!("{other}{head}")),
        ] {
            let shown = texts(&tree(&[
                (1, "RootWebArea", "", &[2, 3, 4]),
                (2, "StaticText", first, &[]),
                (3, "StaticText", second, &[]),
                (4, "button", &name, &[]),
            ]));
            assert_eq!(shown.last().unwrap(), "button \"[伏字]\"", "{name}");
        }
    }

    /// 切れ端の全体がなかった名前は、切れ端と同じ字の並びや、番号・メールがあっても、名前ごとは伏せない。
    #[test]
    fn an_ordinary_name_is_not_hidden_whole() {
        let head = ["xox", "b-1234567890"].concat();
        let tail = "-0987654321-AbCdEfGhIjKlMnOpQrStUvWx";
        let shown = texts(&tree(&[
            (1, "RootWebArea", "", &[2, 3, 4, 5, 6]),
            (2, "StaticText", &head, &[]),
            (3, "StaticText", tail, &[]),
            (4, "button", "注文 1234567890 の明細", &[]),
            (5, "button", "AbCdEfGh の設定", &[]),
            (6, "button", "電話 090-1234-5678", &[]),
        ]));
        assert_eq!(
            shown[1..],
            [
                "button \"注文 1234567890 の明細\"",
                "button \"AbCdEfGh の設定\"",
                "button \"電話 [伏字: 電話番号]\""
            ]
        );
    }

    /// 枠がいくつあっても、上限で読むのをやめる。
    #[test]
    fn many_frames_are_cut() {
        let children: Vec<i64> = (2..102).collect();
        let mut nodes = vec![(1, "RootWebArea", "", &children[..])];
        nodes.extend(children.iter().map(|id| (*id, "Iframe", "", &[][..])));
        let rows: Vec<i64> = (2..5_002).collect();
        let mut inner = vec![(-1, "RootWebArea", "", &rows[..])];
        inner.extend(rows.iter().map(|id| (*id, "StaticText", "行", &[][..])));
        let read = Cell::new(0);
        let lines = lines(&tree(&nodes), &|node| {
            (node > 1).then(|| {
                read.set(read.get() + 1);
                tree(&inner)
            })
        });
        assert!(lines.len() <= NODES_MAX + 1);
        assert!(lines.last().unwrap().text.contains("途中でやめた"));
        assert!(read.get() < 10, "{}", read.get());
    }
}
