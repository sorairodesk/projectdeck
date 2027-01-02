//! 作業の変更（diff）を行ごとに見て、行へコメントを付ける（#101）。
//!
//! セッションの画面の「変更」から開く。行を押すと、その下にコメントを書く欄が開き、足したコメントは
//! 送る前のレビュー（[`ReviewDraft`]）に溜まる。溜めたものは入力欄の上（[`ReviewPending`]）に並び、
//! 「まとめて送る」で同じセッションへ1つの発言として送る（送る道は入力欄と同じ）。
//!
//! 変更はサービスが worktree から読む（`GET /v2/sessions/{session}/diff`）。行の多いファイルは
//! 畳んでおき、開いたときに行を描く。行の塊は横にスクロールし、ページの幅は広げない。
//!
//! 行は数千になりうるので、行ごとの仕掛けは軽くする。キーボードで止まるのはファイルごとに1か所で、
//! 上下の矢印で行を移る（roving tabindex。DOM の属性を直接書き換え、信号は使わない）。行に付いた
//! コメントは、パスと行番号で引く表（[`Memo`]）から行ごとに引き、開いている行は [`Selector`] で
//! その行だけに知らせる。
//!
//! チェックポイントからの差分（#100、[`LazyCheckpointDiff`]）も、同じファイルと行の部品で出す。こちらは
//! 読むだけで、行へのコメントは付けない（比べる先がチェックポイントだと、行番号が今のファイルを指さない）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use deck_api::{
    CheckpointDiff, CheckpointList, DiffFile, DiffFileStatus, DiffLine, DiffLineKind, SessionDiff,
    SessionId,
};
use leptos::html::Textarea;
use leptos::prelude::*;
use leptos::reactive::computed::Selector;
use wasm_bindgen::JsCast as _;

use crate::browser;
use crate::cards;
use crate::checkpoint::{WORKTREE, diff_summary, no_files_text, omitted_note, target_gone, title};
use crate::client;
use crate::highlight::{self, Tok};
use crate::review::{Comment, LineSide, NewComment, Review, cut_graphemes};
use crate::sort::SmallSort;
use crate::view::lazy_part::{Part, split_fn};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};

/// この行数より多いファイルは、畳んだまま出す。
const OPEN_FILE_LINES: usize = 400;
/// 全部の行がこの数より多ければ、どのファイルも畳んだまま出す。
const OPEN_TOTAL_LINES: usize = 1_500;
/// 行の読み上げ（aria-label）に入れる本文の長さ（見た目の文字）。
const LABEL_CHARS: usize = 80;

/// セッションの送る前のレビュー。端末の中（localStorage）にセッションごとに残す。
#[derive(Clone, Copy)]
pub struct ReviewDraft {
    review: RwSignal<Review>,
}

impl ReviewDraft {
    /// 残したレビューを読んで作る。変わったら残し直す。ほかのタブで書き換えたとき（`storage`）と、
    /// このタブで保存を直接書き換えたとき（送れたコメントを外した。[`browser::REVIEW_CHANGED_EVENT`]）
    /// は読み直す。
    pub fn new(session: &SessionId) -> Self {
        let review = RwSignal::new(browser::stored_review(&session.0));
        let name = session.0.clone();
        effect({
            let name = name.clone();
            move |first: Option<()>| {
                let Some(raw) = review.try_with(Clone::clone) else {
                    return;
                };
                // 読んだ直後は書き直さない。
                if first.is_some() {
                    browser::store_review(&name, &raw);
                }
            }
        });
        let reload = move || {
            let fresh = browser::stored_review(&name);
            if review.try_with_untracked(|now| *now != fresh) == Some(true) {
                review.try_set(fresh);
            }
        };
        let other_tabs = window_event_listener_untyped("storage", {
            let reload = reload.clone();
            move |_| reload()
        });
        let this_tab =
            window_event_listener_untyped(browser::REVIEW_CHANGED_EVENT, move |_| reload());
        on_cleanup(move || {
            other_tabs.remove();
            this_tab.remove();
        });
        Self { review }
    }

    /// 溜めたコメントの数（追う）。
    pub fn count(self) -> usize {
        self.review.try_with(Review::len).unwrap_or(0)
    }

    /// 溜めたコメント（追う）。
    fn comments(self) -> Vec<Comment> {
        self.review
            .try_with(|review| review.comments().to_vec())
            .unwrap_or_default()
    }

    fn add(self, new: NewComment) -> bool {
        self.review
            .try_update(|review| review.add(new))
            .unwrap_or(false)
    }

    fn remove(self, id: u32) {
        self.review.try_update(|review| {
            review.remove(id);
        });
    }

    /// `ids` のコメントを外す。
    fn remove_all(self, ids: &[u32]) {
        self.review.try_update(|review| {
            review.remove_all(ids);
        });
    }

