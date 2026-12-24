//! 足すとよいテストの案の行（`bot_test_ideas`、#773）と、外部発行台帳とのつなぎ。
//!
//! 1件は PR ごとで、鍵は「Track にする／足さない」の判断待ちの ID。`waiting`（まだ聞いていない）と `asked`
//! （聞いた）の行は、判断待ちが保存先にあるかと同じ `inner` のロックの中で書く（`merge_queue/test_ideas.rs`）。
//! `adopting`（Issue か Track がまだそろっていない）の行は、台帳の行と同じ書き込みで進めるので、`bot.lock` の
//! 中で書く。採用した Issue の番号は1つだけで、先に見つかったほうを使い、あとから変えない。

use deck_api::Timestamp;
use deck_store::{BotTable, DeckStore, StoreError};
use serde::{Deserialize, Serialize};

use super::ledger::{IssuanceKind, IssuanceRow, RequestEnd};
use super::ops::sha256_hex;
use crate::service::{Service, internal, lock};

type Docs = Vec<(BotTable, String, String)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdeaState {
    /// まだ聞いていない。新しい合格の案で置き換える。
    Waiting,
    /// 聞いた。これより先は、新しい合格の案が来ても変えない。
    Asked,
    /// 「Track にする」と答えた。Issue か Track がまだそろっていない。
    Adopting,
    Done,
}

