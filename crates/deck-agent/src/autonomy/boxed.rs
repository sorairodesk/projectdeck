//! 許したコマンドのうち、作業フォルダのコードを動かすもの（ビルド・試験）を、OS の箱の中で動かす（#840、
//! docs/work-autonomy.md）。箱の引数は [`deck_box`] が組み、起こすのは Claude Code のシェル。Deck は、許すと
//! 答えるときに、コマンドの文の決まった場所へ箱の引数を差し込んで返す。
//!
//! - 箱の中では、作業フォルダも読むだけ。書けるのは `target/` などの決めたフォルダだけで、通信はできない。
//! - **箱に入れないものを並べ、ほかは全部入れる**（[`kind`]）。書き忘れは、箱の中で失敗して気づく。
//! - 書けるフォルダは「汚れた場所」。箱の中のコードが、外へのリンクや偽の設定を置ける。箱の外のコマンドが
//!   そこに触るときは、同じ箱に入れるか、書き直させる（[`Sandbox::place`]）。
//! - `target/deck-scratch/` は箱から書けない。出力の控えなど、箱の外で読み書きするファイルを置く。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use deck_box::{BoxSpec, Ends, find_bwrap};

use super::args::{Places, is_also_protected, is_hook};
use super::commands::{READERS, is_version};
use super::shell::{self, Simple, Word};
use super::{Verdict, git};
use crate::Worktree;

/// 書けるフォルダの既定。[`SCRATCH`] を置くので、設定に書かなくても使う。
const TARGET: &str = "target";
/// 箱の外で読み書きするファイルの置き場所。
pub(super) const SCRATCH: &str = "target/deck-scratch";
/// プレビュー（箱の外で動く）が使う場所。
const PREVIEW: &str = "target/deck-preview";

/// 設定に書ける数の上限。
const MAX_DIRS: usize = 16;
const MAX_OUTSIDE: usize = 32;

/// 箱の `/tmp` と `HOME` の大きさの上限。どちらもメモリに置かれる。
const TMP_BYTES: u64 = 2 << 30;
const HOME_BYTES: u64 = 512 << 20;

/// 書けるフォルダや、依存のファイルを調べるときの、項目の数の上限。
const MAX_ENTRIES: usize = 200_000;

/// 箱の決まり（企画ごと）。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// 書けるフォルダ（作業フォルダからの道のり）。
    write: Vec<PathBuf>,
    /// 足して見せるもの（読むだけ）。
    read: Vec<PathBuf>,
    /// 箱に入れずに動かすコマンド（語の並び。書いたとおりの1つだけ）。
    outside: Vec<Vec<String>>,
    /// 見せない場所（Deck の保存先など）。
    hidden: Vec<PathBuf>,
    /// 箱に渡す、起動ごとの環境変数。
    env: Vec<(String, String)>,
    /// 箱を作れないわけ。あれば、箱に入れるはずのコマンドは、毎回聞く。
    broken: Option<String>,
}

/// 起動の記録（[`crate::stamp`]）に入る。起動ごとに変わるものは出さない。
impl std::fmt::Debug for Sandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sandbox")
            .field("write", &self.write)
            .field("read", &self.read)
            .field("outside", &self.outside)
            .finish()
    }
}

/// 場所が、箱の中のコードに汚されうるか。並びは軽い順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Dirt {
    Clean,
    /// [`SCRATCH`] の中。中のファイルは汚されないが、上のフォルダ（`target/`）には設定を置かれうる。
    Scratch,
    Dirty,
}

/// 1つのコマンドが触った場所（[`Places`] が確かめるときに覚える）。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Touch {
    dirty: bool,
    scratch: bool,
    /// 書けるフォルダを含むフォルダを、読む。
    whole: bool,
    /// 書けるフォルダを含むフォルダを、書く・消す・移す。
    moved: bool,
    /// 箱の中では書けない場所に書く。
    clean_write: bool,
}

/// 箱に入れるかの、コマンドの分け方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// ファイルに触らないもの。
    Builtin,
    /// 名前で渡したファイルだけを読み書きする、小さい道具。
    File,
    /// 箱の外で動かす、git・gh・整形など。設定を上のフォルダへ探す。
    Tool,
    /// 作業フォルダのコードを動かすもの。
    Boxed,
}

/// 箱を差し込む場所：`parsed` の何番めの、何番めの語の前か。
#[derive(Debug, Clone)]
pub(super) struct Insert {
    pub simple: usize,
    pub word: usize,
    /// そのコマンドが動く場所（作業フォルダからの道のり）。
    pub cwd: PathBuf,
}

const WHOLE: &str = "ビルドの置き場（`write` に書いたフォルダ）を含むフォルダは、まとめて写す・移すことができない。\
    中のものを1つずつ写すか移す";

