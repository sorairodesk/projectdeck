//! 中継の試験。名前引きは偽物で、つなぐ先は手元の偽の相手。

use super::hello::sample;
use super::*;
use std::net::{IpAddr, Ipv4Addr};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicUsize;

const NAME: &str = "a.example";
const PUBLIC: &str = "1.1.1.1";

/// 名前を `addresses` に引き、どのアドレスへの接続も `server` につなぐ。
struct Fake {
    addresses: Vec<IpAddr>,
    server: TcpListener,
    resolved: AtomicUsize,
    connected: Mutex<Vec<SocketAddr>>,
    /// 名前を引くのにかかる時間。
    slow: Duration,
    /// 持っている間、名前引きと接続を止める。
    gate: Mutex<()>,
    /// 最後の接続に渡された、待つ長さ。
    waited: Mutex<Duration>,
}

impl Fake {
    fn new(addresses: &[&str], slow: Duration) -> Self {
        Self {
            addresses: addresses.iter().map(|a| a.parse().unwrap()).collect(),
            server: local(),
            resolved: AtomicUsize::new(0),
            connected: Mutex::default(),
            slow,
            gate: Mutex::default(),
            waited: Mutex::default(),
        }
    }
}

impl Net for Fake {
    fn resolve(&self, _: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        self.resolved.fetch_add(1, Ordering::SeqCst);
        thread::sleep(self.slow);
        drop(lock(&self.gate));
        Ok(self.addresses.iter().map(|a| (*a, port).into()).collect())
    }

    fn connect(&self, address: SocketAddr, wait: Duration) -> io::Result<TcpStream> {
        lock(&self.connected).push(address);
        *lock(&self.waited) = wait;
        drop(lock(&self.gate));
        TcpStream::connect(self.server.local_addr()?)
    }

    fn own_v6(&self) -> Vec<Ipv6Addr> {
        vec!["2400:1:2:3::5".parse().unwrap()]
    }
}

struct Bench {
    relay: Relay,
    at: SocketAddr,
    fake: Arc<Fake>,
}

impl Bench {
    fn new() -> Self {
        Self::with(&[PUBLIC], |_| {})
    }

    fn with(addresses: &[&str], edit: impl FnOnce(&mut Policy)) -> Self {
        Self::on(Fake::new(addresses, Duration::ZERO), edit)
    }

    fn on(fake: Fake, edit: impl FnOnce(&mut Policy)) -> Self {
        let mut policy = Policy::https(&["A.example"]);
        edit(&mut policy);
        let fake = Arc::new(fake);
        let listener = local();
        let at = listener.local_addr().unwrap();
        let relay = Relay::start_with(listener, policy, Arc::clone(&fake) as Arc<dyn Net>).unwrap();
        Self { relay, at, fake }
    }

    fn dial(&self) -> TcpStream {
        let stream = TcpStream::connect(self.at).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream
    }

    /// `CONNECT` を通し、偽の相手の側の口も返す。
    fn tunnel(&self) -> (TcpStream, TcpStream) {
        let mut client = self.dial();
        client.write_all(connect(NAME).as_bytes()).unwrap();
        assert!(answer(&mut client).starts_with("HTTP/1.1 200 "));
        (client, self.server())
    }

    /// TLS の始まりまで通した口。
    fn open(&self) -> (TcpStream, TcpStream) {
        let (mut client, mut server) = self.tunnel();
        send(&mut client, &mut server, &sample::hello(NAME));
        send(&mut server, &mut client, &sample::server_hello([7; 32]));
        (client, server)
    }

    fn server(&self) -> TcpStream {
        let (server, _) = self.fake.server.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        server
    }

    /// 1つだけの接続の記録を待つ。
    fn record(&self) -> Record {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let mut records = self.relay.take_records();
            if let Some(record) = records.pop() {
                assert!(records.is_empty());
                return record;
            }
            assert!(Instant::now() < end, "記録が来ない");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn local() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn connect(name: &str) -> String {
    format!("CONNECT {name}:443 HTTP/1.1\r\nHost: {name}:443\r\n\r\n")
}

/// 答えの頭（空行まで）。閉じられたら、そこまで。
fn answer(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut one = [0];
    while !bytes.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut one), Ok(1)) {
        bytes.push(one[0]);
    }
    String::from_utf8(bytes).unwrap()
}

