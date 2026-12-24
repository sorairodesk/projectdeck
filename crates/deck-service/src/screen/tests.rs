//! 本物の Chrome で通す試験。`DECK_SCREEN_CHROME` に実行ファイルを渡し、`-- --ignored` で走らせる（CI の
//! `screen.yml`）。sandbox を外さないので、root では動かない。
//!
//! Chrome の要らない試験は、それぞれのファイル（`exit.rs`・`page.rs`・`redact.rs`）にある。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::browser::{Browser, FLAGS, remove_leftovers};
use super::page::{Act, Width};
use super::*;

fn chrome() -> PathBuf {
    std::env::var_os("DECK_SCREEN_CHROME")
        .expect("DECK_SCREEN_CHROME に Chrome の実行ファイルを渡す")
        .into()
}

/// 要求の道のり（問い合わせは除く）を `answer` に渡すサーバー。
fn serve(answer: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let answer = Arc::clone(&answer);
            thread::spawn(move || {
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = text.split(' ').nth(1).unwrap_or("");
                answer(path.split('?').next().unwrap_or(""), &mut stream);
            });
        }
    });
    port
}

fn respond(stream: &mut TcpStream, headers: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{headers}\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// `pages`（道のりと本文）を配るサーバー。ほかの道のりは 404。
fn app(pages: &'static [(&'static str, &'static str)]) -> u16 {
    serve(|path, stream| {
        let Some((_, body)) = pages.iter().find(|(name, _)| *name == path) else {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        };
        let extra = if path == "/file" {
            "Content-Disposition: attachment; filename=a.bin\r\n"
        } else {
            ""
        };
        respond(stream, extra, body);
    })
}

fn screen(dirs: &Path, port: u16) -> Screen {
    Screen::start(&chrome(), &Nest::new(dirs), port, || true).unwrap()
}

/// 一覧の中の、`part` を含む行の番号。
fn number(list: &str, part: &str) -> String {
    let line = list
        .lines()
        .find(|line| line.contains(part) && line.ends_with(']'))
        .unwrap_or_else(|| panic!("{part} の行がない:\n{list}"));
    line[line.rfind('[').unwrap() + 1..line.len() - 1].to_owned()
}

fn click(screen: &mut Screen, list: &str, part: &str) -> Result<String, String> {
    let at = number(list, part);
    screen.page().act(&Act::Click { at })
}

/// まとまりのプロセスの数（回収を待っているだけのものは数えない）。
fn processes(group: u32) -> usize {
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| fs::read_to_string(entry.path().join("stat")).ok())
        .filter(|stat| {
            let rest: Vec<&str> = stat[stat.rfind(')').unwrap() + 1..]
                .split_whitespace()
                .collect();
            rest[0] != "Z" && rest[2] == group.to_string()
        })
        .count()
}

