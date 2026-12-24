//! 本物の擬似端末とシェルで確かめる。

use std::fs;

use super::*;

/// 混んだ機械でも届く、待つ時間の上限。
const LONG: Duration = Duration::from_secs(30);

struct Shell {
    terminal: Terminal,
    dir: tempfile::TempDir,
}

fn spawn(dir: &Path) -> Spawn {
    // ログインシェルは `/etc/profile` も読むので、機械ごとに違う入力待ちの印を、その後で決め直す。
    fs::write(dir.join(".profile"), "PS1='ready> '\n").unwrap();
    Spawn {
        // 端末に出る文を決めておけるように、どこにでもある `sh` を使う。
        shell: "/bin/sh".into(),
        dir: dir.into(),
        env: [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", dir.to_str().unwrap()),
            ("TERM", "xterm-256color"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .to_vec(),
        size: Size { cols: 91, rows: 37 },
    }
}

impl Shell {
    fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let terminal = Terminal::open(&spawn(dir.path())).unwrap();
        Self { terminal, dir }
    }

    async fn send(&self, typed: &str) {
        self.terminal.write(typed.as_bytes()).await.unwrap();
    }

    /// 今までの出力の全部から始めて、`until` が出るまで読む（受け取った分は返事をする）。
    async fn read_until(&self, until: &str) -> String {
        let (replay, mut view) = self.terminal.attach(None, usize::MAX);
        let mut seen = replay.bytes;
        let done = async {
            while !String::from_utf8_lossy(&seen).contains(until) {
                match view.next().await {
                    Next::Output { start, bytes } => {
                        view.ack(start + bytes.len() as u64);
                        seen.extend(bytes);
                    }
                    other => panic!("{other:?}: {}", String::from_utf8_lossy(&seen)),
                }
            }
        };
        if tokio::time::timeout(LONG, done).await.is_err() {
            panic!("{until:?} が出ない: {}", String::from_utf8_lossy(&seen));
        }
        String::from_utf8_lossy(&seen).into_owned()
    }

    /// つないだときの `from` から `stop` まで溜まって読むのが止まったあとに、`last` と出してシェルを終わらせる。
    ///
    /// 1回で `stop` を超えるまで書かせると、書く側が待っている間に読むのが止まることがある。カーネルは、次に
    /// 読まれるまで書く側を起こさない（溜めに空きがあっても）ので、シェルが終わらなくなる。止まる前に大きい方を
    /// 書き終わらせ、そのあとは、待たずに書ける量だけを出す。
    async fn end_after_the_reading_stops(&self, from: u64, stop: u64) {
        let written = || self.terminal.output_bytes() - from;
        let most = stop - 1_000;
        self.send(&format!("head -c {most} /dev/zero | tr '\\0' z\n"))
            .await;
        until(|| written() > most && !self.terminal.running()).await;
        self.send("head -c 2000 /dev/zero | tr '\\0' z\n").await;
        until(|| written() > stop).await;
        self.send("echo la''st; exit 3\n").await;
    }

    /// 裏で動かしたものが `name` に書いた番号。
    async fn pid(&self, name: &str) -> i32 {
        let path = self.dir.path().join(name);
        let mut pid = None;
        until(|| {
            pid = fs::read_to_string(&path)
                .ok()
                .filter(|text| text.ends_with('\n'))
                .and_then(|text| text.trim().parse().ok());
            pid.is_some()
        })
        .await;
        pid.unwrap()
    }
}

async fn until(mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LONG, "待っても変わらない");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn alive(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| running_session(&stat).is_some())
}

async fn closed(terminal: &Terminal) -> Ended {
    terminal.close();
    tokio::time::timeout(LONG, terminal.ended()).await.unwrap()
}