    /// 送れたコメント（`ids`）を外す。送っている間に足したコメントは残る。送っている間に画面を移って
    /// この画面の信号が片付いていても、保存（`session` のもの）から直接外し、同じタブで開き直した画面には
    /// 読み直させる。
    pub fn remove_sent(self, session: &str, ids: &[u32]) {
        let alive = self
            .review
            .try_update(|review| {
                review.remove_all(ids);
            })
            .is_some();
        match alive
            .then(|| self.review.try_with_untracked(Clone::clone))
            .flatten()
        {
            // 画面があれば、その中身（送っている間に足したコメントを含む）をすぐに残す。
            Some(now) => {
                browser::store_review(session, &now);
            }
            None => browser::remove_sent_review(session, ids),
        }
    }

    /// 送る発言と、そこに入れたコメントの番号（追わない）。空なら `None`。
    pub fn message(self) -> Option<(String, Vec<u32>)> {
        self.review
            .try_with_untracked(|review| {
                let text = review.message()?;
                Some((text, review.comments().iter().map(|c| c.id).collect()))
            })
            .flatten()
    }

    fn is_full(self) -> bool {
        self.review.try_with(Review::is_full).unwrap_or(false)
    }
}

/// 開いている行（ファイル・まとまり・行の番号）。
type LineKey = (usize, usize, usize);

/// コメントを引く鍵（パス、新しい側の行番号、元の側の行番号）。
type NoteKey = (String, Option<u32>, Option<u32>);

/// ファイルの中の1行（新しい側の行番号、元の側の行番号、行の内容）。
type LineId = (Option<u32>, Option<u32>, String);

/// パスと行番号ごとのコメント。
type Notes = Arc<HashMap<NoteKey, Vec<Comment>>>;

/// 変更の画面。
#[component]
pub fn SessionDiffView(
    session: StoredValue<SessionId>,
    review: ReviewDraft,
    /// 作業がどこまで進んだか（[`crate::review_head::progress`]）。変更を取ったあとに進んだら、古いと知らせる。
    progress: Memo<Option<u32>>,
    /// 出している変更のブランチを入れる。頭の PR の結果が、同じブランチのものかを見る（#483）。
    branch: RwSignal<Option<String>>,
) -> impl IntoView {
    let diff = RwSignal::new(None::<Arc<SessionDiff>>);
    let error = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    let open_at = RwSignal::new(None::<LineKey>);
    let text = RwSignal::new(String::new());
    // 出している変更を頼んだときの `progress`。
    let taken = RwSignal::new(None::<u32>);
    let load = move || {
        if loading.try_get_untracked() != Some(false) {
            return;
        }
        let Some(id) = session.try_get_value() else {
            return;
        };
        loading.try_set(true);
        error.try_set(None);
        let at = progress.try_get_untracked().flatten();
        spawn_local(async move {
            match client::fetch_session_diff(&id).await {
                Ok(found) => {
                    taken.try_set(at);
                    branch.try_set(found.branch.clone());
                    // 番号で覚えた開いている行は、取り直すと別の行を指しうる。
                    open_at.try_set(None);
                    diff.try_set(Some(Arc::new(found)));
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            loading.try_set(false);
        });
    };
    load();
    // 会話より先に変更が届いたら、最初に届いた会話の所で取ったものとみなす。
    effect(move |_| {
        let now = progress.get();
        if diff.with(Option::is_some) && taken.with_untracked(Option::is_none) {
            taken.set(now);
        }
    });
    let old = memo(move |_| {
        diff.with(Option::is_some)
            && taken
                .get()
                .zip(progress.get())
                .is_some_and(|(at, now)| now > at)
    });
    let writing =
        memo(move |_| open_at.get().is_some() && text.with(|text| !text.trim().is_empty()));
    let notes = memo(move |_| {
        let mut map: HashMap<NoteKey, Vec<Comment>> = HashMap::new();
        review.review.try_with(|review| {
            for comment in review.comments() {
                map.entry((comment.path.clone(), comment.new_line, comment.old_line))
                    .or_default()
                    .push(comment.clone());
            }
        });
        Arc::new(map)
    });
    let proxy = NodeRef::<Textarea>::new();
    let parts = LineParts {
        review,
        notes,
        open_at,
        open: StoredValue::new(Selector::new(move || open_at.get())),
        text,
        proxy,
    };

    view! {
        <section class="diff-view" aria-label="作業の変更">
            // iOS は、押した処理の中で入力欄へ焦点を移さないとキーボードを出さない。コメントの欄は押した
            // あとで描くので、押したときにはこの見えない欄へ焦点を移してキーボードを出し、欄を描いたら
            // そちらへ移す。
            <textarea
                node_ref=proxy
                class="diff-focus-proxy"
                aria-hidden="true"
                tabindex="-1"
            ></textarea>
            <div class="diff-head">
                <p class="diff-summary">{move || diff.with(|d| d.as_deref().map(summary_text))}</p>
                <button type="button" disabled=move || loading.get() on:click=click_fn(move |_| load())>
                    {move || if loading.get() { "取得中…" } else { "取り直す" }}
                </button>
            </div>
            <p class="hint">"行を押すと、その行へのコメントを書けます。溜めたコメントは下の入力欄の上から、まとめて送れます。キーボードでは上下の矢印で行を移り、Enter で開きます。"</p>
            {move || old.get().then(|| view! {
                <Notice kind=NoticeKind::Warn>
                    "この変更を取ったあとに、作業が進んでいます。上の要約と合わないことがあるので、取り直してください。"
                    {move || writing.get().then_some("書きかけのコメントは消えるので、先に足してください。")}
                </Notice>
            })}
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{format!("変更を取得できません：{m}")}</Notice> })}
            {move || {
                (diff.with(Option::is_none) && loading.get() && error.with(Option::is_none)).then(|| view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                })
            }}
            {move || diff.with(|d| d.as_deref().and_then(truncated_note)).map(|note| view! {
                <Notice kind=NoticeKind::Warn>{note}</Notice>
            })}
            {move || diff.get().map(|d| {
                if d.files.is_empty() {
                    return view! { <p class="weak">"変更はありません。"</p> }.into_any();
                }
                files_view(&d.files, Some(parts))
            })}
        </section>
    }
}