/// 閉じられるまでに届いた物。閉じ方（FIN か RST か）は問わず、待ちの期限だけを失敗にする。
fn rest(stream: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Err(e) = stream.read_to_end(&mut bytes) {
        assert!(!retry(&e), "閉じられていない");
    }
    bytes
}

/// `from` から送った物が、そのまま `to` に届くのを見る。
fn send(from: &mut TcpStream, to: &mut TcpStream, bytes: &[u8]) {
    from.write_all(bytes).unwrap();
    assert_eq!(exactly(to, bytes.len()), bytes);
}

fn exactly(stream: &mut TcpStream, count: usize) -> Vec<u8> {
    let mut bytes = vec![0; count];
    stream.read_exact(&mut bytes).unwrap();
    bytes
}

#[test]
fn an_allowed_name_is_passed_both_ways() {
    let bench = Bench::new();
    let (mut client, mut server) = bench.tunnel();
    assert_eq!(
        *lock(&bench.fake.connected),
        [(PUBLIC.parse::<IpAddr>().unwrap(), 443).into()]
    );
    assert_eq!(
        bench.fake.resolved.load(Ordering::SeqCst),
        1,
        "引き直さない"
    );
    assert_eq!(
        bench.relay.counts(),
        Counts {
            received: 1,
            passed: 0
        }
    );

    let hello = sample::hello("A.Example");
    send(&mut client, &mut server, &hello);
    // ServerHello の前の知らせも届く。
    send(&mut server, &mut client, &[21, 3, 3, 0, 2, 1, 112]);
    let answer = sample::server_hello([7; 32]);
    send(&mut server, &mut client, &answer);
    send(&mut server, &mut client, b"welcome");
    assert_eq!(
        bench.relay.counts(),
        Counts {
            received: 1,
            passed: 1
        }
    );

    // 片方が送り終えても、もう片方の答えは届く。
    client.write_all(b"bye").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    assert_eq!(rest(&mut server), b"bye");
    server.write_all(b"late").unwrap();
    drop(server);
    assert_eq!(rest(&mut client), b"late");

    let record = bench.record();
    assert_eq!(
        (record.name.as_str(), record.outcome),
        (NAME, Outcome::Passed)
    );
    let received = 7 + answer.len() as u64 + 11;
    assert_eq!(
        (record.sent, record.received),
        (hello.len() as u64 + 3, received)
    );
}

#[test]
fn the_second_address_is_tried_when_the_first_fails() {
    /// 1つ目だけつながらない。
    struct Half(Fake);
    impl Net for Half {
        fn resolve(&self, name: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
            self.0.resolve(name, port)
        }
        fn connect(&self, address: SocketAddr, wait: Duration) -> io::Result<TcpStream> {
            if lock(&self.0.connected).is_empty() {
                lock(&self.0.connected).push(address);
                assert!(wait <= Duration::from_secs(5), "1つ目で使い切る：{wait:?}");
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            self.0.connect(address, wait)
        }
    }
    let half = Arc::new(Half(Fake::new(&["2606:4700::1", PUBLIC], Duration::ZERO)));
    let listener = local();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let _relay = Relay::start_with(listener, Policy::https(&[NAME]), half.clone()).unwrap();
    client.write_all(connect(NAME).as_bytes()).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 200 "));
    assert_eq!(lock(&half.0.connected).len(), 2);
}

#[test]
fn pieces_are_put_together_and_early_bytes_are_kept() {
    let bench = Bench::new();
    let hello = sample::hello(NAME);
    let all = [connect(NAME).as_bytes(), &hello, b"after"].concat();
    let arrives = || {
        let mut server = bench.server();
        assert_eq!(exactly(&mut server, hello.len()), hello);
        // 後ろの分は、相手が答えてから流れる。
        server.write_all(&sample::server_hello([7; 32])).unwrap();
        assert_eq!(exactly(&mut server, 5), b"after");
    };
    // 1バイトずつ。
    let mut client = bench.dial();
    client.set_nodelay(true).unwrap();
    for byte in &all {
        client.write_all(&[*byte]).unwrap();
    }
    assert!(answer(&mut client).starts_with("HTTP/1.1 200 "));
    arrives();
    // 答えを待たずに、全部を1度に。
    let mut client = bench.dial();
    client.write_all(&all).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 200 "));
    arrives();
}

#[test]
fn a_long_body_arrives_whole() {
    let bench = Bench::new();
    let (client, server) = bench.open();
    let body: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    thread::scope(|scope| {
        for (from, to) in [(&client, &server), (&server, &client)] {
            let body = &body;
            scope.spawn(move || {
                let mut from = from;
                from.write_all(body).unwrap();
            });
            scope.spawn(move || {
                let (mut to, mut got) = (to, vec![0; body.len()]);
                to.read_exact(&mut got).unwrap();
                assert!(got == *body);
            });
        }
    });
}

#[test]
fn names_outside_the_list_are_refused_before_any_lookup() {
    let bench = Bench::new();
    for target in [
        "b.example:443",
        "a.example:80",
        "a.example:444",
        "a.example.:443",
        "x.a.example:443",
        "xa.example:443",
        "1.1.1.1:443",
        "127.0.0.1:443",
        "2130706433:443",
        "[::1]:443",
    ] {
        let mut client = bench.dial();
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())
            .unwrap();
        assert!(answer(&mut client).starts_with("HTTP/1.1 403 "), "{target}");
        assert_eq!(rest(&mut client), b"");
        assert_eq!(bench.record().outcome, Outcome::NotAllowed, "{target}");
    }
    // 一覧に書いてしまっても、IP の形は通さない。
    let bench = Bench::with(&[PUBLIC], |p| p.allow.push((PUBLIC.into(), 443)));
    let mut client = bench.dial();
    client.write_all(connect(PUBLIC).as_bytes()).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 403 "));
    assert_eq!(bench.fake.resolved.load(Ordering::SeqCst), 0);
    assert_eq!(
        bench.relay.counts(),
        Counts {
            received: 1,
            passed: 0
        }
    );
}

