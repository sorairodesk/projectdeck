//! 起動役。箱の外（`run`）と、箱の中の1番（`init`）。
//!
//! ```text
//! deck-box run --control <ソケット> -- <bwrap> <引数…>
//! deck-box init --port <番号> --max-file <バイト> -- <動かす物> <引数…>
//! ```
//!
//! `run` は、Deck が待つ `control` につなぎ、その口を引き継いだまま `bwrap` に替わる。`init` は箱の中に
//! 待ち受けを作って `control` で Deck に渡し、動かす物を起こして、終わるまで残る。`control` が閉じたら、すぐ
//! 終わる。1番が終わると、箱の中の全部が消える。
//!
//! **引き継ぎ方**：口を番号で引き継ぐと、`init` は CLOEXEC に戻せず（番号から口を作るのは unsafe）、動かす物に
//! 漏れる。そこで `run` は、`control` と本当の標準入力を入れたソケットを、標準入力として渡す。`init` は中身を
//! 取り出し、標準入力を元に戻す。ほかの口はどれも CLOEXEC のままなので、`bwrap` にも動かす物にも渡らない。

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;

use rustix::process::{
    DumpableBehavior, Resource, Rlimit, WaitOptions, getpid, getrlimit, set_child_subreaper,
    set_dumpable_behavior, setrlimit, wait,
};

use crate::fds::{receive, send};
use crate::{BoxSpec, Ends, Refusal};

/// 動かす物を起こす前にやめた。
///
/// 終わりの値だけでは決められない：動かした物が自分で同じ値で終わることも、`bwrap` が箱を作れずに 1 で終わる
/// こともある。起きたかは [`crate::Control::accept`] の成否で見る。
pub const NOT_STARTED: u8 = 125;
/// `control` が閉じたので終わった。動かした物が自分で同じ値で終わることもあるので、使う側は、自分が
/// [`crate::Held`] を捨てたかで見分ける。
pub const CONTROL_CLOSED: u8 = 124;

/// 起動役を、箱の中で見せる場所。
const INSIDE: &str = "/.deck-box";

/// 起動役（`launcher`）から始まり、箱の1番の `--` で終わる、起こすときの引数の列。[`BoxSpec::prefix`] と同じく、
/// 使う側が後ろに動かすプログラム（箱の中の絶対の道のり）と引数を続ける。
///
/// `launcher` は PC にある `deck-box` の実際の場所、`control` は [`crate::Control::listen`] に渡した場所、`port` は
/// 箱の中の待ち受けの番号。`max_file_bytes` は、箱の中のプログラムが作るファイル1つの大きさの上限。
pub fn prefix(
    spec: &BoxSpec,
    launcher: &Path,
    control: &Path,
    port: u16,
    max_file_bytes: u64,
) -> Result<Vec<OsString>, Refusal> {
    if spec.ends != Ends::WithProgram {
        return Err(Refusal {
            what: launcher.into(),
            why: "起動役が1番になる箱（`Ends::WithProgram`）でしか使えない",
        });
    }
    let boxed = spec.clone().read_at(launcher, INSIDE).prefix()?;
    let mut args: Vec<OsString> = vec![launcher.into(), "run".into(), "--control".into()];
    args.extend([control.into(), "--".into()]);
    args.extend(boxed);
    args.extend([INSIDE, "init", "--port"].map(OsString::from));
    args.push(port.to_string().into());
    args.push("--max-file".into());
    args.extend([max_file_bytes.to_string().into(), "--".into()]);
    Ok(args)
}

/// `deck-box` の入口。
pub fn main(args: Vec<OsString>) -> ExitCode {
    match start(args) {
        Ok(code) => code.into(),
        Err(e) => {
            eprintln!("deck-box: {e}");
            NOT_STARTED.into()
        }
    }
}

fn start(args: Vec<OsString>) -> io::Result<u8> {
    let usage = || io::Error::other("使い方が違う");
    let mut args = args.into_iter();
    let verb = args.next().ok_or_else(usage)?;
    // `<名前> <値>` を1つ読む。
    let mut option = |name: &str| {
        let found = args.next().is_some_and(|arg| arg == name);
        args.next().filter(|_| found).ok_or_else(usage)
    };
    let number = |value: OsString| value.to_str().and_then(|v| v.parse::<u64>().ok());
    match verb.as_bytes() {
        b"run" => {
            let control = option("--control")?;
            let mut bwrap = program(option("--")?, args)?;
            Err(run(Path::new(&control), &mut bwrap))
        }
        b"init" => {
            let port = number(option("--port")?).and_then(|port| u16::try_from(port).ok());
            let max_file = number(option("--max-file")?);
            let mut command = program(option("--")?, args)?;
            init(
                port.ok_or_else(usage)?,
                max_file.ok_or_else(usage)?,
                &mut command,
            )
        }
        _ => Err(usage()),
    }
}

fn program(program: OsString, args: impl Iterator<Item = OsString>) -> io::Result<Command> {
    // 名前だけだと、PATH で探した別の物が動く。
    if !Path::new(&program).is_absolute() {
        return Err(io::Error::other("動かす物は、絶対の道のりで書く"));
    }
    let mut command = Command::new(program);
    command.args(args);
    Ok(command)
}

