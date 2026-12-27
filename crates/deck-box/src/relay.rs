//! 箱からの、たった1本の出口。`CONNECT` だけを受け、一覧にある名前へだけつなぐ。
//!
//! 1. 名前と番号が一覧にあるか。
//! 2. 名前を引いた結果に、PC の中や LAN のアドレスが1つもないか。つなぐのは、確かめたそのアドレス
//!    （引き直すと、違う答えが返ることがある）。
//! 3. つないだ後の TLS の始まりが、同じ名前を名乗っているか（共用の配信網で、別の名前へ行かせないため）。
//!    相手が選び直し（HelloRetryRequest）を求めると、名乗りはもう1度、暗号化せずに送られる。それも見る。
//!
//! 3 の後の中身は暗号化されていて見えない。次の2つは止められない。
//!
//! - 同じ宛先へ、別の人の鍵で送ること。
//! - 暗号の中の `Host`・`:authority` に、別の名前を書くこと（TLS 1.2 の再交渉も同じ）。外から見える名前と
//!   違っても受ける相手なら、同じアドレスが受け持つ別の名前へ届く。
//!
//! 接続1つにつき、スレッドは2つまで（名前を引く間は、そのための1つが付く）。数は
//! [`Policy::max_connections`] で限る。

mod address;
mod head;
mod hello;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use rustix::event::{PollFd, PollFlags, poll};

/// 残しておく記録の数。
const MAX_RECORDS: usize = 1000;

/// 通してよい相手と、使い切りを防ぐ上限。
#[derive(Clone, Debug)]
pub struct Policy {
    /// 小文字の名前と番号。
    pub allow: Vec<(String, u16)>,
    /// 同時の接続。期限で諦めた後も OS の中で続く名前引きの数も、これで限る。
    pub max_connections: usize,
    /// 受けてから、TLS の始まり（相手の ServerHello か、2通目の ClientHello）を確かめるまでの全体。
    /// 名前を引いてつなぐ間も入る。
    pub head_wait: Duration,
    /// どちら向きにも何も流れない時間。
    pub idle_wait: Duration,
}

impl Policy {
    /// `names` の 443 だけを通す。
    pub fn https(names: &[&str]) -> Self {
        Self {
            allow: names
                .iter()
                .map(|n| (n.to_ascii_lowercase(), 443))
                .collect(),
            max_connections: 32,
            head_wait: Duration::from_secs(10),
            idle_wait: Duration::from_secs(15 * 60),
        }
    }
}

/// 始めてからの数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// 受けた接続（断ったものも含む）。
    pub received: u64,
    /// 名前を確かめ終えて、両向きに流し始めた接続（[`Outcome::Passed`]）。
    pub passed: u64,
}

/// 接続1つの結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 相手へ流した。
    Passed,
    /// 同時の接続の上限。
    Busy,
    /// 要求を読めないか、`CONNECT` ではない。
    BadRequest,
    /// 一覧にない。
    NotAllowed,
    /// 名前の先に、つないではいけないアドレスがある。
    InnerAddress,
    /// 名前を引けないか、つながらない。
    Unreachable,
    /// TLS の始まりが、同じ名前を名乗っていないか、読めないか、期限までに揃わない。
    BadTls,
}

/// 接続1つの記録。中身は残さない。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub at: SystemTime,
    /// 頼まれた名前。名前の形でなければ空。
    pub name: String,
    pub outcome: Outcome,
    /// 相手へ送った量と、相手から受けた量（バイト）。
    pub sent: u64,
    pub received: u64,
}

/// 動いている中継。捨てると、待ち受けも、つながっている全部も閉じる。最後の記録まで要るなら [`Relay::close`]。
pub struct Relay {
    shared: Arc<Shared>,
    /// 閉じると、受ける側が起きて終わる。
    wake: Option<UnixStream>,
    acceptor: Option<JoinHandle<()>>,
}

impl Relay {
    pub fn start(listener: TcpListener, policy: Policy) -> io::Result<Self> {
        Self::start_with(listener, policy, Arc::new(Internet))
    }

