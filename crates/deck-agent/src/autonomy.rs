//! 作業セッションを、許可待ちで止めずに進めるための決まり（#810、docs/work-autonomy.md）。
//!
//! 企画ごとに入れる（既定は切）。入れた作業セッションは、Claude Code にすべてのコマンドと編集を Deck へ
//! 聞かせ（[`launch_args`]）、Deck が1つずつ決める（[`WorkAutonomy::judge`]）。
//!
//! - 許す（[`Verdict::Read`]・[`Verdict::Write`]）：作業フォルダの中で終わり、戻せると確かめられたもの。
//! - 言い直させる（[`Verdict::Rephrase`]）：Deck が中身を読めない形と、安全な別の書き方があるもの。実行は
//!   しないで、書き直し方を返す。利用者がいなくても進む。続くときは聞く（[`Rephrases`]）。
//! - 聞く（[`Verdict::Ask`]）：ほかのすべて。
//!
//! コマンドは前方一致で見ない。[`shell`] が読み切れる形だけに絞って分け、全部のコマンドが許せるときだけ
//! 許す。旗は知っているものだけを受け、場所はリンクをたどった実際の場所で、ブランチは作業フォルダを
//! 読んで確かめる。
//!
//! 防げないもの：ビルドと試験は作業フォルダのコードを動かすので、エージェントが書いた試験の中身が外へ
//! 出ることは、コマンドを読むだけでは止められない（今までの [`crate::WORK_TOOLS`] でも同じ）。

mod args;
mod boxed;
mod commands;
mod git;
mod hold;
mod shell;

use std::path::{Path, PathBuf};

use deck_api::RiskTier;
use serde_json::{Value, json};

use crate::{TierAction, Worktree, auto_allowed_in, classify_tool};
pub use boxed::{Sandbox, odd_cargo_settings};

use args::{Changed, Places, SECRET, secret_rules, touches_secret};
use boxed::{Dirt, Fetch, Insert, SCRATCH, Touch};
use shell::{Link, Redirect, Simple};

pub use hold::hold_scene;

/// 企画ごとの決まり。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WorkAutonomy {
    /// Draft PR を出してよい merge 先（マージキューの設定の `base`）。`None` なら PR はいつも聞く。
    pub pr_base: Option<String>,
    /// 設定で足した、聞かずに動かしてよいコマンド（語の並び。完全一致だけ）。
    commands: Vec<Vec<String>>,
    /// 作業フォルダのほかに読んでよいフォルダ（依存のソースなど）。実際の場所。
    read_dirs: Vec<PathBuf>,
    /// 子のエージェントの設定を置くフォルダ（作業フォルダのほか）。
    agent_dirs: Vec<PathBuf>,
    /// Deck が起動ごとに渡した MCP の道具の名前（`mcp__<サーバー>__<道具>`。完全一致だけ）。
    deck_tools: Vec<String>,
    /// ビルドと試験を OS の箱の中で動かす決まり（#840）。`None` なら箱を使わない。
    sandbox: Option<Sandbox>,
}

/// 起動の記録（[`crate::stamp`]）がこの文をハッシュに入れる。前からある記録と同じになるよう、道具を渡して
/// いないとき・箱を使わないときは欄を出さない。
impl std::fmt::Debug for WorkAutonomy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("WorkAutonomy");
        out.field("pr_base", &self.pr_base)
            .field("commands", &self.commands)
            .field("read_dirs", &self.read_dirs)
            .field("agent_dirs", &self.agent_dirs);
        if !self.deck_tools.is_empty() {
            out.field("deck_tools", &self.deck_tools);
        }
        if let Some(sandbox) = &self.sandbox {
            out.field("sandbox", sandbox);
        }
        out.finish()
    }
}

/// 1つの操作の扱い。並びは軽い順。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 読むだけ。
    Read,
    /// 作業フォルダの中で終わり、戻せる。
    Write,
    /// 実行せずに断り、書き直し方を返す。
    Rephrase(String),
    /// 利用者に聞く。理由を添える。
    Ask(String),
}

impl Verdict {
    fn rephrase(how: impl Into<String>) -> Self {
        Self::Rephrase(how.into())
    }

    fn ask(why: impl Into<String>) -> Self {
        Self::Ask(why.into())
    }

    fn weight(&self) -> u8 {
        match self {
            Self::Read => 0,
            Self::Write => 1,
            Self::Rephrase(_) => 2,
            Self::Ask(_) => 3,
        }
    }

    /// 重いほう。
    fn and(self, other: Self) -> Self {
        if other.weight() > self.weight() {
            other
        } else {
            self
        }
    }

    /// リスクの段階。
    pub fn risk(&self) -> RiskTier {
        match self {
            Self::Read => RiskTier::Read,
            Self::Write => RiskTier::ReversibleWrite,
            Self::Rephrase(_) | Self::Ask(_) => RiskTier::Irreversible,
        }
    }
}

