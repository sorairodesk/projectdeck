//! 入口の切符と Cookie。値は 256 ビットの乱数で、こちらはハッシュだけを持つ。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::task::AbortHandle;

/// 切符を使えるまでの長さ。
pub const TICKET_SECS: u64 = 60;
/// Cookie の長さ。
pub const SESSION_SECS: u64 = 12 * 60 * 60;
/// 覚える切符と Cookie の数（それぞれ）。超えたら古いものから捨てる。
const MAX_KEPT: usize = 64;
/// 1つの Cookie で同時につなぐ WebSocket の数。超えたら古いものから切る（端末が眠って残った接続で
/// 埋まらないように）。
const MAX_SOCKETS: usize = 8;

type Hash = [u8; 32];

/// 切符と Cookie が指すもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// 見せる worktree（実体のパス）。
    pub worktree: PathBuf,
    /// Deck を開いているオリジン（`<scheme>://<host>`）。枠に入れてよい相手。
    pub deck_origin: String,
    /// 入口を https で開くか。
    pub https: bool,
}

struct Kept {
    hash: Hash,
    grant: Grant,
    until: Instant,
    sockets: Vec<AbortHandle>,
}

impl Drop for Kept {
    /// 無効になった Cookie の WebSocket を切る。
    fn drop(&mut self) {
        for socket in &self.sockets {
            socket.abort();
        }
    }
}

/// 使える Cookie を指すもの（値は持たない）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionKey(Hash);

#[derive(Default)]
struct Inner {
    tickets: Vec<Kept>,
    sessions: Vec<Kept>,
}

/// 切符と Cookie の置き場所。Deck を起こし直すと、全部なくなる。
#[derive(Default)]
pub struct Gate(Mutex<Inner>);

fn random() -> std::io::Result<String> {
    let bytes = crate::new_trace_secret()?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn hash(value: &[u8]) -> Hash {
    Sha256::digest(value).into()
}

fn keep(list: &mut Vec<Kept>, grant: Grant, secs: u64) -> std::io::Result<String> {
    let now = Instant::now();
    list.retain(|kept| kept.until > now);
    if list.len() >= MAX_KEPT {
        list.remove(0);
    }
    let value = random()?;
    list.push(Kept {
        hash: hash(value.as_bytes()),
        grant,
        until: now + Duration::from_secs(secs),
        sockets: Vec::new(),
    });
    Ok(value)
}

fn find(list: &[Kept], hash: Hash) -> Option<usize> {
    let now = Instant::now();
    list.iter()
        .position(|kept| kept.hash == hash && kept.until > now)
}

impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 1回だけ使える切符を作る。
    pub fn ticket(&self, grant: Grant) -> std::io::Result<String> {
        keep(&mut self.lock().tickets, grant, TICKET_SECS)
    }

    /// 切符を使い切り、Cookie の値を作る。同じブラウザの前の Cookie（`previous`）は無効にする。
    pub fn enter(
        &self,
        ticket: &str,
        previous: &[SessionKey],
    ) -> std::io::Result<Option<(String, Grant)>> {
        let mut inner = self.lock();
        let Some(at) = find(&inner.tickets, hash(ticket.as_bytes())) else {
            return Ok(None);
        };
        let grant = inner.tickets.remove(at).grant.clone();
        inner
            .sessions
            .retain(|kept| !previous.contains(&SessionKey(kept.hash)));
        let value = keep(&mut inner.sessions, grant.clone(), SESSION_SECS)?;
        Ok(Some((value, grant)))
    }

    /// 使える Cookie か。
    pub fn session(&self, value: &[u8]) -> Option<(SessionKey, Grant)> {
        let inner = self.lock();
        let kept = &inner.sessions[find(&inner.sessions, hash(value))?];
        Some((SessionKey(kept.hash), kept.grant.clone()))
    }

    /// Cookie が切れるまでの長さ。もう使えなければ 0。
    pub fn left(&self, key: SessionKey) -> Duration {
        let inner = self.lock();
        find(&inner.sessions, key.0).map_or(Duration::ZERO, |at| {
            inner.sessions[at]
                .until
                .saturating_duration_since(Instant::now())
        })
    }

    /// つないだ WebSocket を Cookie に結びつける。Cookie がもう使えなければ切る。
    pub fn attach(&self, key: SessionKey, socket: AbortHandle) {
        let mut inner = self.lock();
        let Some(at) = find(&inner.sessions, key.0) else {
            socket.abort();
            return;
        };
        let sockets = &mut inner.sessions[at].sockets;
        sockets.retain(|socket| !socket.is_finished());
        if sockets.len() >= MAX_SOCKETS {
            sockets.remove(0).abort();
        }
        sockets.push(socket);
    }

    /// 全部を無効にする。
    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }
}