/// `bwrap` に替わる。返るのは、替われなかったときだけ。スレッドは作らない。
fn run(control: &Path, bwrap: &mut Command) -> io::Error {
    let prepare = || -> io::Result<()> {
        let control = UnixStream::connect(control)?;
        let (inherited, ours) = UnixStream::pair()?;
        send(ours.as_fd(), &[control.as_fd(), io::stdin().as_fd()])?;
        rustix::stdio::dup2_stdin(&inherited)?;
        Ok(())
    };
    match prepare() {
        Ok(()) => bwrap.exec(),
        Err(e) => e,
    }
}

/// 箱の1番。返すのは、動かした物の終わりの値（信号なら 128＋番号）。
fn init(port: u16, max_file: u64, command: &mut Command) -> io::Result<u8> {
    let [control, stdin] = receive(io::stdin().as_fd())?;
    rustix::stdio::dup2_stdin(&stdin)?;
    drop(stdin);
    refuse_strays()?;
    // 動かす物は同じ利用者なので、1番を `ptrace` で止めれば、`control` が閉じても箱を残せる。それを断らせる
    // （PC の Yama の設定に頼らない）。`exec` で元に戻るので、動かす物には効かない。`/proc/self` を読めなく
    // なるので、上の確かめの後。
    set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    // 箱の中では元から1番なので、何も変わらない。1番でないときも、孤児をここで回収する。
    set_child_subreaper(Some(getpid()))?;

    let mut control = UnixStream::from(control);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    send(control.as_fd(), &[listener.as_fd()])?;
    // 自分では持たない。持つと、受けない待ち受けが箱の中に残る。
    drop(listener);

    // 起こす前に見張り始める。起こしている間に閉じても、残さないため。
    thread::Builder::new().spawn(move || {
        let mut ignored = [0; 64];
        loop {
            match control.read(&mut ignored) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        std::process::exit(CONTROL_CLOSED.into());
    })?;

    // 動かす物は、付けた上限を引き継ぎ、上げられない。
    limit(Resource::Fsize, max_file)?;
    limit(Resource::Core, 0)?;
    let child = command.spawn()?.id();
    loop {
        match wait(WaitOptions::empty()) {
            Ok(Some((pid, status))) if pid.as_raw_nonzero().get().cast_unsigned() == child => {
                let code = status
                    .exit_status()
                    .or_else(|| status.terminating_signal().map(|s| 128 + s));
                return Ok(code.and_then(|c| u8::try_from(c).ok()).unwrap_or(u8::MAX));
            }
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// 上限を `most` にする。もっと低ければ、そのまま。
fn limit(resource: Resource, most: u64) -> io::Result<()> {
    let hard = getrlimit(resource).maximum;
    let most = Some(hard.map_or(most, |hard| hard.min(most)));
    setrlimit(
        resource,
        Rlimit {
            current: most,
            maximum: most,
        },
    )?;
    Ok(())
}

/// 標準の3つのほかに、動かす物へ渡る口があれば断る。Deck の側の漏れを、箱の中へ通さないため。
fn refuse_strays() -> io::Result<()> {
    /// `/proc/<pid>/fdinfo` の `flags`（8進）の、CLOEXEC の印。
    const CLOEXEC: u32 = 0o2_000_000;
    for entry in fs::read_dir("/proc/self/fdinfo")? {
        let entry = entry?;
        if ["0", "1", "2"].iter().any(|n| entry.file_name() == *n) {
            continue;
        }
        let info = match fs::read_to_string(entry.path()) {
            Ok(info) => info,
            // この一覧を読むための口は、もう閉じていることがある。
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let flags = info
            .lines()
            .find_map(|l| l.strip_prefix("flags:"))
            .and_then(|v| u32::from_str_radix(v.trim(), 8).ok());
        if flags.is_none_or(|f| f & CLOEXEC == 0) {
            let name = entry.file_name();
            return Err(io::Error::other(format!(
                "余分な口を引き継いでいる: {}",
                name.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(ends: Ends) -> BoxSpec {
        BoxSpec::new("/usr/bin/bwrap", "/", ends)
    }

    fn launched(spec: &BoxSpec) -> Result<Vec<OsString>, Refusal> {
        let launcher = Path::new("/usr/bin/env").canonicalize().unwrap();
        prefix(spec, &launcher, Path::new("/d/control"), 3128, 1 << 30)
    }

    #[test]
    fn the_launcher_goes_around_the_box() {
        let spec = spec(Ends::WithProgram).nested();
        let args = launched(&spec).unwrap();
        let launcher = &args[0];
        assert_eq!(args[1..5], ["run", "--control", "/d/control", "--"]);
        let last = [
            INSIDE,
            "init",
            "--port",
            "3128",
            "--max-file",
            "1073741824",
            "--",
        ];
        let (boxed, inside) = args[5..].split_at(args.len() - 5 - last.len());
        assert_eq!(inside, last);
        // 箱は、起動役を読むだけで見せるほかは、元のまま。
        let show = boxed.iter().position(|arg| arg == INSIDE).unwrap();
        assert_eq!(boxed[show - 2], "--ro-bind");
        assert_eq!(&boxed[show - 1], launcher);
        let rest = [&boxed[..show - 2], &boxed[show + 1..]].concat();
        assert_eq!(rest, spec.prefix().unwrap());
    }

    #[test]
    fn boxes_the_launcher_cannot_hold_are_refused() {
        assert!(launched(&spec(Ends::WithParent)).is_err());
        // 見せてはいけないものの断りも、そのまま効く。
        assert!(launched(&spec(Ends::WithProgram).read("/var")).is_err());
        assert!(launched(&spec(Ends::WithProgram).empty(INSIDE, 1)).is_err());
    }
}