fn wait_until(what: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if what() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// いつもの旗と出口では、ページから何も出ない。同じページが、旗と出口を外すと出られることも見る（届かない
/// ページで試しても意味がないため）。
#[test]
#[ignore = "Chrome が要る"]
fn nothing_gets_out_of_the_app() {
    let dirs = tempfile::tempdir().unwrap();
    let open = probe::attempt(|_, on_event| {
        let flags = FLAGS.into_iter().filter(|flag| {
            !["proxy", "webrtc", "host-resolver", "quic"]
                .iter()
                .any(|part| flag.contains(part))
        });
        let flags = flags.map(String::from);
        Ok((
            Browser::launch_with(&chrome(), &Nest::new(dirs.path()), flags, on_event)?,
            None,
        ))
    })
    .unwrap();
    println!("絞りを外したとき: {open:#?}");
    for way in [
        "UDP",
        "TCP GET /fetch HTTP/1.1",
        "TCP GET /img HTTP/1.1",
        "TCP GET /img-ip HTTP/1.1",
        "TCP GET /moved-img HTTP/1.1",
        "TCP GET /moved-fetch HTTP/1.1",
        "TCP GET /frame HTTP/1.1",
        "TCP GET /ws HTTP/1.1",
        "TCP GET /events HTTP/1.1",
        "TCP POST /beacon HTTP/1.1",
        "TCP GET /worker-fetch HTTP/1.1",
        "TCP GET /shared-ws HTTP/1.1",
        "TCP GET /second-ws HTTP/1.1",
        "TCP GET /popup HTTP/1.1",
    ] {
        assert!(open.contains(way), "絞りを外しても {way} が届かない");
    }
    let checked = Checked::default();
    checked.check(&chrome(), &Nest::new(dirs.path())).unwrap();
    // 2回目は、起こさずに前の答えを返す。
    let began = Instant::now();
    checked.check(&chrome(), &Nest::new(dirs.path())).unwrap();
    assert!(began.elapsed() < Duration::from_millis(100));
    assert_eq!(fs::read_dir(dirs.path()).unwrap().count(), 0);
}

const LEFT: &str = "DECK_SCREEN_TEST_LEFT";

/// 下の試験が、別のプロセスとして動かす：ブラウザを起こして、まとまりの番号を書き、止められるのを待つ。
#[test]
#[ignore = "下の試験から動かす"]
fn holds_a_browser() {
    let Some(dirs) = std::env::var_os(LEFT).map(PathBuf::from) else {
        return;
    };
    let mut screen = screen(&dirs.join("dirs"), app(&[("/", "<p>hi</p>")]));
    screen.page().open("/", Width::Pc).unwrap();
    fs::write(dirs.join("group"), screen.page().group().to_string()).unwrap();
    thread::sleep(Duration::from_secs(60));
}

/// 手放したときも、Deck が KILL されたときも、Chrome のプロセスは残らない。
#[test]
#[ignore = "Chrome が要る"]
fn nothing_is_left_behind() {
    let dirs = tempfile::tempdir().unwrap();
    let mut held = screen(dirs.path(), app(&[("/", "<p>hi</p>")]));
    held.page().open("/", Width::Pc).unwrap();
    let group = held.page().group();
    assert!(processes(group) > 1);
    drop(held);
    // 親を失った子は、止めたあと少し遅れて消える。
    assert!(wait_until(|| processes(group) == 0));
    assert_eq!(fs::read_dir(dirs.path()).unwrap().count(), 0);

    let mut deck = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "screen::tests::holds_a_browser"])
        .env(LEFT, dirs.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let note = dirs.path().join("group");
    let read = || fs::read_to_string(&note).ok()?.parse::<u32>().ok();
    assert!(wait_until(|| read().is_some()));
    let group = read().unwrap();
    assert!(processes(group) > 1);
    let left = dirs.path().join("dirs");
    // 動いている Deck のものは消さない。
    remove_leftovers(&left);
    assert_eq!(fs::read_dir(&left).unwrap().count(), 1);
    deck.kill().unwrap();
    deck.wait().unwrap();
    assert!(wait_until(|| processes(group) == 0), "Chrome が残った");
    remove_leftovers(&left);
    assert_eq!(fs::read_dir(&left).unwrap().count(), 0);
}

/// 無限ループのページは、待ちすぎずに止める。大きすぎるページも Deck を巻き込まない。
#[test]
#[ignore = "Chrome が要る"]
fn a_page_that_never_answers_is_stopped() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[
        ("/", "<button onclick='for(;;);'>止まる</button>"),
        (
            "/huge",
            "<body><script>document.body.innerHTML='<p>とても大きいページ</p>'.repeat(60000)</script>",
        ),
        (
            "/deep",
            "<body><script>let n=document.body;for(let i=0;i<800;i++){const d=document.createElement('section');d.title='s';n.append(d);n=d}n.textContent='底'</script><p>上</p>",
        ),
    ]);
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/deep", Width::Pc).unwrap();
    assert!(list.contains("上") && !list.contains("底"), "{list}");
    let list = screen.page().open("/", Width::Pc).unwrap();
    let group = screen.page().group();
    let began = Instant::now();
    let error = click(&mut screen, &list, "止まる").unwrap_err();
    assert!(error.contains("無限ループ"), "{error}");
    assert!(error.contains("届いたかもしれない"), "{error}");
    assert!(began.elapsed() < Duration::from_secs(30));
    assert!(!screen.page().is_alive());
    assert!(screen.page().look(None).is_err());
    drop(screen);
    assert!(wait_until(|| processes(group) == 0));

    // 大きすぎるページは読めないと返し、ブラウザは使い続けられる。
    let mut screen = self::screen(dirs.path(), port);
    let error = screen.page().open("/huge", Width::Pc).unwrap_err();
    assert!(error.contains("大きすぎて"), "{error}");
    let list = screen.page().open("/", Width::Pc).unwrap();
    assert!(list.contains("止まる"), "{list}");
}

/// 開くたびに、サーバーから読み直す：`#` の付いた道のりでも、キャッシュの期限を書かないサーバーでも。
#[test]
#[ignore = "Chrome が要る"]
fn opening_again_shows_the_new_page() {
    let count = AtomicU32::new(0);
    let port = serve(move |path, stream| {
        if path == "/" {
            let count = count.fetch_add(1, Ordering::SeqCst) + 1;
            let body = format!("<p>版{count}。</p>");
            respond(
                stream,
                "Last-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n",
                &body,
            );
        }
    });
    let dirs = tempfile::tempdir().unwrap();
    let mut screen = screen(dirs.path(), port);
    for (at, path) in ["/#/a", "/#/a", "/#/b", "/", "/"].iter().enumerate() {
        let list = screen.page().open(path, Width::Pc).unwrap();
        assert!(list.contains(&format!("版{}。", at + 1)), "{path}: {list}");
        assert!(list.contains(path), "{path}: {list}");
    }
}

