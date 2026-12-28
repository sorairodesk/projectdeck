//! 企画ごとの進捗の並べ方。

use deck_api::*;
use deck_store::StoredState;

use crate::activity::attention_of_project;
use crate::service::WorkColumns;

/// 完了した作業と PR を出す期間。
const RECENT_SECS: i64 = 14 * 24 * 60 * 60;
/// 完了した作業と PR を、それぞれ出す件数。
const RECENT_COUNT: usize = 30;
/// 出すスレッドの件数。
const THREAD_COUNT: usize = 200;

/// 企画の進捗を、新しい順に並べる。`state` は出さないセッションを除いたもの。
pub(crate) fn items(state: StoredState, project: &ProjectId, now: Timestamp) -> Vec<ProgressItem> {
    let attention: Vec<ProgressItem> = state
        .open_attention
        .into_iter()
        .filter(|item| attention_of_project(item, &state.bindings, &state.tracks, project))
        .map(|item| ProgressItem {
            at: item.created_at,
            content: ProgressContent::Attention(item),
        })
        .collect();

    // 作業が終わった時刻と PR の時刻は取得していないので、作業の更新時刻を使う。
    let mut done = Vec::new();
    let mut pulls = Vec::new();
    let columns = WorkColumns::of(&state.tracks);
    for mut work in state.works {
        let Some(at) = work.updated_at else { continue };
        if &work.work.project != project || at.secs_until(now) > RECENT_SECS {
            continue;
        }
        // 終わったかは保存の値（閉じた Issue だけが Done）で分け、出す列は Track にそろえる。
        let closed = work.column == Column::Done;
        columns.show(&mut work);
        if closed {
            done.push(ProgressItem {
                at,
                content: ProgressContent::Done(work),
            });
        } else if work
            .pr
            .as_ref()
            .is_some_and(|pr| pr.state != PrState::Closed)
        {
            pulls.push(ProgressItem {
                at,
                content: ProgressContent::PullRequest(work),
            });
        }
    }
    newest(&mut done, RECENT_COUNT);
    newest(&mut pulls, RECENT_COUNT);

    let mut items: Vec<ProgressItem> = state
        .threads
        .into_iter()
        .filter(|t| &t.project == project)
        .take(THREAD_COUNT)
        .map(|t| ProgressItem {
            at: t.last_post_at,
            content: ProgressContent::Thread(t),
        })
        .collect();
    items.extend(attention);
    items.extend(done);
    items.extend(pulls);
    items.sort_by_key(|item| std::cmp::Reverse(item.at));
    items
}

fn newest(items: &mut Vec<ProgressItem>, count: usize) {
    items.sort_by_key(|item| std::cmp::Reverse(item.at));
    items.truncate(count);
}
