//! 企画の「進捗」（履歴を新しい順に出す画面）の、取ったページの持ち方。
//!
//! 何を履歴に入れ、どう1行にするかはサービスが決める（`GET /v2/projects/{project}/history`）。
//! ここは、読み足したページをつなぐことと、続く報告のスレッドの題のくり返しを外すことだけを行う。ブラウザにも通信にも依存しないので、native の試験で確かめる。

use deck_api::{
    HistoryContent, HistoryCursor, HistoryItem, HistoryLineKind, ProjectHistory, ProjectId,
    ReportRoute, ThreadId, Timestamp, percent_encode,
};

use crate::route;

/// 1回に取る件数。
pub const PAGE_SIZE: u32 = 30;

/// `GET /v2/projects/{project}/history` のパス。`before` があれば、その位置より古いものを取る。
pub fn api_path(project: &ProjectId, before: Option<&HistoryCursor>) -> String {
    let path = route::api_path(ReportRoute::GetProjectHistory, &[&project.0]);
    match before {
        Some(before) => format!(
            "{path}?before={}&limit={PAGE_SIZE}",
            percent_encode(&before.0)
        ),
        None => format!("{path}?limit={PAGE_SIZE}"),
    }
}

fn absorb_threads(history: &mut ProjectHistory, extra: Vec<deck_api::ThreadListItem>) {
    for thread in extra {
        match history.threads.iter_mut().find(|t| t.id == thread.id) {
            Some(found) => *found = thread,
            None => history.threads.push(thread),
        }
    }
}

/// 古いページを足す。続きがあるかと次の位置は、足したページの値にする。
pub fn append_older(history: &mut ProjectHistory, older: ProjectHistory) {
    history.has_more = older.has_more;
    history.next_before = older.next_before;
    let fresh: Vec<HistoryItem> = older
        .items
        .into_iter()
        .filter(|item| !history.items.contains(item))
        .collect();
    history.items.extend(fresh);
    absorb_threads(history, older.threads);
}

/// 同じ出来事の項目か。行の URL は「作業の今の PR」から毎回作られて変わることがあるので、比べない。
fn same_event(a: &HistoryItem, b: &HistoryItem) -> bool {
    a.at == b.at
        && match (&a.content, &b.content) {
            (HistoryContent::Line(a), HistoryContent::Line(b)) => {
                a.kind == b.kind
                    && a.text == b.text
                    && a.work == b.work
                    && a.thread == b.thread
                    && a.author == b.author
            }
            (HistoryContent::Post(a), HistoryContent::Post(b)) => a.id == b.id,
            _ => false,
        }
}

/// 最初のページを取り直した結果を、画面に出ている履歴と入れ替える。
///
/// 画面に出ている履歴が、取り直したページのいちばん古い項目を含み、それより古い項目まで持つときは、
/// 古い分を残す（新しい項目が届いても、読み進めた分が消えないように）。つながらないときは、
/// 取り直したページだけにする。
pub fn refresh(shown: Option<ProjectHistory>, fresh: ProjectHistory) -> ProjectHistory {
    let Some(shown) = shown else {
        return fresh;
    };
    if !fresh.has_more {
        return fresh;
    }
    let Some(oldest) = fresh.items.last() else {
        return fresh;
    };
    let Some(at) = shown.items.iter().position(|item| same_event(item, oldest)) else {
        return fresh;
    };
    if at + 1 >= shown.items.len() {
        return fresh;
    }
    let mut history = fresh;
    history.has_more = shown.has_more;
    history.next_before = shown.next_before;
    history.items.extend(shown.items.into_iter().skip(at + 1));
    absorb_threads(&mut history, shown.threads);
    history
}

/// スレッドの題。履歴が持っていなければ `None`。
pub fn thread_title<'a>(history: &'a ProjectHistory, thread: &ThreadId) -> Option<&'a str> {
    history
        .threads
        .iter()
        .find(|t| &t.id == thread)
        .map(|t| t.title.as_str())
}