#[tokio::test]
async fn a_shell_starts_in_its_folder_with_the_size_and_only_the_given_environment() {
    let shell = Shell::open();
    // 目印は、打った文字がそのまま画面に出る分と区別するため、つなげて出す。
    shell
        .send("pwd -P; stty size; env | sort; tty; echo do''ne\n")
        .await;
    let seen = shell.read_until("done\r\n").await;
    let dir = shell.dir.path().canonicalize().unwrap();
    assert!(seen.contains(&format!("{}\r\n", dir.display())), "{seen}");
    assert!(seen.contains("37 91\r\n"), "{seen}");
    assert!(seen.contains("/dev/pts/"), "{seen}");
    assert!(seen.contains("TERM=xterm-256color\r\n"), "{seen}");
    // 試験を動かしている cargo の変数は渡らない。
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(!seen.contains("CARGO_MANIFEST_DIR="), "{seen}");

    shell.terminal.resize(Size { cols: 0, rows: 50 }).unwrap();
    shell.send("stty size; echo ag''ain\n").await;
    let seen = shell.read_until("again\r\n").await;
    assert!(seen.contains("50 1\r\n"), "{seen}");
    closed(&shell.terminal).await;
}

#[tokio::test]
async fn nothing_in_the_terminal_can_gain_privileges() {
    let shell = Shell::open();
    shell
        .send("grep NoNewPrivs /proc/self/status; echo do''ne\n")
        .await;
    let seen = shell.read_until("done\r\n").await;
    assert!(seen.contains("NoNewPrivs:\t1\r\n"), "{seen}");
    closed(&shell.terminal).await;
}

#[tokio::test]
async fn it_does_not_open_without_setpriv_a_shell_or_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let good = spawn(dir.path());
    assert!(matches!(
        Terminal::open_with(None, &good),
        Err(OpenError::NoSetpriv)
    ));
    // 起こすところで失敗したら、開いたことにしない。
    assert!(matches!(
        Terminal::open_with(Some(Path::new("/nonexistent/setpriv")), &good),
        Err(OpenError::Failed(_))
    ));
    for shell in ["sh", "/nonexistent/sh", "/bin"] {
        let bad = Spawn {
            shell: shell.into(),
            ..good.clone()
        };
        assert!(matches!(Terminal::open(&bad), Err(OpenError::NoShell(_))));
    }
    let bad = Spawn {
        dir: dir.path().join("gone"),
        ..good
    };
    assert!(matches!(Terminal::open(&bad), Err(OpenError::NoDir(_))));
}

#[tokio::test]
async fn ctrl_c_stops_the_command_and_the_shell_is_in_front_again() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    assert!(!shell.terminal.running());
    shell.send("sleep 1000\n").await;
    until(|| shell.terminal.running()).await;
    shell.send("\x03").await;
    until(|| !shell.terminal.running()).await;
    shell.send("echo ba''ck\n").await;
    shell.read_until("back\r\n").await;
    closed(&shell.terminal).await;
}

#[tokio::test]
async fn characters_cut_between_reads_arrive_whole() {
    let shell = Shell::open();
    // 「あ」を1バイトずつ、間を空けて出す。
    shell
        .send("printf '\\343'; sleep 0.2; printf '\\201'; sleep 0.2; printf '\\202'; echo do''ne\n")
        .await;
    let seen = shell.read_until("done\r\n").await;
    assert!(seen.contains("あdone\r\n"), "{seen}");
    closed(&shell.terminal).await;
}

#[tokio::test]
async fn exit_ends_the_terminal_with_its_code_and_its_last_words() {
    let shell = Shell::open();
    let (_, mut view) = shell.terminal.attach(None, usize::MAX);
    shell.send("echo la''st; exit 7\n").await;
    let mut seen = Vec::new();
    let ended = loop {
        match tokio::time::timeout(LONG, view.next()).await.unwrap() {
            Next::Output { bytes, .. } => seen.extend(bytes),
            Next::Ended(ended) => break ended,
            Next::Taken => panic!("取られていない"),
        }
    };
    assert_eq!(
        ended,
        Ended {
            by_shell: true,
            code: Some(7)
        }
    );
    assert!(String::from_utf8_lossy(&seen).contains("last\r\n"));
    assert_eq!(shell.terminal.output_bytes(), seen.len() as u64);
    // もう打てない。閉じ直しても、終わったわけは変わらない。
    assert_eq!(shell.terminal.write(b"x").await, Err(Closed));
    assert_eq!(
        shell.terminal.resize(Size { cols: 80, rows: 24 }),
        Err(Closed)
    );
    assert!(!shell.terminal.running());
    assert_eq!(closed(&shell.terminal).await, ended);
}