/// 1つの操作をどう扱い、許すなら何を動かすか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Judged {
    pub verdict: Verdict,
    /// 許すときに、頼まれたものの代わりに動かす入力と、記録に添える一言。
    pub instead: Option<(Value, &'static str)>,
}

impl From<Verdict> for Judged {
    fn from(verdict: Verdict) -> Self {
        Self {
            verdict,
            instead: None,
        }
    }
}

/// 足すコマンドの数の上限。
const MAX_COMMANDS: usize = 32;

/// 設定に書くコマンドの語。1つのコマンドだけ（つなぎ・リダイレクト・`*`・環境変数は使えない）。`field` は
/// 誤りに添える、欄の名前。
fn plain_commands(field: &str, commands: &[String]) -> Result<Vec<Vec<String>>, String> {
    let words = |command: &String| {
        let parsed =
            shell::parse(command).map_err(|error| format!("{field} の {command:?}: {error}"))?;
        match parsed.as_slice() {
            [one]
                if one.env.is_empty()
                    && one.redirects.is_empty()
                    && !commands::runs_stdin(&one.words)
                    && one.words.iter().all(|word| !word.glob) =>
            {
                Ok(one.words.iter().map(|word| word.text.clone()).collect())
            }
            _ => Err(format!(
                "{field} の {command:?} は、つなぎやリダイレクトのない1つのコマンドにする（`bash`・`python3 -` \
                 など、台本のファイルを書かない形は、標準入力の台本が動くので書けない）"
            )),
        }
    };
    commands.iter().map(words).collect()
}