/// 報告の行の文から、直前の行と同じスレッドの題（「題」）を外す。新しい順に並べた進捗で、
/// 同じスレッドへの報告が続くと、題が毎行くり返されて読みにくいので（#373）。
/// 外せないとき（題が違う、文が題で始まらない）は、そのまま返す。
pub fn without_repeated_title<'a>(text: &'a str, title: Option<&str>) -> &'a str {
    let Some(title) = title else { return text };
    let prefix = format!("「{title}」");
    match text.strip_prefix(&prefix) {
        Some(rest) if !rest.trim().is_empty() => rest.trim_start(),
        _ => text,
    }
}

/// 報告の項目が指すスレッド。Issue・PR の行は `None`。
pub fn post_thread(item: &HistoryItem) -> Option<&ThreadId> {
    match &item.content {
        HistoryContent::Line(line) if line.kind == HistoryLineKind::Post => line.thread.as_ref(),
        HistoryContent::Post(post) => Some(&post.thread),
        HistoryContent::Line(_) => None,
    }
}

/// 画面の1行。
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: RowId,
    pub item: HistoryItem,
    /// 項目が指すスレッドの題。
    pub title: Option<String>,
    /// 直前の行と同じスレッドへの報告。題をくり返さない。上に行が増えると変わるので、`key` には入れない。
    pub repeated: bool,
}

/// 取り直しても同じ行かを見分ける値。中身が同じ行は作り直さず、再生中の動画や焦点を残す。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowId {
    at: Timestamp,
    /// 投稿の ID か、行の元（URL かスレッド）。
    source: String,
    text: String,
    title: Option<String>,
    /// ほかがすべて同じ行の中で、何番目か。
    nth: usize,
}

/// 履歴を、画面に出す行にする。
pub fn rows(history: &ProjectHistory) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::with_capacity(history.items.len());
    let mut previous = None;
    for item in &history.items {
        let thread = post_thread(item);
        let repeated = thread.is_some() && thread == previous;
        previous = thread;
        let title = match &item.content {
            HistoryContent::Line(line) => line.thread.as_ref(),
            HistoryContent::Post(post) => Some(&post.thread),
        }
        .and_then(|thread| thread_title(history, thread))
        .map(str::to_owned);
        let mut key = match &item.content {
            HistoryContent::Line(line) => RowId {
                at: item.at,
                source: line
                    .url
                    .clone()
                    .or_else(|| line.thread.as_ref().map(|t| t.0.clone()))
                    .unwrap_or_default(),
                text: line.text.clone(),
                title: title.clone(),
                nth: 0,
            },
            // 上に同じスレッドの報告が増えても作り直さない（再生中の動画が止まる）。題が続けて出るだけで済む。
            HistoryContent::Post(post) => RowId {
                at: item.at,
                source: post.id.0.clone(),
                text: post.body.clone(),
                title: title.clone(),
                nth: 0,
            },
        };
        // 同じ時刻の行は続いて並ぶ。
        key.nth = rows
            .iter()
            .rev()
            .take_while(|row| row.key.at == key.at)
            .filter(|row| {
                RowId {
                    nth: 0,
                    ..row.key.clone()
                } == key
            })
            .count();
        rows.push(Row {
            key,
            item: item.clone(),
            title,
            repeated,
        });
    }
    rows
}

/// 項目を押したときに開く先。GitHub の Issue か PR なら外の URL、スレッドなら Deck の中の `href`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    External(String),
    Inside(String),
}