impl Sandbox {
    /// `write` は作業フォルダからの道のり、`read` は絶対の道のり、`outside` は1つずつのコマンド。
    pub fn new(write: &[String], read: &[PathBuf], outside: &[String]) -> Result<Self, String> {
        if write.len() > MAX_DIRS || read.len() > MAX_DIRS {
            return Err(format!(
                "sandbox の write と read は {MAX_DIRS} 個までにする"
            ));
        }
        if outside.len() > MAX_OUTSIDE {
            return Err(format!("sandbox の outside は {MAX_OUTSIDE} 個までにする"));
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for dir in write {
            dirs.push(
                writable_name(dir).map_err(|why| format!("sandbox の write の {dir:?}：{why}"))?,
            );
        }
        for (at, dir) in dirs.iter().enumerate() {
            if dirs
                .iter()
                .enumerate()
                .any(|(other, top)| at != other && dir.starts_with(top))
            {
                return Err(format!("sandbox の write の {dir:?} が、ほかと重なる"));
            }
        }
        if let Some(path) = read.iter().find(|path| !path.is_absolute()) {
            return Err(format!(
                "sandbox の read の {path:?} は、絶対の道のりで書く"
            ));
        }
        Ok(Self {
            write: dirs,
            // 余分な `/` を落とす（`BoxSpec` が受けない）。
            read: read
                .iter()
                .map(|path| path.components().collect())
                .collect(),
            outside: super::plain_commands("sandbox の outside", outside)?,
            ..Self::default()
        })
    }

    /// 箱を作れない企画の決まり。箱に入れるはずのコマンドは、`why` を添えて毎回聞く。
    pub fn unusable(why: impl Into<String>) -> Self {
        Self {
            write: vec![TARGET.into()],
            broken: Some(why.into()),
            ..Self::default()
        }
    }

    /// 中も含めて見せない場所を足す。
    pub fn with_hidden(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        // 余分な `/` を落とす（`BoxSpec` が受けない）。
        let tidy = |dir: PathBuf| dir.components().collect::<PathBuf>();
        self.hidden.extend(dirs.into_iter().map(tidy));
        self
    }

    /// 起動ごとの環境変数のうち、箱に渡すもの（worktree ごとのポートとデータベースの名前）。
    pub(super) fn take_env(&mut self, env: &[(String, String)]) {
        const PASSED: [&str; 3] = ["DECK_PORT", "DECK_PORT_COUNT", "DECK_DB_NAME"];
        self.env = env
            .iter()
            .filter(|(name, _)| PASSED.contains(&name.as_str()))
            .cloned()
            .collect();
    }

    /// 箱を作れないわけ。
    pub fn why_unusable(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    /// 使うときと同じ引数で、箱を1つ作ってみる（一時のフォルダを作業フォルダに見立てる）。だめなら、
    /// わけを覚える。
    pub(super) fn try_out(&mut self) {
        if self.broken.is_none() {
            self.broken = self.probe().err();
        }
    }

    fn probe(&self) -> Result<(), String> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |since| since.as_nanos());
        let name = format!("deck-box-probe-{}-{now}", std::process::id());
        // `TMPDIR` は、箱に見せない場所（`/var/tmp` など）のことがある。
        let root = Path::new("/tmp").join(name);
        std::fs::create_dir(&root).map_err(|error| format!("試しのフォルダを作れない：{error}"))?;
        let made = self
            .make_dirs(&root)
            .and_then(|()| self.spec(&Worktree::local(&root), Path::new(""), &[]))
            .and_then(|spec| spec.probe());
        let _ = std::fs::remove_dir_all(&root);
        made
    }

    /// 書けるフォルダと、[`SCRATCH`] を置く `target`。
    fn dirs(&self) -> impl Iterator<Item = &Path> {
        let target = Path::new(TARGET);
        let own = self.write.iter().map(PathBuf::as_path);
        own.chain((!self.write.iter().any(|dir| dir == target)).then_some(target))
    }

    fn in_write(&self, path: &Path) -> bool {
        self.write.iter().any(|dir| path.starts_with(dir))
    }

    /// 作業フォルダからの道のり `path` が、汚れた場所か。`write` なら書く・消す・移すとき。
    fn dirt_at(&self, path: &Path, write: bool) -> Dirt {
        let scratch = Path::new(SCRATCH);
        // 置き場所そのものを消すか移すと、動いている箱が、同じ名前のリンクを置ける。
        if path.starts_with(scratch) && !(write && path == scratch) {
            Dirt::Scratch
        } else if path == scratch
            || path == Path::new(TARGET)
            || path.starts_with(PREVIEW)
            || self.in_write(path)
        {
            Dirt::Dirty
        } else {
            Dirt::Clean
        }
    }

    /// 書いた道のりと、リンクをたどった先の、悪いほう。
    pub(super) fn dirt(&self, tree: &Worktree, path: &str, write: bool) -> Dirt {
        [tree.relative(path), tree.real_relative(path)]
            .iter()
            .flatten()
            .map(|path| self.dirt_at(path, write))
            .max()
            .unwrap_or(Dirt::Clean)
    }

    /// `path` が、書けるフォルダを含むフォルダか。
    fn contains_dirty(&self, tree: &Worktree, path: &str) -> bool {
        let holds = |path: &PathBuf| self.dirs().any(|dir| dir != path && dir.starts_with(path));
        [tree.relative(path), tree.real_relative(path)]
            .iter()
            .flatten()
            .any(holds)
    }

    /// `path` を読む（`write` なら書く・消す）と分かったとき、触った場所を覚える。
    pub(super) fn touch(&self, touch: &mut Touch, tree: &Worktree, path: &str, write: bool) {
        let dirt = self.dirt(tree, path, write);
        touch.dirty |= dirt == Dirt::Dirty;
        touch.scratch |= dirt == Dirt::Scratch;
        let whole = self.contains_dirty(tree, path);
        touch.whole |= whole;
        if write {
            touch.moved |= whole;
            touch.clean_write |= dirt != Dirt::Dirty;
        }
    }