/// ファイルを並べる。`parts` がなければ読むだけ。
fn files_view(files: &[DiffFile], parts: Option<LineParts>) -> AnyView {
    let total: usize = files.iter().map(line_count).sum();
    files
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, file)| {
            let open = total <= OPEN_TOTAL_LINES && line_count(&file) <= OPEN_FILE_LINES;
            view! { <FileView index=index file=file start_open=open parts=parts /> }
        })
        .collect_view()
        .into_any()
}

/// 行を描くのに使う信号。
#[derive(Clone, Copy)]
struct LineParts {
    review: ReviewDraft,
    notes: Memo<Notes>,
    open_at: RwSignal<Option<LineKey>>,
    /// 開いている行。行ごとに、自分が開いたか閉じたときだけ知らせる。
    open: StoredValue<Selector<Option<LineKey>>>,
    /// 開いている欄に書いている文（欄は1つだけ開く）。
    text: RwSignal<String>,
    /// 押したときにキーボードを出すための見えない欄。
    proxy: NodeRef<Textarea>,
}

impl LineParts {
    /// `key` の行が開いているか（追う）。
    fn is_open(self, key: LineKey) -> bool {
        self.open
            .try_with_value(|open| open.selected(&Some(key)))
            .unwrap_or(false)
    }
}

fn line_count(file: &DiffFile) -> usize {
    file.hunks.iter().map(|hunk| hunk.lines.len()).sum()
}

fn summary_text(diff: &SessionDiff) -> String {
    let (adds, dels) = diff.files.iter().fold((0_u32, 0_u32), |(a, d), file| {
        (a + file.additions, d + file.deletions)
    });
    let files = diff.files.len() as u32 + diff.omitted_files;
    let since = match (&diff.base, &diff.merge_base) {
        (Some(base), Some(at)) => format!("{base} との分かれ目（{at}）から"),
        (Some(base), None) => format!("{base} から"),
        _ => "起点のブランチが見つからないので、まだコミットしていない変更だけ".to_string(),
    };
    let branch = diff
        .branch
        .as_ref()
        .map_or_else(String::new, |branch| format!("・{branch}"));
    format!("{since}{branch}・{files} ファイル・+{adds} −{dels}")
}

fn truncated_note(diff: &SessionDiff) -> Option<String> {
    if !diff.truncated {
        return None;
    }
    let mut note = "大きいので一部を省いています。".to_string();
    if diff.omitted_files > 0 {
        note.push_str(&format!(
            "{} ファイルは並べていません。",
            diff.omitted_files
        ));
    }
    note.push_str("全部はターミナルで git diff を見てください。");
    Some(note)
}

fn status_label(status: DiffFileStatus) -> &'static str {
    match status {
        DiffFileStatus::Added => "追加",
        DiffFileStatus::Modified => "変更",
        DiffFileStatus::Deleted => "削除",
        DiffFileStatus::Renamed => "名前の変更",
        DiffFileStatus::Untracked => "未追跡",
    }
}

/// ファイル1つ。畳んでいる間は行を描かない。
#[component]
fn FileView(
    index: usize,
    file: DiffFile,
    start_open: bool,
    parts: Option<LineParts>,
) -> impl IntoView {
    let open = RwSignal::new(start_open);
    let path: Arc<str> = Arc::from(file.path.as_str());
    let shown_path = match &file.old_path {
        Some(old) => format!("{old} → {}", file.path),
        None => file.path.clone(),
    };
    let stat = format!("+{} −{}", file.additions, file.deletions);
    let marks = parts.map(|parts| file_comments(&file, &path, parts));
    let (count, drifted) = marks.map_or((None, None), |(count, drifted)| {
        (Some(count), Some(drifted))
    });
    let review = parts.map(|parts| parts.review);
    let file = StoredValue::new(file);
    view! {
        <details
            class="diff-file"
            open=start_open
            on:toggle=move |ev| {
                let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
                open.try_set(details.has_attribute("open"));
            }
        >
            <summary class="diff-file-head">
                <span class="chip">{status_label(file.with_value(|f| f.status))}</span>
                <span class="diff-path">{shown_path}</span>
                <span class="diff-stat">{stat}</span>
                {count.map(|count| move || {
                    let count = count.get();
                    (count > 0).then(|| view! { <span class="chip">{format!("コメント {count}")}</span> })
                })}
            </summary>
            {drifted.zip(review).map(|(drifted, review)| drifted_view(drifted, review))}
            <Show when=move || open.get()>
                {
                    let path = Arc::clone(&path);
                    file.with_value(|file| file_body(index, file, &path, parts))
                }
            </Show>
        </details>
    }
}