impl WorkAutonomy {
    /// `pr_base` に Draft PR を出してよい決まり。`main` などの公開のブランチは断る。
    pub fn new(pr_base: Option<&str>) -> Result<Self, String> {
        if let Some(base) = pr_base {
            let lower = base.to_ascii_lowercase();
            // `refs/heads/main` や前後の空白で、断る名前をすり抜けさせない。
            let plain = !base.is_empty()
                && !base.starts_with(['-', '/', '.'])
                && !base.ends_with(['/', '.'])
                && !base.contains("..")
                && !["refs/", "heads/", "origin/"]
                    .iter()
                    .any(|head| lower.starts_with(head))
                && base
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c));
            if !plain || ["main", "master", "trunk", "head"].contains(&lower.as_str()) {
                return Err(format!("{base:?} への PR は、聞かずに出せない"));
            }
        }
        Ok(Self {
            pr_base: pr_base.map(String::from),
            ..Self::default()
        })
    }

    /// 聞かずに動かしてよいコマンドを足す。1つのコマンドだけ（つなぎ・リダイレクト・`*`・環境変数は
    /// 使えない）で、書いたとおりの語の並びのときだけ許す。
    pub fn with_commands(mut self, commands: &[String]) -> Result<Self, String> {
        if commands.len() > MAX_COMMANDS {
            return Err(format!("commands は {MAX_COMMANDS} 個までにする"));
        }
        self.commands.extend(plain_commands("commands", commands)?);
        Ok(self)
    }

    /// 作業フォルダのほかに読んでよいフォルダを足す。ないフォルダは飛ばす。
    pub fn with_read_dirs(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        self.read_dirs
            .extend(dirs.into_iter().filter_map(|dir| dir.canonicalize().ok()));
        self
    }

    /// Deck が渡した MCP の道具を足す。同じ名前のときだけ、聞かずに使わせる。
    pub fn with_deck_tools(mut self, tools: impl IntoIterator<Item = String>) -> Self {
        self.deck_tools.extend(tools);
        self
    }

    /// ビルドと試験を箱の中で動かす。
    pub fn with_sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// 箱を使うなら、1つ作ってみる。作れなければ、わけを返す（箱に入れるはずのコマンドは、毎回聞く）。
    pub fn try_sandbox(&mut self) -> Option<&str> {
        let sandbox = self.sandbox.as_mut()?;
        sandbox.try_out();
        sandbox.why_unusable()
    }

    /// 箱を使うか。
    pub fn has_sandbox(&self) -> bool {
        self.sandbox.is_some()
    }

    /// 起動の設定で決まることを足す（[`crate::machine`] が、起動のときに1度だけ呼ぶ）。
    pub(crate) fn for_launch(self, spec: &crate::LaunchSpec) -> Self {
        let mut autonomy = self.with_agent_dirs(spec);
        if let Some(sandbox) = &mut autonomy.sandbox {
            sandbox.take_env(&spec.env);
            sandbox.check_cwd(&spec.cwd);
        }
        autonomy
    }

    /// 子のエージェントの設定を置くフォルダを足す（利用者の設定のフォルダと、渡すプラグインの中）。
    fn with_agent_dirs(mut self, spec: &crate::LaunchSpec) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let config = match &spec.claude_account {
            Some(account) => match (account.config_dir.strip_prefix("~/"), &home) {
                (Some(rest), Some(home)) => Some(home.join(rest)),
                _ => Some(PathBuf::from(&account.config_dir)),
            },
            None => std::env::var_os(crate::CLAUDE_CONFIG_DIR)
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(".claude"))),
        };
        let dirs = config.into_iter().chain(spec.plugin_dirs.iter().cloned());
        self.agent_dirs.extend(dirs.map(|dir| dir.join("agents")));
        self
    }

    /// 足したコマンドと同じ語の並びか。
    fn lists(&self, words: &[shell::Word]) -> bool {
        words.iter().all(|word| !word.glob)
            && self.commands.iter().any(|command| {
                command.len() == words.len() && command.iter().zip(words).all(|(a, b)| *a == b.text)
            })
    }

    fn is_base(&self, branch: &str) -> bool {
        self.pr_base.as_deref() == Some(branch)
    }

    /// `path`（絶対パス）の実際の場所が、読んでよいフォルダの中か。
    fn in_read_dirs(&self, path: &str) -> bool {
        Path::new(path).is_absolute()
            && Path::new(path)
                .canonicalize()
                .is_ok_and(|real| self.read_dirs.iter().any(|dir| real.starts_with(dir)))
    }

    /// 1つの操作をどう扱うか。`worktree` がなければ（別の端末など）いつも聞く。
    pub fn judge(
        &self,
        tool: &str,
        input: &Value,
        blocked_path: Option<&str>,
        worktree: Option<&Worktree>,
    ) -> Verdict {
        self.judge_run(tool, input, blocked_path, worktree).verdict
    }

    /// [`Self::judge`] と、許すときに代わりに動かす入力（箱に入れたもの）。
    pub(crate) fn judge_run(
        &self,
        tool: &str,
        input: &Value,
        blocked_path: Option<&str>,
        worktree: Option<&Worktree>,
    ) -> Judged {
        let Some(tree) = worktree else {
            return Verdict::ask("作業フォルダを確かめられない").into();
        };
        if blocked_path.is_some_and(|path| !tree.contains(path) && !self.in_read_dirs(path)) {
            return Verdict::ask("作業フォルダの外に触る").into();
        }
        let text = |key: &str| input.get(key).and_then(Value::as_str);
        let verdict = match tool {
            "Bash" => {
                if input.get("dangerouslyDisableSandbox") == Some(&Value::Bool(true)) {
                    return Verdict::ask("囲いの外で実行する").into();
                }
                match text("command") {
                    Some(command) => {
                        // 起動のときに切ってある（[`NO_BACKGROUND`]）。
                        if input.get("run_in_background") == Some(&Value::Bool(true)) {
                            return Verdict::rephrase(
                                "後ろ（`run_in_background`）では動かせない。前で動かす（長いものは `timeout` を延ばす）",
                            )
                            .into();
                        }
                        let (verdict, instead) = self.bash(command, tree);
                        let instead = instead.map(|(command, note)| {
                            let mut input = input.clone();
                            input["command"] = command.into();
                            (input, note)
                        });
                        return Judged { verdict, instead };
                    }
                    None => Verdict::ask("コマンドを読めない"),
                }
            }
            "Read" | "NotebookRead" => match text("file_path").or_else(|| text("notebook_path")) {
                Some(path) if !Path::new(path).is_absolute() => {
                    Verdict::ask("絶対パスでない場所を読む")
                }
                Some(path) if touches_secret(tree, path) => Verdict::ask(SECRET),
                Some(path) if tree.contains(path) || self.in_read_dirs(path) => Verdict::Read,
                _ => Verdict::ask("作業フォルダの外を読む"),
            },
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
                let paths = ["file_path", "notebook_path"].map(text);
                if paths
                    .iter()
                    .flatten()
                    .any(|path| !Path::new(path).is_absolute())
                    || paths == [None, None]
                {
                    return Verdict::ask("絶対パスでない場所に書く").into();
                }
                paths
                    .iter()
                    .flatten()
                    .map(|path| self.tool_write(tree, path))
                    .fold(Verdict::Write, Verdict::and)
            }
            // 子のエージェントの操作も、1つずつ Deck に届く。別の作業フォルダで動かす指定と、権限の
            // モードの指定は、ここでの確かめが当たらなくなるので受けない。
            "Agent" | "Task" => {
                const KNOWN: [&str; 7] = [
                    "effort",
                    "description",
                    "prompt",
                    "subagent_type",
                    "model",
                    "run_in_background",
                    "name",
                ];
                let known = input
                    .as_object()
                    .is_some_and(|map| map.keys().all(|key| KNOWN.contains(&key.as_str())));
                if text("subagent_type").is_some_and(|name| name.contains(':')) {
                    Verdict::rephrase(
                        "プラグインの子のエージェントは設定を確かめられない。`general-purpose` か `Explore` を使う",
                    )
                } else if known && self.agents_move_away(tree) {
                    Verdict::ask("子のエージェントの設定に、別の作業フォルダか権限の指定がある")
                } else if known {
                    Verdict::Read
                } else {
                    Verdict::rephrase(
                        "子のエージェントは、別の作業フォルダ（`isolation`）や権限の指定を付けずに起こす",
                    )
                }
            }
            // 手順を読み込むだけで、中の操作は1つずつ届く。
            "Skill" => Verdict::Read,
            "Grep" => Verdict::rephrase(
                "`Grep` は git が無視しているファイルも読むことがある。Bash の `git grep -n <語>` を使う",
            ),
            "Glob" if text("path").is_some_and(|path| touches_secret(tree, path)) => {
                Verdict::ask(SECRET)
            }
            _ if self.deck_tools.iter().any(|name| name == tool) => Verdict::Read,
            _ => match classify_tool(tool, input, None, worktree) {
                RiskTier::Read => Verdict::Read,
                RiskTier::ReversibleWrite => Verdict::Write,
                RiskTier::Irreversible => Verdict::ask("外に出るか、Deck が知らない道具"),
            },
        };
        verdict.into()
    }

    /// Edit や Write の道具で `path` に書いてよいか。
    fn tool_write(&self, tree: &Worktree, path: &str) -> Verdict {
        let verdict = args::write_or_move(self, tree, path);
        let Some(sandbox) = self.sandbox.as_ref().filter(|_| verdict == Verdict::Write) else {
            return verdict;
        };
        match sandbox.dirt(tree, path, true) {
            Dirt::Clean => verdict,
            Dirt::Scratch => match sandbox.prepare(tree) {
                Ok(()) => verdict,
                Err(why) => Verdict::ask(format!("控えの置き場所を使えない：{why}")),
            },
            Dirt::Dirty => Verdict::rephrase(format!(
                "ビルドの置き場（`target/` など）には書かず、`{SCRATCH}/` に書く"
            )),
        }
    }

    /// 子のエージェントの設定に、別の作業フォルダで動かす指定か、権限のモードの指定があるか。あると、
    /// ここでの確かめが当たらない。調べられなければ `true`。
    fn agents_move_away(&self, tree: &Worktree) -> bool {
        const MAX_FILES: usize = 500;
        // `git worktree add` で作ったフォルダに設定がないと、元の clone のものが使われる。
        let own = tree
            .on_disk(".claude/agents")
            .into_iter()
            .chain(tree.main_clone().map(|root| root.join(".claude/agents")))
            .filter(|dir| dir.is_dir());
        let shared = self.agent_dirs.iter().filter(|dir| dir.is_dir()).cloned();
        let mut dirs: Vec<PathBuf> = own.chain(shared).collect();
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return true;
            };
            for path in entries.flatten().map(|entry| entry.path()) {
                seen += 1;
                if seen > MAX_FILES {
                    return true;
                }
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|end| end == "md")
                    && std::fs::read_to_string(&path).map_or(true, |text| {
                        text.lines().any(|line| {
                            let line = line.trim_start().trim_start_matches(['"', '\'']);
                            line.starts_with("isolation") || line.starts_with("permissionMode")
                        })
                    })
                {
                    return true;
                }
            }
        }
        false
    }

    /// Bash の文の扱い。読み切れない形は言い直させ、つないだものは全部のうち最も重いものにする。
    ///
    /// 許すときに、書かれた文の代わりに動かすもの（箱を差し込んだ文など）があれば、記録に添える一言と返す。
    fn bash(&self, command: &str, tree: &Worktree) -> (Verdict, Option<(String, &'static str)>) {
        let parsed = match shell::parse(command) {
            Ok(parsed) => parsed,
            Err(error) => return (Verdict::rephrase(error), None),
        };
        let Some(sandbox) = &self.sandbox else {
            return (self.commands(&parsed, tree).0, None);
        };
        match boxed::fetches(&parsed) {
            Fetch::None => {}
            Fetch::Mixed => {
                return (
                    Verdict::rephrase(
                        "`cargo fetch --locked` は、作業フォルダの直下で、それだけを実行する",
                    ),
                    None,
                );
            }
            Fetch::Alone => {
                return match sandbox.fetch(tree, self.pr_base.as_deref()) {
                    Ok(text) => (Verdict::Write, Some((text, "依存は merge 先と同じ"))),
                    Err(why) => (
                        Verdict::ask(format!("パッケージを入れるか、依存を変える（{why}）")),
                        None,
                    ),
                };
            }
        }
        // `cd` は今あるフォルダにしか移れないので、控えの置き場所は、使うと分かった時に作る。
        let ready = if command.contains(SCRATCH) {
            sandbox.prepare(tree)
        } else {
            Ok(())
        };
        let (verdict, inserts) = self.commands(&parsed, tree);
        match verdict {
            Verdict::Ask(_) if !inserts.is_empty() => (
                Verdict::rephrase(
                    "ビルドや試験（囲いの中で動く）と、利用者に聞くコマンドは、別々に実行する",
                ),
                None,
            ),
            Verdict::Ask(_) | Verdict::Rephrase(_) => (verdict, None),
            Verdict::Read | Verdict::Write => {
                let text = ready.and_then(|()| match inserts.as_slice() {
                    [] => Ok(None),
                    inserts => sandbox.rewrite(tree, command, &parsed, inserts).map(Some),
                });
                match text {
                    Ok(text) => (verdict, text.map(|text| (text, "OS の囲いの中"))),
                    Err(why) => (Verdict::ask(format!("OS の囲いを使えない：{why}")), None),
                }
            }
        }
    }

    /// 分けたコマンドの扱い。箱に入れるものがあれば、差し込む場所も返す（許せるコマンドの分だけ）。
    fn commands(&self, parsed: &[Simple], tree: &Worktree) -> (Verdict, Vec<Insert>) {
        let mut places = Places {
            tree,
            autonomy: self,
            cwd: PathBuf::new(),
            piped: false,
            fed: false,
            changed: Changed::No,
            touch: Default::default(),
        };
        let mut inserts = Vec::new();
        let mut verdict = Verdict::Read;
        // `cd` は、どこで動くかが決まる「先頭から続く `cd … &&`」だけを受ける。
        let mut leading = true;
        // 今のパイプの前までの変わり方と、今のパイプの中の変わり方。
        let mut before_pipe = Changed::No;
        let mut pipe = Changed::No;
        for (at, simple) in parsed.iter().enumerate() {
            // `<` のファイル（`/dev/null` など）は、道具によっては標準入力とみなさず、フォルダを読む。`<` は
            // パイプより強い。
            let from_file = simple
                .redirects
                .iter()
                .any(|redirect| matches!(redirect, Redirect::In(_)));
            let piped = simple.link == Link::Pipe || simple.redirects.contains(&Redirect::HereDoc);
            places.piped = piped && !from_file;
            places.fed = piped || from_file;
            let is_cd = simple.words[0].text == "cd";
            if is_cd {
                let next = parsed.get(at + 1).map(|next| next.link);
                let plain = leading
                    && simple.env.is_empty()
                    && simple.redirects.is_empty()
                    && simple.words.len() == 2
                    && matches!(next, None | Some(Link::And));
                if !plain {
                    verdict = verdict.and(Verdict::rephrase(
                        "`cd` は文の先頭の `cd <フォルダ> && …` だけ使える（次のコマンドには残らない）",
                    ));
                    return (verdict, inserts);
                }
                match places.enter(&simple.words[1]) {
                    Ok(cwd) => places.cwd = cwd,
                    Err(refused) => return (verdict.and(refused), inserts),
                }
                continue;
            }
            leading = false;
            // リダイレクトの先は、コマンドより先に空になる。パイプでつないだものは同時に動くので、ほかの
            // 全部が先に動いたとみなし、パイプの終わりで合わせる。
            if simple.link != Link::Pipe {
                before_pipe = places.changed.max(pipe);
                pipe = Changed::No;
            }
            places.changed = before_pipe;
            let start = (0..at)
                .rev()
                .take_while(|&i| parsed[i + 1].link == Link::Pipe);
            let end = (at + 1..parsed.len()).take_while(|&i| parsed[i].link == Link::Pipe);
            let beside = start
                .chain(end)
                .map(|other| effect(&places, &parsed[other]))
                .fold(Changed::No, Changed::max);
            pipe = pipe.max(effect(&places, simple));
            places.changed = before_pipe.max(beside).max(redirected(&places, simple));
            let (mut one, own, redirected) = simple_command(&places, simple);
            if let Some(sandbox) = &self.sandbox
                && matches!(one, Verdict::Read | Verdict::Write)
            {
                match sandbox.place(&places, simple, own, redirected) {
                    Ok(None) => {}
                    Ok(Some(word)) => inserts.push(Insert {
                        simple: at,
                        word,
                        cwd: places.cwd.clone(),
                    }),
                    Err(refused) => one = refused,
                }
            }
            verdict = verdict.and(one);
            places.changed = before_pipe;
        }
        (verdict, inserts)
    }
}

