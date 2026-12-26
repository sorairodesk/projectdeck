//! プログラムを閉じ込める箱（Linux の `bwrap`、bubblewrap）の引数を組む。
//!
//! 見せるものを1つずつ並べ、並べていないものは見えない。通信・プロセス・IPC は、いつも PC と分ける。
//! 使うのは2つ：作業のビルドと試験（#840）と、Codex の会話（#90）。
//!
//! この crate は引数を組むだけで、[`BoxSpec::probe`] のほかはプロセスを起こさない。使う側は、
//! [`BoxSpec::prefix`] の後ろに、動かすプログラムと引数を続ける。
//!
//! 引数は `bwrap` の約束どおり、前から順に効く。親のフォルダを先、中のフォルダを後に並べるので、書ける
//! フォルダの中の「読むだけ」は、渡した順によらず効く。

mod refuse;
mod system;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub use refuse::Refusal;
pub use system::find_bwrap;

/// 箱の `/dev/shm` の大きさの上限。上限がないと、PC のメモリの半分まで書ける。
const SHM_BYTES: u64 = 256 * 1024 * 1024;

/// 見せるもの1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// PC の `host` を見せる。
    Show { host: PathBuf, write: bool },
    /// 箱だけの空のフォルダ（メモリに置く）。大きさの上限つき。
    Empty { max_bytes: u64 },
    /// 箱の中だけのリンク（`/bin` → `usr/bin` など）。
    Link { target: PathBuf },
}

/// 見せてはいけない場所。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Hidden {
    /// そのものと、それを含むフォルダ。中のものは、名前を挙げれば見せてよい。
    Root(PathBuf),
    /// 中も含めて全部。
    Tree(PathBuf),
}

/// 箱の中の全部が終わる時。どちらかを必ず選ぶ。
///
/// どちらも付けないと、動かしたプログラムが終わった後も、残したプロセスがある限り箱が残る（`bwrap` が
/// 1番になり、子が1つもなくなるまで待つため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    /// 動かしたプログラムが終わった時か、起こした側が終わった時（`--die-with-parent`）。1番は `bwrap` が
    /// 引き受け、終わった孤児を片付ける。
    ///
    /// 「起こした側」は、プロセスでなく**スレッド**（`PR_SET_PDEATHSIG` の決まり）。先に片付くスレッドから
    /// 起こすと、動いている途中で終わる。
    WithParent,
    /// 動かしたプログラムが終わった時だけ（`--as-pid-1`）。プログラムが箱の1番になるので、孤児の片付けと、
    /// 起こした側が終わったのに気づくのは、プログラムの仕事になる。
    WithProgram,
}

/// 箱1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxSpec {
    bwrap: PathBuf,
    ends: Ends,
    cwd: PathBuf,
    /// 箱の中の場所 → 見せるもの。
    entries: Vec<(PathBuf, Entry)>,
    env: Vec<(OsString, OsString)>,
    hidden: Vec<Hidden>,
    nested: bool,
}

impl BoxSpec {
    /// 何も見えない箱。`bwrap` は [`find_bwrap`] で見つけたもの、`cwd` は箱の中で始める場所。
    ///
    /// `PATH` から探した名前（`bwrap`）は受けない。書ける場所に置いた偽物が動くため。
    pub fn new(bwrap: impl Into<PathBuf>, cwd: impl Into<PathBuf>, ends: Ends) -> Self {
        Self {
            bwrap: bwrap.into(),
            ends,
            cwd: cwd.into(),
            entries: Vec::new(),
            env: Vec::new(),
            hidden: Vec::new(),
            nested: false,
        }
    }

    /// `path` を、PC と同じ場所に、読むだけで見せる。
    pub fn read(self, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        self.read_at(path.clone(), path)
    }

    /// `path` を、PC と同じ場所に、書けるように見せる。
    pub fn write(self, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        self.write_at(path.clone(), path)
    }

    /// PC の `host` を、箱の中の `inside` に、読むだけで見せる。`host` はリンクを通らない実際の場所
    /// （`canonicalize` したもの）にする。リンクの先は、確かめた後に替えられるため。
    pub fn read_at(mut self, host: impl Into<PathBuf>, inside: impl Into<PathBuf>) -> Self {
        let host = host.into();
        self.entries
            .push((inside.into(), Entry::Show { host, write: false }));
        self
    }