/// ファイルに付いたコメントの数と、今の変更に無い行（取り直して行の内容が変わった、上限で省いた）に
/// 付いたもの。後者は行には付けずに「ずれた」として並べる。
fn file_comments(
    file: &DiffFile,
    path: &Arc<str>,
    parts: LineParts,
) -> (Memo<usize>, Memo<Vec<Comment>>) {
    let notes = parts.notes;
    let comments = {
        let path = Arc::clone(path);
        memo(move |_| {
            notes.with(|notes| {
                notes
                    .iter()
                    .filter(|((p, _, _), _)| **p == *path)
                    .map(|(_, list)| list.len())
                    .sum::<usize>()
            })
        })
    };
    let lines: Arc<HashSet<LineId>> = Arc::new(
        file.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| (line.new_line, line.old_line, line.text.clone()))
            .collect(),
    );
    let path = Arc::clone(path);
    let drifted = memo(move |_| {
        notes.with(|notes| {
            let mut list: Vec<Comment> = notes
                .iter()
                .filter(|((p, _, _), _)| **p == *path)
                .flat_map(|(_, list)| list)
                .filter(|c| !lines.contains(&(c.new_line, c.old_line, c.line_text.clone())))
                .cloned()
                .collect();
            list.small_sort_by_key(|c| c.id);
            list
        })
    });
    (comments, drifted)
}

/// 「ずれた」コメントの並び。
fn drifted_view(drifted: Memo<Vec<Comment>>, review: ReviewDraft) -> impl IntoView {
    move || {
        let list = drifted.get();
        (!list.is_empty()).then(|| view! {
            <div class="diff-drifted">
                <p class="hint">"行の内容が変わったか、今は出していない行へのコメント（ずれた）："</p>
                {list.into_iter().map(|note| {
                    let id = note.id;
                    let place = note.place();
                    let label = format!("{place} のコメントを外す");
                    view! {
                        <div class="diff-note">
                            <div class="diff-note-main">
                                <p class="review-place">{format!("{place}・ずれた")}</p>
                                <code class="review-line">{note.line_text.trim().to_string()}</code>
                                <p class="diff-note-body">{note.body}</p>
                            </div>
                            <button type="button" aria-label=label on:click=click_fn(move |_| review.remove(id))>"外す"</button>
                        </div>
                    }
                }).collect_view()}
            </div>
        })
    }
}

/// まとまりの中で、改行の形（CRLF と LF）だけが違う行。同じ本文の消した行と足した行で `cr` が違うもの。
fn eol_only(lines: &[DiffLine]) -> Vec<bool> {
    let mut seen: HashMap<(DiffLineKind, &str), [bool; 2]> = HashMap::new();
    for line in lines {
        if line.kind != DiffLineKind::Context {
            seen.entry((line.kind, line.text.as_str())).or_default()[usize::from(line.cr)] = true;
        }
    }
    lines
        .iter()
        .map(|line| {
            let other = match line.kind {
                DiffLineKind::Added => DiffLineKind::Removed,
                DiffLineKind::Removed => DiffLineKind::Added,
                DiffLineKind::Context => return false,
            };
            seen.get(&(other, line.text.as_str()))
                .is_some_and(|crs| crs[usize::from(!line.cr)])
        })
        .collect()
}

fn file_body(index: usize, file: &DiffFile, path: &Arc<str>, parts: Option<LineParts>) -> AnyView {
    if file.binary {
        return view! { <p class="weak diff-empty">"バイナリのファイルです（中身は出しません）。"</p> }
            .into_any();
    }
    if file.hunks.is_empty() {
        let note = if file.truncated {
            "大きいので行を省きました。"
        } else {
            "中身の変更はありません（名前や権限だけ）。"
        };
        return view! { <p class="weak diff-empty">{note}</p> }.into_any();
    }
    let lang = highlight::lang_for_path(&file.path).map(str::to_string);
    let hunks = file
        .hunks
        .iter()
        .enumerate()
        .map(|(h, hunk)| {
            let eol = eol_only(&hunk.lines);
            let rows = hunk
                .lines
                .iter()
                .zip(eol)
                .enumerate()
                .map(|(l, (line, eol))| match parts {
                    Some(parts) => line_row(
                        Arc::clone(path),
                        (index, h, l),
                        line.clone(),
                        eol,
                        lang.as_deref(),
                        parts,
                    ),
                    None => plain_row(line, eol, lang.as_deref()),
                })
                .collect_view();
            // 読むだけのときは行に焦点が止まらないので、横に送る塊をキーボードで選べるようにする。
            let scroll_stop = parts.is_none().then_some("0");
            let scroll_role = parts.is_none().then_some("group");
            let scroll_label = parts
                .is_none()
                .then(|| format!("{path} {}", hunk.header));
            view! {
                <div class="diff-hunk">
                    <p class="diff-hunk-head">{hunk.header.clone()}</p>
                    <div class="diff-scroll" tabindex=scroll_stop role=scroll_role aria-label=scroll_label>
                        <div class="diff-table">{rows}</div>
                    </div>
                </div>
            }
        })
        .collect_view();
    view! {
        {hunks}
        {file.truncated.then(|| view! { <p class="hint">"このファイルは大きいので、後ろの行を省きました。"</p> })}
    }
    .into_any()
}