/// リダイレクトの書き込みによる変わり方。
fn redirected(places: &Places, simple: &Simple) -> Changed {
    simple
        .redirects
        .iter()
        .map(|redirect| match redirect {
            Redirect::Out(word) if places.changes_ignores(word) => Changed::Moved,
            Redirect::Out(word) if word.text != "/dev/null" => Changed::Files,
            _ => Changed::No,
        })
        .fold(Changed::No, Changed::max)
}

/// コマンドとリダイレクトのあとの変わり方。
fn effect(places: &Places, simple: &Simple) -> Changed {
    redirected(places, simple).max(commands::effect(places, &simple.words))
}

/// 環境変数・コマンド・リダイレクトを合わせた扱いと、コマンドの語・リダイレクトが触った場所。
fn simple_command(places: &Places, simple: &Simple) -> (Verdict, Touch, Touch) {
    places.touch.take();
    let mut verdict = commands::judge(places, &simple.words);
    let own = places.touch.take();
    for (name, value) in &simple.env {
        if !env_ok(name, value) {
            verdict = verdict.and(Verdict::rephrase(format!(
                "環境変数 `{name}` は付けずに実行する"
            )));
        }
    }
    for redirect in &simple.redirects {
        verdict = verdict.and(match redirect {
            Redirect::Out(word) => places.write(word),
            Redirect::In(word) => places.read(word),
            Redirect::HereDoc => Verdict::Read,
        });
    }
    (verdict, own, places.touch.take())
}