    /// 名前引きとつなぐ所を替えて始める。一覧と、アドレスと、TLS の名前の確かめは変わらない。
    pub fn start_with(
        listener: TcpListener,
        policy: Policy,
        net: Arc<dyn Net>,
    ) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let (wake, woken) = UnixStream::pair()?;
        let shared = Arc::new(Shared {
            policy,
            net,
            live: Mutex::default(),
            ended: Condvar::new(),
            lookups: Arc::default(),
            records: Mutex::default(),
            received: AtomicU64::new(0),
            passed: AtomicU64::new(0),
        });
        let acceptor = thread::Builder::new()
            .name("deck-box-relay".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || accept_all(&listener, &woken, &shared)
            })?;
        Ok(Self {
            shared,
            wake: Some(wake),
            acceptor: Some(acceptor),
        })
    }

    pub fn counts(&self) -> Counts {
        Counts {
            received: self.shared.received.load(Ordering::SeqCst),
            passed: self.shared.passed.load(Ordering::SeqCst),
        }
    }

    /// 終わった接続の記録を、古い順に取り出す。
    ///
    /// 残すのは1000件まで。あふれたら、相手へ何も送っていないものから捨てる（断られる要求を続けて、通した記録を
    /// 押し流させないため）。まだつながっているものは入らない。
    pub fn take_records(&self) -> Vec<Record> {
        lock(&self.shared.records).drain(..).collect()
    }

    /// 全部閉じ、つながっていたものの記録も揃えて返す。名前を引くか、つなぐ途中のものがあれば、長くて
    /// [`Policy::head_wait`] だけ待つ。
    pub fn close(mut self) -> Vec<Record> {
        self.shut();
        let live = lock(&self.shared.live);
        let live = self.shared.ended.wait_while(live, |live| !live.is_empty());
        drop(live);
        self.take_records()
    }

    fn shut(&mut self) {
        self.wake = None;
        if let Some(acceptor) = self.acceptor.take() {
            // 待ち受けが閉じるまで待つ。
            let _ = acceptor.join();
        }
        // ここより後に相手とつなぎ終えたものは、受けた側へ答えを書けずに終わる。
        for stream in lock(&self.shared.live).values().flatten() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.shut();
    }
}

/// 名前引きと接続。手元の偽の相手で試すときに替える。
pub trait Net: Send + Sync {
    fn resolve(&self, name: &str, port: u16) -> io::Result<Vec<SocketAddr>>;
    /// `wait` は、つながるのを待つ長さの上限。
    fn connect(&self, address: SocketAddr, wait: Duration) -> io::Result<TcpStream>;
    /// この PC の IPv6 のアドレス。同じ /64 の相手は、LAN の機器とみなして断る。
    fn own_v6(&self) -> Vec<Ipv6Addr> {
        address::own_v6()
    }
}

struct Internet;

impl Net for Internet {
    fn resolve(&self, name: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        Ok((name, port).to_socket_addrs()?.collect())
    }

    fn connect(&self, address: SocketAddr, wait: Duration) -> io::Result<TcpStream> {
        TcpStream::connect_timeout(&address, wait)
    }
}

struct Shared {
    policy: Policy,
    net: Arc<dyn Net>,
    /// つながっているもの（接続の番号 → 両側のソケット）。
    live: Mutex<HashMap<u64, Vec<Arc<TcpStream>>>>,
    /// `live` から1つ減った。
    ended: Condvar,
    /// 動いている名前引きが1つずつ持つ印。持ち主の数で数える。
    lookups: Arc<()>,
    records: Mutex<VecDeque<Record>>,
    received: AtomicU64,
    passed: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn record(&self, record: Record) {
        let mut records = lock(&self.records);
        if records.len() == MAX_RECORDS {
            let oldest = records.iter().position(|record| record.sent == 0);
            records.remove(oldest.unwrap_or(0));
        }
        records.push_back(record);
    }
}

