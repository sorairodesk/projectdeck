//! Codex の回収（#90 設計 v2.9l 6.1・6.2）。
//!
//! 世代ごとに1本のスレッドだけが、終わりを出す。子が自分で終わったとき、契約違反、書けなくなったとき、`close`、起動の
//! 失敗は、どれも [`begin`] で頼むだけ。判断待ちはすぐ閉じる。ターンもすぐ閉じるが、`close` のときだけは、終わりを
//! 記録するため、子が終わるか、待つのを諦めるまで読む。終わり（`Done`・`Failed`）は、子孫も含めて
//! 消えたと停止ポートで証明できるまで出さない。上限はない。
//!
//! 停止ポートを持つのはこのスレッドだけ（登録表 → 監督者 → [`Supervised`] → 停止ポート、の輪を作らない）。停止ポートを
//! 呼ぶ間は、セッションの状態も子のロックも持たない。

use std::sync::Condvar;

use super::*;
use crate::{Reclaimed, Registered};

/// 終わった子の、読み残した出力を待つ上限。子孫が標準出力を持ち続けることがある。
const READ_WAIT: Duration = Duration::from_secs(1);
/// 停止ポートの1回の確認を待つ上限。
const PROOF_WAIT: Duration = Duration::from_secs(2);

/// 頼まれていないのに片付けるわけ（[`ExecutorSignal::Broken`]）。会話に出すので、画面の言葉で書く。
pub(super) mod why {
    pub const SLOW_STOP: &str = "中断が時間内に終わらなかった";
    pub const NO_REPLY: &str = "発言への返事が時間内に来なかった";
    pub const UNRECOVERED: &str = "確認の後始末で、作業を中断できなかった";
    pub const UNREADABLE: &str = "Codex からの知らせを正しく読めなかった";
    pub const UNWRITABLE: &str = "Codex に書き込めなくなった";
    /// Deck が止めたときも、ここから見えるのは終わったことだけ。
    pub const EXITED: &str = "Codex のプロセスが終わった";
}

/// 1つの世代の回収の進み。
pub(super) struct Reclaim {
    execution: Registered,
    progress: Mutex<Progress>,
    changed: Condvar,
}

#[derive(Default)]
struct Progress {
    /// 回収を頼まれた時刻。
    begun: Option<Instant>,
    /// 頼んだのは `close`。直接の子が終わるか、待つのを諦めるまで、行を読み続ける。
    gentle: bool,
    /// 頼まれていないのに片付けるわけ（[`why`]）。
    why: Option<&'static str>,
    /// 標準出力を読み終えた。
    read: bool,
    /// 準備の見張りが終わったら、準備ができていたか。断った理由を出すなら、もう出した。
    prepared: Option<bool>,
    /// 終わりの出来事を渡し終えた。
    done: bool,
}

impl Reclaim {
    pub(super) fn new(execution: Registered) -> Self {
        Self {
            execution,
            progress: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        change(&mut lock(&self.progress));
        self.changed.notify_all();
    }

    /// `ready` になるのを、`until` まで待つ。
    fn wait(&self, until: Instant, ready: impl Fn(&Progress) -> bool) -> bool {
        let progress = lock(&self.progress);
        let limit = until.saturating_duration_since(Instant::now());
        let waited = self
            .changed
            .wait_timeout_while(progress, limit, |progress| !ready(progress));
        ready(&waited.unwrap_or_else(|p| p.into_inner()).0)
    }

    pub(super) fn begun(&self) -> Option<Instant> {
        lock(&self.progress).begun
    }

    /// 片付けたわけ。準備の途中で終わったものは、断った理由のほうで分かる。
    fn why(&self) -> Option<&'static str> {
        let progress = lock(&self.progress);
        progress.why.filter(|_| progress.prepared == Some(true))
    }

    pub(super) fn done(&self) -> bool {
        lock(&self.progress).done
    }

    pub(super) fn wait_done(&self, until: Instant) -> bool {
        self.wait(until, |progress| progress.done)
    }

    pub(super) fn prepared(&self, ready: bool) {
        self.update(|progress| progress.prepared = Some(ready));
    }