/// 前面のコマンド、`&` の仕事、止めてある仕事は、HUP で終わる。
#[tokio::test]
async fn closing_ends_the_command_in_front_and_the_jobs_behind() {
    let shell = Shell::open();
    shell
        .send(
            "sleep 1001 & echo $! > behind\nsh -c 'echo $$ > stopped; kill -STOP $$; sleep 1002'\n",
        )
        .await;
    let behind = shell.pid("behind").await;
    let stopped = shell.pid("stopped").await;
    until(|| !shell.terminal.running()).await;
    shell
        .send("sh -c 'echo $$ > front; exec sleep 1003'\n")
        .await;
    let front = shell.pid("front").await;
    let started = Instant::now();
    let ended = closed(&shell.terminal).await;
    assert!(!ended.by_shell);
    assert!(started.elapsed() < GRACE, "HUP で終わるはず");
    for pid in [behind, stopped, front] {
        assert!(!alive(pid), "{pid} が残っている");
    }
}

/// HUP を無視するものは KILL で終わる。`setsid` で切り離したものだけが残る。
#[tokio::test]
async fn what_ignores_the_hangup_is_killed_and_only_a_new_session_survives() {
    let shell = Shell::open();
    shell
        .send(concat!(
            "nohup sleep 1004 > /dev/null 2>&1 & echo $! > nohup\n",
            "setsid sh -c 'echo $$ > away; exec sleep 1005' > /dev/null 2>&1 < /dev/null &\n",
        ))
        .await;
    let nohup = shell.pid("nohup").await;
    let away = shell.pid("away").await;
    let started = Instant::now();
    closed(&shell.terminal).await;
    let took = started.elapsed();
    assert!(took >= GRACE, "待たずに止めた: {took:?}");
    assert!(took < GRACE + GIVE_UP, "{took:?}");
    assert!(!alive(nohup));
    assert!(alive(away));
    kill_process(Pid::from_raw(away).unwrap(), Signal::KILL).unwrap();
}

/// シェルが `exit` で終わったときも、残った仕事を片付ける。
#[tokio::test]
async fn jobs_left_by_exit_are_ended_too() {
    let shell = Shell::open();
    shell
        .send("nohup sleep 1006 > /dev/null 2>&1 & echo $! > left\n")
        .await;
    let left = shell.pid("left").await;
    shell.send("exit\n").await;
    let ended = tokio::time::timeout(LONG, shell.terminal.ended())
        .await
        .unwrap();
    assert!(ended.by_shell);
    assert!(!alive(left));
}

#[tokio::test]
async fn dropping_the_terminal_closes_it() {
    let shell = Shell::open();
    shell
        .send("sh -c 'echo $$ > front; exec sleep 1007'\n")
        .await;
    let front = shell.pid("front").await;
    drop(shell.terminal);
    until(|| !alive(front)).await;
}

/// 打ったものをだれも読まなくて詰まっていても、閉じられる。
#[tokio::test]
async fn closing_does_not_wait_for_typing_that_is_stuck() {
    let shell = Shell::open();
    shell
        .send("stty raw -echo; echo $$ > raw; sleep 1008\n")
        .await;
    shell.pid("raw").await;
    until(|| shell.terminal.running()).await;
    let paste = vec![b'x'; 1024 * 1024];
    let (written, resized) = tokio::join!(shell.terminal.write(&paste), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        // 詰まっている間も、大きさは変えられる。
        let resized = shell.terminal.resize(Size { cols: 80, rows: 24 });
        closed(&shell.terminal).await;
        resized
    });
    assert_eq!(written, Err(Closed));
    assert_eq!(resized, Ok(()));
}