    /// 許せると分かったコマンド `simple` を箱に入れるなら、差し込む語の番号。箱の外でも中でも危ないか
    /// 動かない形は、書き直させる。`own` はコマンドの語、`redirected` はリダイレクトが触った場所。
    pub(super) fn place(
        &self,
        places: &Places,
        simple: &Simple,
        own: Touch,
        redirected: Touch,
    ) -> Result<Option<usize>, Verdict> {
        if redirected.dirty {
            return Err(Verdict::rephrase(format!(
                "ビルドの置き場（`target/` など）には、`>` で書かず `<` で読まない。控えは `{SCRATCH}/` に書き、\
                 読むのは `cat` を使う"
            )));
        }
        let words = &simple.words;
        // `time` はシェルの語なので、箱の外に残す。`timeout` は、箱ごと止めると中が残らないが、
        // 中で止めても同じなので、箱に入れる。
        let word = words.iter().take_while(|word| word.text == "time").count();
        let mut inner = word;
        while let Some(name) = words.get(inner).map(|word| word.text.as_str()) {
            match name {
                "time" => inner += 1,
                "timeout" => inner += 2,
                _ => break,
            }
        }
        let inner = words.get(inner..).unwrap_or_default();
        let Some(name) = inner.first().map(|word| word.text.as_str()) else {
            return Ok(None);
        };
        let here = match places.cwd.to_str() {
            Some("") => Dirt::Clean,
            Some(cwd) => self.dirt(places.tree, cwd, false),
            None => Dirt::Dirty,
        };
        let listed = self
            .listed(places, words)
            .or_else(|| self.listed(places, inner));
        let boxed = match listed.unwrap_or_else(|| kind(inner)) {
            Kind::Builtin => false,
            // 中の書けるフォルダごと写すか移すと、箱の中のコードが置いたものが、汚れていない場所に出てくる。
            Kind::File if own.whole && ["cp", "mv"].contains(&name) => {
                return Err(Verdict::rephrase(WHOLE));
            }
            Kind::File => {
                let dirty = own.dirty
                    || own.moved
                    || here == Dirt::Dirty
                    || self.looks_through(places, inner);
                if dirty && own.clean_write {
                    return Err(Verdict::rephrase(if ["cp", "mv"].contains(&name) {
                        format!(
                            "ビルドの置き場（`target/` など）とほかの場所の間は、`{name}` でなく `cat <元> > <先>` で写す"
                        )
                    } else {
                        format!(
                            "`{name}` は、ビルドの置き場（`target/` など）の中のものと、ほかのものを、分けて実行する"
                        )
                    }));
                }
                dirty
            }
            Kind::Tool => {
                let message = name == "gh" || (name == "git" && git::is(&inner[1..], "commit"));
                if here != Dirt::Clean {
                    return Err(Verdict::rephrase(format!(
                        "`{name}` は、ビルドの置き場（`target/` など）の中でなく、作業フォルダの直下で動かす"
                    )));
                }
                if own.dirty && message {
                    return Err(Verdict::rephrase(format!(
                        "`{name}` に渡すファイルは、`{SCRATCH}/` に書く"
                    )));
                }
                if own.dirty || (own.scratch && !message) {
                    return Err(Verdict::rephrase(format!(
                        "`{name}` は、作業フォルダのソースにだけ使う（`target/` の中のものには使わない）"
                    )));
                }
                // git は、追跡している別のリポジトリ（サブモジュール）の設定に書かれたプログラムを動かす。
                // 書けるフォルダを `git add` させると、箱の中のコードがそれを置ける。
                // リンクのときは、箱を作れない（`prepare`）ので、置かれることもない。
                let made = |dir: &&Path| {
                    places.tree.on_disk(&dir.to_string_lossy()).is_some()
                        && real_dirs(places.tree.root(), dir).is_ok()
                };
                for dir in self.dirs().filter(made) {
                    match hidden_from_git(places.tree, dir) {
                        Ok(()) => {}
                        Err(Exposed::Tracked(why)) => return Err(Verdict::ask(why)),
                        Err(Exposed::Unignored(why)) => {
                            return Err(Verdict::rephrase(format!("先に、{why}")));
                        }
                    }
                }
                let moves_whole = || {
                    let mut given = inner[1..].iter().filter(|word| !word.text.starts_with('-'));
                    // 最後は先。今あるフォルダなら、そこに入れるだけ。
                    given.next_back();
                    given.any(|word| self.holds_dirty(places, &word.text))
                };
                if name == "git" && git::is(&inner[1..], "mv") && moves_whole() {
                    return Err(Verdict::rephrase(WHOLE));
                }
                // 書けるフォルダには、偽の設定（`ruff.toml`）を置ける。`ruff` は git が無視しているフォルダに
                // 入らないのがふつうだが、設定しだいで入る。
                if name == "ruff" && listed.is_none() && own.whole {
                    return Err(Verdict::rephrase(
                        "`ruff` は、ビルドの置き場（`target/` など）を含まないフォルダを名前で書く（`ruff check src`）",
                    ));
                }
                false
            }
            Kind::Boxed => {
                if let [_, flag, module, ..] = inner
                    && name.starts_with("python")
                    && flag.text == "-m"
                    && module.text == "ruff"
                {
                    return Err(Verdict::rephrase(
                        "`python3 -m ruff` でなく、`ruff` と直に書く",
                    ));
                }
                true
            }
        };
        Ok(boxed.then_some(word))
    }

