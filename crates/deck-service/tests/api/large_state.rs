//! 件数が多いときの、状態の読み込みと定期の処理の重さ（#2451）。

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

/// 測るだけ。本番の切り替えの確かめ（`deckctl`）は、起動した直後の `/v2/state` を1回5秒で打ち切る。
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
    let counts = std::env::var("DECK_LARGE").unwrap_or_else(|_| "1000,3200".into());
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
        drop(h);
        println!(" 起動し直した直後");
        let h = harness_in_data_dir(dir.path());
        state(&h);
        state(&h);
    }
}