#[test]
fn one_inner_address_refuses_the_whole_name() {
    for bad in [
        "127.0.0.1",
        "192.168.1.1",
        "100.100.1.1",
        "::1",
        "fd7a::1",
        "::ffff:10.0.0.1",
        // 同じ LAN の機器の、グローバルなアドレス。
        "2400:1:2:3::9",
    ] {
        for addresses in [[bad, PUBLIC], [PUBLIC, bad]] {
            let bench = Bench::with(&addresses, |_| {});
            let mut client = bench.dial();
            client.write_all(connect(NAME).as_bytes()).unwrap();
            assert!(
                answer(&mut client).starts_with("HTTP/1.1 403 "),
                "{addresses:?}"
            );
            assert_eq!(bench.record().outcome, Outcome::InnerAddress);
            assert!(lock(&bench.fake.connected).is_empty(), "{addresses:?}");
        }
    }
}

#[test]
fn a_real_lookup_of_this_machine_is_refused() {
    let listener = local();
    let at = listener.local_addr().unwrap();
    let relay = Relay::start(listener, Policy::https(&["localhost"])).unwrap();
    let mut client = TcpStream::connect(at).unwrap();
    client.write_all(connect("localhost").as_bytes()).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 403 "));
    assert_eq!(rest(&mut client), b"");
    let records = relay.take_records();
    assert_eq!(
        records.iter().map(|r| r.outcome).collect::<Vec<_>>(),
        [Outcome::InnerAddress]
    );
}

#[test]
fn a_name_without_addresses_is_unreachable() {
    let bench = Bench::with(&[], |_| {});
    let mut client = bench.dial();
    client.write_all(connect(NAME).as_bytes()).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 502 "));
    assert_eq!(bench.record().outcome, Outcome::Unreachable);
}

#[test]
fn other_requests_are_refused() {
    let bench = Bench::new();
    let long = format!(
        "CONNECT {NAME}:443 HTTP/1.1\r\nX: {}",
        "x".repeat(head::MAX_HEAD)
    );
    for (request, status) in [
        ("GET http://a.example/ HTTP/1.1\r\n\r\n", "405"),
        ("POST / HTTP/1.1\r\nHost: a.example\r\n\r\n", "405"),
        ("hello\r\n\r\n", "400"),
        (&long[..head::MAX_HEAD], "431"),
    ] {
        let mut client = bench.dial();
        client.write_all(request.as_bytes()).unwrap();
        assert!(
            answer(&mut client).starts_with(&format!("HTTP/1.1 {status} ")),
            "{status}"
        );
        let record = bench.record();
        assert_eq!(
            (record.name.as_str(), record.outcome),
            ("", Outcome::BadRequest)
        );
    }
    assert_eq!(bench.fake.resolved.load(Ordering::SeqCst), 0);
}