/// 動かすプログラムや送り先を変えない環境変数だけ。
fn env_ok(name: &str, value: &str) -> bool {
    const PLAIN: [&str; 14] = [
        "CARGO_BUILD_JOBS",
        "RUST_BACKTRACE",
        "RUST_LOG",
        "RUST_TEST_THREADS",
        "CARGO_TERM_COLOR",
        "CARGO_INCREMENTAL",
        "CI",
        "NO_COLOR",
        "FORCE_COLOR",
        "LANG",
        "LC_ALL",
        "TZ",
        "NODE_ENV",
        "PYTHONDONTWRITEBYTECODE",
    ];
    if ["RUSTFLAGS", "RUSTDOCFLAGS"].contains(&name) {
        return commands::lint_flags_ok(value.split_ascii_whitespace());
    }
    PLAIN.contains(&name)
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.,:=/".contains(c))
        && !value.contains("..")
        && !value.starts_with('/')
}

/// 言い直しを続けて頼む回数の上限。越えたら聞く（Claude Code の auto のモードの上限と同じ数）。
const REPHRASE_IN_A_ROW: u32 = 3;
const REPHRASE_IN_ALL: u32 = 20;

/// 言い直させた回数。同じ所で回り続けないように数える。
#[derive(Debug, Clone, Default)]
pub(crate) struct Rephrases {
    in_a_row: u32,
    in_all: u32,
    /// 今の返答で、もう数えたか。並べて頼んだ道具は、まとめて1回と数える。
    counted: bool,
    /// 近ごろの返答の番号。子のエージェントが並ぶと、いくつかの返答が交互に届く。
    seen: std::collections::VecDeque<String>,
}

