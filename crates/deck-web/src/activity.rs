//! 企画の「動き」（出来事のマインドマップ）の、取った木の持ち方と、節を置く位置の計算。
//!
//! 出来事をどの枝・どの項目に入れるかと、枝や項目の名前はサービスの値をそのまま使う。ここは、
//! 読み足したページを同じ木にまとめることと、節の位置と線の形を決めることだけを行う。
//! ブラウザにも通信にも依存しないので、native の試験で確かめる。

use deck_api::{
    ActivityBranch, ActivityBranchKind, ActivityItem, ActivityItemKind, ProjectActivity, ProjectId,
    ReportRoute, Rev, SessionId, TrackId, WorkRef,
};

use crate::route;
use crate::sort::SmallSort;

/// 1回に取る出来事の件数。
pub const PAGE_SIZE: u32 = 50;

/// `GET /v2/projects/{project}/activity` のパス。`before` があれば、その版より前を取る。
pub fn api_path(project: &ProjectId, before: Option<Rev>) -> String {
    let path = route::api_path(ReportRoute::GetProjectActivity, &[&project.0]);
    match before {
        Some(before) => format!("{path}?before={}&limit={PAGE_SIZE}", before.0),
        None => format!("{path}?limit={PAGE_SIZE}"),
    }
}

fn revs(tree: &ProjectActivity) -> impl Iterator<Item = Rev> + '_ {
    tree.branches
        .iter()
        .flat_map(|branch| &branch.items)
        .flat_map(|item| &item.entries)
        .map(|entry| entry.rev)
}

/// 取り直しても同じ枝かを見分ける値。
pub type BranchKey = (ActivityBranchKind, Option<TrackId>);
/// 1つの枝の中で、取り直しても同じ項目かを見分ける値。
pub type ItemKey = (ActivityItemKind, Option<WorkRef>, Option<SessionId>);

pub fn branch_key(branch: &ActivityBranch) -> BranchKey {
    (branch.kind, branch.track.clone())
}

pub fn item_key(item: &ActivityItem) -> ItemKey {
    (item.kind, item.work.clone(), item.session.clone())
}

/// `extra` の出来事のうち、`tree` にまだないものを、同じ枝の同じ項目へ足す。`tree` にない枝と項目は
/// 末尾に足す（足すのは `tree` より古い出来事なので、新しい順の並びは変わらない）。
fn absorb(tree: &mut ProjectActivity, extra: ProjectActivity) {
    let have: Vec<Rev> = revs(tree).collect();
    for mut branch in extra.branches {
        for item in &mut branch.items {
            item.entries.retain(|entry| !have.contains(&entry.rev));
        }
        branch.items.retain(|item| !item.entries.is_empty());
        if branch.items.is_empty() {
            continue;
        }
        let Some(into) = tree
            .branches
            .iter_mut()
            .find(|b| branch_key(b) == branch_key(&branch))
        else {
            tree.branches.push(branch);
            continue;
        };
        for item in branch.items {
            match into
                .items
                .iter_mut()
                .find(|i| item_key(i) == item_key(&item))
            {
                Some(found) => {
                    found.entries.extend(item.entries);
                    found
                        .entries
                        .small_sort_by_key(|entry| std::cmp::Reverse(entry.rev));
                }
                None => into.items.push(item),
            }
        }
    }
}

/// 前のページを足す。続きがあるかと次の起点は、足したページの値にする。
pub fn append_older(tree: &mut ProjectActivity, older: ProjectActivity) {
    tree.has_more = older.has_more;
    tree.next_before = older.next_before;
    absorb(tree, older);
}