    /// 設定（`outside`・`commands`）に書いたコマンドの分け方。
    fn listed(&self, places: &Places, words: &[Word]) -> Option<Kind> {
        if !places.cwd.as_os_str().is_empty() || places.fed {
            return None;
        }
        let same = |command: &Vec<String>| {
            command.len() == words.len() && command.iter().zip(words).all(|(a, b)| *a == b.text)
        };
        if self.outside.iter().any(same) {
            Some(Kind::Tool)
        } else {
            places.autonomy.lists(words).then_some(Kind::Boxed)
        }
    }

    /// 今いる場所からの道のり `path` が、書けるフォルダを含むフォルダか。
    fn holds_dirty(&self, places: &Places, path: &str) -> bool {
        let path = places.resolve(path);
        let path = if path.is_empty() { "." } else { &path };
        self.contains_dirty(places.tree, path)
    }

    /// `ls -R .` のように、書けるフォルダを含む場所の中までたどるか。
    fn looks_through(&self, places: &Places, words: &[Word]) -> bool {
        let (name, rest) = (words[0].text.as_str(), &words[1..]);
        let deep = match name {
            "find" | "tree" | "du" => true,
            "ls" => rest.iter().any(|word| {
                word.text == "--recursive"
                    || (word.text.starts_with('-')
                        && !word.text.starts_with("--")
                        && word.text.contains('R'))
            }),
            _ => false,
        };
        // 旗の値（`-name '*.rs'`・`-L 2`）は、場所ではない。
        let end = match name {
            "find" => rest.iter().position(|word| word.text.starts_with('-')),
            _ => None,
        };
        let mut given = Vec::new();
        let mut words = rest[..end.unwrap_or(rest.len())].iter();
        while let Some(word) = words.next() {
            match word.text.as_str() {
                "-L" | "-P" | "-I" | "-d" | "--max-depth" if name != "ls" => {
                    words.next();
                }
                text if text.starts_with('-') => {}
                _ => given.push(word),
            }
        }
        let here = given.is_empty();
        let holds = |path: &str| self.holds_dirty(places, path);
        // `*` で当たるものは、1つ上のフォルダで見る（広いほうに倒す）。
        deep && ((here && holds("."))
            || given.iter().any(|word| {
                holds(&word.text)
                    || (word.glob && holds(word.text.rsplit_once('/').map_or(".", |(dir, _)| dir)))
            }))
    }

    /// 書けるフォルダを確かめ、なければ作る。1つでも使えなければ、わけを返す。
    pub(super) fn prepare(&self, tree: &Worktree) -> Result<(), String> {
        if let Some(why) = &self.broken {
            return Err(why.clone());
        }
        if !tree.on_this_machine() {
            return Ok(());
        }
        for dir in self.dirs() {
            let name = dir.display();
            real_dirs(tree.root(), dir)?;
            hidden_from_git(tree, dir).map_err(Exposed::into_why)?;
            if is_hook(tree, dir) {
                return Err(format!("`{name}/` に git のフックがある"));
            }
            // `cargo` は `target` の中どうしでハードリンクを作るので、`target` では見ない。
            if dir != Path::new(TARGET) {
                own_content(&tree.root().join(dir))?;
            }
        }
        self.make_dirs(tree.root())?;
        // まだなかったフォルダは、できてからでないと、無視のしかたを確かめきれない。
        self.dirs()
            .try_for_each(|dir| hidden_from_git(tree, dir))
            .map_err(Exposed::into_why)
    }

    fn make_dirs(&self, root: &Path) -> Result<(), String> {
        for dir in self.dirs().chain([Path::new(SCRATCH), Path::new(PREVIEW)]) {
            real_dirs(root, dir)?;
            std::fs::create_dir_all(root.join(dir))
                .map_err(|error| format!("`{}/` を作れない：{error}", dir.display()))?;
        }
        Ok(())
    }

