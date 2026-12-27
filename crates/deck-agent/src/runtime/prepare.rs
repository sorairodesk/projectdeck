//! 起こした後の準備（initialize → 認証 → 設定の読み返し → thread → もう一度読み返し → 入力の最後の検査）を、
//! `start` を待たせずに見張る（#90 設計 v2.9l 7.4）。Codex だけが使う。
//!
//! 世代ごとに1本のスレッドが期限を計る。最後の検査はファイルを読むので、別のスレッドで行い、期限までしか待たない。
//! どちらも `runtime` のロックも状態のロックも持たない。

use std::sync::mpsc::TryRecvError;

use super::*;
use crate::LaunchRecheck;

const POLL: Duration = Duration::from_millis(5);

/// 準備ができてから行うことと、期限。
pub(super) struct Preparation {
    pub recheck: LaunchRecheck,
    /// 最初の発言。
    pub prompt: Option<String>,
    pub started_at: Instant,
    pub init_timeout: Duration,
    /// 初期化より後の、段ごとの期限。
    pub rpc_timeout: Duration,
}

/// 準備ができたら最初の発言を渡して [`ExecutorSignal::Ready`] を出す。断られるか期限を過ぎたら、理由を
/// [`ExecutorSignal::Refused`] で出して回収を頼む。どちらか1つだけで、Deck が閉じたときは出さない。
pub(super) fn watch<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    session: SessionId,
    todo: Preparation,
) {
    let prepared = prepare(sup, &session, todo);
    let ready = prepared.is_ok();
    if let Err(reason) = prepared {
        refuse(sup, session, reason);
    }
    if let Some(reclaim) = &sup.reclaim {
        reclaim.prepared(ready);
    }
}

/// 失敗として終わらせる。知らせるのと終わらせるのを1つのロックの中で行うので、後から閉じても `Failed` のまま。
fn refuse<W: CliWriter + 'static>(sup: &Supervised<W>, session: SessionId, reason: String) {
    let generation = *lock(&sup.generation);
    let mut machine = lock(&sup.machine);
    if machine.readiness() == Readiness::Closing {
        return;
    }
    eprintln!("deck-agent: {session} の Codex を断った: {reason}");
    if let Some(generation) = generation {
        sup.events.signal(ExecutorSignal::Refused {
            session,
            generation,
            reason,
        });
    }
    let out = machine.exit(None, now());
    sup.emit(out);
    sup.input.close();
    reclaim::begin(sup, false, None);
}

fn prepare<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    session: &SessionId,
    todo: Preparation,
) -> Result<(), String> {
    let mut recheck = Some(todo.recheck);
    let mut checked: Option<Receiver<Result<(), LaunchPreparationError>>> = None;
    let mut since = (
        ReadinessStage::Initialize,
        todo.started_at,
        todo.init_timeout,
    );
    loop {
        // 一度に読む。分けて読むと、断って終わった実行を「準備の前に終わった」と取り違えることがある。
        let (readiness, exited) = {
            let machine = lock(&sup.machine);
            (machine.readiness(), machine.exit_code().is_some())
        };
        let stage = match readiness {
            Readiness::Ready | Readiness::Closing => return Ok(()),
            Readiness::Rejected => return Err("契約・版・認証・権限の確認に合わなかった".into()),
            Readiness::Initializing(_) if exited => {
                return Err("準備の前にプロセスが終わった".into());
            }
            Readiness::Initializing(stage) => stage,
        };
        if stage != since.0 {
            since = (stage, Instant::now(), todo.rpc_timeout);
        }
        if stage == ReadinessStage::Inputs {
            if let Some(recheck) = recheck.take() {
                let (done, result) = mpsc::channel();
                let check = move || done.send(recheck());
                let started = thread::Builder::new().spawn(check);
                started.map_err(|e| format!("起動の入力を確かめられない: {e}"))?;
                checked = Some(result);
            }
            match checked.as_ref().map(Receiver::try_recv) {
                Some(Ok(Ok(()))) => {
                    if admit(sup, session, todo.prompt.as_deref())? {
                        return Ok(());
                    }
                    // 始められなかったなら、終わる途中になっている。次の回に見る。
                    checked = None;
                }
                Some(Ok(Err(error))) => return Err(error.as_str().into()),
                Some(Err(TryRecvError::Disconnected)) => {
                    return Err("起動の入力を確かめられない".into());
                }
                Some(Err(TryRecvError::Empty)) | None => {}
            }
        }
        if since.1.elapsed() >= since.2 {
            // 結果不明の要求は再送しない。
            return Err(format!("初期化の期限切れ（{stage:?}）"));
        }
        thread::sleep(POLL);
    }
}

/// 送受信を始める。最初の発言と合図は、始めたのと同じロックの中で出す（ほかの発言に追い越されない）。もう回収を
/// 始めていれば、何もしない。始めたかを返す。
fn admit<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    session: &SessionId,
    prompt: Option<&str>,
) -> Result<bool, String> {
    let turn = match prompt {
        Some(text) => Some((TurnId(new_uuid().map_err(|e| e.to_string())?), text)),
        None => None,
    };
    let generation = *lock(&sup.generation);
    let mut machine = lock(&sup.machine);
    if !sup.can_write() {
        return Ok(false);
    }
    let Some((thread_id, prompted, out)) = machine.admit(turn, now()) else {
        return Ok(false);
    };
    sup.emit(out);
    if let Some(generation) = generation {
        sup.events.signal(ExecutorSignal::Ready {
            session: session.clone(),
            generation,
            thread_id,
            prompted,
        });
    }
    Ok(true)
}
