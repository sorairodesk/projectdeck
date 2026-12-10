//! 別の端末から、サービスの PC の loopback へ戻るトンネル。
//!
//! 統括 dot を別の端末で動かすとき、dot は Deck の MCP（サービスの PC の `127.0.0.1:<port>`）を読む。
//! 端末1つにつき `ssh -N -R 127.0.0.1:<port>:127.0.0.1:<port> <接続先>` を1本だけ動かし、端末の
//! `127.0.0.1:<port>` をサービスの PC の同じポートへつなぐ。dot ごとに張ると、同じ端末の2つめの dot が
//! ポートを取れず、1つめが終わると MCP を失うため。切れていたら、次に dot を起こすときに張り直す。

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use deck_agent::{SSH_OPTIONS, SshKeys};

/// トンネルの `ssh` の引数。転送が張れなければ `ssh` を終える（`ExitOnForwardFailure`）。
pub(crate) fn tunnel_args(keys: &SshKeys, destination: &str, port: u16) -> io::Result<Vec<String>> {
    if destination.is_empty() || destination.starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("SSH の接続先が不正: {destination}"),
        ));
    }
    keys.check()
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    let mut args: Vec<String> = SSH_OPTIONS.map(String::from).into();
    args.extend(keys.args());
    args.extend(
        [
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-R",
            &format!("127.0.0.1:{port}:127.0.0.1:{port}"),
            "--",
            destination,
        ]
        .map(String::from),
    );
    Ok(args)
}

/// 張っているトンネル。キーは接続先とポート。
pub(crate) struct Tunnels {
    program: PathBuf,
    open: Mutex<HashMap<(String, u16), Child>>,
}

impl Tunnels {
    pub(crate) fn new(program: PathBuf) -> Self {
        Self {
            program,
            open: Mutex::new(HashMap::new()),
        }
    }

    /// `destination` の `127.0.0.1:port` から、この PC の `127.0.0.1:port` へのトンネルを張る。
    /// 動いていれば何もしない。張れたかは待たない（dot の起動の側で、ポートが開くのを待つ）。
    pub(crate) fn ensure(&self, keys: &SshKeys, destination: &str, port: u16) -> io::Result<()> {
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (destination.to_string(), port);
        if let Some(child) = open.get_mut(&key)
            && child.try_wait()?.is_none()
        {
            return Ok(());
        }
        let child = Command::new(&self.program)
            .args(tunnel_args(keys, destination, port)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        open.insert(key, child);
        Ok(())
    }
}

impl Drop for Tunnels {
    fn drop(&mut self) {
        let open = self
            .open
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for child in open.values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn args_forward_the_same_loopback_port_back_and_refuse_bad_destinations() {
        let args = tunnel_args(&SshKeys::default(), "user@mac", 4100).unwrap();
        assert_eq!(
            &args[args.len() - 7..],
            [
                "-N",
                "-o",
                "ExitOnForwardFailure=yes",
                "-R",
                "127.0.0.1:4100:127.0.0.1:4100",
                "--",
                "user@mac"
            ]
        );
        let keys = SshKeys {
            identity_file: Some("/k".into()),
            known_hosts: None,
        };
        let with_keys = tunnel_args(&keys, "user@mac", 4100).unwrap();
        let at = with_keys.iter().position(|arg| arg == "-i").unwrap();
        assert_eq!(with_keys[at + 1], "/k");
        assert!(with_keys.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(tunnel_args(&SshKeys::default(), "-oProxyCommand=x", 1).is_err());
        assert!(tunnel_args(&SshKeys::default(), "", 1).is_err());
    }

    /// 書いたばかりの台本は、ほかの試験が同時に fork した子がまだ書き込みの fd を持っていて、
    /// 起動が「Text file busy」（ETXTBSY）で失敗することがある。子が exec すれば閉じるので、少し待って試し直す。
    fn ensure(tunnels: &Tunnels, destination: &str, port: u16) {
        for _ in 0..50 {
            match tunnels.ensure(&SshKeys::default(), destination, port) {
                Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                result => return result.unwrap(),
            }
        }
        panic!("台本が起動できない（Text file busy が続く）");
    }

    #[test]
    fn a_live_tunnel_is_kept_and_a_dead_one_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let program = dir.path().join("ssh");
        // 起動の回数を数え、`stay` があれば終わらずに待つ。
        fs::write(
            &program,
            format!(
                "#!/bin/sh\necho x >> '{}'\n[ -e '{}' ] && exec sleep 30\nexit 0\n",
                count.display(),
                dir.path().join("stay").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let tunnels = Tunnels::new(program);
        // 起動した `ssh` が数え終わるのを待ってから数える。
        let started = |expected: usize| {
            for _ in 0..100 {
                let lines = fs::read_to_string(&count)
                    .unwrap_or_default()
                    .lines()
                    .count();
                if lines >= expected {
                    return lines;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            0
        };

        ensure(&tunnels, "mac", 4100);
        // 終わったトンネルは張り直す。
        let wait_exit = || {
            for _ in 0..100 {
                let mut open = tunnels.open.lock().unwrap();
                let child = open.get_mut(&("mac".to_string(), 4100)).unwrap();
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                drop(open);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("トンネルが終わらない");
        };
        wait_exit();
        fs::write(dir.path().join("stay"), "").unwrap();
        ensure(&tunnels, "mac", 4100);
        assert_eq!(started(2), 2);
        // 動いている間は張り直さない。
        ensure(&tunnels, "mac", 4100);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(started(2), 2);
        // 別の端末には別に張る。
        ensure(&tunnels, "mini", 4100);
        assert_eq!(started(3), 3);
    }
}