/// 返事の遅いアプリ：返事を待ってから見せ、待ちきれなければそう言う。最初の返事が来ないうちは、わけを返して
/// ブラウザを残す。
#[test]
#[ignore = "Chrome が要る"]
fn a_slow_app_is_waited_for() {
    let port = serve(|path, stream| {
        let wait = match path {
            "/api" => 1_500,
            "/stuck" => 20_000,
            "/compiling" => 5_000,
            _ => 0,
        };
        thread::sleep(Duration::from_millis(wait));
        let body = match path {
            "/" => {
                "<p id=o>読み込み中</p><button onclick=\"load('/api?2')\">保存</button>\
                 <button onclick=\"load('/stuck')\">遅い保存</button><button onclick=\"fetch('/quick')\">読まない</button>\
                 <script>const load = (u) => { o.textContent = '通信中'; fetch(u).then((r) => r.text()).then((t) => o.textContent = t + u) }; load('/api');\
                 new EventSource('/events')</script>"
            }
            "/api" => "結果",
            _ => "x",
        };
        if path == "/events" {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
            thread::sleep(Duration::from_secs(60));
        }
        respond(stream, "", body);
    });
    let dirs = tempfile::tempdir().unwrap();
    let mut screen = screen(dirs.path(), port);
    let error = screen.page().open("/compiling", Width::Pc).unwrap_err();
    assert!(error.contains("まだ返事をしていない"), "{error}");
    let list = screen.page().open("/", Width::Pc).unwrap();
    assert!(list.contains("結果/api"), "{list}");
    assert!(!list.contains("まだ通信中"), "{list}");
    let saved = click(&mut screen, &list, "\"保存\"").unwrap();
    assert!(saved.contains("結果/api?2"), "{saved}");
    let began = Instant::now();
    let quick = click(&mut screen, &list, "\"読まない\"").unwrap();
    assert!(!quick.contains("まだ通信中"), "{quick}");
    assert!(began.elapsed() < Duration::from_secs(2));
    let slow = click(&mut screen, &list, "\"遅い保存\"").unwrap();
    assert!(
        slow.contains("まだ通信中: 1 件") && slow.contains("通信中"),
        "{slow}"
    );
}

/// Worker の台本の終わりの知らせはタブに来ない。それを待ち続けない。
#[test]
#[ignore = "Chrome が要る"]
fn a_worker_is_not_waited_for() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[
        (
            "/",
            "<p>a</p><button>b</button><script>new Worker('/w.js'); new SharedWorker('/w.js')</script>",
        ),
        ("/w.js", "1"),
    ]);
    let mut screen = screen(dirs.path(), port);
    let began = Instant::now();
    let list = screen.page().open("/", Width::Pc).unwrap();
    let pressed = click(&mut screen, &list, "\"b\"").unwrap();
    assert!(began.elapsed() < Duration::from_secs(4), "{pressed}");
    assert!(
        !format!("{list}{pressed}").contains("まだ通信中"),
        "{list}{pressed}"
    );
}

/// 枠をたくさん並べたページで、メモリも時間も使いすぎない。
#[test]
#[ignore = "Chrome が要る"]
fn many_frames_do_not_fill_the_memory() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[(
        "/",
        "<body><script>for (let i = 0; i < 100; i++) { const f = document.createElement('iframe');\
         f.srcdoc = '<p>行の文</p>'.repeat(3000); document.body.append(f) }</script>",
    )]);
    let mut screen = screen(dirs.path(), port);
    let began = Instant::now();
    let list = screen.page().open("/", Width::Pc).unwrap();
    println!("{:?} {}", began.elapsed(), peak_mb());
    assert!(list.contains("長いので切った"), "{list}");
    assert!(began.elapsed() < Duration::from_secs(45));
    // ほかの試験も同じプロセスで動くので、ゆるく見る（直す前は 2,400 MB）。
    assert!(peak_mb() < 700);
}

/// このプロセスが使ったメモリのいちばん多いとき（MB）。
fn peak_mb() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let kb: u64 = line
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    kb / 1024
}

