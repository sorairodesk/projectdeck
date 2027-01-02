//! 看板のカードに出す、Track の実行の費用と使ったモデル（[`CardRun`]、#2832）。Track の始めから今までの
//! 累計で、作業セッションのターン（差し戻しの直しを含む）と、Track の PR の独立レビューを足す。
//!
//! - ターンは保存の版、レビューの記録（`merge_queue/review_costs.rs`）はファイルの読んだ位置を覚え、
//!   看板を作るたびに増えた分だけを読む。覚えはメモリだけで、起動し直すと初めから読み直す。
//! - 会話用と統括の bot のセッションは足さない。
//! - 2つ以上の Track に紐づくセッションは、どちらにも足さない（費用の台帳の Track の行と同じ）。足して
//!   いない分があるので、その Track の費用は全額と言わない。
//! - 費用が 0 のターン（Codex、途中で終わったターンなど）と、`cost_usd` のないレビューの行は「取れない」。
//!   保存にレビューの件があるのに記録の行がないもの（記録を始める前のレビュー）も「取れない」。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{DeckStore, StoreError, StoredState};

use super::super::merge_queue::review_costs::ReviewCost;
use super::super::tracks::track_session_ids;
use super::micro_usd;

/// 費用と、取れた件数・取れない件数。
#[derive(Debug, Default, Clone, Copy)]
struct Amount {
    cost_micro_usd: i64,
    known: u32,
    unknown: u32,
}

