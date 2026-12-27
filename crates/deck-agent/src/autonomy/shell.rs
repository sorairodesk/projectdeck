//! Bash の文を、Deck が読み切れる形だけに絞って、単純なコマンドの並びに分ける。
//!
//! 読めるのは、語・引用符・`&&`・`||`・`;`・改行・`|`・ファイルへのリダイレクト・引用符つきの区切りの
//! ヒアドキュメントだけ。変数（`$x`）・コマンドの置き換え（`$( )`・`` ` ``）・かっこ・波かっこ・`!`・
//! 背景実行（`&`）・`\` での打ち消しは、動かすまで中身が決まらないか、読み違えやすいので受けない。
//! 許すものを並べる方式にする（断るものを並べる方式は、書き方を変えて破られてきた。CVE-2025-66032）。
//!
//! 例外は1つだけ：複数行の commit の文や PR の本文に使う `"$(cat <<'EOF' … EOF\n)"`。区切りに引用符が
//! あるので中身は展開されず、そのままの文字になる。

/// 受けるコマンドの長さの上限（文字）。
const MAX_CHARS: usize = 20_000;

/// 1つの語（引用符を外したもの）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Word {
    pub text: String,
    /// 引用符の外に `*` `?` `[` `]` がある（シェルがファイル名に展開する）。
    pub glob: bool,
    /// 引用符を1つでも含む。
    pub quoted: bool,
}

/// 前のコマンドとのつながり。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    /// 最初のコマンド。
    First,
    /// `&&`
    And,
    /// `||`
    Or,
    /// `;` か改行
    Then,
    /// `|`
    Pipe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Redirect {
    /// `>`・`>>`・`&>` のファイル。
    Out(Word),
    /// `<` のファイル。
    In(Word),
    /// 引用符つきの区切りのヒアドキュメント（中身は展開されない）。
    HereDoc,
}

/// 単純なコマンド1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Simple {
    pub link: Link,
    /// 前に付いた環境変数。
    pub env: Vec<(String, String)>,
    pub words: Vec<Word>,
    /// `words` のそれぞれが始まる、文の中の位置（文字の数）。
    pub starts: Vec<usize>,
    pub redirects: Vec<Redirect>,
}

impl Simple {
    fn new(link: Link) -> Self {
        Self {
            link,
            env: Vec::new(),
            words: Vec::new(),
            starts: Vec::new(),
            redirects: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.env.is_empty() && self.words.is_empty() && self.redirects.is_empty()
    }
}

/// 読めなかった理由（エージェントに返す文に使う）。
pub(super) type Unreadable = &'static str;

/// `command` を分ける。読み切れない形が1つでもあれば、全体を断る。
pub(super) fn parse(command: &str) -> Result<Vec<Simple>, Unreadable> {
    if command.chars().count() > MAX_CHARS {
        return Err("コマンドが長すぎる");
    }
    parse_any_length(command)
}

/// 長さの上限を見ない [`parse`]。Deck が箱を差し込んだ文を読み直すのに使う。
pub(super) fn parse_any_length(command: &str) -> Result<Vec<Simple>, Unreadable> {
    Parser {
        chars: command.chars().collect(),
        at: 0,
        done: Vec::new(),
        now: Simple::new(Link::First),
        word: None,
        target: None,
        heredocs: Vec::new(),
    }
    .run()
}

/// 読んでいる途中の語。
#[derive(Default)]
struct Building {
    word: Word,
    /// `名前=` の `=` の場所（名前が引用符の外の変数名のとき）。
    assign: Option<usize>,
    /// 始まりの位置。
    start: usize,
}

/// 次の語をリダイレクトの先として受けるときの種類。
#[derive(Clone, Copy)]
enum Target {
    Out,
    In,
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    done: Vec<Simple>,
    now: Simple,
    word: Option<Building>,
    target: Option<Target>,
    /// 次の改行のあとに中身が来るヒアドキュメントの区切り。
    heredocs: Vec<String>,
}

impl Parser {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    /// 今読んだ文字が、つなぎの途中でない行の、最初の文字か。
    fn starts_line(&self) -> bool {
        self.word.is_none()
            && self.target.is_none()
            && self.heredocs.is_empty()
            && self.now.is_empty()
            && matches!(self.now.link, Link::First | Link::Then)
            && self.chars[..self.at - 1]
                .iter()
                .rev()
                .find(|c| !matches!(c, ' ' | '\t'))
                .is_none_or(|c| *c == '\n')
    }

