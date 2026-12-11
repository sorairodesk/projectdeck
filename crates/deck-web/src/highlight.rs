//! コードの囲みの色付け。言語の指定に従って、コメント・文字列・数・予約語だけを分ける。
//! shiki のような文法の定義は持たず（WASM が大きくなる）、言語ごとの小さな表だけで足りる範囲に絞る。
//! 知らない言語と、言語の指定がないものは、色を付けない。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tok {
    Plain,
    Comment,
    Str,
    Num,
    Keyword,
    /// diff の追加行と削除行、`@@` の行。
    Add,
    Del,
    Hunk,
}

impl Tok {
    /// 色の CSS のクラス名。色を付けないものは `None`。
    pub fn class(self) -> Option<&'static str> {
        match self {
            Tok::Plain => None,
            Tok::Comment => Some("tok-comment"),
            Tok::Str => Some("tok-str"),
            Tok::Num => Some("tok-num"),
            Tok::Keyword => Some("tok-kw"),
            Tok::Add => Some("tok-add"),
            Tok::Del => Some("tok-del"),
            Tok::Hunk => Some("tok-hunk"),
        }
    }
}

struct Spec {
    line_comments: &'static [&'static str],
    block_comment: bool,
    quotes: &'static [char],
    keywords: &'static [&'static str],
    /// Rust の `'a`（寿命）を文字列と見なさない。
    lifetimes: bool,
}

const C_LIKE: Spec = Spec {
    line_comments: &["//"],
    block_comment: true,
    quotes: &['"', '\''],
    keywords: &[
        "if",
        "else",
        "for",
        "while",
        "do",
        "return",
        "break",
        "continue",
        "switch",
        "case",
        "default",
        "struct",
        "enum",
        "union",
        "typedef",
        "static",
        "const",
        "void",
        "int",
        "char",
        "long",
        "short",
        "float",
        "double",
        "unsigned",
        "signed",
        "sizeof",
        "class",
        "public",
        "private",
        "protected",
        "new",
        "delete",
        "this",
        "true",
        "false",
        "null",
        "nullptr",
        "namespace",
        "using",
        "template",
        "typename",
        "import",
        "package",
        "interface",
        "extends",
        "implements",
        "throw",
        "throws",
        "try",
        "catch",
        "finally",
        "func",
        "go",
        "defer",
        "chan",
        "map",
        "range",
        "var",
        "type",
        "fn",
        "let",
        "boolean",
        "final",
        "abstract",
    ],
    lifetimes: false,
};

fn spec(lang: &str) -> Option<Spec> {
    let lang = lang.to_ascii_lowercase();
    Some(match lang.as_str() {
        "rust" | "rs" => Spec {
            line_comments: &["//"],
            block_comment: true,
            quotes: &['"', '\''],
            keywords: &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
                "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "true", "type", "unsafe", "use", "where", "while",
            ],
            lifetimes: true,
        },
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" | "json" | "jsonc" => Spec {
            line_comments: &["//"],
            block_comment: true,
            quotes: &['"', '\'', '`'],
            keywords: &[
                "async",
                "await",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "default",
                "delete",
                "else",
                "export",
                "extends",
                "false",
                "finally",
                "for",
                "function",
                "if",
                "import",
                "in",
                "instanceof",
                "interface",
                "let",
                "new",
                "null",
                "of",
                "return",
                "static",
                "super",
                "switch",
                "this",
                "throw",
                "true",
                "try",
                "type",
                "typeof",
                "undefined",
                "var",
                "void",
                "while",
                "yield",
            ],
            lifetimes: false,
        },
        "python" | "py" => Spec {
            line_comments: &["#"],
            block_comment: false,
            quotes: &['"', '\''],
            keywords: &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "False", "finally", "for", "from", "global", "if",
                "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise",
                "return", "True", "try", "while", "with", "yield",
            ],
            lifetimes: false,
        },
        "bash" | "sh" | "shell" | "zsh" | "console" => Spec {
            line_comments: &["#"],
            block_comment: false,
            quotes: &['"', '\''],
            keywords: &[
                "if", "then", "else", "elif", "fi", "for", "while", "do", "done", "case", "esac",
                "in", "function", "return", "export", "local", "set", "exit", "echo", "cd",
            ],
            lifetimes: false,
        },
        "toml" | "yaml" | "yml" | "ini" => Spec {
            line_comments: &["#"],
            block_comment: false,
            quotes: &['"', '\''],
            keywords: &["true", "false", "null"],
            lifetimes: false,
        },
        "sql" => Spec {
            line_comments: &["--"],
            block_comment: true,
            quotes: &['\''],
            keywords: &[
                "select", "from", "where", "insert", "into", "values", "update", "set", "delete",
                "create", "table", "drop", "alter", "join", "left", "right", "inner", "outer",
                "on", "group", "by", "order", "limit", "and", "or", "not", "null", "as", "index",
                "primary", "key", "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE",
                "SET", "DELETE", "CREATE", "TABLE", "DROP", "ALTER", "JOIN", "LEFT", "RIGHT",
                "INNER", "OUTER", "ON", "GROUP", "BY", "ORDER", "LIMIT", "AND", "OR", "NOT",
                "NULL", "AS", "INDEX", "PRIMARY", "KEY",
            ],
            lifetimes: false,
        },
        "c" | "h" | "cpp" | "c++" | "cc" | "hpp" | "java" | "go" | "golang" | "swift"
        | "kotlin" | "cs" | "csharp" => C_LIKE,
        _ => return None,
    })
}

/// ファイルのパスから、色付けに使う言語の名前（拡張子）。拡張子がなければ `None`。
/// 知らない拡張子は [`highlight`] が色を付けない。
pub fn lang_for_path(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then_some(ext)
}

