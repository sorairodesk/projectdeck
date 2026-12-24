//! GitHub Projects への反映の表（`board_items`、`board_outbox`）。

use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::SqliteStore;
use super::read::many;
use super::value::{parse, parse_opt, read_github, text, text_opt, time};
use crate::{
    BoardItem, BoardMove, BoardRef, BoardSyncStore, OUTBOX_MAX_ATTEMPTS, OutboxEntry, StoreError,
};
use deck_api::Timestamp;

fn board(row: &Row<'_>) -> Result<BoardRef, StoreError> {
    let owner: String = row.get("board_owner")?;
    Ok(BoardRef::new(&owner, row.get("board_number")?))
}

/// 列の変更を outbox に積む。同じ（Project、項目）の待ちは消して積み直し、`seq` を新しくして、
/// 送っている途中の結果で消されないようにする。引き継ぐ値は [`crate::StoreWrite::moves`] に書く。
/// 確定は呼ぶ側がする。
pub(super) fn enqueue(
    tx: &Transaction<'_>,
    at: Timestamp,
    moves: &[BoardMove],
) -> Result<(), StoreError> {
    for BoardMove {
        board,
        item,
        column,
        label,
    } in moves
    {
        let key = params![
            board.owner(),
            board.number(),
            item.repo().owner,
            item.repo().name,
            item.number().0,
        ];
        let before = tx
            .query_row(
                "SELECT attempts, next_at, last_error, adopted_label FROM board_outbox
                 WHERE board_owner = ?1 AND board_number = ?2 AND owner = ?3 AND repo = ?4 AND number = ?5",
                key,
                |row| {
                    Ok((
                        row.get::<_, u32>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<bool>>(3)?,
                    ))
                },
            )
            .optional()?;
        // ラベルを書く待ちは、諦めた待ちからも引き継ぐ（Deck の操作は変わっていない）。
        let label = label.or(before.as_ref().and_then(|row| row.3));
        let (attempts, next_at, last_error) = before
            .map(|(attempts, next_at, last_error, _)| (attempts, next_at, last_error))
            .filter(|(attempts, ..)| *attempts < OUTBOX_MAX_ATTEMPTS)
            .unwrap_or((0, at.unix_secs(), None));
        tx.execute(
            "DELETE FROM board_outbox
             WHERE board_owner = ?1 AND board_number = ?2 AND owner = ?3 AND repo = ?4 AND number = ?5",
            key,
        )?;
        tx.execute(
            "INSERT INTO board_outbox(board_owner, board_number, owner, repo, number, board_column,
                 attempts, next_at, last_error, enqueued_at, adopted_label)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                board.owner(),
                board.number(),
                item.repo().owner,
                item.repo().name,
                item.number().0,
                text(column)?,
                attempts,
                next_at,
                last_error,
                at.unix_secs(),
                label,
            ],
        )?;
    }
    Ok(())
}

impl BoardSyncStore for SqliteStore {
    fn board_items(&self) -> Result<Vec<BoardItem>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM board_items ORDER BY board_owner, board_number, owner, repo, number",
            [],
            |row| {
                Ok(BoardItem {
                    board: board(row)?,
                    item: read_github(row)?,
                    project_item_id: row.get("project_item_id")?,
                    status: parse_opt(row.get("status")?)?,
                    github_updated_at: time(row.get("github_updated_at")?)?,
                })
            },
        )
    }

    fn put_board_item(&mut self, item: &BoardItem) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO board_items(board_owner, board_number, owner, repo, number,
                 project_item_id, status, github_updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(board_owner, board_number, owner, repo, number) DO UPDATE SET
                 project_item_id = excluded.project_item_id,
                 status = excluded.status,
                 github_updated_at = excluded.github_updated_at",
            params![
                item.board.owner(),
                item.board.number(),
                item.item.repo().owner,
                item.item.repo().name,
                item.item.number().0,
                item.project_item_id,
                text_opt(item.status.as_ref())?,
                item.github_updated_at.unix_secs(),
            ],
        )?;
        Ok(())
    }

    fn outbox(&self) -> Result<Vec<OutboxEntry>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM board_outbox ORDER BY next_at, seq",
            [],
            |row| {
                Ok(OutboxEntry {
                    seq: row.get("seq")?,
                    board: board(row)?,
                    item: read_github(row)?,
                    column: parse(row.get("board_column")?)?,
                    label: row.get("adopted_label")?,
                    attempts: row.get("attempts")?,
                    next_at: time(row.get("next_at")?)?,
                    last_error: row.get("last_error")?,
                    enqueued_at: time(row.get("enqueued_at")?)?,
                })
            },
        )
    }

    fn finish_outbox(&mut self, entry: &OutboxEntry) -> Result<bool, StoreError> {
        // seq は使い回さないので、seq だけで行が決まる。
        let changed = self
            .connection
            .execute("DELETE FROM board_outbox WHERE seq = ?1", [entry.seq])?;
        Ok(changed > 0)
    }

    fn retry_outbox(
        &mut self,
        entry: &OutboxEntry,
        next_at: Timestamp,
        error: &str,
    ) -> Result<bool, StoreError> {
        let changed = self.connection.execute(
            "UPDATE board_outbox SET attempts = attempts + 1, next_at = ?2, last_error = ?3
             WHERE seq = ?1",
            params![entry.seq, next_at.unix_secs(), error],
        )?;
        Ok(changed > 0)
    }

    fn settle_outbox_label(&mut self, entry: &OutboxEntry) -> Result<bool, StoreError> {
        let changed = self.connection.execute(
            "UPDATE board_outbox SET adopted_label = NULL, attempts = 0, last_error = NULL,
                 next_at = min(next_at, enqueued_at)
             WHERE seq = ?1",
            [entry.seq],
        )?;
        Ok(changed > 0)
    }
}