/// 打つ途中のものを持ったまま進めなくても（ほかのことを待っているなど）、閉じて片付ける。
#[tokio::test]
async fn closing_does_not_need_the_typing_to_move() {
    let shell = Shell::open();
    shell
        .send("stty raw -echo; echo $$ > raw; exec sleep 1009\n")
        .await;
    let front = shell.pid("raw").await;
    let paste = vec![b'x'; 1024 * 1024];
    let mut typing = Box::pin(shell.terminal.write(&paste));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut typing)
            .await
            .is_err()
    );
    closed(&shell.terminal).await;
    assert!(!alive(front));
    assert_eq!(typing.await, Err(Closed));
}

/// 裏のタスクごと実行環境が止まっても、待っているものは終わり、シェルは残らない。
#[test]
fn a_stopped_runtime_leaves_nobody_waiting() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let first = runtime();
    let (shell, pid) = first.block_on(async {
        let shell = Shell::open();
        shell.send("echo $$ > shell\n").await;
        let pid = shell.pid("shell").await;
        (shell, pid)
    });
    drop(first);
    runtime().block_on(async {
        let ended = closed(&shell.terminal).await;
        assert_eq!(
            ended,
            Ended {
                by_shell: false,
                code: None
            }
        );
        assert_eq!(shell.terminal.write(b"x").await, Err(Closed));
        until(|| !alive(pid)).await;
    });
}

/// 画面の返事が遅れているときにシェルが終わっても、終わりの行は届く。
#[tokio::test]
async fn the_last_line_arrives_even_when_the_screen_answers_late() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    let (replay, mut view) = shell.terminal.attach(None, 0);
    let mut seen = Vec::new();
    // 返事を一度もしない。
    let taking = async {
        loop {
            match tokio::time::timeout(LONG, view.next()).await.unwrap() {
                Next::Output { bytes, .. } => seen.extend(bytes),
                Next::Ended(ended) => break ended,
                Next::Taken => panic!("取られていない"),
            }
        }
    };
    let ending = shell.end_after_the_reading_stops(replay.start, MAX_LAG);
    let ((), ended) = tokio::join!(ending, taking);
    assert_eq!(ended.code, Some(3));
    assert!(seen.ends_with(b"last\r\n"), "{} バイト", seen.len());
}

/// シェルのあとに残った仕事が書き続けても、返事をしない画面へ流し込まない。
#[tokio::test]
async fn a_job_that_writes_on_after_exit_does_not_flood_the_screen() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    let (_, mut view) = shell.terminal.attach(None, 0);
    shell.send("yes & exit\n").await;
    let mut got = 0;
    while let Next::Output { bytes, .. } = tokio::time::timeout(LONG, view.next()).await.unwrap() {
        got += bytes.len() as u64;
    }
    // 返事を待ちながら読む分と、最後に古いものを捨てて読む分。
    assert!(got <= MAX_LAG + 2 * (LAST_LAG + CHUNK as u64), "{got}");
}

/// シェルのあとに残った仕事が、間をあけずに少しずつ書き続けていても、すぐ片付く。
#[tokio::test]
async fn a_job_that_trickles_on_after_exit_does_not_hold_the_terminal() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    shell
        .send("(while :; do printf x; sleep 0.005; done) & exit 4\n")
        .await;
    // 残った仕事は HUP で終わるので、KILL までは待たない。
    let ended = tokio::time::timeout(GRACE, shell.terminal.ended()).await;
    assert_eq!(ended.unwrap().code, Some(4));
}