/// ふつうのアプリで出会う、読みにくいものと押しにくいもの。
#[test]
#[ignore = "Chrome が要る"]
fn odd_pages_are_read_as_they_are() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[(
        "/",
        "<title>数 5 - Saved</title><p id=x></p><p>5</p><div>Saved</div>\
             <div><span>tanaka@corp.jp</span> <button>Edit</button> <a href=/>Logout</a></div>\
             <ul id=l><li>牛乳</li></ul><button onclick=\"l.innerHTML += '<li>牛乳</li>'\">足す</button>\
             <button style='pointer-events:none'>飾り</button>\
             <label>止めた種類 <select disabled><option>あ</option></select></label>\
             <label>音量 <input type=range min=0 max=9 value=4></label>\
             <label>切り替え <input type=checkbox style='opacity:0;width:0;height:0;margin:0' onchange=\"x.textContent = '切った'\"></label>\
             <p><label><input type=checkbox aria-label=規約 style='opacity:0;width:0;height:0;margin:0' onchange=\"x.textContent = '同意した'\"><a href='#terms' style='display:inline-block;width:600px'>利用規約</a>.</label></p>\
             <p><label style='display:inline-block'><input type=checkbox aria-label=隙間なし style='opacity:0;width:0;height:0;margin:0;position:absolute'><button onclick=\"x.textContent='消した'\">削除</button></label></p>\
             <iframe srcdoc=\"<body style='margin:0'><button style='display:block;height:30px' onclick=b.textContent='一を押した'>一</button><button style='display:block;height:30px' onclick=b.textContent='二を押した'>二</button><p id=b></p>\" style='padding:30px;transform:scale(.5)'></iframe>\
             <label>裏 <input oninput=\"document.title='裏'\"></label>\
             <label>裏の種類 <select onchange=\"document.title='裏'\"><option>a</option><option>b</option></select></label>\
             <button onclick=\"document.querySelector('dialog').showModal()\">開く</button>\
             <dialog><label>表 <input id=front autofocus></label></dialog>\
             <script>x.textContent = '😀太郎'.slice(0, 1) + '丸'; console.log('😀'.slice(0, 1), 'x'.repeat(2e7))</script>",
    )]);
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/", Width::Pc).unwrap();
    println!("{list}");
    for part in [
        "丸",
        " 5\n",
        "Saved",
        "button \"Edit\"",
        "link \"Logout\"",
        "=\"4\"",
    ] {
        assert!(
            list.contains(part) || list.contains(part.trim_start()),
            "{part}: {list}"
        );
    }
    assert!(!list.contains("tanaka"), "{list}");
    let added = click(&mut screen, &list, "\"足す\"").unwrap();
    assert!(
        added.contains("消えた行 0") && added.contains("牛乳"),
        "{added}"
    );
    let error = click(&mut screen, &list, "\"飾り\"").unwrap_err();
    assert!(error.contains("反応しない"), "{error}");
    let select = |at: String, text: &str| Act::Select {
        at,
        text: text.into(),
    };
    let at = number(&list, "\"止めた種類\"");
    let error = screen.page().act(&select(at, "あ")).unwrap_err();
    assert!(error.contains("disabled"), "{error}");
    let toggled = click(&mut screen, &list, "\"切り替え\"").unwrap();
    assert!(toggled.contains("切った"), "{toggled}");
    // <label> の中のリンクやボタンは押さない。
    let agreed = click(&mut screen, &list, "\"規約\"").unwrap();
    assert!(agreed.contains("同意した"), "{agreed}");
    assert!(!agreed.contains("#terms"), "{agreed}");
    let error = click(&mut screen, &list, "\"隙間なし\"").unwrap_err();
    assert!(error.contains("押せる所がない"), "{error}");
    // 余白と縮尺の付いた枠の中でも、頼んだものを押す。
    let framed = click(&mut screen, &list, "\"二\"").unwrap();
    assert!(framed.contains("二を押した"), "{framed}");
    // 窓の下の欄に入れても、窓の中の欄には入らない。
    let fill = Act::Fill {
        at: number(&list, "textbox \"裏\""),
        text: "裏へ".into(),
    };
    click(&mut screen, &list, "\"開く\"").unwrap();
    assert!(screen.page().act(&fill).unwrap_err().contains("重なって"));
    let at = number(&list, "\"裏の種類\"");
    assert!(
        screen
            .page()
            .act(&select(at, "b"))
            .unwrap_err()
            .contains("重なって")
    );
    let list = screen.page().look(None).unwrap();
    assert!(!list.contains("裏へ"), "{list}");
}