    /// PC の `host` を、箱の中の `inside` に、書けるように見せる（[`Self::read_at`] と同じ決まり）。
    pub fn write_at(mut self, host: impl Into<PathBuf>, inside: impl Into<PathBuf>) -> Self {
        let host = host.into();
        self.entries
            .push((inside.into(), Entry::Show { host, write: true }));
        self
    }

    /// 箱だけの、空の書けるフォルダ（`/tmp` や `HOME`）。中身はメモリに置かれ、箱が終わると消える。
    pub fn empty(mut self, inside: impl Into<PathBuf>, max_bytes: u64) -> Self {
        self.entries
            .push((inside.into(), Entry::Empty { max_bytes }));
        self
    }

    /// 環境変数を足す。PC の環境は1つも渡らない（`--clearenv`）。同じ名前は、後に足したものが勝つ。
    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// `path` そのものと、それを含むフォルダを見せない（本人のホーム、作業フォルダの置き場所など）。中の
    /// ものは、名前を挙げれば見せてよい。
    pub fn hide_root(mut self, path: impl Into<PathBuf>) -> Self {
        self.hidden.push(Hidden::Root(path.into()));
        self
    }

    /// `path` の中も含めて見せない（鍵の置き場所、Deck の保存先など）。
    pub fn hide_tree(mut self, path: impl Into<PathBuf>) -> Self {
        self.hidden.push(Hidden::Tree(path.into()));
        self
    }

    /// 箱の中で、もう1つ箱を作れるようにする。付けなければ、新しい利用者の名前空間を作れない。
    pub fn nested(mut self) -> Self {
        self.nested = true;
        self
    }

    /// `bwrap` の場所から `--` までの、起こすときの引数の列。見せてはいけないものが1つでもあれば断る。
    ///
    /// 見せるものの種類（リンク・ソケットなど）は、呼んだ時の PC の様子で確かめる。
    pub fn prefix(&self) -> Result<Vec<OsString>, Refusal> {
        refuse::check(self)?;
        let mut args = Args(vec![self.bwrap.clone().into()]);
        args.flag("--unshare-all");
        // `--unshare-all` は、利用者の名前空間を「できれば」分ける。できないときに、分けないまま続けさせない。
        args.flag("--unshare-user");
        if !self.nested {
            args.flag("--disable-userns");
        }
        args.flag(match self.ends {
            Ends::WithParent => "--die-with-parent",
            Ends::WithProgram => "--as-pid-1",
        });
        // 外の端末に打ち込ませない。
        args.flag("--new-session");
        args.one("--cap-drop", "ALL");
        args.one("--hostname", "deck-box");
        args.flag("--clearenv");
        for (name, value) in &self.env {
            args.two("--setenv", name, value);
        }
        args.one("--proc", "/proc");
        args.one("--dev", "/dev");
        args.empty(Path::new("/dev/shm"), SHM_BYTES);

        let mut entries: Vec<_> = self.entries.iter().collect();
        // 道のりの順に並べると、親が必ず先に来る。
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (inside, entry) in entries {
            match entry {
                Entry::Show { host, write: false } => args.two("--ro-bind", host, inside),
                Entry::Show { host, write: true } => args.two("--bind", host, inside),
                Entry::Empty { max_bytes } => args.empty(inside, *max_bytes),
                Entry::Link { target } => args.two("--symlink", target, inside),
            }
        }
        args.one("--chdir", &self.cwd);
        // 箱の根と `/dev` も、書けるメモリに置かれる。見せたもののほかには書かせない。
        args.one("--remount-ro", "/dev");
        args.one("--remount-ro", "/");
        args.flag("--");
        Ok(args.0)
    }
}

/// 引数の列。
struct Args(Vec<OsString>);

impl Args {
    fn flag(&mut self, flag: &str) {
        self.0.push(flag.into());
    }

    fn one(&mut self, flag: &str, value: impl AsRef<OsStr>) {
        self.flag(flag);
        self.0.push(value.as_ref().into());
    }

    fn two(&mut self, flag: &str, first: impl AsRef<OsStr>, second: impl AsRef<OsStr>) {
        self.one(flag, first);
        self.0.push(second.as_ref().into());
    }

    fn empty(&mut self, inside: &Path, max_bytes: u64) {
        self.one("--size", max_bytes.to_string());
        self.one("--tmpfs", inside);
    }
}

#[cfg(test)]
mod tests;
