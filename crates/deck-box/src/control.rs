//! 使う側（Deck）が、箱の1番から、箱の中の待ち受けを受け取る。

use std::fs;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::net::sockopt::socket_acceptconn;

use crate::fds::receive;

/// 起動役を待つソケット。捨てるとファイルも消える。
#[derive(Debug)]
pub struct Control {
    listener: UnixListener,
    path: PathBuf,
}

/// 動いている箱につながる口。捨てると（この側のプロセスが終わっても）、箱の中の全部が終わる。
#[derive(Debug)]
#[must_use = "捨てると、箱がすぐ終わる"]
pub struct Held {
    _connection: UnixStream,
}

impl Control {
    /// `path` に作って待つ。箱を起こす前に呼ぶ。
    ///
    /// 先につないだものを箱とみなすので、`path` は、本人だけが入れて、どの箱にも見せないフォルダに置く。
    pub fn listen(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let listener = UnixListener::bind(&path)?;
        Ok(Self { listener, path })
    }

    /// 起動役を1つだけ受け、箱の中の待ち受けを受け取る。`wait` は、受け取り終わるまでの全体の長さ。
    pub fn accept(self, wait: Duration) -> io::Result<(TcpListener, Held)> {
        let deadline = Instant::now() + wait;
        ready(&self.listener, deadline)?;
        let (connection, _) = self.listener.accept()?;
        // 2つ目は受けない。
        drop(self);

        ready(&connection, deadline)?;
        let [fd] = receive(connection.as_fd())?;
        let listener = TcpListener::from(fd);
        if listener.local_addr()?.ip() != Ipv4Addr::LOCALHOST || !socket_acceptconn(&listener)? {
            return Err(io::Error::other(
                "箱から届いた口が、127.0.0.1 の待ち受けではない",
            ));
        }
        Ok((
            listener,
            Held {
                _connection: connection,
            },
        ))
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// 読めるようになるか、相手が閉じるまで待つ。
fn ready(socket: &impl AsFd, deadline: Instant) -> io::Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        match poll(&mut [PollFd::new(socket, PollFlags::IN)], Some(&left)) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Ok(_) => return Ok(()),
            Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::{TcpStream, UdpSocket};
    use std::os::fd::BorrowedFd;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::fds::send;

    const WAIT: Duration = Duration::from_secs(20);

    fn control() -> Control {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("deck-control-{}-{next}", std::process::id());
        Control::listen(std::env::temp_dir().join(name)).unwrap()
    }

    /// `fds` を届けたときに、受け取れるか。
    fn taken(fds: &[BorrowedFd<'_>]) -> io::Result<TcpListener> {
        let control = control();
        let theirs = UnixStream::connect(&control.path).unwrap();
        send(theirs.as_fd(), fds)?;
        control.accept(WAIT).map(|(listener, _)| listener)
    }

    #[test]
    fn only_one_listener_on_loopback_is_taken() {
        let good = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let got = taken(&[good.as_fd()]).unwrap();
        assert_eq!(got.local_addr().unwrap(), good.local_addr().unwrap());
        let flags = rustix::io::fcntl_getfd(&got).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));

        let open = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let v6 = TcpListener::bind("[::1]:0");
        let connected = TcpStream::connect(good.local_addr().unwrap()).unwrap();
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (unix, _) = UnixStream::pair().unwrap();
        let mut bad = vec![
            vec![open.as_fd()],
            vec![connected.as_fd()],
            vec![udp.as_fd()],
            vec![unix.as_fd()],
            vec![good.as_fd(), good.as_fd()],
        ];
        bad.extend(v6.iter().map(|v6| vec![v6.as_fd()]));
        for fds in bad {
            assert!(taken(&fds).is_err(), "{fds:?}");
        }
    }

    #[test]
    fn words_without_a_listener_are_refused() {
        for said in [&b"x"[..], b""] {
            let control = control();
            let mut theirs = UnixStream::connect(&control.path).unwrap();
            theirs.write_all(said).unwrap();
            drop(theirs);
            assert!(control.accept(WAIT).is_err());
        }
    }

    #[test]
    fn one_deadline_covers_the_whole_wait() {
        let short = Duration::from_millis(200);
        // だれも来ない。
        let nobody = control();
        let path = nobody.path.clone();
        assert_eq!(
            nobody.accept(short).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(!path.exists());
        // つないだまま、何も渡さない。
        let silent = control();
        let _theirs = UnixStream::connect(&silent.path).unwrap();
        assert_eq!(
            silent.accept(short).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn the_second_visitor_is_turned_away() {
        let control = control();
        let path = control.path.clone();
        let first = UnixStream::connect(&path).unwrap();
        let good = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        send(first.as_fd(), &[good.as_fd()]).unwrap();
        let mut second = UnixStream::connect(&path).unwrap();
        let _held = control.accept(WAIT).unwrap();
        assert!(!path.exists());
        second.set_read_timeout(Some(WAIT)).unwrap();
        let end = io::Read::read(&mut second, &mut [0]);
        assert!(!end.is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock));
    }
}