/// `Done` になった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdeaEnd {
    Declined,
    Abandoned,
    Adopted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IdeaRow {
    /// 「Track にする／足さない」の判断待ちの ID。
    pub id: String,
    /// PR のリポジトリ（`owner/name`）。
    pub repo: String,
    pub pr: u32,
    /// この案で合格した head。変更の指紋が同じ別の head が合格を引き継いだら、その head に替える。
    pub head: String,
    /// 変更の指紋。前の版の判断待ちから作った行では分からない。
    #[serde(default)]
    pub print: Option<u64>,
    pub title: String,
    pub ideas: String,
    /// 利用者に見せる（見せた）判断待ちの文のハッシュ。
    pub shown: String,
    pub state: IdeaState,
    /// 採用した Issue の番号。
    #[serde(default)]
    pub issue: Option<u32>,
    /// この採用で始めた Issue の要求の番号（許した答えの判断待ちの ID。古い順）。作り直しの答えは、その
    /// 判断待ちの ID がここにあれば処理し終えている。
    #[serde(default)]
    pub requests: Vec<String>,
    #[serde(default)]
    pub end: Option<IdeaEnd>,
    #[serde(default)]
    pub answered_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl IdeaRow {
    /// 要求 `request` がこの採用のものか。
    pub(crate) fn owns(&self, request: &str) -> bool {
        self.id == request || self.requests.iter().any(|r| r == request)
    }

    pub(crate) fn finish(&mut self, end: IdeaEnd, now: Timestamp) {
        self.state = IdeaState::Done;
        self.end = Some(end);
        self.updated_at = now;
    }

    pub(super) fn doc(&self) -> Result<(BotTable, String, String), StoreError> {
        let body = serde_json::to_string(self).map_err(|e| StoreError::Io(e.to_string()))?;
        Ok((BotTable::TestIdeas, self.id.clone(), body))
    }

    /// 本文のハッシュ（[`Self::shown`]）。
    pub(crate) fn hash(ask: &str) -> String {
        sha256_hex(ask)
    }

    pub(crate) fn load(store: &dyn DeckStore, id: &str) -> Result<Option<IdeaRow>, StoreError> {
        store
            .bot_doc(BotTable::TestIdeas, id)?
            .map(|body| parse(&body))
            .transpose()
    }

    pub(crate) fn all(store: &dyn DeckStore) -> Result<Vec<IdeaRow>, StoreError> {
        store
            .bot_docs(BotTable::TestIdeas)?
            .iter()
            .map(|(_, body)| parse(body))
            .collect()
    }

    /// 案の行を書き、消す（1回の書き込み）。
    pub(crate) fn save(
        store: &mut dyn DeckStore,
        at: Timestamp,
        put: &[IdeaRow],
        remove: &[String],
    ) -> Result<(), StoreError> {
        if put.is_empty() && remove.is_empty() {
            return Ok(());
        }
        store.bot_control_commit(&deck_store::BotControlCommit {
            at,
            expected_revision: 0,
            control: None,
            audit: vec![],
            docs: put.iter().map(IdeaRow::doc).collect::<Result<_, _>>()?,
            remove: remove
                .iter()
                .map(|id| (BotTable::TestIdeas, id.clone()))
                .collect(),
            boots: vec![],
        })?;
        Ok(())
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, StoreError> {
    serde_json::from_str(body).map_err(|e| StoreError::Io(format!("表の行を読めない: {e}")))
}

fn ledger_doc(row: &IssuanceRow) -> Result<(BotTable, String, String), StoreError> {
    let body = serde_json::to_string(row).map_err(|e| StoreError::Io(e.to_string()))?;
    Ok((BotTable::Issuance, row.operation_id.clone(), body))
}

/// これから書くもの（`docs`）を当てた、`table` の全部の行。
pub(super) fn overlaid<T: serde::de::DeserializeOwned>(
    store: &dyn DeckStore,
    table: BotTable,
    docs: &[(BotTable, String, String)],
) -> Result<Vec<T>, StoreError> {
    let mut rows = store.bot_docs(table)?;
    for (_, id, body) in docs.iter().filter(|(t, _, _)| *t == table) {
        match rows.iter_mut().find(|(known, _)| known == id) {
            Some(row) => row.1 = body.clone(),
            None => rows.push((id.clone(), body.clone())),
        }
    }
    rows.iter().map(|(_, body)| parse(body)).collect()
}

/// 要求の終わり方を行に書く。変わったら真。
///
/// - `Tracked`：番号の決まった要求を、Track につないだ。
/// - `Unneeded`・`Abandoned`：別の Issue を採用したか、採用をやめた。送られていない要求はそのまま終える。
///   送った結果が分からない行は開いたまま残し、元の Issue が見つかったときに閉じる。
pub(super) fn end_request(row: &mut IssuanceRow, end: RequestEnd, now: Timestamp) -> bool {
    if row.end.is_some() {
        return false;
    }
    row.end = match end {
        RequestEnd::Tracked if row.issue.is_none() => return false,
        RequestEnd::Unneeded | RequestEnd::Abandoned if row.never_sent() => {
            Some(RequestEnd::Unneeded)
        }
        RequestEnd::Unneeded => return false,
        other => Some(other),
    };
    row.refresh(now);
    true
}

/// 採用に属する要求の行を `end` で終える。変えた行を `docs` に足す。
fn end_requests(
    store: &dyn DeckStore,
    idea: &IdeaRow,
    except: Option<&str>,
    end: impl Fn(&IssuanceRow) -> RequestEnd,
    docs: &mut Docs,
    now: Timestamp,
) -> Result<(), StoreError> {
    for mut row in overlaid::<IssuanceRow>(store, BotTable::Issuance, docs)? {
        let ours = row.kind == IssuanceKind::IssueCreate
            && row.request.as_deref().is_some_and(|r| idea.owns(r))
            && except != Some(row.operation_id.as_str());
        if ours {
            let end = end(&row);
            if end_request(&mut row, end, now) {
                docs.push(ledger_doc(&row)?);
            }
        }
    }
    Ok(())
}

impl Service {
    /// 作成の結果か照合で変わった要求の行を、案の行につなぐ（`bot.lock` の中で呼ぶ）。番号が決まったら、案の行に
    /// 採用した番号を書き、送られていないほかの要求を終える。もう要らない要求が `NotSent` になったら終える。
    /// 変えた行は `docs` に足すので、`row` と同じ書き込みで保存する。
    pub(super) fn bot_link_idea(&self, row: &mut IssuanceRow, docs: &mut Docs, now: Timestamp) {
        let result = (|| -> Result<(), StoreError> {
            let Some(request) = row.request.clone() else {
                return Ok(());
            };
            let inner = lock(&self.inner);
            let store = inner.store.as_ref();
            let Some(mut idea) = overlaid::<IdeaRow>(store, BotTable::TestIdeas, docs)?
                .into_iter()
                .find(|idea| idea.owns(&request))
            else {
                return Ok(());
            };
            let Some(number) = row.issue else {
                if (idea.issue.is_some() || idea.state == IdeaState::Done) && row.never_sent() {
                    end_request(row, RequestEnd::Unneeded, now);
                }
                return Ok(());
            };
            match idea.issue {
                Some(adopted) if adopted != number => {
                    let note = format!(
                        "この採用では Issue #{adopted} をもう使っていて、二重にできた Issue #{number} は使わない"
                    );
                    eprintln!("deck-service: {note}");
                    row.note = Some(note);
                }
                Some(_) => {}
                None if idea.state == IdeaState::Done && row.note.is_some() => {}
                None if idea.state == IdeaState::Done => {
                    let note = format!(
                        "採用をやめたあとに Issue #{number} が見つかった（Track は作らない）"
                    );
                    eprintln!("deck-service: {note}");
                    row.note = Some(note);
                }
                None => {
                    idea.issue = Some(number);
                    idea.updated_at = now;
                    end_requests(
                        store,
                        &idea,
                        Some(&row.operation_id),
                        |_| RequestEnd::Unneeded,
                        docs,
                        now,
                    )?;
                    docs.push(idea.doc()?);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            // 番号は台帳の行に残るので、次の回の採用の処理が案の行に書く。
            eprintln!("deck-service: テストの案の行に Issue の結果をつなげない: {error}");
        }
    }

    /// `adopting` の案の行を変え、同じ採用の要求の行と一緒に書く。
    fn bot_change_idea(
        &self,
        id: &str,
        change: impl FnOnce(
            &dyn DeckStore,
            &mut IdeaRow,
            &mut Docs,
            Timestamp,
        ) -> Result<bool, StoreError>,
    ) -> Result<bool, StoreError> {
        let _serial = lock(&self.bot.lock);
        let now = self.clock.now();
        let docs = {
            let inner = lock(&self.inner);
            let store = inner.store.as_ref();
            let Some(mut idea) = IdeaRow::load(store, id)? else {
                return Ok(false);
            };
            let mut docs = Vec::new();
            if idea.state != IdeaState::Adopting || !change(store, &mut idea, &mut docs, now)? {
                return Ok(false);
            }
            idea.updated_at = now;
            docs.push(idea.doc()?);
            docs
        };
        self.bot_write_docs(&[], docs)
            .map_err(|e| StoreError::Io(internal(e.message).message))?;
        Ok(true)
    }

    /// 採用した番号を決める（前の版が作った Issue を見つけた、など）。もう決まっていれば変えない。
    pub(crate) fn bot_idea_adopt(&self, id: &str, number: u32) -> Result<bool, StoreError> {
        self.bot_change_idea(id, |store, idea, docs, now| {
            if idea.issue.is_some() {
                return Ok(false);
            }
            idea.issue = Some(number);
            end_requests(store, idea, None, |_| RequestEnd::Unneeded, docs, now)?;
            Ok(true)
        })
    }

    /// Track につないだ。台帳の行の「済み」と案の行の `done` を、1回で書く。
    pub(crate) fn bot_idea_tracked(&self, id: &str) -> Result<bool, StoreError> {
        self.bot_change_idea(id, |store, idea, docs, now| {
            let issue = idea.issue;
            let end = |row: &IssuanceRow| match row.issue.is_some() && row.issue == issue {
                true => RequestEnd::Tracked,
                false => RequestEnd::Unneeded,
            };
            end_requests(store, idea, None, end, docs, now)?;
            idea.finish(IdeaEnd::Adopted, now);
            Ok(true)
        })
    }

    /// 採用をやめる。番号がもう決まっていれば、やめずに `false`（採用を続ける）。
    pub(crate) fn bot_idea_abandon(&self, id: &str) -> Result<bool, StoreError> {
        self.bot_change_idea(id, |store, idea, docs, now| {
            if idea.issue.is_some() {
                return Ok(false);
            }
            end_requests(store, idea, None, |_| RequestEnd::Abandoned, docs, now)?;
            idea.finish(IdeaEnd::Abandoned, now);
            Ok(true)
        })
    }

    /// 試験用：案の行。
    #[cfg(test)]
    pub(crate) fn bot_test_idea(&self, id: &str) -> Option<IdeaRow> {
        IdeaRow::load(lock(&self.inner).store.as_ref(), id).unwrap()
    }

    /// 試験用：案の行を消す（前の版が開いた判断待ちにする）。
    #[cfg(test)]
    pub(crate) fn bot_test_drop_idea(&self, id: &str) {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        IdeaRow::save(inner.store.as_mut(), now, &[], &[id.to_string()]).unwrap();
    }

    /// 試験用：案の行を直接置く（間で落ちた状態を作る）。
    #[cfg(test)]
    pub(crate) fn bot_test_put_idea(&self, row: &IdeaRow) {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        IdeaRow::save(inner.store.as_mut(), now, std::slice::from_ref(row), &[]).unwrap();
    }
}