    fn word(&mut self) -> &mut Building {
        // 最初の文字は、もう読み終えている。
        let start = self.at - 1;
        self.word.get_or_insert_with(|| Building {
            start,
            ..Building::default()
        })
    }

    fn push(&mut self, c: char) {
        self.word().word.text.push(c);
    }

    fn run(mut self) -> Result<Vec<Simple>, Unreadable> {
        while let Some(c) = self.peek(0) {
            self.at += 1;
            match c {
                ' ' | '\t' => self.end_word()?,
                '\n' => {
                    self.end_word()?;
                    self.end_command(Link::Then)?;
                    self.read_heredocs()?;
                }
                ';' => {
                    self.end_word()?;
                    if self.now.is_empty() || self.peek(0) == Some('&') {
                        return Err("この形の `;` は読めない");
                    }
                    self.end_command(Link::Then)?;
                }
                '&' => self.ampersand()?,
                '|' => {
                    self.end_word()?;
                    let link = match self.peek(0) {
                        Some('|') => {
                            self.at += 1;
                            Link::Or
                        }
                        Some('&') => return Err("`|&` は読めない。`2>&1 |` と書く"),
                        _ => Link::Pipe,
                    };
                    self.operator(link)?;
                }
                '\'' => self.single_quoted()?,
                '"' => self.double_quoted()?,
                '\\' => match self.peek(0) {
                    // 行の続き。
                    Some('\n') => self.at += 1,
                    _ => return Err("引用符の外の `\\` は読めない。引用符で囲む"),
                },
                '>' | '<' => self.redirect(c)?,
                '*' | '?' | '[' | ']' => {
                    self.word().word.glob = true;
                    self.push(c);
                }
                '$' => return Err("変数と `$( )` は、動かすまで中身が決まらないので読めない"),
                '`' => return Err("`` ` `` での置き換えは読めない"),
                '(' | ')' | '{' | '}' => return Err("引用符の外のかっこは読めない"),
                // 行の全体がコメントのとき。文の途中のものは受けない。
                '#' if self.starts_line() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '!' | '#' => {
                    return Err("引用符の外の `!` と `#` は読めない（コメントは行の頭だけ）");
                }
                '~' => {
                    let expands = self
                        .word
                        .as_ref()
                        // zsh は、空の引用符のあとの `~` もホームに展開する（`''~`）。
                        .is_none_or(|b| {
                            b.word.text.is_empty() || b.word.text.ends_with([':', '='])
                        });
                    if expands {
                        return Err("`~` で始まる場所は読めない。作業フォルダからの道のりで書く");
                    }
                    self.push(c);
                }
                '=' => {
                    let building = self.word();
                    let name = &building.word.text;
                    if name.is_empty() && !building.word.quoted {
                        // `test a = b` の `=`。1つだけなら、zsh も広げない。
                        if matches!(self.peek(0), Some(' ' | '\t')) {
                            self.push(c);
                            continue;
                        }
                        return Err("`=` で始まる語は読めない");
                    }
                    if name.is_empty() {
                        return Err("`=` で始まる語は読めない");
                    }
                    if building.assign.is_none() && !building.word.quoted && is_variable(name) {
                        building.assign = Some(name.len());
                    }
                    self.push(c);
                }
                c if c.is_ascii_graphic() => self.push(c),
                _ => return Err("引用符の外に、読めない文字がある。引用符で囲む"),
            }
        }
        self.end_word()?;
        if self.target.is_some() {
            return Err("リダイレクトの先がない");
        }
        if !self.heredocs.is_empty() {
            return Err("ヒアドキュメントの中身がない");
        }
        if self.now.is_empty() {
            if matches!(self.now.link, Link::And | Link::Or | Link::Pipe) {
                return Err("`&&`・`||`・`|` のあとにコマンドがない");
            }
        } else {
            self.end_command(Link::Then)?;
        }
        if self.done.is_empty() {
            return Err("コマンドがない");
        }
        Ok(self.done)
    }