/// 決めた扱い（[`crate::machine`] が答えに使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    pub action: TierAction,
    pub risk: RiskTier,
    /// 断るときに Claude に返す文。
    pub message: Option<String>,
    /// 聞くときに、判断待ちに添える理由。
    pub why: Option<String>,
    /// 許すときに、頼まれたものの代わりに動かす入力と、記録に添える一言。
    pub instead: Option<(Value, &'static str)>,
    /// 言い直しの上限で聞くもの。Deck が中身を読めていないので、答えがなくても保留にしない（#841）。
    pub unread: bool,
}

impl Rephrases {
    /// Claude の返答 `id` が届いた。
    pub(crate) fn message(&mut self, id: Option<&str>) {
        const KEEP: usize = 64;
        match id {
            Some(id) if self.seen.iter().any(|seen| seen == id) => {}
            Some(id) => {
                self.counted = false;
                self.seen.push_back(id.into());
                if self.seen.len() > KEEP {
                    self.seen.pop_front();
                }
            }
            None => self.counted = false,
        }
    }

    /// `verdict` から、許す・断る・聞くを決める。`mode` は今の CLI の権限のモードで、毎回聞くモードで
    /// なければ、確かめの前提が違うので許さずに聞く。
    pub(crate) fn decide(&mut self, verdict: Verdict, mode: Option<&str>) -> Decision {
        let risk = verdict.risk();
        let ask = |why: String| Decision {
            action: TierAction::Ask,
            risk,
            message: None,
            why: Some(why),
            instead: None,
            unread: false,
        };
        match verdict {
            Verdict::Read | Verdict::Write if !auto_allowed_in(mode) => {
                ask("Claude Code の権限のモードが変わっている".into())
            }
            Verdict::Read | Verdict::Write => {
                self.in_a_row = 0;
                Decision {
                    action: TierAction::Auto,
                    risk,
                    message: None,
                    why: None,
                    instead: None,
                    unread: false,
                }
            }
            Verdict::Rephrase(how) => {
                if !self.counted
                    && (self.in_a_row >= REPHRASE_IN_A_ROW || self.in_all >= REPHRASE_IN_ALL)
                {
                    self.in_a_row = 0;
                    self.in_all = 0;
                    return Decision {
                        unread: true,
                        ..ask(format!("書き直しが続いた：{how}"))
                    };
                }
                if !std::mem::replace(&mut self.counted, true) {
                    self.in_a_row += 1;
                    self.in_all += 1;
                }
                Decision {
                    action: TierAction::Deny,
                    risk,
                    message: Some(format!(
                        "Deck: この書き方は実行していません。{how}。直した形でもう一度実行してください。"
                    )),
                    why: None,
                    instead: None,
                    unread: false,
                }
            }
            Verdict::Ask(why) => {
                self.in_a_row = 0;
                ask(why)
            }
        }
    }
}