/// 画面が受け取り自体を止めていて、溜める所が埋まっていても、終わりの行は残る。
#[tokio::test]
async fn the_last_line_stays_even_when_the_screen_takes_nothing() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    let (replay, mut view) = shell.terminal.attach(None, 0);
    shell
        .end_after_the_reading_stops(replay.start, (CAPACITY - CHUNK) as u64)
        .await;
    let ended = tokio::time::timeout(LONG, shell.terminal.ended())
        .await
        .unwrap();
    assert_eq!(ended.code, Some(3));
    let mut seen = Vec::new();
    while let Next::Output { bytes, .. } = tokio::time::timeout(LONG, view.next()).await.unwrap() {
        seen.extend(bytes);
    }
    assert!(seen.ends_with(b"last\r\n"), "{} バイト", seen.len());
}

/// 行の編集を自分でしないものでも、Backspace は1文字を消す。
#[tokio::test]
async fn backspace_erases_a_whole_character() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    shell.send("cat > typed\n").await;
    until(|| shell.terminal.running()).await;
    shell.send("あい\x7f\n\x04").await;
    until(|| !shell.terminal.running()).await;
    assert_eq!(
        fs::read_to_string(shell.dir.path().join("typed")).unwrap(),
        "あ\n"
    );
    closed(&shell.terminal).await;
}

/// ログに `{:?}` で書いても、出力の中身は出ない。
#[tokio::test]
async fn debug_output_does_not_show_what_was_on_the_screen() {
    let shell = Shell::open();
    shell.send("echo se''cret\n").await;
    shell.read_until("secret\r\n").await;
    let (replay, mut view) = shell.terminal.attach(None, usize::MAX);
    shell.send("echo se''cret\n").await;
    let next = view.next().await;
    let shown = format!("{:?} {replay:?} {view:?} {next:?}", shell.terminal);
    // バイト列は数の並びで出るので、「s」「e」「c」の並びも見る。
    assert!(
        !shown.contains("secret") && !shown.contains("115, 101, 99"),
        "{shown}"
    );
    closed(&shell.terminal).await;
}

/// 画面が受け取らない間は読むのを止め、途中を抜かさずに続きを渡す。
#[tokio::test]
async fn a_slow_screen_stops_the_reading_and_loses_nothing() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    let (replay, mut view) = shell.terminal.attach(None, 0);
    let base = replay.start;
    let total = 3_000_000;
    shell
        .send(&format!(
            "head -c {total} /dev/zero | tr '\\0' z; echo do''ne\n"
        ))
        .await;
    let settled = || async {
        let mut before = shell.terminal.output_bytes();
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let now = shell.terminal.output_bytes();
            if now == before && now > base + 100_000 {
                return now;
            }
            before = now;
        }
    };
    // 渡していない分は、溜める量に収まる。
    let held = tokio::time::timeout(LONG, settled()).await.unwrap();
    assert!(held - base <= CAPACITY as u64, "{held}");

    // 受け取っても返事をしなければ、決めた量で止まる。
    let mut seen = Vec::new();
    let mut position = base;
    loop {
        match tokio::time::timeout(Duration::from_secs(2), view.next()).await {
            Ok(Next::Output { start, bytes }) => {
                assert_eq!(start, position, "途中が抜けた");
                position += bytes.len() as u64;
                seen.extend(bytes);
            }
            Ok(other) => panic!("{other:?}"),
            Err(_) => break,
        }
    }
    assert!(position - base >= MAX_LAG);
    assert!(position - base <= MAX_LAG + CHUNK as u64, "{position}");
    // 渡していない先まで受け取ったと言っても、信じない。
    view.ack(u64::MAX);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), view.next())
            .await
            .is_err()
    );

    view.ack(position);
    while !seen.ends_with(b"done\r\nready> ") {
        match tokio::time::timeout(LONG, view.next()).await.unwrap() {
            Next::Output { start, bytes } => {
                assert_eq!(start, position, "途中が抜けた");
                position += bytes.len() as u64;
                view.ack(position);
                seen.extend(bytes);
            }
            other => panic!("{other:?}"),
        }
    }
    // 打った文字も画面に出るので、続いている `z` のうち、いちばん長いものを数える。
    let longest = seen.split(|byte| *byte != b'z').map(<[u8]>::len).max();
    assert_eq!(longest, Some(total));
    closed(&shell.terminal).await;
}

