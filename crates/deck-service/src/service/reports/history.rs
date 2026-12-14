//! 企画の履歴（`GET /v2/projects/{project}/history`）。
//!
//! 2つの元を時刻の新しい順に混ぜて、期間で切らずに `limit` 件ずつ返す。
//!
//! - 全体の流れのうち、その企画の作業の列の移動・PR の作成・PR の merge（`timeline` の表。`rev` で送る）
//! - その企画のスレッドへの報告の投稿（動画か画像を持つものは発言、文字だけのものは1行）
//!
//! 続きの位置（[`HistoryCursor`]）には、元ごとにどこまで返したかを入れる。中身は
//! `t<rev>~p<秒>.<投稿の ID>` で、読み終えた元は `t-`・`p-` にする。クライアントはそのまま送り返す。

use std::cmp::Reverse;

use deck_api::*;
use deck_store::TimelineScope;

use super::super::{Service, invalid, lock, not_found, page_limit};

/// 全体の流れを読むときの1回の行数。関係のない行（セッションや判断待ち）を飛ばしながら読む。
const SCAN_PAGE: u32 = 200;

/// 元ごとの、次に読む位置。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Position<T> {
    /// まだ読んでいない（いちばん新しいところから）。
    Start,
    /// この位置より古いものから。
    Before(T),
    /// 読み終えた。
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    timeline: Position<Rev>,
    posts: Position<(Timestamp, ThreadPostId)>,
}

impl Cursor {
    const START: Self = Self {
        timeline: Position::Start,
        posts: Position::Start,
    };

    fn encode(&self) -> HistoryCursor {
        let timeline = match &self.timeline {
            Position::Start => "t".to_string(),
            Position::Before(rev) => format!("t{}", rev.0),
            Position::Done => "t-".to_string(),
        };
        let posts = match &self.posts {
            Position::Start => "p".to_string(),
            Position::Before((at, id)) => format!("p{}.{}", at.unix_secs(), id.0),
            Position::Done => "p-".to_string(),
        };
        HistoryCursor(format!("{timeline}~{posts}"))
    }

    fn decode(cursor: &HistoryCursor) -> Result<Self, ApiError> {
        let bad = || invalid(format!("before が読めない: {}", cursor.0));
        let (timeline, posts) = cursor.0.split_once('~').ok_or_else(bad)?;
        let timeline = match timeline.strip_prefix('t').ok_or_else(bad)? {
            "" => Position::Start,
            "-" => Position::Done,
            rev => Position::Before(Rev(rev.parse().map_err(|_| bad())?)),
        };
        let posts = match posts.strip_prefix('p').ok_or_else(bad)? {
            "" => Position::Start,
            "-" => Position::Done,
            rest => {
                let (secs, id) = rest.split_once('.').ok_or_else(bad)?;
                let at = secs
                    .parse()
                    .ok()
                    .and_then(Timestamp::from_unix_secs)
                    .ok_or_else(bad)?;
                if id.is_empty() {
                    return Err(bad());
                }
                Position::Before((at, ThreadPostId(id.to_string())))
            }
        };
        Ok(Self { timeline, posts })
    }
}

/// 全体の流れの1行のうち、履歴に出すもの。
fn line_of(entry: &TimelineEntry, works: &[WorkSummary]) -> Option<HistoryLine> {
    let kind = match entry.kind {
        TimelineKind::ColumnChanged => HistoryLineKind::Column,
        TimelineKind::PrOpened => HistoryLineKind::PrOpened,
        TimelineKind::PrMerged => HistoryLineKind::PrMerged,
        _ => return None,
    };
    let work = entry.work.clone()?;
    let issue_url = format!(
        "https://github.com/{}/{}/issues/{}",
        work.repo.owner, work.repo.name, work.issue.0
    );
    let url = match kind {
        // PR の番号は出来事に持っていないので、作業の今の PR を開く。なければ Issue を開く。
        HistoryLineKind::PrOpened | HistoryLineKind::PrMerged => works
            .iter()
            .find(|w| w.work == work)
            .and_then(|w| w.pr.as_ref())
            .map(|pr| pr.url.clone())
            .unwrap_or(issue_url),
        _ => issue_url,
    };
    Some(HistoryLine {
        kind,
        text: entry.summary.clone(),
        url: Some(url),
        work: Some(work),
        thread: None,
        author: None,
    })
}

/// 投稿を履歴の1件にする。動画か画像を持つものは発言のまま、文字だけのものは1行にする。
fn post_item(post: ThreadPost, title: &str) -> HistoryItem {
    let at = post.posted_at;
    if post.media.is_some() {
        return HistoryItem {
            at,
            content: HistoryContent::Post(post),
        };
    }
    let first = post
        .body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let text = if first.is_empty() {
        format!("「{title}」に投稿した")
    } else {
        format!("「{title}」{first}")
    };
    HistoryItem {
        at,
        content: HistoryContent::Line(HistoryLine {
            kind: HistoryLineKind::Post,
            text,
            url: None,
            work: None,
            thread: Some(post.thread),
            author: post.author,
        }),
    }
}

/// 読んだ候補。混ぜたあと、どの元の何件目まで使ったかで続きの位置を決める。
struct Candidates {
    /// 全体の流れの、履歴に出す行（新しい順）と、その `rev`。
    timeline: Vec<(Rev, HistoryItem)>,
    /// 全体の流れに、`timeline` より古い行がまだあるかもしれない。
    timeline_more: bool,
    /// 投稿（新しい順）と、並べ替えの鍵。
    posts: Vec<((Timestamp, ThreadPostId), HistoryItem)>,
    /// `posts` より古い投稿がまだある。
    posts_more: bool,
}