#[test]
fn only_a_hello_with_the_same_name_reaches_the_server() {
    let hidden = [sample::names(&[NAME]), sample::extension(0xfe0d, &[0])].concat();
    let whole = sample::message(&sample::names(&[NAME]));
    // 2つの記録に分けた ClientHello。
    let split = [sample::record(&whole[..20]), sample::record(&whole[20..])].concat();
    for first in [
        sample::hello("b.example"),
        sample::hello("a.example."),
        sample::hello(""),
        sample::record(&sample::message(&[])),
        sample::record(&sample::message(&hidden)),
        split,
        // ほかの記録が先に来る。
        [&[20, 3, 3, 0, 1, 1], sample::hello(NAME).as_slice()].concat(),
        b"GET / HTTP/1.1\r\nHost: a.example\r\n\r\n".to_vec(),
        b"SSH-2.0-x\r\n".to_vec(),
        // 長すぎる記録。
        vec![22, 3, 1, 0x40, 1, 1],
    ] {
        let bench = Bench::new();
        let (mut client, mut server) = bench.tunnel();
        client.write_all(&first).unwrap();
        assert_eq!(rest(&mut server), b"", "{first:?}");
        assert_eq!(rest(&mut client), b"", "{first:?}");
        assert_eq!(bench.relay.counts().passed, 0);
        assert_eq!(bench.record().outcome, Outcome::BadTls);
    }
}

#[test]
fn the_server_cannot_speak_before_the_hello() {
    let bench = Bench::with(&[PUBLIC], |p| p.head_wait = Duration::from_millis(300));
    let (mut client, mut server) = bench.tunnel();
    server.write_all(b"first").unwrap();
    // 何も送らなければ、期限で切れる。
    assert_eq!(rest(&mut client), b"");
    assert_eq!(bench.record().outcome, Outcome::BadTls);
    // 相手が ServerHello を返さないときも、2通目の ClientHello が来ないときも。
    for answer in [vec![], sample::retry()] {
        let (mut client, mut server) = bench.tunnel();
        send(&mut client, &mut server, &sample::hello(NAME));
        send(&mut server, &mut client, &answer);
        assert_eq!(rest(&mut client), b"");
        assert_eq!(bench.record().outcome, Outcome::BadTls);
    }
}