    fn end_word(&mut self) -> Result<(), Unreadable> {
        let Some(building) = self.word.take() else {
            return Ok(());
        };
        if let Some(target) = self.target.take() {
            if building.word.text.is_empty() {
                return Err("リダイレクトの先がない");
            }
            self.now.redirects.push(match target {
                Target::Out => Redirect::Out(building.word),
                Target::In => Redirect::In(building.word),
            });
            return Ok(());
        }
        match building.assign {
            Some(at) if self.now.words.is_empty() => {
                let (name, value) = building.word.text.split_at(at);
                if building.word.glob {
                    return Err("環境変数の値に `*` などは使えない");
                }
                self.now.env.push((name.into(), value[1..].into()));
            }
            _ => {
                self.now.words.push(building.word);
                self.now.starts.push(building.start);
            }
        }
        Ok(())
    }

    /// 今のコマンドを閉じ、次のコマンドのつながりを `next` にする。空なら何もしない（空行、`&&` の
    /// あとの改行）。
    fn end_command(&mut self, next: Link) -> Result<(), Unreadable> {
        if self.target.is_some() {
            return Err("リダイレクトの先がない");
        }
        if self.now.is_empty() {
            return Ok(());
        }
        if self.now.words.is_empty() {
            return Err("コマンドのない代入とリダイレクトは読めない");
        }
        let done = std::mem::replace(&mut self.now, Simple::new(next));
        self.done.push(done);
        Ok(())
    }

    /// `&&`・`||`・`|`。前にコマンドが要る。
    fn operator(&mut self, link: Link) -> Result<(), Unreadable> {
        if self.now.is_empty() {
            return Err("`&&`・`||`・`|` の前にコマンドがない");
        }
        self.end_command(link)
    }

    fn ampersand(&mut self) -> Result<(), Unreadable> {
        match self.peek(0) {
            Some('&') => {
                self.at += 1;
                self.end_word()?;
                self.operator(Link::And)
            }
            Some('>') => {
                self.at += 1;
                self.end_word()?;
                if self.peek(0) == Some('>') {
                    self.at += 1;
                }
                self.start_target(Target::Out)
            }
            _ => Err("`&` での背景の実行は読めない"),
        }
    }

    fn start_target(&mut self, target: Target) -> Result<(), Unreadable> {
        if self.target.is_some() {
            return Err("リダイレクトの先がない");
        }
        if matches!(self.peek(0), Some('|' | '&' | '(' | '<' | '>')) {
            return Err("この形のリダイレクトは読めない");
        }
        self.target = Some(target);
        Ok(())
    }