/// 候補を時刻の新しい順に混ぜて `limit` 件を取り、続きの位置を返す。同じ時刻は投稿を先にする。
fn merge(candidates: Candidates, cursor: &Cursor, limit: usize) -> (Vec<HistoryItem>, Cursor) {
    let Candidates {
        timeline,
        timeline_more,
        posts,
        posts_more,
    } = candidates;
    let (mut t, mut p) = (0, 0);
    let mut items = Vec::new();
    while items.len() < limit {
        let take_post = match (timeline.get(t), posts.get(p)) {
            (None, None) => break,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some((_, line)), Some((_, post))) => post.at >= line.at,
        };
        if take_post {
            items.push(posts[p].1.clone());
            p += 1;
        } else {
            items.push(timeline[t].1.clone());
            t += 1;
        }
    }
    let next_timeline = if t < timeline.len() || timeline_more {
        match t.checked_sub(1).map(|i| timeline[i].0) {
            Some(rev) => Position::Before(rev),
            None => cursor.timeline.clone(),
        }
    } else {
        Position::Done
    };
    let next_posts = if p < posts.len() || posts_more {
        match p.checked_sub(1).map(|i| posts[i].0.clone()) {
            Some(key) => Position::Before(key),
            None => cursor.posts.clone(),
        }
    } else {
        Position::Done
    };
    (
        items,
        Cursor {
            timeline: next_timeline,
            posts: next_posts,
        },
    )
}

impl Service {
    /// 企画の履歴の1ページ（新しい順）。
    pub fn project_history(
        &self,
        project: &ProjectId,
        query: ProjectHistoryQuery,
    ) -> Result<ProjectHistory, ApiError> {
        let limit = page_limit(query.limit.unwrap_or(HISTORY_DEFAULT_LIMIT))? as usize;
        let cursor = match &query.before {
            Some(before) => Cursor::decode(before)?,
            None => Cursor::START,
        };
        let now = self.clock.now();
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        if !state.projects.iter().any(|p| &p.id == project) {
            return Err(not_found(format!("企画 {project}")));
        }

        // 全体の流れ。関係のない行を飛ばしながら、履歴に出す行を `limit` 件まで集める。
        let mut timeline = Vec::new();
        let mut timeline_more = false;
        let mut before = match &cursor.timeline {
            Position::Start => Some(None),
            Position::Before(rev) => Some(Some(*rev)),
            Position::Done => None,
        };
        let scope = TimelineScope {
            project: project.clone(),
            sessions: Vec::new(),
        };
        while let Some(position) = before {
            let page = inner.store.project_timeline(
                &scope,
                &TimelineQuery {
                    before: position,
                    limit: SCAN_PAGE,
                },
            )?;
            for entry in &page.entries {
                if let Some(line) = line_of(entry, &state.works) {
                    timeline.push((
                        entry.rev,
                        HistoryItem {
                            at: entry.at,
                            content: HistoryContent::Line(line),
                        },
                    ));
                }
            }
            let last = page.entries.last().map(|e| e.rev);
            before = match last {
                Some(rev) if page.has_more && timeline.len() < limit => Some(Some(rev)),
                _ => None,
            };
            timeline_more = page.has_more && timeline.len() >= limit;
            if timeline.len() >= limit {
                // 集めすぎた分は捨てる。続きは使った最後の行から読み直す。
                if timeline.len() > limit {
                    timeline.truncate(limit);
                    timeline_more = true;
                }
                break;
            }
        }

        // 報告の投稿。スレッドごとに全部読み、位置より古いものを新しい順に並べる。
        let threads: Vec<&ThreadListItem> = state
            .threads
            .iter()
            .filter(|t| &t.project == project)
            .collect();
        let mut posts = Vec::new();
        if cursor.posts != Position::Done {
            for thread in &threads {
                let page = inner.store.thread(&thread.id)?;
                for post in page.posts {
                    let key = (post.posted_at, post.id.clone());
                    if let Position::Before(before) = &cursor.posts
                        && key >= *before
                    {
                        continue;
                    }
                    posts.push((key, post, thread.title.clone()));
                }
            }
        }
        drop(inner);
        posts.sort_by(|a, b| Reverse(&a.0).cmp(&Reverse(&b.0)));
        let posts_more = posts.len() > limit;
        posts.truncate(limit);
        let posts = posts
            .into_iter()
            .map(|(key, post, title)| (key, post_item(post, &title)))
            .collect();

        let (items, next) = merge(
            Candidates {
                timeline,
                timeline_more,
                posts,
                posts_more,
            },
            &cursor,
            limit,
        );
        let has_more = next.timeline != Position::Done || next.posts != Position::Done;
        let used: Vec<&ThreadId> = items
            .iter()
            .filter_map(|item| match &item.content {
                HistoryContent::Post(post) => Some(&post.thread),
                HistoryContent::Line(line) => line.thread.as_ref(),
            })
            .collect();
        let threads = threads
            .into_iter()
            .filter(|t| used.contains(&&t.id))
            .cloned()
            .collect();
        Ok(ProjectHistory {
            generated_at: now,
            project: project.clone(),
            items,
            threads,
            has_more,
            next_before: has_more.then(|| next.encode()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips() {
        for cursor in [
            Cursor::START,
            Cursor {
                timeline: Position::Before(Rev(1203)),
                posts: Position::Before((
                    Timestamp::from_unix_secs(1_764_579_600).unwrap(),
                    ThreadPostId("tp-a.b~c".into()),
                )),
            },
            Cursor {
                timeline: Position::Done,
                posts: Position::Done,
            },
        ] {
            assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
        }
        for bad in ["", "t1", "x~p", "t1~p12", "t1~p12.", "ta~p"] {
            assert!(Cursor::decode(&HistoryCursor(bad.into())).is_err(), "{bad}");
        }
    }
}