/// だれも見ていない間は、読み続けて古いものを捨てる。
#[tokio::test]
async fn without_a_screen_the_command_runs_on_and_old_output_is_dropped() {
    let shell = Shell::open();
    shell
        .send("head -c 3000000 /dev/zero | tr '\\0' z; echo $$ > finished; echo do''ne\n")
        .await;
    shell.pid("finished").await;
    until(|| shell.terminal.output_bytes() > 3_000_000).await;
    let (replay, view) = shell.terminal.attach(Some(0), usize::MAX);
    assert!(replay.restart);
    assert!(replay.bytes.len() <= CAPACITY);
    drop(view);
    closed(&shell.terminal).await;
}

#[tokio::test]
async fn the_newer_screen_takes_over_and_the_older_one_is_told() {
    let shell = Shell::open();
    shell.read_until("ready> ").await;
    let (first, mut older) = shell.terminal.attach(None, usize::MAX);
    let have = first.start + first.bytes.len() as u64;
    let (second, mut newer) = shell.terminal.attach(Some(have), usize::MAX);
    assert_eq!((second.restart, second.bytes.len()), (false, 0));
    assert_eq!(older.next().await, Next::Taken);
    // 前の画面が後から切れても、受け取ったと言っても、今の画面には響かない。
    let acked = || shell.terminal.state.borrow().viewer.unwrap().acked;
    shell.send("echo fi''rst\n").await;
    let Next::Output { start, bytes } = newer.next().await else {
        panic!("出力が来るはず");
    };
    let end = start + bytes.len() as u64;
    older.ack(end);
    assert_eq!(acked(), have);
    drop(older);
    newer.ack(end);
    assert_eq!(acked(), end);
    shell.send("echo he''re\n").await;
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("here\r\n") {
        match tokio::time::timeout(LONG, newer.next()).await.unwrap() {
            Next::Output { bytes, .. } => seen.extend(bytes),
            other => panic!("{other:?}"),
        }
    }
    drop(newer);
    assert!(shell.terminal.state.borrow().viewer.is_none());
    closed(&shell.terminal).await;
}

#[test]
fn the_session_is_read_past_a_name_with_spaces_and_brackets() {
    let stat = |name: &str, state: &str| format!("12 ({name}) {state} 1 34 56 34816 34 4194304");
    assert_eq!(running_session(&stat("sh", "S")), Some(56));
    assert_eq!(running_session(&stat("a) S 7 8 9 (b", "T")), Some(56));
    // 終わって受け取られるのを待っているだけのもの。
    assert_eq!(running_session(&stat("sh", "Z")), None);
    assert_eq!(running_session(""), None);
    assert_eq!(running_session("12 (sh) S 1"), None);
}

/// 受け取ったあとのシェルの番号が別のプロセスに使い回されていたら、何も止めない。
#[test]
fn a_reused_number_is_left_alone() {
    let proc = tempfile::tempdir().unwrap();
    let add = |pid: i32, session: i32| {
        let dir = proc.path().join(pid.to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("stat"), format!("{pid} (x) S 1 {pid} {session} 0")).unwrap();
    };
    let shell = Pid::from_raw(50).unwrap();
    let found = |reaped| {
        let mut found: Vec<_> = session_members(proc.path(), shell, reaped)
            .iter()
            .map(|pid| pid.as_raw_nonzero().get())
            .collect();
        found.sort_unstable();
        found
    };
    add(51, 50);
    add(60, 60);
    fs::create_dir(proc.path().join("self")).unwrap();
    assert_eq!(found(false), [51]);
    assert_eq!(found(true), [51]);
    add(50, 50);
    assert_eq!(found(false), [50, 51]);
    assert!(found(true).is_empty());
}