    fn redirect(&mut self, c: char) -> Result<(), Unreadable> {
        // すぐ前の数字だけの語は、つなぐ番号（`2>`）。
        let number = self
            .word
            .take_if(|b| !b.word.quoted && b.word.text.chars().all(|c| c.is_ascii_digit()));
        let number = number.map(|b| b.word.text);
        self.end_word()?;
        if self.target.is_some() {
            return Err("リダイレクトの先がない");
        }
        if c == '>' {
            if !matches!(number.as_deref(), None | Some("1" | "2")) {
                return Err("1 と 2 のほかの番号のリダイレクトは読めない");
            }
            match self.peek(0) {
                Some('>') => self.at += 1,
                // `2>&1`・`>&2` だけ。`>&file` は受けない。
                Some('&') => {
                    self.at += 1;
                    let ok = matches!(self.peek(0), Some('1' | '2'))
                        && self
                            .peek(1)
                            .is_none_or(|c| matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&' | ')'));
                    if !ok {
                        return Err("`2>&1` と `>&2` のほかの `>&` は読めない");
                    }
                    self.at += 1;
                    return Ok(());
                }
                _ => {}
            }
            return self.start_target(Target::Out);
        }
        if number.is_some() {
            return Err("番号つきの `<` は読めない");
        }
        // zsh は `a<1-9>b` を、ファイルの名前の形として読む。
        let digits =
            (0..).take_while(|&i| self.peek(i).is_some_and(|c| c.is_ascii_digit() || c == '-'));
        if self.peek(digits.count()) == Some('>') {
            return Err("この形のリダイレクトは読めない");
        }
        if self.peek(0) != Some('<') {
            return self.start_target(Target::In);
        }
        self.at += 1;
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        let delimiter = self.delimiter()?;
        self.heredocs.push(delimiter);
        self.now.redirects.push(Redirect::HereDoc);
        Ok(())
    }

    /// 引用符で囲んだヒアドキュメントの区切り（`'EOF'`・`"EOF"`）。引用符がないと中身が展開される。
    fn delimiter(&mut self) -> Result<String, Unreadable> {
        const BAD: Unreadable = "ヒアドキュメントの区切りは `<<'EOF'` のように引用符で囲む";
        let quote = self
            .peek(0)
            .filter(|c| matches!(c, '\'' | '"'))
            .ok_or(BAD)?;
        self.at += 1;
        let mut name = String::new();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == quote {
                // 区切りの直後に語が続くと、区切りの一部になる。
                let ends = self
                    .peek(0)
                    .is_none_or(|c| matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&' | '>'));
                return if name.is_empty() || !ends {
                    Err(BAD)
                } else {
                    Ok(name)
                };
            }
            if !(c.is_ascii_alphanumeric() || c == '_') {
                return Err(BAD);
            }
            name.push(c);
        }
        Err(BAD)
    }

    /// 1行読む（改行は含めない）。最後の行なら改行がなくてもよい。
    fn line(&mut self) -> Option<String> {
        if self.at >= self.chars.len() {
            return None;
        }
        let end = self.chars[self.at..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(self.chars.len(), |n| self.at + n);
        let line = self.chars[self.at..end].iter().collect();
        self.at = (end + 1).min(self.chars.len());
        Some(line)
    }

    /// 区切りの行までの中身。
    fn heredoc(&mut self, delimiter: &str) -> Result<String, Unreadable> {
        let mut lines = Vec::new();
        while let Some(line) = self.line() {
            if line == delimiter {
                return Ok(lines.join("\n"));
            }
            if line.chars().any(|c| c.is_control() && c != '\t') {
                return Err("ヒアドキュメントの中に読めない文字がある");
            }
            lines.push(line);
        }
        Err("ヒアドキュメントの終わりの行がない")
    }

    fn read_heredocs(&mut self) -> Result<(), Unreadable> {
        for delimiter in std::mem::take(&mut self.heredocs) {
            self.heredoc(&delimiter)?;
        }
        Ok(())
    }

    fn single_quoted(&mut self) -> Result<(), Unreadable> {
        self.word().word.quoted = true;
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == '\'' {
                return Ok(());
            }
            self.quoted_char(c)?;
        }
        Err("引用符が閉じていない")
    }

    fn quoted_char(&mut self, c: char) -> Result<(), Unreadable> {
        if c.is_control() && c != '\n' && c != '\t' {
            return Err("引用符の中に読めない文字がある");
        }
        self.push(c);
        Ok(())
    }