/// 行の本文を色の付いた区間にする。
fn code_parts(lang: Option<&str>, text: &str) -> AnyView {
    highlight::highlight(lang, text)
        .into_iter()
        .map(|(tok, part)| match (tok, tok.class()) {
            (Tok::Plain, _) | (_, None) => part.into_any(),
            (_, Some(class)) => view! { <span class=class>{part}</span> }.into_any(),
        })
        .collect_view()
        .into_any()
}

/// 行の読み上げ（「12行目・追加：…」）。
fn line_label(line: &DiffLine, eol: bool) -> String {
    let place = match (line.kind, line.new_line, line.old_line) {
        (DiffLineKind::Removed, _, Some(n)) => format!("元の{n}行目"),
        (_, Some(n), _) => format!("{n}行目"),
        (_, None, Some(n)) => format!("元の{n}行目"),
        (_, None, None) => String::new(),
    };
    let kind = match line.kind {
        DiffLineKind::Added => "追加",
        DiffLineKind::Removed => "削除",
        DiffLineKind::Context => "変更なし",
    };
    let trimmed = line.text.trim();
    let text = cut_graphemes(trimmed, LABEL_CHARS);
    let more = if text.len() < trimmed.len() || line.cut {
        "…"
    } else {
        ""
    };
    let body = if text.is_empty() {
        "（空行）"
    } else {
        text
    };
    let eol = if eol {
        "（改行の形だけが違う）"
    } else {
        ""
    };
    format!("{place}・{kind}{eol}：{body}{more}")
}

/// ページで文字を選んでいるか（行を押したつもりでなく、写そうとしている）。
fn selecting_text() -> bool {
    web_sys::window()
        .and_then(|window| window.get_selection().ok().flatten())
        .is_some_and(|selection| !selection.is_collapsed())
}

/// キーボードで止まる行を `row` にする（ファイルの中で1つだけ `tabindex="0"`）。
fn take_tab_stop(row: &web_sys::Element) {
    if let Ok(Some(file)) = row.closest(".diff-file")
        && let Ok(Some(old)) = file.query_selector(".diff-row[tabindex=\"0\"]")
    {
        let _ = old.set_attribute("tabindex", "-1");
    }
    let _ = row.set_attribute("tabindex", "0");
}

/// 矢印のキーで移る先。
#[derive(Clone, Copy)]
enum Step {
    Prev,
    Next,
    First,
    Last,
}

