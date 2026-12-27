//! 件数が多いときの、状態の読み込みと定期の処理の重さ（#2451）。

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use deck_service::Service;

use crate::common::*;

/// `count` 件の Issue。半分は終わっていて、3件に1件は PR が付く。開いている PR は 30 件まで。
fn many_works(count: u32) -> Vec<WorkSummary> {
    let tags = ["priority:2", "area:deck-service", "enhancement"];
    (1..=count)
        .map(|issue| {
            let done = issue % 2 == 0;
            let mut work = work_summary(issue, if done { Column::Done } else { Column::Idea });
            work.title = format!("作業 {issue} の、少し長い題名を持つ Issue");
            work.tags = tags.map(|tag| Tag(tag.into())).to_vec();
            work.updated_at = Some(at(T0 + i64::from(issue)));
            let state = if done { PrState::Merged } else { PrState::Open };
            if issue % 3 == 0 && (done || issue < 180) {
                work.pr = Some(PrRef {
                    number: 100_000 + issue,
                    ..pr(state)
                });
            }
            work
        })
        .collect()
}

/// 会話の記録のある、外のセッション `count` 件。記録は合わせて `mb` MB で、`records`（`~/.claude` に当たる）に
/// 置く。10件に1件は、途中で除くフォルダ（`company`）へ移っている。
///
/// 外のセッションを出してよいかは、記録の全部の作業フォルダを見て決めるので、起動した直後の1回目は、
/// どこかでこの全部を読む。
fn recorded_sessions(records: &Path, count: usize, mb: usize) -> Vec<AgentSession> {
    let line = |cwd: &str, text: &str| {
        let message = serde_json::json!({"role": "user", "content": text});
        serde_json::json!({"type": "user", "cwd": cwd, "message": message}).to_string() + "\n"
    };
    let long = line("/w/app", &"記録の本文 let value = read(rev)?; ".repeat(60));
    let lines = (mb * 1024 * 1024 / count).div_ceil(long.len());
    (0..count)
        .map(|n| {
            let id = format!("{n:08x}-1111-4111-8111-111111111111");
            let folder = records.join(format!("projects/-w-app-{}", n % 30));
            std::fs::create_dir_all(&folder).unwrap();
            let file = std::fs::File::create(folder.join(format!("{id}.jsonl"))).unwrap();
            let mut file = std::io::BufWriter::new(file);
            for _ in 0..lines {
                file.write_all(long.as_bytes()).unwrap();
            }
            if n % 10 == 0 {
                file.write_all(line("/w/company/x", "業務").as_bytes())
                    .unwrap();
            }
            file.write_all(line("/w/app", "後").as_bytes()).unwrap();
            session(&id, SessionState::Done)
        })
        .collect()
}

/// `dir` の保存で Deck を起動し直す。`records` は、新しいホームの会話の記録にする（同じファイルのまま移す）。
fn restarted(dir: &Path, records: &Path) -> Harness {
    let h = harness_in_data_dir(dir);
    std::fs::rename(records, h.home.path().join(".claude")).unwrap();
    h
}

/// 定期の処理1つ。
type Poll = fn(&Service);

fn timed<T>(name: &str, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = run();
    println!("  {name}: {:.3} 秒", start.elapsed().as_secs_f64());
    value
}

fn state(h: &Harness) {
    let size = timed("/v2/state", || {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let response = h.get("/v2/state").await;
                assert_eq!(response.status(), StatusCode::OK);
                let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
                body.unwrap().len()
            })
        })
    });
    println!("    {} KB", size / 1024);
}