    fn double_quoted(&mut self) -> Result<(), Unreadable> {
        self.word().word.quoted = true;
        while let Some(c) = self.peek(0) {
            self.at += 1;
            match c {
                '"' => return Ok(()),
                '`' => return Err("二重引用符の中の `` ` `` は実行される。一重引用符にする"),
                '\\' => match self.peek(0) {
                    Some(next @ ('"' | '\\' | '$' | '`')) => {
                        self.at += 1;
                        self.push(next);
                    }
                    Some('\n') => self.at += 1,
                    _ => self.push(c),
                },
                '$' => self.dollar_in_quotes()?,
                c => self.quoted_char(c)?,
            }
        }
        Err("引用符が閉じていない")
    }

    /// 二重引用符の中の `$`。`$(cat <<'EOF'` の決まった形と、あとに空白か終わりの引用符が続くただの
    /// `$` だけを受ける。
    fn dollar_in_quotes(&mut self) -> Result<(), Unreadable> {
        const HEAD: [char; 7] = ['(', 'c', 'a', 't', ' ', '<', '<'];
        if matches!(self.peek(0), Some(' ' | '"')) {
            self.push('$');
            return Ok(());
        }
        if !self.chars[self.at..].starts_with(&HEAD) {
            return Err(
                "二重引用符の中の変数と `$( )` は読めない。文字のまま渡すなら一重引用符にする",
            );
        }
        self.at += HEAD.len();
        while self.peek(0) == Some(' ') {
            self.at += 1;
        }
        let delimiter = self.delimiter()?;
        if self.peek(0) != Some('\n') {
            return Err("`$(cat <<'EOF'` のあとは改行にする");
        }
        self.at += 1;
        let body = self.heredoc(&delimiter)?;
        // macOS の `/bin/bash`（3.2）は、本文の `)` で `$( )` が終わるとみなすことがある。
        if cfg!(target_os = "macos") && body.contains(')') {
            return Err(
                "本文に `)` があるときは、ファイルに書いて `git commit -F <ファイル>` か `--body-file` で渡す",
            );
        }
        // `$( )` の中では、bash は `EOF)` のように区切りで始まる行でも本文を終わらせ、残りを実行する。
        if body
            .lines()
            .any(|line| line.trim_start_matches('\t').starts_with(&delimiter))
        {
            return Err(
                "ヒアドキュメントの中に、区切りの文字で始まる行がある。区切りの名前を変える",
            );
        }
        while matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
            self.at += 1;
        }
        if self.peek(0) != Some(')') {
            return Err("`$(cat <<'EOF' … EOF` のあとは `)` だけにする");
        }
        self.at += 1;
        // 置き換えは終わりの改行を落とす。
        let body = body.trim_end_matches('\n');
        self.word().word.text.push_str(body);
        Ok(())
    }
}