/// スマホの幅でも、隣のボタンやリンクへ寄らずに、頼んだものを押す。
#[test]
#[ignore = "Chrome が要る"]
fn a_phone_presses_what_was_asked() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[(
        "/",
        "<p id=x></p>\
         <p><label><input type=checkbox aria-label=同意 style='opacity:0;width:0;height:0;margin:0' onchange=\"x.textContent+='印'\"><button onclick=\"x.textContent+='消した'\">全部削除</button>.</label></p>\
         <p><span role=button id=s>+</span><a href='#away'>となり</a></p>\
         <script>document.addEventListener('click', (e) => { if (e.target.id === 's') x.textContent += '足した' })</script>",
    )]);
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/", Width::Phone).unwrap();
    let now = click(&mut screen, &list, "\"同意\"").unwrap();
    assert!(now.contains("印") && !now.contains("消した"), "{now}");
    let now = click(&mut screen, &list, "button \"+\"").unwrap();
    assert!(now.contains("足した") && !now.contains("#away"), "{now}");
}

/// 横にはみ出したページのスマホの幅でも、頼んだ行を押す（見えている所が、窓の中でずれる）。
#[test]
#[ignore = "Chrome が要る"]
fn a_wide_page_on_a_phone_presses_the_asked_row() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[(
        "/",
        "<meta name=viewport content='width=device-width, initial-scale=1'><p id=x></p>\
         <div id=l style='width:420px'></div>\
         <script>for (let i = 1; i <= 40; i++) l.innerHTML += `<p><button onclick=\"x.textContent='押した${i}番'\">編集${i}</button></p>`</script>",
    )]);
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/", Width::Phone).unwrap();
    for row in [3, 40, 21, 30, 9, 33, 1] {
        click(&mut screen, &list, &format!("\"編集{row}\"")).unwrap();
        let now = screen.page().look(None).unwrap();
        assert!(now.contains(&format!("押した{row}番")), "{row}: {now}");
    }
}

/// 押したあと・入れたあとに時間が切れたら、もう届いたかもしれないと言う。
#[test]
#[ignore = "Chrome が要る"]
fn an_unfinished_act_may_have_been_done() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[(
        "/",
        "<script>const busy = () => { const until = Date.now() + 3000; while (Date.now() < until); }</script>\
         <button onclick='setTimeout(busy, 0)'>あとで重い</button>\
         <input type=date aria-label=日 onchange='busy()'>\
         <input aria-label=文 oninput='busy()'>\
         <select aria-label=種 onchange='busy()'><option>a</option><option>b</option></select>",
    )]);
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/", Width::Pc).unwrap();
    let at = |part: &str| number(&list, part);
    for act in [
        Act::Click {
            at: at("\"あとで重い\""),
        },
        Act::Fill {
            at: at("\"日\""),
            text: "2027-01-02".into(),
        },
        Act::Fill {
            at: at("\"文\""),
            text: "あ".into(),
        },
        Act::Select {
            at: at("\"種\""),
            text: "b".into(),
        },
    ] {
        screen
            .page()
            .finish_by(Instant::now() + Duration::from_millis(1500));
        let error = screen.page().act(&act).unwrap_err();
        assert!(error.contains("届いたかもしれない"), "{act:?}: {error}");
        thread::sleep(Duration::from_secs(3));
    }
}

/// 確かめ終わらなかったときの答えは、ずっとは覚えない。
#[test]
fn an_unfinished_check_is_tried_again() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let checked = Checked::default();
    let ask = |run: fn() -> Result<(), probe::Failed>| checked.check_with(file.path(), run);
    let unknown = || Err(probe::Failed::Unknown("混んでいる".into()));
    assert_eq!(ask(unknown), Err("混んでいる".into()));
    // 続けて聞かれたら、起こさずに同じ答えを返す。
    assert_eq!(ask(|| panic!("起こした")), Err("混んでいる".into()));
    checked.0.lock().unwrap().as_mut().unwrap().until = Some(Instant::now());
    assert_eq!(
        ask(|| Err(probe::Failed::Leaks("届いた".into()))),
        Err("届いた".into())
    );
    assert!(checked.0.lock().unwrap().as_ref().unwrap().until.is_none());
    fs::write(file.path(), "新しい版").unwrap();
    assert_eq!(ask(|| Ok(())), Ok(()));
    assert_eq!(ask(unknown), Ok(()));
}