/// `enter` のページが、前と同じ worktree かを確かめる印。パスは出さない。
pub fn place_mark(worktree: &Path) -> String {
    let digest = hash(worktree.as_os_str().as_encoded_bytes());
    digest[..12].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(name: &str) -> Grant {
        Grant {
            worktree: PathBuf::from(name),
            deck_origin: "http://deck".into(),
            https: false,
        }
    }

    #[test]
    fn a_ticket_works_once_and_replaces_the_earlier_session() {
        let gate = Gate::default();
        let ticket = gate.ticket(grant("a")).unwrap();
        assert!(
            gate.session(ticket.as_bytes()).is_none(),
            "切符は Cookie にならない"
        );
        let (first, found) = gate.enter(&ticket, &[]).unwrap().unwrap();
        assert_eq!(found, grant("a"));
        assert!(gate.enter(&ticket, &[]).unwrap().is_none(), "1回だけ");
        let (key, _) = gate.session(first.as_bytes()).unwrap();

        let ticket = gate.ticket(grant("b")).unwrap();
        let (second, _) = gate.enter(&ticket, &[key]).unwrap().unwrap();
        assert!(gate.session(first.as_bytes()).is_none());
        assert_eq!(gate.session(second.as_bytes()).unwrap().1, grant("b"));
        gate.clear();
        assert!(gate.session(second.as_bytes()).is_none());
    }

    #[test]
    fn old_ones_are_dropped() {
        let gate = Gate::default();
        let first = gate.ticket(grant("a")).unwrap();
        for _ in 0..MAX_KEPT {
            gate.ticket(grant("b")).unwrap();
        }
        assert!(gate.enter(&first, &[]).unwrap().is_none());
        let ticket = gate.ticket(grant("d")).unwrap();
        let (value, _) = gate.enter(&ticket, &[]).unwrap().unwrap();
        let (key, _) = gate.session(value.as_bytes()).unwrap();
        assert!(gate.left(key) > Duration::from_secs(SESSION_SECS - 60));
        for kept in &mut gate.lock().sessions {
            kept.until = Instant::now();
        }
        assert_eq!(gate.left(key), Duration::ZERO);
        assert!(gate.session(value.as_bytes()).is_none());
        let ticket = gate.ticket(grant("c")).unwrap();
        for kept in &mut gate.lock().tickets {
            kept.until = Instant::now();
        }
        assert!(gate.enter(&ticket, &[]).unwrap().is_none(), "期限切れ");
    }

    #[tokio::test]
    async fn sockets_are_cut_with_their_session_and_beyond_the_limit() {
        let gate = Gate::default();
        let ticket = gate.ticket(grant("a")).unwrap();
        let (value, _) = gate.enter(&ticket, &[]).unwrap().unwrap();
        let (key, _) = gate.session(value.as_bytes()).unwrap();
        let mut tasks = Vec::new();
        for _ in 0..=MAX_SOCKETS {
            let task = tokio::spawn(std::future::pending::<()>());
            gate.attach(key, task.abort_handle());
            tasks.push(task);
        }
        assert!(tasks.remove(0).await.unwrap_err().is_cancelled());
        assert!(tasks.iter().all(|task| !task.is_finished()));
        gate.clear();
        for task in tasks {
            assert!(task.await.unwrap_err().is_cancelled());
        }
        let late = tokio::spawn(std::future::pending::<()>());
        gate.attach(key, late.abort_handle());
        assert!(late.await.unwrap_err().is_cancelled());
    }
}