/// 同じファイルの中で、`row` から `step` の行へ焦点を移す。
fn move_focus(row: &web_sys::Element, step: Step) {
    let Ok(Some(file)) = row.closest(".diff-file") else {
        return;
    };
    let Ok(rows) = file.query_selector_all(".diff-row") else {
        return;
    };
    let count = rows.length();
    if count == 0 {
        return;
    }
    let Some(at) = (0..count).find(|i| {
        rows.get(*i)
            .is_some_and(|node| node.is_same_node(Some(row.as_ref())))
    }) else {
        return;
    };
    let to = match step {
        Step::Prev => at.saturating_sub(1),
        Step::Next => (at + 1).min(count - 1),
        Step::First => 0,
        Step::Last => count - 1,
    };
    if let Some(next) = rows
        .get(to)
        .and_then(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
    {
        take_tab_stop(&next);
        let _ = next.focus();
    }
}

/// 読むだけの1行。追加か削除かは、読み上げにだけ言葉で入れる（左の印は読み上げから外している）。
fn plain_row(line: &DiffLine, eol: bool, lang: Option<&str>) -> AnyView {
    let (class, mark, said) = match line.kind {
        DiffLineKind::Added => ("diff-row diff-plain diff-add", "+", Some("追加：")),
        DiffLineKind::Removed => ("diff-row diff-plain diff-del", "-", Some("削除：")),
        DiffLineKind::Context => ("diff-row diff-plain", " ", None),
    };
    view! {
        <div class=class>
            <span class="diff-gutter" aria-hidden="true">
                <span class="diff-num">{line.old_line}</span>
                <span class="diff-num">{line.new_line}</span>
                <span class="diff-mark">{mark}</span>
            </span>
            {said.map(|said| view! { <span class="visually-hidden">{said}</span> })}
            <code class="diff-code">{code_parts(lang, &line.text)}{line.cut.then_some("…")}</code>
            {eol.then(|| view! {
                <span class="diff-eol" title="改行の形（CRLF と LF）だけが違う行">"改行の形"</span>
            })}
        </div>
    }
    .into_any()
}

/// 1行。押すと下にコメントの欄を開く（もう一度押すと閉じる）。
fn line_row(
    path: Arc<str>,
    key: LineKey,
    line: DiffLine,
    eol: bool,
    lang: Option<&str>,
    parts: LineParts,
) -> AnyView {
    let (class, mark, side) = match line.kind {
        DiffLineKind::Added => ("diff-row diff-add", "+", LineSide::Added),
        DiffLineKind::Removed => ("diff-row diff-del", "-", LineSide::Removed),
        DiffLineKind::Context => ("diff-row", " ", LineSide::Context),
    };
    let old = line.old_line.map(|n| n.to_string()).unwrap_or_default();
    let new = line.new_line.map(|n| n.to_string()).unwrap_or_default();
    let label = line_label(&line, eol);
    let code = code_parts(lang, &line.text);
    let cut = line.cut.then_some("…");
    let open_at = parts.open_at;
    let text = parts.text;
    let proxy = parts.proxy;
    let review = parts.review;
    let toggle = move || {
        let opening = open_at.try_with_untracked(|at| *at != Some(key)) == Some(true);
        if opening {
            // キーボードを出すため、押した処理の中で焦点を移す（欄はこのあとで描く）。
            if let Some(proxy) = proxy.try_get_untracked().flatten() {
                let _ = proxy.focus();
            }
            text.try_set(String::new());
            open_at.try_set(Some(key));
        } else {
            open_at.try_set(None);
        }
    };
    // この行に付いたコメント（行の内容も同じもの）。
    let mine = {
        let note_key: NoteKey = (path.to_string(), line.new_line, line.old_line);
        let text = line.text.clone();
        let notes = parts.notes;
        memo(move |_| {
            notes.with(|notes| {
                notes
                    .get(&note_key)
                    .map(|list| {
                        list.iter()
                            .filter(|c| c.line_text == text)
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
        })
    };
    let line = StoredValue::new(line);
    let is_open = move || parts.is_open(key);
    let below = {
        move || {
            let notes = mine.get();
            let open = is_open();
            if notes.is_empty() && !open {
                return None;
            }
            let path = Arc::clone(&path);
            Some(view! {
                <div class="diff-below">
                    {notes.into_iter().map(|note| {
                        let id = note.id;
                        view! {
                            <div class="diff-note">
                                <p class="diff-note-body">{note.body}</p>
                                <button type="button" on:click=click_fn(move |_| review.remove(id))>"外す"</button>
                            </div>
                        }
                    }).collect_view()}
                    {open.then(|| view! { <CommentBox path=path line=line side=side parts=parts /> })}
                </div>
            })
        }
    };
    let first = key.1 == 0 && key.2 == 0;
    view! {
        <div
            class=class
            role="button"
            tabindex=if first { "0" } else { "-1" }
            aria-label=label
            aria-expanded=move || is_open().to_string()
            on:focus=move |ev| {
                let row = event_target::<web_sys::Element>(&ev);
                take_tab_stop(&row);
            }
            on:click=click_fn(move |_| {
                // 文字を選んで写そうとしているときは開かない。
                if !selecting_text() {
                    toggle();
                }
            })
            on:keydown=move |ev| {
                let step = match ev.key().as_str() {
                    "Enter" | " " => {
                        ev.prevent_default();
                        toggle();
                        return;
                    }
                    "ArrowUp" => Step::Prev,
                    "ArrowDown" => Step::Next,
                    "Home" => Step::First,
                    "End" => Step::Last,
                    _ => return,
                };
                ev.prevent_default();
                let row = event_target::<web_sys::Element>(&ev);
                move_focus(&row, step);
            }
        >
            <span class="diff-gutter" aria-hidden="true">
                <span class="diff-num">{old}</span>
                <span class="diff-num">{new}</span>
                <span class="diff-mark">{mark}</span>
            </span>
            <code class="diff-code">{code}{cut}</code>
            {eol.then(|| view! {
                <span class="diff-eol" aria-hidden="true" title="改行の形（CRLF と LF）だけが違う行">"改行の形"</span>
            })}
        </div>
        {below}
    }
    .into_any()
}

/// 行へのコメントを書く欄。
#[component]
fn CommentBox(
    path: Arc<str>,
    line: StoredValue<DiffLine>,
    side: LineSide,
    parts: LineParts,
) -> impl IntoView {
    let LineParts {
        review,
        open_at,
        text,
        ..
    } = parts;
    let area = NodeRef::<Textarea>::new();
    // 描いたら欄へ焦点を移す（押したときに見えない欄で出したキーボードを、そのまま使う）。
    area.on_load(move |area| {
        let _ = area.focus();
    });
    let full = move || review.is_full();
    let add = {
        let path = Arc::clone(&path);
        move || {
            let body = text.try_get_untracked().unwrap_or_default();
            if body.trim().is_empty() {
                return;
            }
            let Some(new) = line.try_with_value(|line| NewComment {
                path: path.to_string(),
                side,
                new_line: line.new_line,
                old_line: line.old_line,
                line_text: line.text.clone(),
                body,
            }) else {
                return;
            };
            if review.add(new) {
                text.try_set(String::new());
                open_at.try_set(None);
            }
        }
    };
    let add_on_submit = add.clone();
    view! {
        <form
            class="diff-comment"
            on:submit=move |ev| {
                ev.prevent_default();
                add_on_submit();
            }
        >
            <textarea
                node_ref=area
                class="diff-comment-input"
                rows="3"
                aria-label="この行へのコメント"
                placeholder="この行へのコメント（Ctrl+Enter で足す）"
                prop:value=move || text.get()
                on:input=change_fn(move |ev| {
                    text.try_set(event_target_value(&ev));
                })
                on:keydown=move |ev| {
                    if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                        ev.prevent_default();
                        add();
                    } else if ev.key() == "Escape" {
                        open_at.try_set(None);
                    }
                }
            ></textarea>
            <div class="actions">
                <button
                    type="submit"
                    class="primary"
                    disabled=move || full() || text.with(|t| t.trim().is_empty())
                >
                    "コメントを足す"
                </button>
                <button type="button" on:click=click_fn(move |_| { open_at.try_set(None); })>"やめる"</button>
            </div>
            {move || full().then(|| view! {
                <p class="hint">{format!("コメントは {} 件までです。先に送るか、外してください。", crate::review::MAX_COMMENTS)}</p>
            })}
        </form>
    }
}

/// 入力欄の上に置く、送る前のレビュー。「まとめて送る」で `on_send` を呼ぶ。
#[component]
pub fn ReviewPending(
    review: ReviewDraft,
    /// 今送れるか（終わったセッション、送っている途中は送れない）。
    #[prop(into)]
    can_send: Signal<bool>,
    /// 送れないわけ、または送るとどうなるか。
    #[prop(into)]
    note: Signal<Option<&'static str>>,
    on_send: Callback<()>,
) -> impl IntoView {
    let clear_all = move |_| {
        let sure = web_sys::window()
            .and_then(|w| {
                w.confirm_with_message("溜めたレビューのコメントを、すべて外しますか？")
                    .ok()
            })
            .unwrap_or(false);
        if sure {
            let ids: Vec<u32> = review
                .review
                .try_with_untracked(|r| r.comments().iter().map(|c| c.id).collect())
                .unwrap_or_default();
            review.remove_all(&ids);
        }
    };
    view! {
        <Show when=move || review.count() != 0>
            <section class="review-pending" aria-label="送る前のレビュー">
                <details class="fold">
                    <summary>{move || format!("レビューのコメント（{}件）", review.count())}</summary>
                    <ol class="review-list">
                        <For
                            each=move || review.comments()
                            key=|c| c.id
                            children=move |comment| {
                                let id = comment.id;
                                let place = comment.place();
                                let label = format!("{place} のコメントを外す");
                                let quoted = comment.line_text.trim().to_string();
                                view! {
                                    <li class="review-item">
                                        <div class="review-item-main">
                                            <p class="review-place">{place}</p>
                                            <code class="review-line">{quoted}</code>
                                            <p class="review-body">{comment.body}</p>
                                        </div>
                                        <button type="button" aria-label=label on:click=click_fn(move |_| review.remove(id))>"外す"</button>
                                    </li>
                                }
                            }
                        />
                    </ol>
                    <div class="actions">
                        <button type="button" on:click=click_fn(clear_all)>"すべて外す"</button>
                    </div>
                </details>
                <div class="actions">
                    <button
                        type="button"
                        class="primary"
                        disabled=move || !can_send.get()
                        on:click=click_fn(move |_| on_send.run(()))
                    >
                        "まとめて送る"
                    </button>
                    {move || note.get().map(|note| view! { <span class="hint">{note}</span> })}
                </div>
            </section>
        </Show>
    }
}

/// チェックポイントからの差分。WASM を分けるビルドでは、別の WASM から読んで出す。
#[component]
pub fn LazyCheckpointDiff(
    session: StoredValue<SessionId>,
    /// 比べる元のチェックポイントの番号。
    from: u32,
    /// 比べる先に選べるチェックポイントの一覧。
    list: RwSignal<Option<CheckpointList>>,
    /// 今見えているか。隠れていたあと見えたときに取り直す。
    shown: Signal<bool>,
) -> impl IntoView {
    Part::new("差分").show(move || checkpoint_diff_pane(session, from, list, shown))
}

split_fn! {
    fn checkpoint_diff_pane(
        session: StoredValue<SessionId>,
        from: u32,
        list: RwSignal<Option<CheckpointList>>,
        shown: Signal<bool>,
    ) -> AnyView {
        view! { <CheckpointDiffView session=session from=from list=list shown=shown /> }.into_any()
    }
}

#[component]
fn CheckpointDiffView(
    session: StoredValue<SessionId>,
    from: u32,
    list: RwSignal<Option<CheckpointList>>,
    shown: Signal<bool>,
) -> impl IntoView {
    // 比べる先（`None` は今の作業フォルダ）。
    let to = RwSignal::new(None::<u32>);
    let diff = RwSignal::new(None::<Arc<CheckpointDiff>>);
    let error = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    // 何回目の取得か。比べる先を替えたあとに届いた前の答えは捨てる。
    let asked = RwSignal::new(0_u32);
    let load = move || {
        let Some(id) = session.try_get_value() else {
            return;
        };
        let Some(turn) = asked.try_get_untracked().map(|n| n.wrapping_add(1)) else {
            return;
        };
        asked.try_set(turn);
        loading.try_set(true);
        error.try_set(None);
        let target = to.try_get_untracked().flatten();
        spawn_local(async move {
            let found = client::fetch_checkpoint_diff(&id, from, target).await;
            if asked.try_get_untracked() != Some(turn) {
                return;
            }
            match found {
                Ok(found) => {
                    diff.try_set(Some(Arc::new(found)));
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            loading.try_set(false);
        });
    };
    load();
    effect(move |before: Option<bool>| {
        let now = shown.try_get().unwrap_or(false);
        if now && before == Some(false) {
            load();
        }
        now
    });
    // 選んでいた比べる先が一覧から消えると、選択欄は先頭（今の作業フォルダ）の表示になる。実際の比べる先も
    // 合わせて取り直し、わけを出す。
    let dropped = RwSignal::new(false);
    effect(move |_: Option<()>| {
        let gone = list.with(|l| target_gone(l.as_ref(), to.get_untracked()));
        if gone {
            to.try_set(None);
            dropped.try_set(true);
            diff.try_set(None);
            load();
        }
    });
    let choose = move |ev: leptos::ev::Event| {
        dropped.try_set(false);
        to.try_set(event_target_value(&ev).parse().ok());
        // 前の比べる先の結果を、新しい先の結果として見せない。
        diff.try_set(None);
        load();
    };
    let summary = move || {
        diff.with(|d| {
            d.as_deref().map(|d| {
                let (adds, dels) = d.files.iter().fold((0_u32, 0_u32), |(a, r), file| {
                    (a + file.additions, r + file.deletions)
                });
                let files = d.files.len() as u32 + d.omitted_files;
                let at = cards::clock(d.generated_at, now(), utc_offset_secs());
                format!(
                    "{}（{at} に取得）",
                    diff_summary(&d.from, d.to.as_ref(), files, adds, dels)
                )
            })
        })
    };
    // 選択肢は番号ごとに同じ要素を使い続ける。位置で使い回すと、一覧が変わったときに選択の表示がほかの
    // チェックポイントへずれる。
    let targets = move || {
        list.with(|l| {
            l.iter()
                .flat_map(|l| &l.checkpoints)
                .filter(|c| c.number != from)
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    view! {
        <section class="diff-view" aria-label="チェックポイントからの差分">
            <label class="checkpoint-compare">
                <span class="weak">"比べる先"</span>
                <select on:change=choose>
                    <option value="">{WORKTREE}</option>
                    <For
                        each=targets
                        key=|c| c.number
                        children=move |c| {
                            let text = format!(
                                "{}（{}）",
                                title(&c),
                                cards::clock(c.created_at, now(), utc_offset_secs())
                            );
                            view! { <option value=c.number.to_string()>{text}</option> }
                        }
                    />
                </select>
            </label>
            <div class="diff-head">
                <p class="diff-summary">{summary}</p>
                <button type="button" disabled=move || loading.get() on:click=click_fn(move |_| load())>
                    {move || if loading.get() { "取得中…" } else { "取り直す" }}
                </button>
            </div>
            <p class="hint">"読むだけの画面です。行へのコメントは「変更」で書けます。"</p>
            {move || dropped.get().then(|| view! {
                <Notice kind=NoticeKind::Warn>"比べる先に選んでいたチェックポイントが一覧から消えたので、今の作業フォルダと比べています。"</Notice>
            })}
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{format!("差分を取得できません：{m}")}</Notice> })}
            {move || {
                (diff.with(Option::is_none) && loading.get()).then(|| view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                })
            }}
            {move || {
                diff.with(|d| d.as_deref().and_then(|d| omitted_note(d.omitted_files, d.truncated)))
                    .map(|note| view! { <Notice kind=NoticeKind::Warn>{note}</Notice> })
            }}
            {move || diff.get().map(|d| {
                if d.files.is_empty() {
                    let text = no_files_text(d.omitted_files, d.truncated);
                    return view! { <p class="weak">{text}</p> }.into_any();
                }
                files_view(&d.files, None)
            })}
        </section>
    }
}