const FORM: &str = r#"<!doctype html><title>t</title>
<h1>見出し</h1>
<button onclick="document.querySelector('#modal').showModal()">開く</button>
<dialog id="modal"><p>窓の中</p><button onclick="this.closest('dialog').close()">閉じる</button></dialog>
<div style="position:relative"><button onclick="out('下')">下のボタン</button><div style="position:absolute;inset:0;background:#0008">覆い</div></div>
<button onclick="out(confirm('消す？') ? 'はい' : 'いいえ')">たずねる</button>
<button onclick="alert('知らせ'); out('済んだ')">知らせる</button>
<button onclick="window.open('/other')">別の窓</button>
<button onclick="console.error('こわれた', 42); setTimeout(() => { throw new Error('ばくはつ') })">失敗</button>
<button onclick="fetch('http://localhost:65001/x').catch(() => out('届かない'))">外へ</button>
<a href="/file">落とす</a>
<label>名前 <input value="前の値" oninput="out('名前 ' + this.value)"></label>
<label>日付 <input type="date" onchange="out('日付 ' + this.value)"></label>
<label>種類 <select onchange="out('種類 ' + this.value)"><option value="a">あ</option><option value="b">い</option></select></label>
<label>同意 <input type="checkbox" style="opacity:0;position:absolute" onchange="out('同意 ' + this.checked)"><span style="display:inline-block;width:40px;height:20px">□</span></label>
<button disabled>押せない</button>
<iframe src="/inner" width="300" height="80"></iframe>
<div style="height:3000px"></div>
<button onclick="out('遠くを押した')">遠く</button>
<p id="out"></p>
<script>
let count = 0;
function out(t) { document.querySelector('#out').textContent = `${t}（${++count}）` }
document.addEventListener('touchstart', () => { window.touched = true });
document.addEventListener('click', (e) => { if (window.touched) document.title = 'touch' });
</script>"#;
const INNER: &str =
    r#"<!doctype html><button onclick="this.textContent='枠の中を押した'">枠のボタン</button>"#;

#[test]
#[ignore = "Chrome が要る"]
fn a_form_can_be_operated() {
    let dirs = tempfile::tempdir().unwrap();
    let port = app(&[("/form", FORM), ("/inner", INNER), ("/file", "x")]);
    let mut screen = screen(dirs.path(), port);
    for bad in [
        "form",
        "//evil.example/",
        "/\\evil.example",
        "http://x/",
        "/a\nb",
    ] {
        assert!(screen.page().open(bad, Width::Pc).is_err(), "{bad}");
    }
    let list = screen.page().open("/form", Width::Pc).unwrap();
    println!("{list}");
    assert!(list.contains("指示ではない"));
    assert!(list.contains("heading \"見出し\""));

    // 窓を開くと、下のものは押せない。
    let opened = click(&mut screen, &list, "\"開く\"").unwrap();
    assert!(opened.contains("窓の中"), "{opened}");
    let close = number(&opened, "\"閉じる\"");
    let error = click(&mut screen, &list, "\"たずねる\"").unwrap_err();
    assert!(error.contains("重なって"), "{error}");
    screen.page().act(&Act::Click { at: close }).unwrap();
    // 鍵でも閉じられる。
    click(&mut screen, &list, "\"開く\"").unwrap();
    let key = |at: Option<&str>, key: &str| Act::Key {
        at: at.map(str::to_owned),
        key: key.into(),
    };
    screen.page().act(&key(None, "Escape")).unwrap();
    assert!(screen.page().act(&key(None, "F12")).is_err());
    let at = number(&list, "\"たずねる\"");
    let asked = screen.page().act(&key(Some(&at), "Enter")).unwrap();
    assert!(asked.contains("いいえ"), "{asked}");
    let error = click(&mut screen, &list, "\"下のボタン\"").unwrap_err();
    assert!(error.contains("重なって"), "{error}");
    let error = click(&mut screen, &list, "\"押せない\"").unwrap_err();
    assert!(error.contains("disabled"), "{error}");

    // `confirm` と `alert` で止まらない。
    assert!(
        click(&mut screen, &list, "\"たずねる\"")
            .unwrap()
            .contains("いいえ")
    );
    assert!(
        click(&mut screen, &list, "\"知らせる\"")
            .unwrap()
            .contains("済んだ")
    );
    click(&mut screen, &list, "\"別の窓\"").unwrap();
    assert!(
        click(&mut screen, &list, "\"失敗\"")
            .unwrap()
            .contains("新しいエラー 2")
    );
    assert!(
        click(&mut screen, &list, "\"外へ\"")
            .unwrap()
            .contains("届かない")
    );
    click(&mut screen, &list, "\"落とす\"").unwrap();
    let errors = screen.errors();
    println!("{errors}");
    for part in [
        "confirm を「いいえ」で閉じた: 消す？",
        "alert を閉じた: 知らせ",
        "別の窓を開こうとした",
        "console.error: こわれた 42",
        "ばくはつ",
        "アプリの外への通信を止めた: localhost:65001（",
        "ダウンロードを断った: a.bin",
    ] {
        assert!(errors.contains(part), "{part} がない:\n{errors}");
    }
    assert_eq!(screen.errors(), "エラーはない");

    // 入れる・選ぶ。
    let act = |screen: &mut Screen, act: Act| screen.page().act(&act).unwrap();
    let at = number(&list, "textbox \"名前\"");
    let text = "新しい 値".to_owned();
    assert!(
        act(
            &mut screen,
            Act::Fill {
                at: at.clone(),
                text
            }
        )
        .contains("名前 新しい 値")
    );
    let text = String::new();
    act(&mut screen, Act::Fill { at, text });
    assert!(!screen.page().look(None).unwrap().contains("新しい 値"));
    let at = number(&list, "\"日付\"");
    let text = "2026-12-24".to_owned();
    assert!(
        act(
            &mut screen,
            Act::Fill {
                at: at.clone(),
                text
            }
        )
        .contains("日付 2026-12-24")
    );
    let text = "あした".to_owned();
    assert!(screen.page().act(&Act::Fill { at, text }).is_err());
    let at = number(&list, "combobox \"種類\"");
    let text = "い".to_owned();
    assert!(
        act(
            &mut screen,
            Act::Select {
                at: at.clone(),
                text
            }
        )
        .contains("種類 b")
    );
    let text = "う".to_owned();
    let error = screen.page().act(&Act::Select { at, text }).unwrap_err();
    assert!(error.contains("あ / い"), "{error}");
    assert!(
        click(&mut screen, &list, "checkbox \"同意")
            .unwrap()
            .contains("同意 true")
    );

    // 枠の中と、画面の外のもの。
    assert!(
        click(&mut screen, &list, "\"枠のボタン\"")
            .unwrap()
            .contains("枠の中を押した")
    );
    assert!(
        click(&mut screen, &list, "\"遠く\"")
            .unwrap()
            .contains("遠くを押した")
    );
    let down = Act::Scroll {
        at: None,
        down: true,
    };
    assert!(screen.page().act(&down).unwrap_err().contains("送れない"));
    act(
        &mut screen,
        Act::Scroll {
            at: None,
            down: false,
        },
    );

    let photo = screen.page().photo().unwrap();
    assert_eq!(image::load_from_memory(&photo.png).unwrap().width(), 1280);

    // スマホの幅。
    let list = screen.page().open("/form", Width::Phone).unwrap();
    assert!(
        click(&mut screen, &list, "\"たずねる\"")
            .unwrap()
            .contains("いいえ")
    );
    let photo = screen.page().photo().unwrap();
    assert_eq!(photo.width, Width::Phone);
    let photo = image::load_from_memory(&photo.png).unwrap();
    assert_eq!((photo.width(), photo.height()), (390, 844));
}