/// コードを、色の種類ごとの区間に分ける。つなげると元のコードに戻る。
pub fn highlight(lang: Option<&str>, code: &str) -> Vec<(Tok, String)> {
    let Some(lang) = lang else {
        return vec![(Tok::Plain, code.to_string())];
    };
    if matches!(lang.to_ascii_lowercase().as_str(), "diff" | "patch") {
        return diff(code);
    }
    match spec(lang) {
        Some(spec) => scan(&spec, code),
        None => vec![(Tok::Plain, code.to_string())],
    }
}

fn push(out: &mut Vec<(Tok, String)>, tok: Tok, text: &str) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some((last, body)) if *last == tok => body.push_str(text),
        _ => out.push((tok, text.to_string())),
    }
}

fn diff(code: &str) -> Vec<(Tok, String)> {
    let mut out = Vec::new();
    for line in code.split_inclusive('\n') {
        let tok = if line.starts_with("+++") || line.starts_with("---") {
            Tok::Hunk
        } else if line.starts_with('+') {
            Tok::Add
        } else if line.starts_with('-') {
            Tok::Del
        } else if line.starts_with("@@") {
            Tok::Hunk
        } else {
            Tok::Plain
        };
        push(&mut out, tok, line);
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn scan(spec: &Spec, code: &str) -> Vec<(Tok, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let rest = &code[at..];
        let c = rest.chars().next().unwrap_or_default();
        let (tok, len) = if spec.block_comment && rest.starts_with("/*") {
            (
                Tok::Comment,
                rest.find("*/").map_or(rest.len(), |end| end + 2),
            )
        } else if spec.line_comments.iter().any(|mark| rest.starts_with(mark)) {
            (Tok::Comment, rest.find('\n').unwrap_or(rest.len()))
        } else if spec.quotes.contains(&c)
            && !(spec.lifetimes && c == '\'' && !is_char_literal(rest))
        {
            (Tok::Str, string_len(rest, c))
        } else if c.is_ascii_digit() && !code[..at].chars().next_back().is_some_and(is_ident) {
            let len = rest
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '.'))
                .unwrap_or(rest.len());
            (Tok::Num, len)
        } else if is_ident(c) {
            let len = rest.find(|ch: char| !is_ident(ch)).unwrap_or(rest.len());
            let tok = if spec.keywords.contains(&&rest[..len]) {
                Tok::Keyword
            } else {
                Tok::Plain
            };
            (tok, len)
        } else {
            (Tok::Plain, c.len_utf8())
        };
        push(&mut out, tok, &rest[..len]);
        at += len;
    }
    out
}

/// Rust の `'` が、寿命（`'a`）でなく文字（`'a'`、`'\n'`）の始まりか。
fn is_char_literal(rest: &str) -> bool {
    let mut chars = rest.chars().skip(1);
    match chars.next() {
        Some('\\') => true,
        Some(_) => chars.next() == Some('\''),
        None => false,
    }
}

/// 引用符で始まる文字列の長さ。閉じる前に行が終わったら、行の終わりまで（`` ` `` だけは複数行）。
fn string_len(rest: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == quote {
            return at + c.len_utf8();
        } else if c == '\n' && quote != '`' {
            return at;
        }
    }
    rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(parts: &[(Tok, String)]) -> String {
        parts.iter().map(|(_, text)| text.as_str()).collect()
    }

    #[test]
    fn colors_rust_and_keeps_every_character() {
        let code = "fn main() { let x = 42; // 数\n    let s = \"a\\\"b\"; let c = 'x'; let r: &'a str; }\n";
        let parts = highlight(Some("rust"), code);
        assert_eq!(joined(&parts), code);
        assert!(parts.contains(&(Tok::Keyword, "fn".into())));
        assert!(parts.contains(&(Tok::Num, "42".into())));
        assert!(parts.contains(&(Tok::Comment, "// 数".into())));
        assert!(parts.contains(&(Tok::Str, "\"a\\\"b\"".into())));
        assert!(parts.contains(&(Tok::Str, "'x'".into())));
        // 寿命は文字列にしない。
        assert!(
            parts
                .iter()
                .all(|(tok, text)| *tok != Tok::Str || !text.contains("'a"))
        );
    }

    #[test]
    fn leaves_unknown_and_unspecified_languages_plain() {
        for lang in [None, Some("brainfuck"), Some("")] {
            assert_eq!(
                highlight(lang, "let x = 1;"),
                vec![(Tok::Plain, "let x = 1;".to_string())]
            );
        }
    }

    #[test]
    fn colors_diff_lines() {
        let parts = highlight(Some("diff"), "@@ -1 +1 @@\n-old\n+new\n ctx\n");
        assert_eq!(parts[0].0, Tok::Hunk);
        assert_eq!(parts[1], (Tok::Del, "-old\n".into()));
        assert_eq!(parts[2], (Tok::Add, "+new\n".into()));
        assert_eq!(parts[3].0, Tok::Plain);
    }

    #[test]
    fn language_comes_from_the_extension() {
        assert_eq!(lang_for_path("crates/a/src/lib.rs"), Some("rs"));
        assert_eq!(lang_for_path("a.b/Makefile"), None);
        assert_eq!(lang_for_path(".gitignore"), None);
        assert_eq!(lang_for_path("x.toml"), Some("toml"));
    }

    #[test]
    fn survives_unclosed_strings_and_comments_and_non_ascii() {
        for code in ["\"abc", "/* abc", "日本語 \"あ", "'", "x = 1.5e3"] {
            for lang in ["rust", "js", "python", "sql", "go"] {
                assert_eq!(joined(&highlight(Some(lang), code)), code);
            }
        }
    }
}
