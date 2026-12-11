//! 会話の日付の区切りの見出し。日付の決め方と区切る位置は [`crate::day_break`] にある。

use deck_api::SessionId;
use leptos::prelude::*;

use crate::chat;
use crate::day_break::{Dated, DatedKey, LocalDate, day_label, keyed, with_day_breaks};
use crate::view::session::{RowItem, row_key};
use crate::view::time::{local_date, this_year};

/// 日付の区切りの1行。会話の `<ol class="posts">` の中に置く。
#[component]
pub(super) fn DayBreak(date: LocalDate) -> impl IntoView {
    view! {
        <li class="day-break">
            <h3 class="day-break-label">{day_label(date, this_year())}</h3>
        </li>
    }
}

/// 日付の区切りを入れた会話の行（発言1件か、畳んだツールの行）と、`For` で使う鍵。
pub(super) type DatedRow = (
    DatedKey<(SessionId, u32, bool), LocalDate>,
    Dated<chat::Row<RowItem>, LocalDate>,
);

/// 会話の行の間に、日付の区切りを入れる。畳んだ行はその先頭の発言の日付で比べる。
pub(super) fn dated_rows(rows: &[chat::Row<RowItem>]) -> Vec<DatedRow> {
    let entries = with_day_breaks(rows.iter().cloned(), |row| {
        let first = match row {
            chat::Row::One((_, message)) => message,
            chat::Row::Quiet(list) => &list.first()?.1,
        };
        Some(local_date(first.at))
    });
    keyed(entries, row_key)
}