    /// 箱1つ。`env` は、コマンドの前に付いた環境変数。
    fn spec(
        &self,
        tree: &Worktree,
        cwd: &Path,
        env: &[(String, String)],
    ) -> Result<BoxSpec, String> {
        // `BoxSpec` は、余分な `/` や `.` のある道のりを受けない。
        let tidy = |path: PathBuf| path.components().collect::<PathBuf>();
        let root = &tidy(tree.root().into());
        let real = root
            .canonicalize()
            .map_err(|error| format!("作業フォルダを開けない：{error}"))?;
        let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let place = |name: &str| variable(name).map(|value| tidy(value.into()));
        let home = place("HOME").unwrap_or_else(|| "/tmp/home".into());

        let mut spec = BoxSpec::new(find_bwrap()?, tidy(root.join(cwd)), Ends::WithParent)
            .system()
            .empty("/tmp", TMP_BYTES)
            .read_at(&real, root)
            .hide_root(&home);
        if home != Path::new("/tmp") {
            spec = spec.empty(&home, HOME_BYTES);
        }
        for dir in &self.write {
            spec = spec.write_at(real.join(dir), root.join(dir));
        }
        for dir in [SCRATCH, PREVIEW] {
            if self.in_write(Path::new(dir)) {
                spec = spec.read_at(real.join(dir), root.join(dir));
            }
        }
        // ビルドや試験が `git` を呼ぶため。フックや設定は書けない。
        if let Some(git) = tree.shared_git_dir() {
            let same = git.canonicalize().map_err(|error| error.to_string())?;
            if same != git {
                spec = spec.read_at(&same, &git);
            }
            spec = spec.read(same);
        }

        let mut path: Vec<OsString> = Vec::new();
        // 見せるのは実際の場所、箱の中の名前は元のまま（`~/.cargo` などがリンクの PC がある）。
        let show = |spec: BoxSpec, path: &Path| match path.canonicalize() {
            Ok(real) => spec.read_at(real, path),
            Err(_) => spec,
        };
        let cargo = tidy(cargo_home(&home));
        if !cargo.starts_with(&home) {
            spec = spec.empty(&cargo, HOME_BYTES);
        }
        for name in ["bin", "registry", "git"] {
            spec = show(spec, &cargo.join(name));
        }
        // `credentials.toml` は見せない。設定にも鍵を書けるので、あれば見せない。
        for name in ["config.toml", "config"] {
            let file = cargo.join(name);
            if std::fs::read_to_string(&file).is_ok_and(|text| !text.contains("token")) {
                spec = show(spec, &file);
            }
        }
        path.push(cargo.join("bin").into());
        let rustup = place("RUSTUP_HOME").unwrap_or_else(|| home.join(".rustup"));
        spec = show(spec, &rustup);
        for extra in &self.read {
            let real = extra
                .canonicalize()
                .map_err(|_| format!("sandbox の read の {} がない", extra.display()))?;
            if real.join("bin").is_dir() {
                path.push(extra.join("bin").into());
            }
            spec = spec.read_at(real, extra);
        }
        for name in KEYS {
            spec = spec.hide_tree(home.join(name));
        }
        // `/usr` の中の `CARGO_HOME` は、空のフォルダを重ねて隠してある。
        if !cargo.starts_with("/usr") {
            for name in ["credentials", "credentials.toml"] {
                spec = spec.hide_tree(cargo.join(name));
            }
        }
        // 作業フォルダや元の clone を中に置く設定では、中の名指しは見せる。
        let shared = tree.shared_git_dir();
        let shown = |dir: &Path| {
            [Some(real.as_path()), Some(root), shared.as_deref()]
                .iter()
                .flatten()
                .any(|path| path.starts_with(dir))
        };
        for dir in &self.hidden {
            spec = if shown(dir) {
                spec.hide_root(dir)
            } else {
                spec.hide_tree(dir)
            };
        }

        path.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(OsString::from));
        let path = std::env::join_paths(path).map_err(|error| error.to_string())?;
        spec = spec
            .env("PATH", path)
            .env("HOME", &home)
            .env("TMPDIR", "/tmp")
            .env("LANG", variable("LANG").unwrap_or_else(|| "C.UTF-8".into()))
            .env("CARGO_HOME", &cargo)
            .env("RUSTUP_HOME", &rustup)
            // 足りない依存を、通信のやり直しを待たずに言わせる。
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TERM_COLOR", "never")
            // ソースの隣に `__pycache__` は書けない。
            .env("PYTHONDONTWRITEBYTECODE", "1")
            // 箱の中では動かない試験（別の利用者に替わる・箱を作る）が、飛ばす印に使う。
            .env("DECK_SANDBOX", "1");
        if let Some(ci) = variable("CI") {
            spec = spec.env("CI", ci);
        }
        for (name, value) in self.env.iter().chain(env) {
            spec = spec.env(name, value);
        }
        Ok(spec)
    }

    /// `command` の決めた場所に箱を差し込んだ文。元の文字は変えない。
    pub(super) fn rewrite(
        &self,
        tree: &Worktree,
        command: &str,
        parsed: &[Simple],
        inserts: &[Insert],
    ) -> Result<String, String> {
        self.prepare(tree)?;
        let mut prefixes = Vec::new();
        for insert in inserts {
            let prefix = self
                .spec(tree, &insert.cwd, &parsed[insert.simple].env)?
                .prefix()
                .map_err(|refusal| refusal.to_string())?;
            let words: Result<Vec<String>, _> =
                prefix.into_iter().map(|word| word.into_string()).collect();
            prefixes.push(words.map_err(|_| "箱の引数に、文字にできない名前がある")?);
        }
        splice(command, parsed, inserts, &prefixes)
    }

    /// Claude Code に読ませない指示のファイルの場所（`claudeMdExcludes`）。箱の中のコードが置けるため。
    pub(super) fn excluded_guides(&self, cwd: &Path) -> Vec<String> {
        let mut roots = vec![cwd.to_path_buf()];
        roots.extend(cwd.canonicalize().ok().filter(|real| real != cwd));
        roots
            .iter()
            .flat_map(|root| self.dirs().map(move |dir| root.join(dir)))
            .map(|dir| format!("{}/**", dir.display()))
            .collect()
    }

    /// 起動する作業フォルダ `cwd` で、[`Self::excluded_guides`] が効かないなら、箱を使わせない。
    pub(super) fn check_cwd(&mut self, cwd: &Path) {
        let odd = |path: &Path| {
            path.to_str()
                .is_none_or(|text| text.contains(['*', '?', '[', ']', '(', ')', '{', '}', '!']))
        };
        if self.broken.is_none() && (odd(cwd) || cwd.canonicalize().is_ok_and(|real| odd(&real))) {
            self.broken = Some("作業フォルダの道のりに、`*` や `( )` などの文字がある".into());
        }
    }
}

/// 鍵や、ほかのエージェントの設定の置き場所（`HOME` の中）。
const KEYS: [&str; 16] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".claude",
    ".claude.json",
    ".codex",
    ".gemini",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".config/gh",
    ".config/gcloud",
];