fn accept_all(listener: &TcpListener, woken: &UnixStream, shared: &Arc<Shared>) {
    for id in 0.. {
        let client = loop {
            let mut waits = [
                PollFd::new(listener, PollFlags::IN),
                PollFd::new(woken, PollFlags::IN),
            ];
            let polled = poll(&mut waits, None);
            if !waits[1].revents().is_empty() {
                return;
            }
            match polled
                .map_err(io::Error::from)
                .and_then(|_| listener.accept())
            {
                Ok((client, _)) => break client,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                // 口が足りないときなど。空くまで、間を置いてやり直す。
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        };
        let at = SystemTime::now();
        shared.received.fetch_add(1, Ordering::SeqCst);
        let client = Arc::new(client);
        let connection = Connection {
            shared: Arc::clone(shared),
            id,
            client: Arc::clone(&client),
        };
        let mut live = lock(&shared.live);
        let busy = live.len() >= shared.policy.max_connections;
        if !busy {
            live.insert(id, vec![client]);
        }
        drop(live);
        if busy {
            connection.refuse("503 Service Unavailable");
            shared.record(Record {
                at,
                name: String::new(),
                outcome: Outcome::Busy,
                sent: 0,
                received: 0,
            });
            continue;
        }
        // 起こせなければ、`connection` が捨てられて閉じる。
        let _ = thread::Builder::new().spawn(move || {
            let mut record = Record {
                at,
                name: String::new(),
                outcome: Outcome::BadRequest,
                sent: 0,
                received: 0,
            };
            record.outcome = connection
                .serve(&mut record)
                .unwrap_or_else(|refused| refused);
            connection.shared.record(record);
        });
    }
}

/// 受けた接続1つ。捨てると、席を空ける。
struct Connection {
    shared: Arc<Shared>,
    id: u64,
    client: Arc<TcpStream>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        lock(&self.shared.live).remove(&self.id);
        self.shared.ended.notify_all();
    }
}