impl Amount {
    /// `cost_usd` が分からない、または 0 なら「取れない」と数える。
    fn add(&mut self, cost_usd: Option<f64>) {
        match cost_usd.map_or(0, micro_usd) {
            0 => self.unknown += 1,
            micro => {
                self.cost_micro_usd = self.cost_micro_usd.saturating_add(micro);
                self.known += 1;
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.cost_micro_usd = self.cost_micro_usd.saturating_add(other.cost_micro_usd);
        self.known += other.known;
        self.unknown += other.unknown;
    }
}

/// 1つのセッションのターンの合計。
#[derive(Debug, Default)]
struct SessionTurns {
    amount: Amount,
    /// モデルごとの、主なモデル（ターンの先頭）だった回数。脇で動いただけなら 0。
    models: HashMap<String, u32>,
}

/// 1件の PR のレビューの記録の合計。
#[derive(Debug, Default)]
struct PrReviews {
    amount: Amount,
    /// 記録の行がある head。
    heads: HashSet<String>,
}

/// PR を、記録のファイルと同じ形（`owner/name` は小文字）で指すもの。
type PrKey = (String, u32);

fn pr_key(item: &GitHubItem) -> PrKey {
    let repo = item.repo();
    let name = format!("{}/{}", repo.owner, repo.name).to_lowercase();
    (name, item.number().0)
}

/// レビューの記録を読んだところまで。
#[derive(Debug, Default)]
struct ReviewLog {
    /// 読み終えた行の終わりの位置（バイト）。
    offset: u64,
    /// いちばん古い行の時刻。これより前に始まったレビューには、記録していない回がある。
    recording_since: Option<Timestamp>,
    by_pr: HashMap<PrKey, PrReviews>,
}

impl ReviewLog {
    /// 前に読んだあとに足された行を読む。書きかけの最後の行は、次に回す。
    fn read_new_lines(&mut self, file: &Path) -> std::io::Result<()> {
        let mut input = match File::open(file) {
            Ok(input) => input,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *self = Self::default();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let len = input.metadata()?.len();
        // 短くなっていれば、別のファイルに置き換わったので初めから。
        if len < self.offset {
            *self = Self::default();
        }
        if len == self.offset {
            return Ok(());
        }
        input.seek(SeekFrom::Start(self.offset))?;
        let mut added = Vec::new();
        input.read_to_end(&mut added)?;
        let Some(end) = added.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        for line in added[..end].split(|byte| *byte == b'\n') {
            if let Ok(cost) = serde_json::from_slice::<ReviewCost>(line) {
                self.add(cost);
            }
        }
        self.offset += end as u64 + 1;
        Ok(())
    }

    fn add(&mut self, cost: ReviewCost) {
        let since = self.recording_since.map_or(cost.at, |at| at.min(cost.at));
        self.recording_since = Some(since);
        let key = (cost.repo.to_lowercase(), cost.pr);
        let reviews = self.by_pr.entry(key).or_default();
        reviews.amount.add(cost.cost_usd);
        reviews.heads.insert(cost.head);
    }

    /// 担当を呼んだレビューの件 `review` の費用が、記録に残っていないか。
    fn is_unrecorded(&self, review: &PrReview) -> bool {
        let recorded = self
            .by_pr
            .get(&pr_key(&review.pr))
            .is_some_and(|reviews| reviews.heads.contains(&review.head_sha));
        !recorded
            || self
                .recording_since
                .is_none_or(|since| review.started_at < since)
    }
}

/// レビューの担当を呼んだ件か。決まった検査と、前の判断の引き継ぎは呼んでいない。
fn called_a_reviewer(review: &PrReview) -> bool {
    match &review.basis {
        Some(basis) => basis.source == ReviewSource::Ai,
        // 出どころを残す前の版の記録と、まだ読んでいる件。
        None => review.state != PrReviewState::Reviewing && review.review.is_some(),
    }
}

/// 読んだところまでの覚え。実績の台帳（`run_outcomes.rs`）が持つ。
#[derive(Debug, Default)]
pub(in crate::service) struct RunCostMemo {
    /// ここまでの版のターンは足した。
    read_rev: Rev,
    sessions: HashMap<SessionId, SessionTurns>,
    reviews: ReviewLog,
}

impl RunCostMemo {
    /// 前に読んだあとのターンと、レビューの記録を足す。`reviews_file` が `None` なら、レビューは記録して
    /// いない。
    fn catch_up(
        &mut self,
        store: &dyn DeckStore,
        reviews_file: Option<PathBuf>,
    ) -> Result<(), StoreError> {
        for (rev, turn) in store.finished_turns_after(self.read_rev)? {
            self.read_rev = rev;
            let session = self.sessions.entry(turn.session).or_default();
            session.amount.add(Some(turn.usage.cost_usd));
            for (at, model) in turn.models.into_iter().enumerate() {
                *session.models.entry(model).or_default() += u32::from(at == 0);
            }
        }
        match reviews_file {
            Some(file) => {
                // 読めなければ、覚えている分で出す（記録のない件は「取れない」になる）。
                if let Err(error) = self.reviews.read_new_lines(&file) {
                    eprintln!(
                        "deck-service: レビューの費用（{}）を読めない: {error}",
                        file.display()
                    );
                }
            }
            None => self.reviews = ReviewLog::default(),
        }
        Ok(())
    }

    /// 看板のカードの [`CardDisplay::run`] を埋める。
    pub(in crate::service) fn fill<'a>(
        &mut self,
        store: &dyn DeckStore,
        state: &StoredState,
        reviews_file: Option<PathBuf>,
        cards: impl IntoIterator<Item = (&'a Track, &'a mut Option<CardRun>)>,
    ) -> Result<(), StoreError> {
        self.catch_up(store, reviews_file)?;
        let mut reviews: HashMap<PrKey, Vec<&PrReview>> = HashMap::new();
        for review in state.pr_reviews.iter().filter(|r| called_a_reviewer(r)) {
            reviews.entry(pr_key(&review.pr)).or_default().push(review);
        }
        let shared = shared_sessions(state);
        for (track, run) in cards {
            *run = self.run_of(track, state, &shared, &reviews);
        }
        Ok(())
    }

    /// 1本の Track の累計。まだ実行がなければ `None`。
    fn run_of(
        &self,
        track: &Track,
        state: &StoredState,
        shared: &HashSet<&SessionId>,
        reviews: &HashMap<PrKey, Vec<&PrReview>>,
    ) -> Option<CardRun> {
        let mut turns = Amount::default();
        let mut models: HashMap<&str, u32> = HashMap::new();
        let mut left_out = false;
        for id in track_session_ids(track, &state.bindings) {
            let Some(session) = self.sessions.get(id) else {
                continue;
            };
            let role = state
                .sessions
                .iter()
                .find(|s| &s.id == id)
                .and_then(|s| s.role);
            if matches!(role, Some(SessionRole::Chat | SessionRole::Coordinator)) {
                continue;
            }
            if shared.contains(id) {
                left_out = true;
                continue;
            }
            turns.merge(session.amount);
            for (model, as_main) in &session.models {
                *models.entry(model).or_default() += as_main;
            }
        }
        let prs: BTreeSet<PrKey> = track
            .links
            .iter()
            .filter_map(|link| match &link.item {
                TrackItem::Pr(item) => Some(pr_key(item)),
                TrackItem::Issue(_) | TrackItem::Doc(_) => None,
            })
            .collect();
        let mut recorded = Amount::default();
        let mut unrecorded = 0;
        for key in &prs {
            if let Some(found) = self.reviews.by_pr.get(key) {
                recorded.merge(found.amount);
            }
            let missing = reviews.get(key).into_iter().flatten();
            unrecorded += missing.filter(|r| self.reviews.is_unrecorded(r)).count();
        }

        let mut missing = Vec::new();
        if turns.unknown > 0 {
            missing.push(format!(
                "作業のターン {} 件は費用が分かりません",
                turns.unknown
            ));
        }
        if recorded.unknown > 0 {
            missing.push(format!(
                "独立レビュー {} 回は費用が分かりません",
                recorded.unknown
            ));
        }
        if unrecorded > 0 {
            missing.push(format!(
                "独立レビュー {unrecorded} 件は費用の記録が残っていません"
            ));
        }
        if left_out {
            missing.push("ほかの Track と共有する作業の費用は足していません".to_string());
        }
        let mut total = turns;
        total.merge(recorded);
        let cost_state = match (total.known, missing.is_empty()) {
            (0, true) => return None,
            (0, false) => CardCostState::Unknown,
            (_, true) => CardCostState::Complete,
            (_, false) => CardCostState::Partial,
        };
        let cost_micro_usd = (total.known > 0).then_some(total.cost_micro_usd);
        let models = model_names(models);
        Some(CardRun {
            cost_state,
            cost_label: cost_label(cost_state, total.cost_micro_usd),
            cost_micro_usd,
            missing,
            model_label: model_label(&models),
            models,
        })
    }
}

/// 2つ以上の Track に紐づくセッション。つないだ Issue の作業への紐づけは、その Issue の Track に数える。
fn shared_sessions(state: &StoredState) -> HashSet<&SessionId> {
    let issue_tracks: HashMap<&GitHubItem, &TrackId> = state
        .tracks
        .iter()
        .flat_map(|track| {
            track.links.iter().filter_map(|link| match &link.item {
                TrackItem::Issue(issue) => Some((issue, &track.id)),
                TrackItem::Pr(_) | TrackItem::Doc(_) => None,
            })
        })
        .collect();
    let mut first: HashMap<&SessionId, &TrackId> = HashMap::new();
    let mut shared = HashSet::new();
    for binding in &state.bindings {
        let track = match &binding.target {
            BindingTarget::Track(id) => Some(id),
            // つないだ側の `owner/name` は小文字なので、作業の側もそろえて引く。
            BindingTarget::Work(work) => issue_tracks
                .get(&GitHubItem::new(work.repo.clone(), work.issue))
                .copied(),
            BindingTarget::Project(_) => None,
        };
        let Some(track) = track else {
            continue;
        };
        if *first.entry(&binding.session).or_insert(track) != track {
            shared.insert(&binding.session);
        }
    }
    shared
}

/// カードに出すモデルの名前。主なモデルだった回数が多いものから並べ、同じ名前は重ねない。
fn model_names(models: HashMap<&str, u32>) -> Vec<String> {
    let mut by_name: HashMap<String, u32> = HashMap::new();
    for (model, as_main) in models {
        *by_name.entry(model_name(model)).or_default() += as_main;
    }
    let mut names: Vec<(String, u32)> = by_name.into_iter().collect();
    names.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    names.into_iter().map(|(name, _)| name).collect()
}

/// `claude-opus-5-1-20270101` を `Opus 5.1` にする。形の違う名前は、そのまま出す。
fn model_name(model: &str) -> String {
    let Some(rest) = model.strip_prefix("claude-") else {
        return model.to_string();
    };
    let rest = rest.split('[').next().unwrap_or(rest);
    let mut family = None;
    let mut version = Vec::new();
    for part in rest.split('-') {
        if part.bytes().all(|b| b.is_ascii_digit()) {
            // 8桁は日付。
            if part.len() < 8 {
                version.push(part);
            }
        } else if family.is_none() {
            family = Some(part);
        } else {
            return model.to_string();
        }
    }
    let Some(family) = family else {
        return model.to_string();
    };
    let mut letters = family.chars();
    let family: String = letters
        .next()
        .map(|first| first.to_ascii_uppercase())
        .into_iter()
        .chain(letters)
        .collect();
    match version.is_empty() {
        true => family,
        false => format!("{family} {}", version.join(".")),
    }
}

fn model_label(models: &[String]) -> Option<String> {
    let (main, others) = models.split_first()?;
    Some(match others.len() {
        0 => main.clone(),
        count => format!("{main} ほか{count}"),
    })
}

/// 費用の文言。取れた分が1セントに満たないときも、$0 とは出さない。
fn cost_label(state: CardCostState, cost_micro_usd: i64) -> String {
    if state == CardCostState::Unknown {
        return "費用不明".to_string();
    }
    let cents = cost_micro_usd.saturating_add(5_000) / 10_000;
    let partial = state == CardCostState::Partial;
    if cents == 0 {
        let rest = if partial { "（一部は不明）" } else { "" };
        return format!("API換算 $0.01未満{rest}");
    }
    let rest = if partial { "以上" } else { "" };
    format!("API換算 ${}.{:02}{rest}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests;