fn cargo_home(home: &Path) -> PathBuf {
    std::env::var_os("CARGO_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| home.join(".cargo"), PathBuf::from)
}

/// `CARGO_HOME` の設定のうち、箱の中でだけビルドが落ちるもとになる欄。
pub fn odd_cargo_settings() -> Vec<String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let text = std::fs::read_to_string(cargo_home(&home).join("config.toml")).unwrap_or_default();
    ["target-dir", "build-dir", "rustc-wrapper", "linker"]
        .iter()
        .filter(|name| {
            text.lines().any(|line| {
                line.trim_start()
                    .strip_prefix(**name)
                    .is_some_and(|rest| rest.trim_start().starts_with('='))
            })
        })
        .map(|name| name.to_string())
        .collect()
}

/// 箱に入れるかの分け方（設定に書いたものを除く）。知らないものは入れる。
pub(super) fn kind(words: &[Word]) -> Kind {
    let Some((first, rest)) = words.split_first() else {
        return Kind::Boxed;
    };
    let name = first.text.as_str();
    let sub = rest.first().map(|word| word.text.as_str());
    match name {
        "command" | "set" | ":" | "true" | "false" | "pwd" | "echo" | "printf" | "basename"
        | "dirname" | "which" | "uname" | "nproc" | "id" | "whoami" | "exit" | "sleep" | "date"
        | "hostname" | "tty" | "seq" | "tr" => Kind::Builtin,
        "jq" | "rg" if is_version(words) => Kind::Builtin,
        "test" | "find" | "grep" | "egrep" | "fgrep" | "rg" | "sed" | "jq" | "uniq" | "mkdir"
        | "touch" | "rmdir" | "tee" | "rm" | "cp" | "mv" | "chmod" => Kind::File,
        "git" | "gh" => Kind::Tool,
        "cargo" if sub == Some("fmt") => Kind::Tool,
        "rustfmt" | "ruff" if !is_version(words) => Kind::Tool,
        // `-I` は、今いる場所のファイルを読み込まない。
        "python3" | "python"
            if sub == Some("-I")
                && rest.get(1).is_some_and(|word| word.text == "-m")
                && rest.get(2).is_some_and(|word| word.text == "py_compile") =>
        {
            Kind::Tool
        }
        _ if READERS.iter().any(|(reader, _)| *reader == name) => Kind::File,
        _ => Kind::Boxed,
    }
}

/// 設定に書いた書けるフォルダの名前。
fn writable_name(text: &str) -> Result<PathBuf, &'static str> {
    const STORES: [&str; 4] = ["node_modules", ".venv", "venv", "vendor"];
    const CACHES: [&str; 3] = [".cache", ".vite", ".vite-temp"];
    let path = Path::new(text);
    let parts: Vec<&str> = path
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<_>>()
        .ok_or("作業フォルダからの道のりで、`..` を使わずに書く")?;
    if parts.is_empty() || text.contains(['*', '?', '[', ']', '{', '}', '(', ')', '!', '\n']) {
        return Err("フォルダの名前を、`*` などを使わずに書く");
    }
    let path: PathBuf = parts.iter().collect();
    // `config` などのファイルの名前でも守るものがあるので、中のものとしても見る。
    if [path.clone(), path.join("x")]
        .iter()
        .any(|path| crate::is_protected(path) || is_also_protected(path))
    {
        return Err("設定や、あとで動くものの置き場所は、書けるようにできない");
    }
    let store = parts
        .iter()
        .position(|name| STORES.contains(name) || name.starts_with(".pnp"));
    if let Some(at) = store
        && !(parts[at] == "node_modules"
            && parts.get(at + 1).is_some_and(|name| CACHES.contains(name)))
    {
        return Err(
            "依存の置き場所は、ほかと中身を共有していることがあるので、書けるようにできない",
        );
    }
    // 箱の外で動く `ruff` が、控えを書く。
    if parts.contains(&".ruff_cache") {
        return Err("囲いの外で動く道具が書く場所なので、書けるようにできない");
    }
    if path != Path::new(TARGET) && [SCRATCH, PREVIEW].iter().any(|own| path.starts_with(own)) {
        return Err("Deck が使う場所なので、書けるようにできない");
    }
    Ok(path)
}

/// 書けるフォルダの中のものが、git に見えるわけ。
enum Exposed {
    /// 中のものを、もう git に入れている（別のリポジトリも）。
    Tracked(String),
    /// フォルダごとは無視していない。
    Unignored(String),
}

impl Exposed {
    fn into_why(self) -> String {
        match self {
            Self::Tracked(why) | Self::Unignored(why) => why,
        }
    }
}

/// 書けるフォルダ `dir` の中のものを、git が1つも見ないか。
fn hidden_from_git(tree: &Worktree, dir: &Path) -> Result<(), Exposed> {
    let name = dir.to_string_lossy();
    if tree
        .git(&["ls-files", "-z", "--", &name])
        .is_none_or(|files| !files.is_empty())
    {
        return Err(Exposed::Tracked(format!(
            "`{name}/` の中に、git に入れたものがある"
        )));
    }
    // `target/*` と書いた無視では足りない。箱の中のコードが、`target/.gitignore` で打ち消せる。今あるフォルダ
    // なら、`/` を付けずに聞くと、フォルダごとの無視だけが当たる。まだないフォルダは、`/` を付けないと
    // `target/` と書いた無視に当たらない。
    let ignored = if tree.on_disk(&name).is_some() {
        tree.ignores(&name)
    } else {
        tree.ignores(&format!("{name}/"))
    };
    if ignored {
        Ok(())
    } else {
        Err(Exposed::Unignored(format!(
            "`.gitignore` に `{name}/` と書いて、フォルダごと無視する"
        )))
    }
}