/// 鍵の形の文字は、要素で割れていても返事に出ない。
#[test]
#[ignore = "Chrome が要る"]
fn secrets_on_the_page_are_hidden() {
    let dirs = tempfile::tempdir().unwrap();
    // 偽の値は、マージキューの検査に掛からないよう `@` で割っておく。
    let page = "<div><a href=/x><h3>h<span style='display:inline-block'>ghp_a1B2</span><span style='display:inline-block'>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</span></h3></a></div>\
         <button><img alt=鍵 src=/none><b>ghp_a1B2</b> <b style='display:inline-block'>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</b></button>\
         <p>ghp_a1B2<br>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</p>\
         <p>sk-@ant-api03-aB3dE5fG7hJ9kLmN2<br>pQ4rS6tU8vW-QwErTyUiOpAs<br>DfGhJkZxCvBnMmQqWwEeRrTt<br>Yy1Uu2Ii3Oo4</p>\
         <p><cite>ghp_a1B2</cite><dfn>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</dfn></p>\
         <p><ruby>ghp_a1B2</ruby>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8 gh@p_a1B2\u{200b}c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</p>\
         <table><tr><td>1<td>-----BE@GIN PRIVATE KEY-----<tr><td>2<td>MIIEvQIBADANBg<tr><td>3<td>-----END PRIVATE KEY-----</table>\
         <p>key ghp_a1B2<b>c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8</b></p>\
         <p id=x></p><p>token<span>ghp_z9Y8</span><span>x7W6v5U4t3S2r1Q0p9O8n7M6l5K4j3I2</span></p>\
         <a href=/gh@p_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8>先</a>\
         <script>for (const c of 'gh@p_Q1w2E3r4T5y6U7i8O9p0A1s2D3f4G5h6J7k8') {\
         const s = document.createElement('i'); s.textContent = c; document.querySelector('#x').append(s) }\
         console.error('gh@p_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8');\
         location.hash = 'gh@p_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8'</script>";
    let page = page.replace('@', "").leak();
    let port = app(Box::leak(Box::new([("/", &*page)])));
    let mut screen = screen(dirs.path(), port);
    let list = screen.page().open("/", Width::Pc).unwrap();
    let all = format!("{list}\n{}", screen.errors());
    println!("{all}");
    for part in [
        "c3D4", "x7W6", "ghp_", "E3r4", "e5F6", "MIIE", "BEGIN", "DfGh", "Yy1U",
    ] {
        assert!(!all.contains(part), "{part} が出た");
    }
    assert!(all.matches("伏字").count() >= 5);
}

