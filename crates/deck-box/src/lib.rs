//! プログラムを閉じ込める箱（Linux の `bwrap`、bubblewrap）の引数を組む。通信の要るものには、箱の起動役と、
//! 出口になる中継を付ける。
//!
//! 見せるものを1つずつ並べ、並べていないものは見えない。通信（IP と名前だけのソケット）・プロセス・共有メモリは、
//! いつも PC と分ける。使うのは2つ：作業のビルドと試験（#840）と、Codex の会話（#90）。
//!
//! 分けないもの（使う側が気をつける）：
//!
//! - 見せたフォルダの中のソケットと FIFO。読むだけで見せても、つながる。
//! - 起こす側が開いたままの口。標準の3つのほかは、閉じてから起こす。
//! - 鍵束（keyring）と、仮想の機械の親への通信（vsock）。断つには seccomp が要る。
//! - メモリに置く空のフォルダの、ファイルの数。絞れるのは中身の大きさだけ。
//!
//! 箱を起こすのは使う側で、この crate の中で起こすのは [`BoxSpec::probe`] だけ。使う側は、
//! [`BoxSpec::prefix`] の後ろに、動かすプログラムと引数を続ける。通信の要るものは、代わりに
//! [`launch::prefix`] を使う。
//!
//! ```text
//! 使う側 ── deck-box run ─exec→ bwrap ─→ 箱の1番（deck-box init）─→ 動かすプログラム
//!   ├ Control：箱の中の待ち受けの口を、1回だけ受け取る
//!   └ Relay：その待ち受けで受け、一覧の名前にだけつなぐ
//! ```
//!
//! 箱は空のネットワークで始まるので、外へ出る道は、箱の中の `127.0.0.1` の待ち受けだけになる。中継の
//! ソケットのファイルは箱に置かない（置くと、箱の中に作った別の箱からも届く）。
//!
//! 引数は `bwrap` の約束どおり、前から順に効く。親のフォルダを先、中のフォルダを後に並べるので、書ける
//! フォルダの中の「読むだけ」は、渡した順によらず効く。間に挟まるフォルダも自動でつなぐので、親ごと動かして
//! 偽物に替えることもできない（つないだ場所は、箱の中から動かせない）。つないだ場所をまたぐ名前の変更と
//! ハードリンクは、書けるフォルダの中どうしでも失敗する。

#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod fds;
#[cfg(target_os = "linux")]
pub mod launch;
mod refuse;
#[cfg(target_os = "linux")]
mod relay;
mod system;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
pub use control::{Control, Held};
pub use refuse::Refusal;
#[cfg(target_os = "linux")]
pub use relay::{Counts, Net, Outcome, Policy, Record, Relay};
pub use system::find_bwrap;

/// 環境を空にして起こすためのプログラム。
const ENV: &str = "/usr/bin/env";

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
    ///
    /// 起こした側が、`bwrap` が備える前（数ミリ秒）に終わると、箱はプログラムが終わるまで残る。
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
    ///
    /// 見せたフォルダの中に重ねるときは、PC の側に、もとのフォルダがなければならない（`bwrap` に作らせると、
    /// PC の側にできるため）。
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

    /// 箱の中で、もう1つ箱を作れるようにする。付けなければ、新しい利用者の名前空間を作れない。中の箱も
    /// `bwrap` で作るなら、`/tmp`（[`Self::empty`]）が要る。
    pub fn nested(mut self) -> Self {
        self.nested = true;
        self
    }

    /// 起こすときの引数の列。先頭がプログラムで、最後が `--`。見せてはいけないものが1つでもあれば断る。
    ///
    /// 先頭は `env -i`。箱の1番になる `bwrap` は、自分が起きたときの環境を持ち続け、箱の中から
    /// `/proc/1/environ` で読める（`--clearenv` は、動かすプログラムの環境を空にするだけ）。
    ///
    /// 見せるものの種類（リンク・ソケットなど）は、呼んだ時の PC の様子で確かめる。
    pub fn prefix(&self) -> Result<Vec<OsString>, Refusal> {
        refuse::check(self)?;
        let mut args = Args(vec![ENV.into(), "-i".into(), self.bwrap.clone().into()]);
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

        let mut entries = self.between();
        entries.extend(self.entries.iter().cloned());
        // 道のりの順に並べると、親が必ず先に来る。
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (inside, entry) in &entries {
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

    /// `inside` より上で、いちばん近くに見せるもの。
    fn above(&self, inside: &Path) -> Option<&(PathBuf, Entry)> {
        self.entries
            .iter()
            .filter(|(place, _)| inside != place && inside.starts_with(place))
            .max_by_key(|(place, _)| place.components().count())
    }

    /// 書けるフォルダと、その中に重ねるものの間に挟まるフォルダ。これも、つないだ場所にする。しないと、
    /// 箱の中で `mv` して、重ねた場所の代わりに偽物を置ける。
    fn between(&self) -> Vec<(PathBuf, Entry)> {
        let mut found: Vec<(PathBuf, Entry)> = Vec::new();
        for (inside, _) in &self.entries {
            let Some((top, Entry::Show { host, write: true })) = self.above(inside) else {
                continue;
            };
            for place in inside.ancestors().skip(1).take_while(|place| place != top) {
                if let Ok(rest) = place.strip_prefix(top)
                    && !found.iter().any(|(known, _)| known == place)
                {
                    let host = host.join(rest);
                    found.push((place.into(), Entry::Show { host, write: true }));
                }
            }
        }
        found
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

// 箱を作れるのは Linux だけなので、試験も Linux だけで動かす（macOS の一時フォルダは `/var` の中にあり、断られる）。
#[cfg(all(test, target_os = "linux"))]
mod tests;