    pub(super) fn read_all(&self) {
        self.update(|progress| progress.read = true);
    }
}

/// 回収を頼む。待たない。最初の1回だけが効く。状態のロックの中からも呼べる。`why` は、頼まれて終わらせるのでない
/// ときのわけ。
pub(super) fn begin<W>(sup: &Supervised<W>, gentle: bool, why: Option<&'static str>) {
    if let Some(reclaim) = &sup.reclaim
        && !sup.reaping.swap(true, Ordering::SeqCst)
    {
        reclaim.update(|progress| {
            progress.begun = Some(Instant::now());
            progress.gentle = gentle;
            progress.why = why;
        });
    }
}

/// 頼まれるか、子が自分で終わるのを待って回収し、消えたと証明してから終わりを出す。
pub(super) fn run<W: CliWriter + 'static>(
    sup: Supervised<W>,
    port: StopPort,
    scope_digest: String,
    exited: Arc<OnceLock<Instant>>,
) {
    let Some(reclaim) = sup.reclaim.clone() else {
        return;
    };
    let gone = || matches!(lock(&sup.child).try_wait(), Ok(Some(_)));
    // 子孫が標準出力を持ち続けると、読むスレッドは子の終わりに気づかない。
    while !reclaim.wait(Instant::now() + RECHECK, |progress| {
        progress.begun.is_some()
    }) {
        if gone() {
            begin(&sup, false, Some(why::EXITED));
        }
    }
    let gentle = lock(&reclaim.progress).gentle;
    if !gentle && !gone() {
        end(&sup, None);
    }
    let mut grace = sup.close_grace;
    let exit = loop {
        match reap(&sup.child, grace, sup.reap_limit) {
            Ok(exit) => break exit,
            Err(_) => grace = Duration::ZERO,
        }
        // 止めても終わらない。もう読まずに、答えられない判断待ちを閉じる。
        end(&sup, None);
        thread::sleep(RECHECK);
    };
    exited.get_or_init(Instant::now);
    // 最後の発言やエラーを読んでから閉じる。
    reclaim.wait(Instant::now() + READ_WAIT, |progress| progress.read);
    end(&sup, exit.code);
    // 断った理由は、終わりより前に出す。
    let prepared = |progress: &Progress| progress.prepared.is_some();
    reclaim.wait(Instant::now() + READ_WAIT, prepared);
    loop {
        if confirm_descendants_gone(&sup.child, sup.close_grace).is_ok()
            && let Some(proof) = port.reclaimed(&reclaim.execution, &scope_digest, PROOF_WAIT)
            && finish(&sup, exit.code, &proof)
        {
            port.retire_reclaimed(&proof);
            reclaim.update(|progress| progress.done = true);
            return;
        }
        thread::sleep(RECHECK);
    }
}

/// ターンと判断待ちを閉じる。もう閉じていれば何もしない。
fn end<W: CliWriter + 'static>(sup: &Supervised<W>, code: Option<i32>) {
    let mut machine = lock(&sup.machine);
    let out = machine.exit(code, now());
    sup.emit(out);
}

/// 終わりを出す。終わりを作るのはここだけで、別の実行・別の世代の証明では作らない。
fn finish<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    code: Option<i32>,
    proof: &Reclaimed,
) -> bool {
    let mine = sup.reclaim.as_ref().map(|reclaim| &reclaim.execution);
    if mine != Some(proof.execution()) {
        return false;
    }
    let generation = *lock(&sup.generation);
    let mut machine = lock(&sup.machine);
    let out = machine.reclaimed(proof, code, now());
    let failed = |event: &DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if s.state == deck_api::SessionState::Failed);
    if out.events.iter().any(failed)
        && let Some(generation) = generation
        && let Some(reason) = sup.reclaim.as_ref().and_then(|reclaim| reclaim.why())
    {
        sup.events.signal(ExecutorSignal::Broken {
            session: SessionId(proof.execution().execution_id.clone()),
            generation,
            reason: reason.into(),
        });
    }
    sup.emit(out);
    true
}