impl Connection {
    /// 断るときは `Err`。
    fn serve(&self, record: &mut Record) -> Result<Outcome, Outcome> {
        let policy = &self.shared.policy;
        let _ = self.client.set_write_timeout(Some(policy.idle_wait));

        let mut bytes = Vec::new();
        let deadline = Instant::now() + policy.head_wait;
        let end = loop {
            if let Some(end) = head::end(&bytes) {
                break end;
            }
            let room = head::MAX_HEAD - bytes.len();
            if room == 0 {
                self.refuse("431 Request Header Fields Too Large");
                return Err(Outcome::BadRequest);
            }
            read_more(&self.client, &mut bytes, room, deadline).ok_or(Outcome::BadRequest)?;
        };
        let (name, port) = head::target(&bytes[..end]).map_err(|bad| match bad {
            head::Bad::Request => self.refused("400 Bad Request", Outcome::BadRequest),
            head::Bad::Method => self.refused("405 Method Not Allowed", Outcome::BadRequest),
            head::Bad::Name => self.refused("403 Forbidden", Outcome::NotAllowed),
        })?;
        record.name.clone_from(&name);
        if !policy.allow.iter().any(|(n, p)| (n, *p) == (&name, port)) {
            return Err(self.refused("403 Forbidden", Outcome::NotAllowed));
        }

        let server = self.reach(&name, port, deadline)?;
        self.client_write(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .map_err(|_| Outcome::Unreachable)?;

        // 頭と一緒に届いた分は、捨てずに TLS の始めとして扱う。
        bytes.drain(..end);
        self.greet(&server, &mut bytes, record, deadline)
            .ok_or(Outcome::BadTls)?;

        self.shared.passed.fetch_add(1, Ordering::SeqCst);
        self.pass(&server, &bytes, record);
        Ok(Outcome::Passed)
    }

    /// 名前を引き、確かめたアドレスにつなぐ。
    fn reach(&self, name: &str, port: u16, deadline: Instant) -> Result<Arc<TcpStream>, Outcome> {
        let unreachable = || self.refused("502 Bad Gateway", Outcome::Unreachable);
        let addresses = self.resolve(name, port, deadline).ok_or_else(unreachable)?;
        // 1つでも中のアドレスがあれば、残りも信じない。
        let own = self.shared.net.own_v6();
        let outside =
            |a: &SocketAddr| address::is_public(a.ip()) && !address::is_near(a.ip(), &own);
        if !addresses.iter().all(outside) {
            return Err(self.refused("403 Forbidden", Outcome::InnerAddress));
        }
        // 答えない1つ目に使い切らないよう、残りの時間を、残りのアドレスで分ける。
        let server = addresses.iter().zip((1..=addresses.len()).rev());
        let server = server.into_iter().find_map(|(address, rest)| {
            let left = deadline.checked_duration_since(Instant::now())?;
            let wait = left / u32::try_from(rest).ok()?;
            let wait = Some(wait).filter(|wait| !wait.is_zero())?;
            self.shared.net.connect(*address, wait).ok()
        });
        let server = Arc::new(server.ok_or_else(unreachable)?);
        let _ = server.set_write_timeout(Some(self.shared.policy.idle_wait));
        // 中継を捨てるときに、一緒に閉じる。
        if let Some(streams) = lock(&self.shared.live).get_mut(&self.id) {
            streams.push(Arc::clone(&server));
        }
        Ok(server)
    }

    /// 名前を引く。OS の名前引きには期限がないので、別のスレッドで引き、期限が来たら置いていく。
    fn resolve(&self, name: &str, port: u16, deadline: Instant) -> Option<Vec<SocketAddr>> {
        let turn = Arc::clone(&self.shared.lookups);
        // 元の1つを除いた数。
        if Arc::strong_count(&turn) - 1 > self.shared.policy.max_connections {
            return None;
        }
        let (send, found) = mpsc::channel();
        let net = Arc::clone(&self.shared.net);
        let name = name.to_owned();
        thread::Builder::new()
            .spawn(move || {
                let addresses = net.resolve(&name, port);
                drop(turn);
                let _ = send.send(addresses);
            })
            .ok()?;
        let left = deadline.checked_duration_since(Instant::now())?;
        found.recv_timeout(left).ok()?.ok()
    }

    /// TLS の始まりを、名前を確かめながら流す。
    ///
    /// 相手の最初の答えまでは、1通目の ClientHello の後に届いた分を流さない。選び直しを求められたかで、次に
    /// 確かめるものが変わるため。
    fn greet(
        &self,
        server: &TcpStream,
        early: &mut Vec<u8>,
        record: &mut Record,
        deadline: Instant,
    ) -> Option<()> {
        self.pass_hello(server, early, record, deadline, false)?;
        loop {
            let answer = read_record(server, &mut Vec::new(), deadline)?;
            // 知らせ（alert）は、ServerHello より前にも来る。
            let again = match hello::kind(&answer) {
                hello::ALERT => None,
                _ => Some(hello::asks_again(&answer)?),
            };
            self.client_write(&answer).ok()?;
            record.received += answer.len() as u64;
            match again {
                None => {}
                Some(false) => return Some(()),
                Some(true) => return self.pass_hello(server, early, record, deadline, true),
            }
        }
    }

    /// 頼まれた名前を名乗る ClientHello を1つ流す。`again` なら、先に来るほかの記録も流す（相手が読み捨てる、
    /// 早く送りすぎたデータなど。そこで見るのをやめると、後ろに別の名前を隠せる）。
    fn pass_hello(
        &self,
        mut server: &TcpStream,
        early: &mut Vec<u8>,
        record: &mut Record,
        deadline: Instant,
        again: bool,
    ) -> Option<()> {
        loop {
            let piece = read_record(&self.client, early, deadline)?;
            let hello = !again || hello::kind(&piece) == hello::HANDSHAKE;
            if hello && !hello::server_name(&piece)?.eq_ignore_ascii_case(&record.name) {
                return None;
            }
            server.write_all(&piece).ok()?;
            record.sent += piece.len() as u64;
            if hello {
                return Some(());
            }
        }
    }

    /// 両向きに流す。片方が送り終えても、もう片方が終わるまで続ける。
    fn pass(&self, server: &TcpStream, first: &[u8], record: &mut Record) {
        let clock = Clock::new(self.shared.policy.idle_wait);
        let mut writer = server;
        if writer.write_all(first).is_err() {
            return;
        }
        record.sent += first.len() as u64;
        let (sent, received) = thread::scope(|scope| {
            let back =
                thread::Builder::new().spawn_scoped(scope, || clock.pump(server, &self.client));
            let Ok(back) = back else { return (0, 0) };
            let sent = clock.pump(&self.client, server);
            (sent, back.join().unwrap_or(0))
        });
        record.sent += sent;
        record.received += received;
    }

    fn client_write(&self, bytes: &[u8]) -> io::Result<()> {
        (&*self.client).write_all(bytes)
    }

    fn refuse(&self, status: &str) {
        let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = self.client_write(answer.as_bytes());
    }

    fn refused(&self, status: &str, outcome: Outcome) -> Outcome {
        self.refuse(status);
        outcome
    }
}

/// TLS の記録を1つ読む。先に届いていた分（`early`）から使い、余りはそこに残す。
fn read_record(from: &TcpStream, early: &mut Vec<u8>, deadline: Instant) -> Option<Vec<u8>> {
    fill(from, early, hello::RECORD_HEAD, deadline)?;
    let size = hello::record_size(*early.first_chunk()?)?;
    fill(from, early, size, deadline)?;
    Some(early.drain(..size).collect())
}

/// `bytes` が `size` 以上になるまで読む。`size` を超えて読まない。
fn fill(from: &TcpStream, bytes: &mut Vec<u8>, size: usize, deadline: Instant) -> Option<()> {
    while bytes.len() < size {
        read_more(from, bytes, size - bytes.len(), deadline)?;
    }
    Some(())
}

/// 多くて `room` バイトを足す。期限が来たか、終わったら `None`。
fn read_more(
    mut from: &TcpStream,
    bytes: &mut Vec<u8>,
    room: usize,
    deadline: Instant,
) -> Option<()> {
    let mut chunk = [0; 4096];
    let room = room.min(chunk.len());
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        // 0 は「待ち続ける」の意味なので渡せない。
        let left = left.max(Duration::from_millis(1));
        from.set_read_timeout(Some(left)).ok()?;
        match from.read(&mut chunk[..room]) {
            Ok(0) => return None,
            Ok(count) => {
                bytes.extend_from_slice(&chunk[..count]);
                return Some(());
            }
            Err(e) if retry(&e) => {}
            Err(_) => return None,
        }
    }
}