/// 最初のページを取り直した結果を、画面に出ている木と入れ替える。
///
/// 画面に出ている木が取り直したページより古い出来事まで持ち、版がつながるときは、古い分を残す。
/// 新しい出来事が届いても、出ていた行が消えないようにするためである。
/// つながらない（間の出来事が抜ける）ときは、取り直したページだけにする。
pub fn refresh(shown: Option<ProjectActivity>, fresh: ProjectActivity) -> ProjectActivity {
    let Some(shown) = shown else {
        return fresh;
    };
    let reaches_further = match (revs(&shown).min(), revs(&fresh).min()) {
        (Some(shown), Some(fresh)) => shown < fresh,
        _ => false,
    };
    let connected = match (revs(&shown).max(), revs(&fresh).min()) {
        (Some(newest_shown), Some(oldest_fresh)) => oldest_fresh <= newest_shown,
        _ => false,
    };
    if !fresh.has_more || !reaches_further || !connected {
        return fresh;
    }
    let mut tree = fresh;
    tree.has_more = shown.has_more;
    tree.next_before = shown.next_before;
    absorb(&mut tree, shown);
    tree
}

/// 出来事の件数。
pub fn entry_count(tree: &ProjectActivity) -> usize {
    revs(tree).count()
}

// ---- 節の位置 ----
//
// 左から、企画、枝、項目、出来事の4つの列に置く。出来事は1件を1行にし、項目は自分の出来事の
// まんなか、枝は自分の項目のまんなか、企画は全体のまんなかの高さに置く。値は px。

/// 企画・枝・項目の節の高さ。
pub const NODE_H: u32 = 34;
/// 出来事の行の高さと、行の間。
pub const ENTRY_H: u32 = 28;
pub const ENTRY_GAP: u32 = 2;
/// 項目の間と、枝の間。
pub const ITEM_GAP: u32 = 10;
pub const BRANCH_GAP: u32 = 24;
/// 列の幅と、列の間（線を引く幅）。
pub const ROOT_W: u32 = 160;
pub const BRANCH_W: u32 = 190;
pub const ITEM_W: u32 = 260;
pub const ENTRY_W: u32 = 580;
pub const LINK_W: u32 = 48;
/// 親の節を、子の列の上の端からどこまで下げてよいか。
///
/// 親は子の列の中央に置くが、出来事が多い項目では中央が画面の外になる。
/// 開いたときの画面に企画と枝が入るよう、これより下へは下げない。
pub const MAX_DROP: u32 = 240;

const BRANCH_X: u32 = ROOT_W + LINK_W;
const ITEM_X: u32 = BRANCH_X + BRANCH_W + LINK_W;
const ENTRY_X: u32 = ITEM_X + ITEM_W + LINK_W;

/// 節を置く四角。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    /// 縦のまんなか。
    pub fn mid(self) -> u32 {
        self.y + self.h / 2
    }

    /// 右の端。
    pub fn right(self) -> u32 {
        self.x + self.w
    }

    /// 節の `style` に書く位置と大きさ。
    pub fn style(self) -> String {
        format!(
            "left:{}px;top:{}px;width:{}px;height:{}px",
            self.x, self.y, self.w, self.h
        )
    }
}

/// 節をつなぐ線。色は枝の種類で決める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub branch: ActivityBranchKind,
    /// SVG の `path` の `d`。親の右の端から子の左の端へ、横に出て横に入る曲線。
    pub d: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLayout {
    pub rect: Rect,
    /// 項目の出来事と同じ順。
    pub entries: Vec<Rect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchLayout {
    pub rect: Rect,
    /// 枝の項目と同じ順。
    pub items: Vec<ItemLayout>,
}

/// 木の全部の節の位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub root: Rect,
    /// 木の枝と同じ順。
    pub branches: Vec<BranchLayout>,
    pub links: Vec<Link>,
}

fn curve(from: Rect, to: Rect) -> String {
    let (x1, y1, x2, y2) = (from.right(), from.mid(), to.x, to.mid());
    let bend = x1 + (x2 - x1) / 2;
    format!("M{x1} {y1}C{bend} {y1} {bend} {y2} {x2} {y2}")
}