#[test]
fn a_slow_head_is_cut_at_the_deadline() {
    let bench = Bench::with(&[PUBLIC], |p| p.head_wait = Duration::from_millis(300));
    let start = Instant::now();
    // 少しずつ届いても、期限は延びない。
    for tls in [false, true] {
        let (mut client, bytes) = if tls {
            (bench.tunnel().0, sample::hello(NAME))
        } else {
            (bench.dial(), connect(NAME).into_bytes())
        };
        for byte in bytes {
            if client.write_all(&[byte]).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(rest(&mut client), b"");
    }
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(bench.relay.counts().passed, 0);
}

#[test]
fn one_deadline_covers_the_head_the_lookup_and_the_hello() {
    let secs = Duration::from_secs;
    let bench = Bench::on(Fake::new(&[PUBLIC], secs(2)), |p| p.head_wait = secs(4));
    let start = Instant::now();
    let (mut client, _server) = bench.tunnel();
    let waited = *lock(&bench.fake.waited);
    assert!(waited <= secs(2), "{waited:?}");
    // 段ごとに数え直すと、ここから4秒かかる。
    assert_eq!(rest(&mut client), b"");
    assert!(start.elapsed() < Duration::from_millis(5500));
    assert_eq!(bench.record().outcome, Outcome::BadTls);

    // 名前引きで使い切れば、つながない。
    let slow = Fake::new(&[PUBLIC], Duration::from_millis(400));
    let bench = Bench::on(slow, |p| p.head_wait = Duration::from_millis(200));
    let mut client = bench.dial();
    client.write_all(connect(NAME).as_bytes()).unwrap();
    assert!(answer(&mut client).starts_with("HTTP/1.1 502 "));
    assert!(lock(&bench.fake.connected).is_empty());
}

#[test]
fn silence_cuts_the_connection_but_one_way_traffic_does_not() {
    let bench = Bench::with(&[PUBLIC], |p| p.idle_wait = Duration::from_secs(2));
    let (mut client, mut server) = bench.open();
    // 送り側が黙っていても、受け側に流れている間は切らない。
    for _ in 0..15 {
        thread::sleep(Duration::from_millis(200));
        server.write_all(b".").unwrap();
        assert_eq!(exactly(&mut client, 1), b".");
    }
    let start = Instant::now();
    assert_eq!(rest(&mut client), b"");
    assert_eq!(rest(&mut server), b"");
    assert!(start.elapsed() > Duration::from_secs(1));
    assert_eq!(bench.record().outcome, Outcome::Passed);
}

#[test]
fn the_number_of_connections_is_limited() {
    let bench = Bench::with(&[PUBLIC], |p| p.max_connections = 2);
    let (first, _first_server) = bench.tunnel();
    let _second = bench.tunnel();
    assert!(answer(&mut bench.dial()).starts_with("HTTP/1.1 503 "));
    assert_eq!(bench.record().outcome, Outcome::Busy);
    assert_eq!(bench.relay.counts().received, 3);
    // 1つ終われば、また受ける。
    drop(first);
    assert_eq!(bench.record().outcome, Outcome::BadTls);
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let mut client = bench.dial();
        // 断りの答えは、要求より先に来ることがある。
        let _ = client.write_all(connect(NAME).as_bytes());
        if answer(&mut client).starts_with("HTTP/1.1 200 ") {
            break;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn dropping_the_relay_closes_everything() {
    let bench = Bench::new();
    let (mut client, mut server) = bench.open();
    // 頭を待っているものと、TLS を待っているものも。
    let mut early = bench.dial();
    early.write_all(b"CONN").unwrap();
    let (mut waiting, mut waiting_server) = bench.tunnel();

    drop(bench.relay);
    // ほかの試験が子を起こす途中は、その子が口の写しを持っていることがある。
    let end = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(bench.at).is_ok() {
        assert!(Instant::now() < end, "待ち受けが残っている");
        thread::sleep(Duration::from_millis(10));
    }
    for stream in [
        &mut client,
        &mut server,
        &mut early,
        &mut waiting,
        &mut waiting_server,
    ] {
        assert_eq!(rest(stream), b"");
    }
}

#[test]
fn the_name_is_checked_again_when_the_server_asks_for_another_hello() {
    let again = sample::hello(NAME);
    let other = sample::hello("b.example");
    let changed: &[u8] = &[20, 3, 3, 0, 1, 1];
    let warning: &[u8] = &[21, 3, 3, 0, 2, 1, 90];
    // 早く送りすぎたデータは、相手が読み捨てて、次の ClientHello を待つ。
    let early: &[u8] = &[23, 3, 3, 0, 3, 1, 2, 3];
    let whole = sample::message(&sample::names(&["b.example"]));
    let split = [sample::record(&whole[..20]), sample::record(&whole[20..])].concat();
    let finished: &[u8] = &[22, 3, 3, 0, 4, 20, 0, 0, 0];
    let ahead = [changed, warning, early].concat();
    for (before, second, passes) in [
        (&[][..], &again, true),
        (&ahead, &again, true),
        (&[], &other, false),
        (changed, &other, false),
        (early, &other, false),
        (&ahead, &other, false),
        (&[], &split, false),
        // ClientHello の代わりに、ほかのやりとりを挟む。
        (&[], &[finished, &other].concat(), false),
        (&[], &b"GET / HTTP/1.1\r\n\r\n".to_vec(), false),
    ] {
        // 求められる前に続けて送っても、求められてから送っても同じ。
        for hurry in [false, true] {
            let bench = Bench::new();
            let (mut client, mut server) = bench.tunnel();
            let rest_of = [before, second].concat();
            let first = sample::hello(NAME);
            client.write_all(&first).unwrap();
            if hurry {
                client.write_all(&rest_of).unwrap();
            }
            assert_eq!(exactly(&mut server, first.len()), first);
            send(&mut server, &mut client, &sample::retry());
            if !hurry {
                client.write_all(&rest_of).unwrap();
            }
            assert_eq!(exactly(&mut server, before.len()), before);
            if passes {
                assert_eq!(exactly(&mut server, second.len()), *second);
                send(&mut server, &mut client, &sample::server_hello([7; 32]));
                send(&mut client, &mut server, b"after");
                assert_eq!(bench.relay.counts().passed, 1);
            } else {
                assert_eq!(rest(&mut server), b"", "{rest_of:?}");
                assert_eq!(rest(&mut client), b"");
                assert_eq!(bench.record().outcome, Outcome::BadTls);
                assert_eq!(bench.relay.counts().passed, 0);
            }
        }
    }
}

#[test]
fn an_answer_that_is_not_a_server_hello_is_cut() {
    let mut other = sample::server_hello([7; 32]);
    other[5] = 4;
    for answer in [
        other,
        vec![22, 3, 3, 0, 4, 2, 0, 0, 0],
        vec![20, 3, 3, 0, 1, 1],
        b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
    ] {
        let bench = Bench::new();
        let (mut client, mut server) = bench.tunnel();
        send(&mut client, &mut server, &sample::hello(NAME));
        server.write_all(&answer).unwrap();
        assert_eq!(rest(&mut client), b"", "{answer:?}");
        assert_eq!(rest(&mut server), b"");
        assert_eq!(bench.record().outcome, Outcome::BadTls);
    }
}

/// 本物の TLS（OpenSSL）が通る。選び直しが起きるものも。証明書は使わず、合言葉（PSK）でつなぐ。
#[test]
fn real_tls_gets_through_with_and_without_another_hello() {
    /// 相手が手元の OpenSSL。
    struct OpenSsl(SocketAddr);
    impl Net for OpenSsl {
        fn resolve(&self, _: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
            Ok(vec![(PUBLIC.parse::<IpAddr>().unwrap(), port).into()])
        }
        fn connect(&self, _: SocketAddr, wait: Duration) -> io::Result<TcpStream> {
            TcpStream::connect_timeout(&self.0, wait)
        }
    }
    let openssl = |args: &str| {
        let mut command = Command::new("openssl");
        command.args(args.split(' ')).args(["-psk", "0123456789ab"]);
        command.stdin(Stdio::null()).stderr(Stdio::null());
        command
    };
    if Command::new("openssl").arg("version").output().is_err() {
        eprintln!("openssl がないので、試さない");
        return;
    }
    for (server, client, hellos) in [
        ("-tls1_3 -groups X25519", "-tls1_3 -groups X25519:P-384", 1),
        ("-tls1_3 -groups P-384", "-tls1_3 -groups X25519:P-384", 2),
        ("-tls1_2", "-tls1_2 -cipher PSK-AES128-GCM-SHA256", 1),
    ] {
        // 空いている番号を借りて、すぐ返す。
        let at = local().local_addr().unwrap();
        let listen = format!("s_server -accept {at} -nocert -quiet -naccept 1 {server}");
        let mut server = openssl(&listen).stdout(Stdio::null()).spawn().unwrap();
        let listener = local();
        let proxy = listener.local_addr().unwrap();
        let net = Arc::new(OpenSsl(at));
        let relay = Relay::start_with(listener, Policy::https(&[NAME]), net).unwrap();
        let dial =
            format!("s_client -proxy {proxy} -connect {NAME}:443 -servername {NAME} -msg {client}");
        // 相手が待ち受けるまで、つなぎ直す。
        let end = Instant::now() + Duration::from_secs(20);
        let said = loop {
            let out = openssl(&dial).output().unwrap();
            if relay.counts().passed == 1 || Instant::now() > end {
                break String::from_utf8_lossy(&out.stdout).into_owned();
            }
            thread::sleep(Duration::from_millis(50));
        };
        let _ = server.kill();
        let _ = server.wait();
        let seen = |mark: &str, name: &str| {
            let line = |line: &&str| line.starts_with(mark) && line.ends_with(name);
            said.lines().filter(line).count()
        };
        assert_eq!(seen(">>>", ", ClientHello"), hellos, "{client}\n{said}");
        assert_eq!(seen("<<<", ", Finished"), 1, "{client}\n{said}");
    }
}

#[test]
fn a_stuck_lookup_gives_up_its_seat_but_stays_counted() {
    let bench = Bench::with(&[PUBLIC], |p| {
        p.max_connections = 2;
        p.head_wait = Duration::from_millis(300);
    });
    let gate = lock(&bench.fake.gate);
    // 3つ目からは、引き始めもしない。
    for lookups in [1, 2, 2, 2] {
        let start = Instant::now();
        let mut client = bench.dial();
        client.write_all(connect(NAME).as_bytes()).unwrap();
        assert!(answer(&mut client).starts_with("HTTP/1.1 502 "));
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(bench.record().outcome, Outcome::Unreachable);
        assert_eq!(bench.fake.resolved.load(Ordering::SeqCst), lookups);
    }
    // 終われば、また引ける。
    drop(gate);
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let mut client = bench.dial();
        client.write_all(connect(NAME).as_bytes()).unwrap();
        if answer(&mut client).starts_with("HTTP/1.1 200 ") {
            break;
        }
        assert!(Instant::now() < end);
    }
}

#[test]
fn a_connection_made_while_the_relay_closes_is_closed_too() {
    let bench = Bench::new();
    let mut client = bench.dial();
    let gate = lock(&bench.fake.gate);
    client.write_all(connect(NAME).as_bytes()).unwrap();
    drop(gate);
    let gate = loop {
        let gate = lock(&bench.fake.gate);
        if !lock(&bench.fake.connected).is_empty() {
            break gate;
        }
        drop(gate);
        thread::yield_now();
    };
    // つなぐ途中（か、つないだ直後）で捨てる。
    drop(bench.relay);
    drop(gate);
    assert!(!answer(&mut client).contains(" 502 "));
    bench.fake.server.set_nonblocking(true).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut server = loop {
        if let Ok((server, _)) = bench.fake.server.accept() {
            break server;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    };
    server.set_nonblocking(false).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    assert_eq!(rest(&mut server), b"");
}

#[test]
fn closing_gives_the_records_of_what_was_open() {
    let bench = Bench::new();
    let (_client, _server) = bench.open();
    let (_waiting, _waiting_server) = bench.tunnel();
    let mut outcomes: Vec<_> = bench.relay.close().iter().map(|r| r.outcome).collect();
    outcomes.sort_by_key(|outcome| *outcome != Outcome::Passed);
    assert_eq!(outcomes, [Outcome::Passed, Outcome::BadTls]);
}

#[test]
fn refused_requests_do_not_push_out_what_was_sent() {
    let bench = Bench::new();
    drop(bench.open());
    let end = Instant::now() + Duration::from_secs(20);
    while lock(&bench.relay.shared.records).is_empty() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
    let refused = |name: String| Record {
        at: SystemTime::now(),
        name,
        outcome: Outcome::NotAllowed,
        sent: 0,
        received: 0,
    };
    for n in 0..=MAX_RECORDS {
        bench.relay.shared.record(refused(n.to_string()));
    }
    let records = bench.relay.take_records();
    assert_eq!(records.len(), MAX_RECORDS);
    assert_eq!(records[0].outcome, Outcome::Passed);
    // 断ったものは、古い順に捨てる。
    assert_eq!(records[1].name, "2");
}

/// 読まない相手へ、書けなくなるまで書く。`true` なら、期限で切られた。
fn flood(stream: &mut TcpStream) -> bool {
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let chunk = vec![0; 1 << 20];
    loop {
        if let Err(e) = stream.write_all(&chunk) {
            return !retry(&e);
        }
    }
}

#[test]
fn a_side_that_stops_reading_is_cut() {
    let short = |p: &mut Policy| p.idle_wait = Duration::from_millis(500);
    // 反対向きは送り終えているので、書く側の期限だけが頼り。
    for to_client in [true, false] {
        let bench = Bench::with(&[PUBLIC], short);
        let (client, server) = bench.open();
        let (mut writer, reader) = if to_client {
            (server, client)
        } else {
            (client, server)
        };
        reader.shutdown(Shutdown::Write).unwrap();
        assert_eq!(rest(&mut writer), b"");
        assert!(flood(&mut writer), "{to_client}");
        assert_eq!(bench.record().outcome, Outcome::Passed);
    }
}

#[test]
fn when_one_way_is_cut_the_other_ends_too() {
    let bench = Bench::with(&[PUBLIC], |p| p.idle_wait = Duration::from_secs(1));
    let (mut client, mut server) = bench.open();
    // 相手は読まないが、送り続けるので、途切れにはならない。
    let sender = thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(20);
        while server.write_all(b".").is_ok() {
            assert!(Instant::now() < end, "閉じられない");
            thread::sleep(Duration::from_millis(50));
        }
    });
    assert!(flood(&mut client));
    sender.join().unwrap();
    assert_eq!(bench.record().outcome, Outcome::Passed);
}