fn is_variable(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(command: &str) -> Vec<Vec<String>> {
        parse(command)
            .unwrap_or_else(|error| panic!("{command:?}: {error}"))
            .into_iter()
            .map(|simple| simple.words.into_iter().map(|word| word.text).collect())
            .collect()
    }

    #[test]
    fn splits_joined_commands_and_removes_quotes() {
        assert_eq!(
            texts("git add -A && git commit -m 'a; b' | tail -3\nls; pwd || true"),
            [
                vec!["git", "add", "-A"],
                vec!["git", "commit", "-m", "a; b"],
                vec!["tail", "-3"],
                vec!["ls"],
                vec!["pwd"],
                vec!["true"],
            ]
        );
        let links: Vec<Link> = parse("a && b || c; d | e\nf")
            .unwrap()
            .iter()
            .map(|simple| simple.link)
            .collect();
        use Link::*;
        assert_eq!(links, [First, And, Or, Then, Pipe, Then]);
        assert_eq!(texts("a &&\n  b"), [["a"], ["b"]]);
        assert_eq!(texts("gh pr \\\n  view"), [["gh", "pr", "view"]]);
        assert_eq!(
            texts(r#"echo "a \"b\" \$x $ y""#),
            [["echo", "a \"b\" $x $ y"]]
        );
        assert_eq!(
            texts("git diff HEAD~1 a^"),
            [["git", "diff", "HEAD~1", "a^"]]
        );
    }

    #[test]
    fn keeps_env_redirects_and_heredocs_apart_from_the_words() {
        let parsed = parse("RUST_LOG='a b' cargo test 2>&1 >> out.txt < in.txt x=1").unwrap();
        assert_eq!(parsed[0].env, [("RUST_LOG".into(), "a b".into())]);
        let words: Vec<&str> = parsed[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["cargo", "test", "x=1"]);
        assert!(matches!(&parsed[0].redirects[..],
            [Redirect::Out(out), Redirect::In(input)] if out.text == "out.txt" && input.text == "in.txt"));

        let parsed = parse("cat > a.md <<'EOF'\n$(rm -rf /) `x`\nEOF\nls").unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(matches!(&parsed[0].redirects[..],
            [Redirect::Out(out), Redirect::HereDoc] if out.text == "a.md"));
        assert_eq!(parsed[1].words[0].text, "ls");
    }

    #[test]
    fn reads_the_quoted_heredoc_message_as_plain_text() {
        let command =
            "git commit -m \"$(cat <<'EOF'\n直す: $(rm -rf /) \"x\" )\n\n本文\nEOF\n)\" && ls";
        assert_eq!(
            texts(command),
            [
                vec!["git", "commit", "-m", "直す: $(rm -rf /) \"x\" )\n\n本文"],
                vec!["ls"],
            ]
        );
        for bad in [
            // 区切りに引用符がないと、中身が展開される。
            "git commit -m \"$(cat <<EOF\n$(rm x)\nEOF\n)\"",
            "git commit -m \"$(cat <<'EOF'\nx\nEOF\nrm -rf x)\"",
            "git commit -m \"$(cat <<'EOF' x\nEOF\n)\"",
            "git commit -m \"$(cat <<'EOF'\nx\n)\"",
            "git commit -m \"$(cat <<'E'OF\nx\nE\n)\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn refuses_whatever_it_cannot_read_to_the_end() {
        for bad in [
            "",
            "  \n",
            "ls $HOME",
            "ls ${x}",
            "echo $(rm x)",
            "echo \"$(rm x)\"",
            "echo \"$x\"",
            "echo `rm x`",
            "echo \"`rm x`\"",
            "(ls)",
            "{ ls; }",
            "ls {a,b}",
            "ls & rm x",
            "ls &",
            "ls |& rm",
            "! ls",
            "ls # x",
            "rm \\-rf",
            "ls ~",
            "ls a:~/x",
            "x=~/y ls",
            "ls '",
            "ls \"",
            "ls &&",
            "&& ls",
            "| ls",
            "ls ;; ls",
            "ls >",
            "ls > > x",
            "ls >| x",
            "ls >&x",
            "ls 2>&1x",
            "ls >(rm)",
            "ls 3> x",
            "cat <<EOF\n$(rm x)\nEOF",
            "cat <<-'EOF'\nx\nEOF",
            "cat <<'EOF'\nx",
            "cat <<<x",
            "cat <(ls)",
            "X=1",
            "> x",
            "=ls",
            "ls\u{3000}-l",
            "ls\r-l",
            "ls \u{7f}",
            "echo '\u{1b}[0m'",
            "for f in *.md; do rm $f; done",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse(&"a".repeat(MAX_CHARS + 1)).is_err());
    }

    #[test]
    fn marks_words_the_shell_would_expand() {
        let parsed = parse("ls src/*.rs '*.md' a[1] x?").unwrap();
        let globs: Vec<bool> = parsed[0].words.iter().map(|word| word.glob).collect();
        assert_eq!(globs, [false, true, false, true, true]);
    }

    /// 読めたと言った文を本物の bash に渡し、同じ語の並びで同じ数のコマンドが動くことを、作った文で
    /// 確かめる。ここがずれると、確かめたものと違うコマンドが動く。
    #[test]
    fn bash_reads_accepted_text_the_same_way() {
        // コマンドは自分で決めた関数（`p`・`q`）だけ。ほかの名前が先頭に来た文は使わない。
        const PIECES: [&str; 60] = [
            "\nEOF)",
            "\nEOF) ; q ",
            "EOF",
            "EOF\n",
            "\nEOFz\n",
            "\n\tEOF\n",
            "<<'A'\n",
            "\nA\n",
            "p",
            "q",
            "p ",
            "q ",
            " ",
            " ",
            "  ",
            "\t",
            "\n",
            "'",
            "'",
            "\"",
            "\"",
            "\\",
            "\\\n",
            "$",
            "`",
            "(",
            ")",
            "{",
            "}",
            "!",
            "#",
            " #",
            "~",
            "=",
            "A=",
            "+=",
            "&",
            "&&",
            " && ",
            ";",
            " ; ",
            "|",
            " | ",
            ">",
            "> x",
            ">>",
            ">|",
            "&>",
            "2>&1",
            ">&",
            "<<'EOF'\n",
            "\nEOF\n",
            "$(cat <<'EOF'\n",
            "\nEOF\n)",
            "\"$(cat <<'EOF'\n",
            "\nEOF\n)\"",
            "é",
            "-x",
            "a,b",
            "1",
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let dir = crate::testing::TempDir::new();
        let log = dir.path().join("log");
        // bash は改行ごとに書き出すので、同時に動くものと混ざらないよう、改行を別の文字にして1度に書く。
        let mut script = String::from(
            "exec 9>>log\n\
             note() { local s=$1 a; shift; for a; do s+=$'\\037'$a; done; printf '%s\\036' \"${s//$'\\n'/$'\\034'}\" >&9; }\n\
             p() { note p \"$@\"; }\n\
             q() { note q \"$@\"; }\n",
        );
        let mut cases = Vec::new();
        for _ in 0..200_000 {
            let mut text = String::from(["p ", "p", "q "][next(3)]);
            for _ in 0..1 + next(12) {
                text.push_str(PIECES[next(PIECES.len())]);
            }
            let Ok(parsed) = parse(&text) else { continue };
            let known = parsed.iter().all(|simple| {
                ["p", "q"].contains(&simple.words[0].text.as_str())
                    && simple.link != Link::Or
                    && simple.words.iter().all(|word| !word.glob)
                    && !simple
                        .redirects
                        .iter()
                        .any(|r| matches!(r, Redirect::In(_)))
            });
            // つないだものは同時に書くので、長さの短いものだけにする。
            if known {
                script.push_str(&text);
                script.push_str("\nprintf '\\035' >&9\n");
                cases.push((text, parsed));
            }
        }
        assert!(cases.len() > 1_000, "確かめた数が少ない: {}", cases.len());
        std::fs::write(dir.path().join("run.sh"), script).unwrap();
        let output = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "run.sh"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let log = String::from_utf8(std::fs::read(log).unwrap()).unwrap();
        let ran: Vec<&str> = log.split_terminator('\u{1d}').collect();
        for ((text, parsed), ran) in cases.iter().zip(&ran) {
            let mut expected: Vec<String> = parsed
                .iter()
                .map(|simple| {
                    let words: Vec<&str> = simple.words.iter().map(|w| w.text.as_str()).collect();
                    words.join("\u{1f}").replace('\n', "\u{1c}")
                })
                .collect();
            let mut ran: Vec<String> = ran.split_terminator('\u{1e}').map(String::from).collect();
            // パイプでつないだものは、書く順が決まらない。
            expected.sort();
            ran.sort();
            assert_eq!(ran, expected, "{text:?}");
        }
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(
            errors.is_empty(),
            "{:?} のあと: {errors}",
            cases.get(ran.len())
        );
        assert_eq!(ran.len(), cases.len());
    }
}
