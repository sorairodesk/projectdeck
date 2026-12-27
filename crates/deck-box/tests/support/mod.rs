//! 起動役を起こす試験の、共通の部品。

use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// 捨てると消える、本人だけが入れる、リンクを通らない一時フォルダ。
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("deck-launch-{}-{next}", std::process::id());
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700).create(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `program` を起こす。先に、試験を動かすシェルや編集の道具が漏らした口を閉じる（漏れた口があると、起動役は断る）。
pub fn clean(program: impl AsRef<std::ffi::OsStr>) -> Command {
    const CLEAN: &str = r#"
        for f in /proc/self/fd/*; do n=${f##*/}; [ "$n" -gt 2 ] && eval "exec $n>&-"; done
        exec "$@"
    "#;
    let mut command = Command::new("/bin/bash");
    command.args(["-c", CLEAN, "bash"]).arg(program);
    command
}