/// `root` から `dir` までの、今あるフォルダが、どれもリンクでない本物のフォルダか。
fn real_dirs(root: &Path, dir: &Path) -> Result<(), String> {
    let mut at = root.to_path_buf();
    for part in dir {
        at.push(part);
        match at.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            _ => {
                return Err(format!(
                    "`{}` が、リンクでないフォルダになっていない",
                    dir.display()
                ));
            }
        }
    }
    Ok(())
}

/// `dir` の中に、ほかの場所と中身を共有するファイル（ハードリンク）がないか。
fn own_content(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    walk(dir, &mut |path, meta| {
        if meta.is_file() && meta.nlink() > 1 {
            return Err(format!(
                "`{}` が、ほかの場所と中身を共有している（ハードリンク）",
                path.display()
            ));
        }
        Ok(true)
    })
}

/// `dir` の中を、リンクをたどらずに見て回る。`visit` が `false` を返したフォルダには入らない。
fn walk(
    dir: &Path,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata) -> Result<bool, String>,
) -> Result<(), String> {
    let mut dirs = vec![dir.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        let unreadable = |_| format!("`{}` の中を調べられない", dir.display());
        let entries = match std::fs::read_dir(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            entries => entries.map_err(unreadable)?,
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_ENTRIES {
                return Err("ファイルが多すぎて調べられない".into());
            }
            let path = entry.map_err(unreadable)?.path();
            let meta = path.symlink_metadata().map_err(unreadable)?;
            if visit(&path, &meta)? && meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}

/// `command` の決めた場所に、語の並び `prefixes`（`inserts` と同じ順）を差し込む。
fn splice(
    command: &str,
    parsed: &[Simple],
    inserts: &[Insert],
    prefixes: &[Vec<String>],
) -> Result<String, String> {
    let mut text: Vec<char> = command.chars().collect();
    let mut expected = parsed.to_vec();
    for (insert, prefix) in inserts.iter().zip(prefixes).rev() {
        let quoted: String = prefix.iter().map(|word| quote(word) + " ").collect();
        let at = parsed[insert.simple].starts[insert.word];
        text.splice(at..at, quoted.chars());
        let words = prefix.iter().map(|word| super::args::plain(word));
        expected[insert.simple]
            .words
            .splice(insert.word..insert.word, words);
    }
    let text: String = text.into_iter().collect();
    // 差し込んだ語のほかは、元と同じに読めるか。
    let read = shell::parse_any_length(&text).map_err(|error| format!("差し込めない：{error}"))?;
    let word = |a: &Word, b: &Word| a.text == b.text && a.glob == b.glob;
    let same = read.len() == expected.len()
        && read.iter().zip(&expected).all(|(a, b)| {
            a.link == b.link
                && a.env == b.env
                && a.redirects == b.redirects
                && a.words.len() == b.words.len()
                && a.words.iter().zip(&b.words).all(|(a, b)| word(a, b))
        });
    if same {
        Ok(text)
    } else {
        Err("箱を差し込むと、文の読み方が変わる".into())
    }
}

/// シェルの語1つにする。`'` は、二重引用符で挟む。
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-:,+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', r#"'"'"'"#))
}

/// 文の中の `cargo fetch --locked`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetch {
    None,
    /// それだけの文。
    Alone,
    /// ほかのものと一緒にある。
    Mixed,
}

pub(super) fn fetches(parsed: &[Simple]) -> Fetch {
    let is_fetch = |simple: &Simple| {
        let words = simple.words.iter().map(|word| word.text.as_str());
        words.eq(["cargo", "fetch", "--locked"])
    };
    match parsed {
        [only] if is_fetch(only) && only.env.is_empty() && only.redirects.is_empty() => {
            Fetch::Alone
        }
        _ if parsed.iter().any(is_fetch) => Fetch::Mixed,
        _ => Fetch::None,
    }
}