/// この決まりが当たる起動か（作業用で、サービスの PC で動くもの）。
pub(crate) fn applies(spec: &crate::LaunchSpec) -> bool {
    spec.autonomy.is_some() && spec.role == deck_api::SessionRole::Work && spec.remote.is_none()
}

/// 使わせない道具。`Grep` は git が無視しているファイルも読み、選択式の質問は答えを返せず、`EnterWorktree` は確かめる作業フォルダからずれ、計画の
/// モードは毎回聞くモードでなくなり、`Monitor` は別の道からコマンドを動かし、`CronCreate` と
/// `ScheduleWakeup` はあとで動き、`SendMessage` はほかのエージェントへ、`Artifact`・`PushNotification`・
/// `RemoteTrigger`（claude.ai のログインで増える）は外へ送る。`answer_attention` と
/// `adopt_track` は、つながっている Deck の窓口から自分の許可に答えられる（#791）。
const DISALLOWED: [&str; 17] = [
    "Artifact",
    "ArtifactCheck",
    "ArtifactComments",
    "ArtifactData",
    "PushNotification",
    "RemoteTrigger",
    "Grep",
    "Workflow",
    "AskUserQuestion",
    "EnterWorktree",
    "ExitWorktree",
    "EnterPlanMode",
    "ExitPlanMode",
    "Monitor",
    "CronCreate",
    "ScheduleWakeup",
    "SendMessage",
];

/// Claude Code に、いつも Deck へ聞かせる道具。許可の規則（利用者の設定やリポジトリのもの、「以後も
/// 許可」）より先に効く。`Edit` の規則は `Write` の道具には当たらないので、書く道具は1つずつ並べる。
///
/// sandbox の自動許可（`autoAllowBashIfSandboxed`）だけは、引数なしの `Bash` の規則より先に効くので、
/// [`launch_args`] で切る。`Read` は丸ごとは聞かせず、秘密の名前だけを足す（[`secret_rules`]）。丸ごと
/// 聞かせると、Claude Code が自分の一時ファイル（長い出力の控えなど）を読むのまで聞くことになる。
const ASKED: [&str; 7] = [
    "Bash",
    "Edit",
    "Write",
    "NotebookEdit",
    "Agent",
    "WebFetch",
    "WebSearch",
];

/// 会話用のセッションの決まりに足す、読ませないファイル。
const DENIED_READS: [&str; 6] = [
    "Read(~/.aws/**)",
    "Read(~/.kube/**)",
    "Read(~/.netrc)",
    "Read(~/.npmrc)",
    "Read(~/.git-credentials)",
    "Read(~/.cargo/credentials*)",
];