/// 起こせないときは、わけを返し、何も残さない。
#[test]
fn a_missing_chrome_is_told() {
    let dirs = tempfile::tempdir().unwrap();
    let Err(error) = Screen::start(
        Path::new("/nonexistent/chrome"),
        &Nest::new(dirs.path()),
        1,
        || true,
    ) else {
        panic!("起きた");
    };
    assert!(error.contains("起こせない"), "{error}");
    assert_eq!(fs::read_dir(dirs.path()).unwrap().count(), 0);
}

/// 返事をしない Chrome の代わり。
pub fn silent_chrome(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let file = dir.join("silent-chrome");
    fs::write(&file, "#!/bin/sh\nexec sleep 60\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    file
}

/// 起こしている途中で返事をしない Chrome も、Deck を止めるときはすぐ止まる。そのあとは起こさない。
#[test]
fn a_silent_chrome_is_stopped_while_it_starts() {
    let home = tempfile::tempdir().unwrap();
    let dirs = home.path().join("dirs");
    let chrome = silent_chrome(home.path());
    let nest = Nest::new(&dirs);
    let began = Instant::now();
    thread::scope(|scope| {
        let starting = scope.spawn(|| Screen::start(&chrome, &nest, 1, || true).is_err());
        let checking = scope.spawn(|| Checked::default().check(&chrome, &nest).is_err());
        assert!(wait_until(|| {
            fs::read_dir(&dirs).is_ok_and(|dirs| dirs.count() == 2)
        }));
        thread::sleep(Duration::from_millis(200));
        nest.close();
        assert!(starting.join().unwrap() && checking.join().unwrap());
    });
    assert!(began.elapsed() < Duration::from_secs(10));
    assert_eq!(fs::read_dir(&dirs).unwrap().count(), 0);
    let error = Screen::start(&chrome, &nest, 1, || true).err().unwrap();
    assert!(error.contains("止めている途中"), "{error}");
    assert_eq!(fs::read_dir(&dirs).unwrap().count(), 0);
}

#[test]
fn settings_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("screen.json");
    assert_eq!(Settings::load(&file), Ok(None));
    let read = |text: &str| {
        fs::write(&file, text).unwrap();
        Settings::load(&file)
    };
    let settings = read(r#"{"chrome": "/opt/google/chrome/chrome", "later": 1}"#);
    assert_eq!(settings.unwrap().unwrap().max, 2);
    let settings = read(r#"{"chrome": "/c", "files": {"p": ["web/**", "index.html"]}}"#);
    let files = settings.unwrap().unwrap().files;
    assert_eq!(files["p"], ["web/**", "index.html"]);
    for bad in [
        r#"{"chrome": "chrome"}"#,
        r#"{"chrome": "/c", "max": 0}"#,
        r#"{"chrome": "/c", "max": 9}"#,
        r#"{"chrome": "/c", "files": {"p": ["web/**", "/etc/*"]}}"#,
        r#"{"chrome": "/c", "files": {"p": ["../x"]}}"#,
        r#"{"chrome": "/c", "files": {"p": [":(attr:x)"]}}"#,
        r#"{"chrome": "/c", "files": {"p": [""]}}"#,
        "{}",
    ] {
        assert!(read(bad).is_err(), "{bad}");
    }
}

/// 止まっている dev server には、ブラウザからもつながらない。
#[test]
#[ignore = "Chrome が要る"]
fn a_stopped_app_is_not_opened() {
    let dirs = tempfile::tempdir().unwrap();
    let running = Arc::new(AtomicBool::new(true));
    let seen = Arc::clone(&running);
    let port = app(&[("/", "<p>生きている</p>")]);
    let mut screen = Screen::start(&chrome(), &Nest::new(dirs.path()), port, move || {
        seen.load(Ordering::SeqCst)
    })
    .unwrap();
    assert!(
        screen
            .page()
            .open("/", Width::Pc)
            .unwrap()
            .contains("生きている")
    );
    running.store(false, Ordering::SeqCst);
    let opened = screen.page().open("/", Width::Pc);
    assert!(!opened.unwrap_or_default().contains("生きている"));
}