pub fn target(item: &HistoryItem) -> Option<Target> {
    match &item.content {
        HistoryContent::Post(post) => Some(Target::Inside(route::thread_href(&post.thread))),
        HistoryContent::Line(line) => line
            .thread
            .as_ref()
            .map(|thread| Target::Inside(route::thread_href(thread)))
            .or_else(|| line.url.clone().map(Target::External)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_thread_titles_are_taken_off_only_when_they_match() {
        assert_eq!(
            without_repeated_title("「段0」まとめた", Some("段0")),
            "まとめた"
        );
        assert_eq!(
            without_repeated_title("「段0」まとめた", Some("段1")),
            "「段0」まとめた"
        );
        assert_eq!(without_repeated_title("「段0」", Some("段0")), "「段0」");
        assert_eq!(
            without_repeated_title("「段0」まとめた", None),
            "「段0」まとめた"
        );
    }
    use deck_api::{HistoryLine, HistoryLineKind, IssueNumber, RepoRef, ThreadPost, WorkRef};

    fn line(secs: i64, text: &str) -> HistoryItem {
        HistoryItem {
            at: Timestamp::from_unix_secs(1_764_000_000 + secs).unwrap(),
            content: HistoryContent::Line(HistoryLine {
                kind: HistoryLineKind::Column,
                text: text.into(),
                url: Some(format!("https://example.invalid/{text}")),
                work: None,
                thread: None,
                author: None,
            }),
        }
    }

    fn page(items: Vec<HistoryItem>, next: Option<&str>) -> ProjectHistory {
        ProjectHistory {
            generated_at: Timestamp::from_unix_secs(1_764_000_100).unwrap(),
            project: ProjectId("p".into()),
            items,
            threads: vec![],
            has_more: next.is_some(),
            next_before: next.map(|n| HistoryCursor(n.into())),
        }
    }

    #[test]
    fn a_row_keeps_its_key_when_newer_items_arrive() {
        let shown = rows(&page(vec![line(3, "a"), line(1, "b")], None));
        let fresh = rows(&page(
            vec![line(5, "new"), line(3, "a"), line(1, "b")],
            None,
        ));
        assert_eq!(shown[0].key, fresh[1].key);
        assert_eq!(shown[1].key, fresh[2].key);
    }

    #[test]
    fn rows_that_look_the_same_have_different_keys() {
        let rows = rows(&page(
            vec![line(1, "a"), line(1, "b"), line(1, "a"), line(1, "a")],
            None,
        ));
        for (i, row) in rows.iter().enumerate() {
            assert!(rows[i + 1..].iter().all(|other| other.key != row.key));
        }
    }

    #[test]
    fn a_post_is_not_remade_when_the_same_thread_reports_again_above_it() {
        let post = |secs: i64, id: &str| {
            let at = Timestamp::from_unix_secs(1_764_000_000 + secs).unwrap();
            let post: ThreadPost = serde_json::from_value(serde_json::json!({
                "id": id, "thread": "t1", "pos": 1, "body": "まとめた", "posted_at": at,
            }))
            .unwrap();
            HistoryItem {
                at,
                content: HistoryContent::Post(post),
            }
        };
        let shown = rows(&page(vec![post(1, "p1")], None));
        let fresh = rows(&page(vec![post(2, "p2"), post(1, "p1")], None));
        assert!(!shown[0].repeated && fresh[1].repeated);
        assert_eq!(shown[0].key, fresh[1].key);
        assert_ne!(fresh[0].key, fresh[1].key);
        // 間に別の行があとから入ると、同じ行のまま、題を隠さなくなる。
        let between = rows(&page(
            vec![post(2, "p2"), line(1, "a"), post(1, "p1")],
            None,
        ));
        assert!(!between[2].repeated);
        assert_eq!(between[2].key, fresh[1].key);
        // 文字だけの報告も同じ。
        let said = |secs: i64| {
            let mut item = line(secs, "「段0」まとめた");
            if let HistoryContent::Line(line) = &mut item.content {
                line.kind = HistoryLineKind::Post;
                line.thread = Some(ThreadId("t1".into()));
            }
            item
        };
        let fresh = rows(&page(vec![said(3), said(1)], None));
        let between = rows(&page(vec![said(3), line(2, "a"), said(1)], None));
        assert!(fresh[1].repeated && !between[2].repeated);
        assert_eq!(between[2].key, fresh[1].key);
    }

    fn texts(history: &ProjectHistory) -> Vec<String> {
        history
            .items
            .iter()
            .map(|item| match &item.content {
                HistoryContent::Line(line) => line.text.clone(),
                HistoryContent::Post(post) => post.id.0.clone(),
            })
            .collect()
    }

    #[test]
    fn the_path_carries_the_cursor_encoded() {
        let project = ProjectId("p d".into());
        assert_eq!(
            api_path(&project, None),
            "/v2/projects/p%20d/history?limit=30"
        );
        let cursor = HistoryCursor("t12~p34.tp-a".into());
        assert_eq!(
            api_path(&project, Some(&cursor)),
            format!(
                "/v2/projects/p%20d/history?before={}&limit=30",
                percent_encode("t12~p34.tp-a")
            )
        );
    }

    #[test]
    fn older_pages_append_below_and_keep_the_newest_first() {
        let mut history = page(vec![line(9, "c"), line(8, "b")], Some("n1"));
        append_older(&mut history, page(vec![line(8, "b"), line(7, "a")], None));
        assert_eq!(texts(&history), ["c", "b", "a"]);
        assert!(!history.has_more);
    }

    #[test]
    fn refreshing_keeps_the_older_pages_when_they_connect() {
        let mut shown = page(vec![line(9, "c"), line(8, "b")], Some("n1"));
        append_older(&mut shown, page(vec![line(7, "a")], Some("n2")));
        // 新しい項目が1件増えて、最初のページが d・c になった。
        let fresh = page(vec![line(10, "d"), line(9, "c")], Some("m1"));
        let merged = refresh(Some(shown.clone()), fresh);
        assert_eq!(texts(&merged), ["d", "c", "b", "a"]);
        assert_eq!(merged.next_before, Some(HistoryCursor("n2".into())));

        // つなぎ目の行の URL（作業の今の PR）が替わっていても、つながる。
        let mut moved = line(9, "c");
        if let HistoryContent::Line(line) = &mut moved.content {
            line.url = Some("https://example.invalid/other".into());
        }
        let fresh = page(vec![line(10, "d"), moved], Some("m1"));
        assert_eq!(
            texts(&refresh(Some(shown.clone()), fresh)),
            ["d", "c", "b", "a"]
        );

        // 同じ題の別の Issue が同じ秒に動いて、つなぎ目に並んでも、行は増えない。
        let twin = |number: u32| {
            let mut item = line(9, "c");
            if let HistoryContent::Line(line) = &mut item.content {
                line.work = Some(WorkRef {
                    project: ProjectId("p".into()),
                    repo: RepoRef {
                        owner: "owner".into(),
                        name: "repo".into(),
                    },
                    issue: IssueNumber(number),
                });
            }
            item
        };
        let mut twins = page(vec![line(10, "d"), twin(1), twin(2)], Some("n1"));
        append_older(&mut twins, page(vec![line(7, "a")], Some("n2")));
        let fresh = page(vec![line(10, "d"), twin(1), twin(2)], Some("m1"));
        assert_eq!(refresh(Some(twins.clone()), fresh).items, twins.items);

        // つながらない（間が抜ける）ときは、取り直したページだけにする。
        let gap = page(vec![line(20, "x"), line(19, "y")], Some("m2"));
        assert_eq!(texts(&refresh(Some(shown), gap)), ["x", "y"]);
    }

    #[test]
    fn lines_open_github_and_posts_open_the_thread() {
        assert_eq!(
            target(&line(1, "a")),
            Some(Target::External("https://example.invalid/a".into()))
        );
        let post = HistoryItem {
            at: Timestamp::from_unix_secs(1_764_000_000).unwrap(),
            content: HistoryContent::Line(HistoryLine {
                kind: HistoryLineKind::Post,
                text: "「題」本文".into(),
                url: None,
                work: None,
                thread: Some(ThreadId("th1".into())),
                author: None,
            }),
        };
        assert_eq!(target(&post), Some(Target::Inside("#/threads/th1".into())));
    }
}