/// 作業セッションの起動の引数のうち、この決まりで変わるところ。`--allowedTools` は渡さない。
pub(crate) fn launch_args(
    spec: &crate::LaunchSpec,
    chat_deny: &[&str],
    disallowed: &[&str],
) -> [(&'static str, String); 3] {
    // `.env.example` などの見本は読ませたいので、`.env.*` は断らずに Deck へ聞かせる（[`secret_rules`]）。
    let deny: Vec<&str> = chat_deny
        .iter()
        .chain(&DENIED_READS)
        .copied()
        .filter(|rule| *rule != "Read(**/.env.*)")
        .collect();
    let ask: Vec<String> = ASKED
        .iter()
        .map(|tool| tool.to_string())
        .chain(secret_rules())
        .collect();
    let mut blocked = DISALLOWED.to_vec();
    blocked.extend(disallowed.iter().filter(|tool| !DISALLOWED.contains(tool)));
    let env: serde_json::Map<String, Value> = [KEEP_CWD_ENV]
        .iter()
        .chain(&NO_BACKGROUND)
        .chain(&CLEARED)
        .map(|(name, value)| (name.to_string(), json!(value)))
        .collect();
    let mut settings = json!({
        "permissions": { "ask": ask, "deny": deny },
        "sandbox": { "autoAllowBashIfSandboxed": false },
        "env": env,
    });
    // Claude Code は、読んだファイルの上のフォルダの `CLAUDE.md` も、聞かずに読む。箱の中のコードが置いた
    // 偽の指示や、外へのリンクを読ませない。
    if let Some(sandbox) = spec.autonomy.as_ref().and_then(|own| own.sandbox.as_ref()) {
        settings["claudeMdExcludes"] = json!(sandbox.excluded_guides(&spec.cwd));
    }
    [
        ("--permission-mode", "default".into()),
        ("--settings", settings.to_string()),
        ("--disallowedTools", blocked.join(",")),
    ]
}

/// 毎回のコマンドを作業フォルダで始めさせる環境変数（前の `cd` を残さない）。Deck は作業フォルダからの
/// 道のりとして確かめるので、残っているとずれる。
pub const KEEP_CWD_ENV: (&str, &str) = ("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR", "1");

/// 後ろで動かす仕組みを切る。前で動かした文も、時間切れになると止まらずに後ろへ回り、次の操作と並んで
/// 動くので、確かめたことが古くなる（`<遅い文> && git add -A` の途中で `.gitignore` を変えるなど）。切ると
/// 時間切れの文は止まるので、ビルドと試験のために、時間の上限を延ばす。
const NO_BACKGROUND: [(&str, &str); 3] = [
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    ("BASH_DEFAULT_TIMEOUT_MS", "600000"),
    ("BASH_MAX_TIMEOUT_MS", "3600000"),
];

/// 空にする環境変数。`CDPATH` は `cd src` の行き先を、`GH_REPO` と `GH_HOST` は `gh` の送り先を、確かめた
/// ものから変える。
const CLEARED: [(&str, &str); 3] = [("CDPATH", ""), ("GH_REPO", ""), ("GH_HOST", "")];

/// 作業セッションに渡す、書き方の案内。言い直しを減らす。セッションごとに変わるもの（ブランチの名前など）は
/// 入れない（起動の設定の記録が、同じ設定でも別のものになる。[`crate::launch_stamp`]）。
pub fn autonomy_guide(autonomy: &WorkAutonomy) -> String {
    let base = autonomy.pr_base.as_deref().map_or_else(
        || "PR の作成はいつも利用者に聞く。".to_string(),
        |base| {
            format!(
                "PR は `gh pr create --draft --base {base} --title '…' --body-file <ファイル>` で作り、本文は\
                 番号を書かずに `gh pr edit --body-file <ファイル>` で直す。"
            )
        },
    );
    let sandbox = if autonomy.has_sandbox() {
        format!(
            "\n- ビルドと試験は OS の囲いの中で動く。書けるのは `target/` などのビルドの置き場と `/tmp`（終わると\
             消える）だけで、通信はできない。依存が足りないと言われたら、`cargo fetch --locked` だけを実行する。\n\
             - `ruff` には、`target/` を含まないフォルダを名前で渡す（`ruff check src`）。\n\
             - コマンドの出力の控えや commit の文のファイルは `{SCRATCH}/` に書く。`target/` のほかの場所には、\
             `>` や Edit で書かない。\n\
             - 囲いの外で動かす必要があるときは、`dangerouslyDisableSandbox` を付けると利用者に聞く。"
        )
    } else {
        String::new()
    };
    let scratch = if autonomy.has_sandbox() {
        "`target/deck-scratch/`"
    } else {
        "`target/` など"
    };
    format!(
        "# コマンドの書き方\n\n\
         この作業では、作業フォルダの中で終わる戻せる操作は、利用者に聞かずに進む。Deck がコマンドを1つずつ\
         読んで決めるので、読める形で書く。\n\n\
         - 値をそのまま書く。変数・`$( )`・`for`・`python3 -c`・`awk`・`xargs` は使わない。`&&`・`|`・`>` は使える。\
         commit の文などの `\"$(cat <<'EOF' … EOF\\n)\"` は使える。\n\
         - `cd` は次のコマンドに残らない。作業フォルダからの道のりで書く。一時ファイルも作業フォルダの中\
         （{scratch}）に置く。\n\
         - ファイルは Edit と Write で直す。探すのは `git grep -n`、ファイルの一覧は `git ls-files`、行を見るのは `sed -n '10,20p'`。\n\
         - cargo には `--locked` を付ける。後ろ（`run_in_background`）では動かせないので、長いビルドと試験は\
         `timeout` を延ばす（60分まで）。\n\
         - push は `git push -u origin <作業ブランチの名前>`（名前は `git branch --show-current`）。develop などを取り込むのは `git merge --no-edit origin/<ブランチ>`。`--amend`・`rebase`・\
         `git checkout -- <ファイル>` は使わない。\n\
         - {base}\n\
         - パッケージの導入、台本のファイルの実行、作業フォルダの外、設定と CI のファイル、コメントの投稿は利用者に\
         聞く。答えがなければ断られるので、その手順は飛ばしてほかを終え、最後の返答に「許可待ち」として書く。\
         あとで許可されたら知らせが届くので、そのとき行う。{sandbox}"
    )
}

#[cfg(test)]
mod tests;