/// 期限を見直して、読み直してよい失敗か。
fn retry(error: &io::Error) -> bool {
    use io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
    matches!(error.kind(), Interrupted | TimedOut | WouldBlock)
}

/// 両向きで1つの、途切れの時計。長い答えを受けている間に、黙っている送り側だけで切らないため。
struct Clock {
    start: Instant,
    /// 最後に流れた時（`start` からのミリ秒）。
    last: AtomicU64,
    limit: Duration,
}

impl Clock {
    fn new(limit: Duration) -> Self {
        Self {
            start: Instant::now(),
            last: AtomicU64::new(0),
            limit,
        }
    }

    fn touch(&self) {
        let now = self.start.elapsed().as_millis() as u64;
        self.last.fetch_max(now, Ordering::SeqCst);
    }

    /// 途切れとみなすまでの残り。
    fn left(&self) -> Option<Duration> {
        let end = Duration::from_millis(self.last.load(Ordering::SeqCst)) + self.limit;
        end.checked_sub(self.start.elapsed())
            .filter(|left| !left.is_zero())
    }

    /// `from` から `to` へ、終わるか途切れるまで流す。返すのは流した量。
    fn pump(&self, mut from: &TcpStream, mut to: &TcpStream) -> u64 {
        let mut chunk = [0; 16 * 1024];
        let mut total = 0;
        while let Some(left) = self.left() {
            if from
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .is_err()
            {
                break;
            }
            match from.read(&mut chunk) {
                Ok(0) => {
                    let _ = to.shutdown(Shutdown::Write);
                    return total;
                }
                Ok(count) => {
                    if to.write_all(&chunk[..count]).is_err() {
                        break;
                    }
                    self.touch();
                    total += count as u64;
                }
                Err(e) if retry(&e) => {}
                Err(_) => break,
            }
        }
        // 反対向きも終わらせる。
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
        total
    }
}