impl Sandbox {
    /// 箱の外で、聞かずに `cargo fetch --locked` を動かしてよければ、動かす文を返す。
    ///
    /// 箱の中では通信できないので、develop を取り込んで増えた依存を、これで取る。`cargo` は、`Cargo.lock`
    /// と合うかを見るより先に `Cargo.toml` の依存を解き、書いてある宛先へつながる。だから、依存を決める
    /// ファイルが merge 先 `base` のものと全部同じときだけ許す。
    pub(super) fn fetch(&self, tree: &Worktree, base: Option<&str>) -> Result<String, String> {
        const DIFFERS: &str = "依存を決めるファイルが、merge 先と同じでない";
        let base = base.ok_or("merge 先が決まっていないので、依存を取ってよいか分からない")?;
        self.prepare(tree)?;
        if tree.has_outside_above(&["Cargo.toml"]) {
            return Err("作業フォルダの上のフォルダに、別の `Cargo.toml` がある".into());
        }
        let remote = format!("refs/remotes/origin/{base}");
        let commit = |args: &[&str]| -> Option<String> {
            let text = tree.git(args)?;
            let id = text.trim();
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit())).then(|| id.to_string())
        };
        // 衝突を直している途中は、まだ commit していない取り込みの相手とも比べる。
        let merging =
            commit(&["rev-parse", "--quiet", "--verify", "MERGE_HEAD^{commit}"]).filter(|id| {
                tree.git(&["merge-base", "--is-ancestor", id, &remote])
                    .is_some()
            });
        let bases = [commit(&["merge-base", "HEAD", &remote]), merging];
        // `members = ["*"]` の企画では、書けるフォルダそのものが crate になりうる。
        let made = |dir: &&Path| tree.root().join(dir).join("Cargo.toml").exists();
        if let Some(dir) = self.dirs().find(made) {
            return Err(format!("`{}/` に `Cargo.toml` がある", dir.display()));
        }
        let own = self.dependency_files(tree)?;
        // 中身が merge 先と同じでも、作業フォルダのほかのファイルを指していれば、その先は替えられる。
        for (name, _) in &own {
            let words: &[&str] = match Path::new(name).file_name().and_then(|name| name.to_str()) {
                Some("rust-toolchain" | "rust-toolchain.toml") => &["path"],
                Some("config" | "config.toml") => &["include", "rustc", "credential"],
                _ => continue,
            };
            let text = std::fs::read_to_string(tree.root().join(name)).unwrap_or_default();
            if let Some(word) = words.iter().find(|word| text.contains(**word)) {
                return Err(format!(
                    "`{name}` に、ほかのプログラムやファイルを指す欄（{word}）がある"
                ));
            }
        }
        let same = bases
            .iter()
            .flatten()
            .any(|id| committed(tree, id).is_some_and(|files| files == own));
        if !same {
            return Err(DIFFERS.into());
        }
        // `cargo` は、`target` に自分の控えを書く。箱の中のコードがそれをリンクに替えていると、外に書く。
        let place = quote(&tree.root().join(SCRATCH).join("fetch").to_string_lossy());
        Ok(format!(
            "CARGO_TARGET_DIR={place} CARGO_BUILD_BUILD_DIR={place} cargo fetch --locked"
        ))
    }

    /// 作業フォルダの、依存を決めるファイルと、ファイルのほかへのリンク（名前の順）。書けるフォルダの中は、
    /// 直下で動かす `cargo` が読まないので見ない。
    fn dependency_files(&self, tree: &Worktree) -> Result<Vec<(String, String)>, String> {
        let root = tree.root();
        let mut files = Vec::new();
        let mut links = Vec::new();
        walk(root, &mut |path, meta| {
            let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
            let name = relative
                .to_str()
                .ok_or("名前を文字にできないファイルがある")?
                .to_string();
            if meta.is_dir() {
                return Ok(relative != Path::new(".git") && !self.dirs().any(|dir| dir == relative));
            }
            if meta.is_symlink() {
                // リンクの先のフォルダにも `Cargo.toml` があるかもしれない。先がまだないものは、あとで
                // フォルダになりうる。
                if decides_dependencies(relative) || !path.is_file() {
                    let inside = tree
                        .real_relative(&name)
                        .is_some_and(|real| self.dirt_at(&real, false) == Dirt::Clean);
                    if !inside {
                        return Err(format!("`{name}` が、作業フォルダのソースの外へのリンク"));
                    }
                    let target = path.read_link().map_err(|error| error.to_string())?;
                    links.push((name, format!("link {}", target.display())));
                }
            } else if decides_dependencies(relative) {
                if !meta.is_file() {
                    return Err(format!("`{name}` が、ふつうのファイルでない"));
                }
                files.push(name);
            }
            Ok(true)
        })?;
        let ids = match files.as_slice() {
            [] => String::new(),
            files => {
                let names: Vec<&str> = files.iter().map(String::as_str).collect();
                tree.git(&[&["hash-object", "--no-filters", "--"][..], &names].concat())
                    .ok_or("依存を決めるファイルを読めない")?
            }
        };
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != files.len() {
            return Err("依存を決めるファイルを読めない".into());
        }
        let mut all: Vec<(String, String)> = files
            .into_iter()
            .zip(ids.iter().map(|id| id.to_string()))
            .chain(links)
            .collect();
        all.sort();
        Ok(all)
    }
}

/// `cargo` が、依存と、呼ぶ道具を決めるのに読むファイルか。
fn decides_dependencies(path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| dir.iter().any(|name| name == ".cargo"))
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                [
                    ".cargo",
                    "Cargo.toml",
                    "Cargo.lock",
                    "rust-toolchain",
                    "rust-toolchain.toml",
                ]
                .contains(&name)
            })
}

/// commit `id` の、依存を決めるファイルと、ファイルのほかへのリンク（[`Sandbox::dependency_files`] と同じ形）。
fn committed(tree: &Worktree, id: &str) -> Option<Vec<(String, String)>> {
    let list = tree.git(&["ls-tree", "-r", "-z", "--full-tree", id])?;
    let mut all = Vec::new();
    for entry in list.split_terminator('\0') {
        let (kind, name) = entry.split_once('\t')?;
        let mut kind = kind.split(' ');
        let (mode, _, blob) = (kind.next()?, kind.next()?, kind.next()?);
        if mode == "120000" {
            // 先が何かは、今の作業フォルダで見る（リンクがなくなっていれば、向こうにもないので合わない）。
            if decides_dependencies(Path::new(name)) || !tree.root().join(name).is_file() {
                let target = tree.git(&["cat-file", "blob", blob])?;
                all.push((name.to_string(), format!("link {target}")));
            }
        } else if decides_dependencies(Path::new(name)) {
            all.push((name.to_string(), blob.to_string()));
        }
    }
    all.sort();
    Some(all)
}

#[cfg(test)]
mod tests;