/// 高さ `span` の子の列の横に置く親の節が、列の上の端から下がる量。
fn drop(span: u32) -> u32 {
    (span.saturating_sub(NODE_H) / 2).min(MAX_DROP)
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// 木の節の位置を決める。
pub fn layout(tree: &ProjectActivity) -> Layout {
    let mut branches = Vec::with_capacity(tree.branches.len());
    let mut links = Vec::new();
    let mut y = 0;
    for branch in &tree.branches {
        let top = y;
        let mut items = Vec::with_capacity(branch.items.len());
        for item in &branch.items {
            let rows = count(item.entries.len());
            let rows_h = rows * ENTRY_H + rows.saturating_sub(1) * ENTRY_GAP;
            let block = rows_h.max(NODE_H);
            let rect = Rect {
                x: ITEM_X,
                y: y + drop(block),
                w: ITEM_W,
                h: NODE_H,
            };
            let first = y + (block - rows_h) / 2;
            let entries: Vec<Rect> = (0..rows)
                .map(|row| Rect {
                    x: ENTRY_X,
                    y: first + row * (ENTRY_H + ENTRY_GAP),
                    w: ENTRY_W,
                    h: ENTRY_H,
                })
                .collect();
            items.push(ItemLayout { rect, entries });
            y += block + ITEM_GAP;
        }
        let bottom = y.saturating_sub(ITEM_GAP).max(top + NODE_H);
        let rect = Rect {
            x: BRANCH_X,
            y: top + drop(bottom - top),
            w: BRANCH_W,
            h: NODE_H,
        };
        for item in &items {
            links.push(Link {
                branch: branch.kind,
                d: curve(rect, item.rect),
            });
            links.extend(item.entries.iter().map(|entry| Link {
                branch: branch.kind,
                d: curve(item.rect, *entry),
            }));
        }
        branches.push(BranchLayout { rect, items });
        y = bottom + BRANCH_GAP;
    }
    let height = y.saturating_sub(BRANCH_GAP).max(NODE_H);
    let root = Rect {
        x: 0,
        y: drop(height),
        w: ROOT_W,
        h: NODE_H,
    };
    let to_branches: Vec<Link> = tree
        .branches
        .iter()
        .zip(&branches)
        .map(|(branch, placed)| Link {
            branch: branch.kind,
            d: curve(root, placed.rect),
        })
        .collect();
    links.splice(0..0, to_branches);
    Layout {
        width: ENTRY_X + ENTRY_W,
        height,
        root,
        branches,
        links,
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        ActivityItemKind, IssueNumber, RepoRef, SessionId, TimelineEntry, TimelineKind, Timestamp,
        TrackId, WorkRef,
    };

    use super::*;

    fn entry(rev: i64) -> TimelineEntry {
        TimelineEntry {
            rev: Rev(rev),
            at: Timestamp::from_unix_secs(rev).unwrap(),
            kind: TimelineKind::ColumnChanged,
            summary: format!("行 {rev}"),
            work: None,
            session: None,
        }
    }

    fn work(issue: u32) -> WorkRef {
        WorkRef {
            project: ProjectId("deck".to_owned()),
            repo: RepoRef {
                owner: "o".to_owned(),
                name: "r".to_owned(),
            },
            issue: IssueNumber(issue),
        }
    }

    fn issue(number: u32, revs: &[i64]) -> ActivityItem {
        ActivityItem {
            kind: ActivityItemKind::Issue,
            label: format!("#{number}"),
            work: Some(work(number)),
            session: None,
            entries: revs.iter().copied().map(entry).collect(),
        }
    }

    fn session(id: &str, revs: &[i64]) -> ActivityItem {
        ActivityItem {
            kind: ActivityItemKind::Session,
            label: id.to_owned(),
            work: None,
            session: Some(SessionId(id.to_owned())),
            entries: revs.iter().copied().map(entry).collect(),
        }
    }

    fn track(id: &str, items: Vec<ActivityItem>) -> ActivityBranch {
        ActivityBranch {
            kind: ActivityBranchKind::Track,
            label: id.to_owned(),
            track: Some(TrackId(id.to_owned())),
            items,
        }
    }

    fn direct(items: Vec<ActivityItem>) -> ActivityBranch {
        ActivityBranch {
            kind: ActivityBranchKind::Project,
            label: "企画に直接".to_owned(),
            track: None,
            items,
        }
    }

    fn tree(branches: Vec<ActivityBranch>, next_before: Option<i64>) -> ProjectActivity {
        ProjectActivity {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            project: ProjectId("deck".to_owned()),
            name: "Project Deck".to_owned(),
            branches,
            has_more: next_before.is_some(),
            next_before: next_before.map(Rev),
        }
    }

    /// 枝の名前と、その項目ごとの名前と版の並び。
    type BranchShape = (String, Vec<(String, Vec<i64>)>);

    /// 枝ごと・項目ごとの版の並び。
    fn shape(tree: &ProjectActivity) -> Vec<BranchShape> {
        tree.branches
            .iter()
            .map(|branch| {
                let items = branch
                    .items
                    .iter()
                    .map(|item| {
                        let revs = item.entries.iter().map(|e| e.rev.0).collect();
                        (item.label.clone(), revs)
                    })
                    .collect();
                (branch.label.clone(), items)
            })
            .collect()
    }

    fn named(branch: &str, items: &[(&str, &[i64])]) -> BranchShape {
        let items = items
            .iter()
            .map(|(label, revs)| ((*label).to_owned(), revs.to_vec()))
            .collect();
        (branch.to_owned(), items)
    }

    #[test]
    fn the_path_carries_the_project_and_the_cursor() {
        let project = ProjectId("deck 1".to_owned());
        assert_eq!(
            api_path(&project, None),
            "/v2/projects/deck%201/activity?limit=50"
        );
        assert_eq!(
            api_path(&project, Some(Rev(7))),
            "/v2/projects/deck%201/activity?before=7&limit=50"
        );
    }

    #[test]
    fn an_older_page_joins_the_same_branches_and_items() {
        let mut shown = tree(vec![track("t1", vec![issue(1, &[9, 8])])], Some(8));
        let older = tree(
            vec![
                track("t1", vec![issue(1, &[7]), session("s1", &[6])]),
                direct(vec![session("s2", &[5])]),
            ],
            None,
        );
        append_older(&mut shown, older);
        assert_eq!(
            shape(&shown),
            [
                named("t1", &[("#1", &[9, 8, 7]), ("s1", &[6])]),
                named("企画に直接", &[("s2", &[5])]),
            ]
        );
        assert!(!shown.has_more);
        assert_eq!(shown.next_before, None);
        assert_eq!(entry_count(&shown), 5);
    }

    #[test]
    fn refreshing_keeps_the_older_pages_when_the_revs_connect() {
        let mut shown = tree(vec![track("t1", vec![issue(1, &[9, 8])])], Some(8));
        append_older(
            &mut shown,
            tree(vec![track("t1", vec![issue(1, &[7, 6])])], Some(6)),
        );
        // 新しい出来事が1件増えて、最初のページが 10・9 になった。
        let fresh = tree(
            vec![
                direct(vec![session("s2", &[10])]),
                track("t1", vec![issue(1, &[9])]),
            ],
            Some(9),
        );
        let merged = refresh(Some(shown), fresh);
        assert_eq!(
            shape(&merged),
            [
                named("企画に直接", &[("s2", &[10])]),
                named("t1", &[("#1", &[9, 8, 7, 6])]),
            ]
        );
        // 前のページの起点は、読み足した分のまま。
        assert!(merged.has_more);
        assert_eq!(merged.next_before, Some(Rev(6)));
    }

    #[test]
    fn refreshing_keeps_the_rows_that_fell_off_the_first_page() {
        let shown = tree(vec![track("t1", vec![issue(1, &[9, 8])])], Some(8));
        // 新しい出来事が届いて、最初のページから 8 が外れた。出ていた行は残す。
        let fresh = tree(vec![track("t1", vec![issue(1, &[10, 9])])], Some(9));
        let merged = refresh(Some(shown), fresh);
        assert_eq!(shape(&merged), [named("t1", &[("#1", &[10, 9, 8])])]);
        assert_eq!(merged.next_before, Some(Rev(8)));
    }

    #[test]
    fn refreshing_replaces_the_tree_when_a_gap_opens_or_nothing_older_is_left() {
        let shown = tree(vec![track("t1", vec![issue(1, &[9, 8])])], Some(8));
        // 間の出来事（10〜19）が抜けるので、出ていた分は捨てる。
        let far = tree(vec![track("t1", vec![issue(1, &[21, 20])])], Some(20));
        assert_eq!(refresh(Some(shown.clone()), far.clone()), far);
        assert_eq!(refresh(None, far.clone()), far);

        // 取り直したページが最後まで届いていれば、そのまま使う。
        let whole = tree(vec![track("t1", vec![issue(1, &[10, 9, 7])])], None);
        assert_eq!(refresh(Some(shown), whole.clone()), whole);
    }

    #[test]
    fn nodes_sit_at_the_middle_of_their_children() {
        let placed = layout(&tree(
            vec![
                track("t1", vec![issue(1, &[9, 8, 7]), session("s1", &[6])]),
                direct(vec![session("s2", &[5])]),
            ],
            None,
        ));
        let rows = 3 * ENTRY_H + 2 * ENTRY_GAP;
        let first = &placed.branches[0];
        // 出来事が3件の項目は、3行のまんなかに置く。
        assert_eq!(first.items[0].entries.len(), 3);
        assert_eq!(first.items[0].entries[0].y, 0);
        assert_eq!(first.items[0].rect.mid(), rows / 2);
        // 出来事が1件の項目は、行より節のほうが高いので、行を節のまんなかに置く。
        let second = &first.items[1];
        assert_eq!(second.rect.y, rows + ITEM_GAP);
        assert_eq!(second.entries[0].mid(), second.rect.mid());
        // 枝は、自分の項目の上の端と下の端のまんなか。
        let bottom = second.rect.y + NODE_H;
        assert_eq!(first.rect.mid(), bottom / 2);
        // 次の枝は、枝の間を空けて始まる。
        let next = &placed.branches[1];
        assert_eq!(next.items[0].rect.y, bottom + BRANCH_GAP);
        assert_eq!(placed.height, bottom + BRANCH_GAP + NODE_H);
        assert_eq!(placed.root.mid(), placed.height / 2);
        // 線は、企画から枝へ2本、枝から項目へ3本、項目から出来事へ5本。
        assert_eq!(placed.links.len(), 2 + 3 + 5);
        assert_eq!(placed.links[0].branch, ActivityBranchKind::Track);
        assert_eq!(placed.links[1].branch, ActivityBranchKind::Project);
    }

    #[test]
    fn a_parent_of_a_long_column_stays_near_its_top() {
        let revs: Vec<i64> = (1..=40).rev().collect();
        let placed = layout(&tree(vec![track("t1", vec![issue(1, &revs)])], None));
        let branch = &placed.branches[0];
        // 40行のまんなかは画面の外になるので、項目も枝も企画も上限の位置で止まる。
        assert!(placed.height / 2 > MAX_DROP + NODE_H);
        assert_eq!(branch.items[0].rect.y, MAX_DROP);
        assert_eq!(branch.rect.y, MAX_DROP);
        assert_eq!(placed.root.y, MAX_DROP);
        // 出来事の行は詰めたまま、上から並ぶ。
        assert_eq!(branch.items[0].entries[0].y, 0);
        assert_eq!(branch.items[0].entries.len(), 40);
    }

    #[test]
    fn a_link_leaves_and_enters_sideways() {
        let placed = layout(&tree(vec![direct(vec![session("s2", &[5])])], None));
        let root = placed.root;
        let branch = placed.branches[0].rect;
        let bend = root.right() + LINK_W / 2;
        assert_eq!(
            placed.links[0].d,
            format!(
                "M{} {}C{bend} {} {bend} {} {} {}",
                root.right(),
                root.mid(),
                root.mid(),
                branch.mid(),
                branch.x,
                branch.mid()
            )
        );
        assert_eq!(root.style(), "left:0px;top:0px;width:160px;height:34px");
    }

    #[test]
    fn an_empty_tree_has_only_the_root() {
        let placed = layout(&tree(Vec::new(), None));
        assert!(placed.branches.is_empty());
        assert!(placed.links.is_empty());
        assert_eq!(placed.height, NODE_H);
    }
}