/// 起動した直後の1回目。切り替えの確かめ（`deckctl`）のほかに、開いたままの画面も同時に取りに来る。
///
/// 1回目だけは何も覚えていないので、保存と会話の記録の全部を読む。それでも、除く会話を1回目から出さない。
/// 実行ファイルを速く作った形での秒数は
/// [`measure_a_large_deck`] で測る（ここは、遅い作り方でも `deckctl` の打ち切りの5秒に収まることだけ）。
#[tokio::test(flavor = "multi_thread")]
async fn the_first_state_after_a_restart_answers_before_the_switch_gives_up() {
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let records = records.path().join("claude");
    let h = harness_in_data_dir(dir.path());
    h.works.lock().unwrap().works = many_works(2_200);
    h.service.poll_works().unwrap();
    let sessions = recorded_sessions(&records, 300, 30);
    h.agents.0.lock().unwrap().sessions.extend(sessions);
    h.service.poll_agents().unwrap();
    drop(h);

    let h = restarted(dir.path(), &records);
    let start = Instant::now();
    let (first, second) = tokio::join!(h.get("/v2/state"), h.get("/v2/state"));
    let took = start.elapsed();
    for response in [first, second] {
        let state: StateSnapshot = read(response).await;
        assert_eq!(state.works.len(), 2_200);
        assert_eq!(state.tracks.len(), 2_200);
        // 途中で除くフォルダへ移ったものは、1回目から出さない。
        assert_eq!(state.sessions.len(), 270);
        let number = |s: &AgentSession| u32::from_str_radix(&s.id.0[..8], 16).unwrap();
        assert!(state.sessions.iter().all(|s| number(s) % 10 != 0));
    }
    assert!(took < Duration::from_secs(5), "1回目に {took:?} かかった");
}

/// 測るだけ。本番の切り替えの確かめ（`deckctl`）は、起動した直後の `/v2/state` を1回5秒で打ち切る。
///
/// 会話の記録は `DECK_LARGE_RECORDS_MB`（既定は 1000）。起動し直した直後の1回目が 2.5 秒を超えたら落とす。
///
/// `DECK_LARGE=3200,10000 CARGO_PROFILE_TEST_OPT_LEVEL=2 cargo test -p deck-service --test api large_state -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "測るためのもの"]
async fn measure_a_large_deck() {
    let polls: [(&str, Poll); 14] = [
        ("freshness", |s| s.refresh_freshness().unwrap()),
        ("agents", |s| s.poll_agents().unwrap()),
        ("owned", |s| s.observe_owned().unwrap()),
        ("bot への知らせ", |s| s.tick_coordinators()),
        ("待ちの出し直し", |s| s.show_waits_again().unwrap()),
        ("自動の開始", |s| s.start_ready_tracks().unwrap()),
        ("節目", |s| s.advance_track_progress().unwrap()),
        ("Todo の知らせ", |s| s.notify_todo_tracks().unwrap()),
        ("残りの Track", |s| s.watch_leftover_tracks().unwrap()),
        ("止まりの見張り", |s| s.watch_stalls().unwrap()),
        ("重なりの見張り", |s| s.watch_overlaps().unwrap()),
        ("看板", |s| s.fetch_boards().unwrap()),
        ("マージキュー", |s| s.advance_merge_queue().unwrap()),
        ("作業の取得", |s| s.poll_works().unwrap()),
    ];
    let counts = std::env::var("DECK_LARGE").unwrap_or_else(|_| "1000,2200,3200".into());
    let mb = std::env::var("DECK_LARGE_RECORDS_MB").map_or(1000, |mb| mb.parse().unwrap());
    for count in counts.split(',').map(|n| n.trim().parse::<u32>().unwrap()) {
        println!("{count} 件");
        let dir = tempfile::tempdir().unwrap();
        let h = harness_in_data_dir(dir.path());
        h.works.lock().unwrap().works = many_works(count);
        timed("最初の取り込み", || h.service.poll_works().unwrap());
        let sessions = (0..200).map(|n| session(&format!("s{n}"), SessionState::Done));
        h.agents.0.lock().unwrap().sessions.extend(sessions);
        timed("200 セッションの記録", || {
            h.service.poll_agents().unwrap()
        });
        let bindings = (0..200).map(|n| {
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Work(work_ref(n * 5 + 1)),
                session: SessionId(format!("s{n}")),
            })
        });
        timed("200 の紐づけの記録", || h.emit(bindings.collect()));
        state(&h);
        for (name, poll) in polls {
            timed(name, || poll(&h.service));
        }
        let records = dir.path().join("claude");
        let sessions = recorded_sessions(&records, 700, mb);
        h.agents.0.lock().unwrap().sessions = sessions;
        h.service.poll_agents().unwrap();
        drop(h);
        println!(" 起動し直した直後（会話の記録 {mb} MB）");
        let h = restarted(dir.path(), &records);
        let start = Instant::now();
        state(&h);
        let first = start.elapsed();
        state(&h);
        assert!(first < Duration::from_millis(2500), "1回目に {first:?}");
    }
}
