//! bot の一時停止（#773）の見せ方と、押したあとの決まり。画面と `deck-cli` が同じ文と同じ判断を使う。
//!
//! 通信と時刻は持たない。状態（[`BotControlStatus`]）から、出す文・押せる操作・送る要求を作る。

use crate::{
    BotControlCommand, BotControlStatus, BotHandoffMode, BotOperation, BotPhase, BotScope,
    BotScopeKind, BotUnresolvedView,
};

/// 引き渡しの保護の `source`。
const HANDOFF: &str = "handoff";
const MANUAL_HOLD: &str = "bot_pause_manual_hold_required";
const LEDGER: &str = "bot_pause_handoff_unresolved";
const UNSUPERVISED: &str = "bot_pause_supervision_unsupported";
const RETIRED: &str = "bot_pause_retired_read_only";

/// 版か世代が古いという断りの理由コード。`ApiError::message` の先頭に付く。
pub const BOT_PAUSE_FENCED: &str = "bot_pause_fenced";

/// bot の頼みを受けた、利用者の Codex の会話が残っている（#90）。見せる項目だけに付け、断りには使わないので、
/// [`crate::BOT_PAUSE_REASONS`] には入れない。
pub const BOT_PAUSE_CODEX_OPEN: &str = "bot_pause_codex_open";

/// 停止を取り消したあとに残った保護のうち、その会話（利用者の Codex）がまだ開いているもの（#2174）。
/// [`BOT_PAUSE_CODEX_OPEN`] と同じで、見せる項目だけに付ける。
pub const BOT_PAUSE_HOLD_CODEX_OPEN: &str = "bot_pause_hold_codex_open";

/// bot の停止の断り（#773）は、文の先頭に理由コード（`bot_pause_fenced: `）が付くので、落として見せる。
pub fn without_code(message: &str) -> &str {
    match message.split_once(": ") {
        Some((code, text)) if code.starts_with("bot_pause_") => text,
        _ => message,
    }
}

impl BotPhase {
    pub fn label(self) -> &'static str {
        match self {
            BotPhase::Running => "bot は動いています",
            BotPhase::Pausing => "bot を止めています",
            BotPhase::Paused => "bot は停止中です",
            BotPhase::Resuming => "bot を再開しています",
        }
    }
}

impl BotScope {
    /// この範囲が `other` をすべて含むか（重なるだけなら偽）。
    pub fn covers(&self, other: &BotScope) -> bool {
        use BotScopeKind::{InstanceAll, Partition, RepoAll};
        match (self.kind, other.kind) {
            (InstanceAll, _) => true,
            (RepoAll, RepoAll | Partition) => self.repo == other.repo,
            (Partition, Partition) => self.repo == other.repo && self.partition == other.partition,
            (Partition, RepoAll | InstanceAll) | (RepoAll, InstanceAll) => false,
        }
    }

    /// 人に見せる名前。
    pub fn label(&self) -> String {
        let repo = self.repo.as_deref().unwrap_or("（不明なリポジトリ）");
        match self.kind {
            BotScopeKind::InstanceAll => "Deck 全体".into(),
            BotScopeKind::RepoAll => repo.into(),
            BotScopeKind::Partition => {
                format!("{repo} の {}", self.partition.as_deref().unwrap_or("？"))
            }
        }
    }
}

/// `scopes` から、ほかに含まれるものと重なりを除く。
fn widest<'a>(scopes: impl Iterator<Item = &'a BotScope>) -> Vec<BotScope> {
    let mut kept: Vec<BotScope> = Vec::new();
    for scope in scopes {
        if kept.iter().any(|k| k.covers(scope)) {
            continue;
        }
        kept.retain(|k| !scope.covers(k));
        kept.push(scope.clone());
    }
    kept
}

fn scope_names(scopes: &[BotScope]) -> String {
    let names: Vec<String> = scopes.iter().map(BotScope::label).collect();
    names.join("、")
}

fn has_instance(scopes: &[BotScope]) -> bool {
    scopes.iter().any(|s| s.kind == BotScopeKind::InstanceAll)
}

impl BotUnresolvedView {
    /// 取り消したあとに残った、作業の保護か（`resolve_local_hold` で解ける）。
    pub fn is_hold(&self) -> bool {
        matches!(self.code.as_str(), MANUAL_HOLD | BOT_PAUSE_HOLD_CODEX_OPEN)
    }

    /// 理由の短い名前。知らないコードはそのまま出す。
    pub fn title(&self) -> &str {
        match self.code.as_str() {
            MANUAL_HOLD | BOT_PAUSE_HOLD_CODEX_OPEN => {
                "取り消した停止で残った、終わりを確かめていない実行"
            }
            LEDGER => "GitHub への書き込みの結果が分からない",
            RETIRED => "解除できないと決めた保護",
            "bot_pause_stop_registration_missing" | "bot_pause_stop_registration_failed" => {
                "終わったかを確かめられない作業がある"
            }
            "bot_pause_stop_evidence_timeout" => "まだ動いている作業がある",
            BOT_PAUSE_CODEX_OPEN => "bot の頼みを受けた、利用者の Codex の会話が開いている",
            UNSUPERVISED => "終わっても、Deck から確かめられない作業がある",
            "bot_pause_prior_boot_alive" => "Deck の再起動の前に始めた作業が、まだ動いている",
            "bot_pause_prior_boot_unverified" => {
                "Deck の再起動の前に始めた作業が、終わったかを確かめられない"
            }
            code => code,
        }
    }

    /// 何が起きていて、待てばよいのか。細かい理由（`detail`）は、読んでも利用者には決められないものだけ、ふだんの
    /// 言葉に替える。終わったことを確かめられない PC もあるので、待てば必ず済むとは言わない。
    pub fn explain(&self) -> String {
        let code = self.code.as_str();
        if !self.outside.is_empty() {
            let far = format!(
                "別の端末（ssh）で動かした作業（会話 {}）が、接続先で終わったかを、Deck からは確かめられません。",
                self.outside.join("、")
            );
            return match code {
                MANUAL_HOLD => far,
                _ => {
                    far + "待っても停止中になりません。停止を取り消し、残った保護を解くと片付きます。"
                }
            };
        }
        match code {
            "bot_pause_stop_evidence_timeout" | "bot_pause_prior_boot_alive" => {
                "終わったと確かめられれば、自動で停止中になります。".into()
            }
            "bot_pause_stop_registration_missing" | "bot_pause_stop_registration_failed" => {
                "Deck に、この作業を始めた記録がありません。しばらく待っても消えなければ、停止を取り消してください。"
                    .into()
            }
            UNSUPERVISED => {
                "この PC には、作業の終わりを確かめる設定がないので、待っても停止中になりません。PC を再起動すると\
                 解けます（設定は docs/release-switch.md の「bot の停止を最後まで進める設定」）。"
                    .into()
            }
            "bot_pause_prior_boot_unverified" => "待っても解けません。PC を再起動すると解けます。".into(),
            MANUAL_HOLD if self.sessions.is_empty() => {
                "停止を取り消したときに、まだ終わりを確かめていなかった作業です。会話の一覧にはもうありません\
                 （Deck を再起動する前に始めた作業など）。"
                    .into()
            }
            MANUAL_HOLD | BOT_PAUSE_HOLD_CODEX_OPEN => {
                "停止を取り消したときに、まだ終わりを確かめていなかった作業です。".into()
            }
            _ => self.detail.clone(),
        }
    }

    /// 取り消したあとに残った保護の解き方。
    pub fn remedy(&self) -> Option<String> {
        match self.code.as_str() {
            MANUAL_HOLD if !self.outside.is_empty() => Some(
                "会話を終わらせ、接続先でプロセスが残っていないことを見てから、解いてください。終わっているのに\
                 断られるときは、PC を再起動してから解いてください。"
                    .into(),
            ),
            MANUAL_HOLD => Some(
                "終わったと Deck が確かめられれば、解けます。bot の会話は、手が空いてから終わるまで15分ほど\
                 かかります。終わっているのに断られるときは、PC を再起動してから解いてください。"
                    .into(),
            ),
            // どの会話を終わらせるかは、サービスが書く。
            BOT_PAUSE_HOLD_CODEX_OPEN => Some(self.detail.clone()),
            LEDGER => Some(match self.closing {
                Some(_) => "Deck が確かめ続けていて、終わったと分かれば自動で解けます。ラベル・看板の列・Ready 化は\
                     自動では解けないので、GitHub の今の状態を見て、確かめてから閉じます。"
                    .into(),
                None => "Deck が確かめ続けていますが、自動では解けないことがあり、画面からは閉じられません。GitHub で\
                     今の状態を見てください。"
                    .into(),
            }),
            RETIRED => Some("この保護は、もう解除できません。".into()),
            _ => None,
        }
    }
}

/// 確かめの文の1つのまとまり。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConfirmPart {
    pub title: Option<&'static str>,
    pub lines: Vec<String>,
}

/// 送る前に出す確かめの文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConfirm {
    pub title: &'static str,
    pub parts: Vec<BotConfirmPart>,
    /// 送るボタンの名前。
    pub button: &'static str,
}

/// 409（[`BOT_PAUSE_FENCED`]）のあと、読み直した状態を見て決めること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotAfterConflict {
    /// 段階も世代も同じで、版だけ進んでいた。新しい版で1度だけ送り直してよい。
    Resend,
    /// 取り消すと残る保護の範囲が、見せたものより広い。確かめの文を出し直す。
    Widened,
    /// ほかの操作が先に入った。
    Moved,
}

impl BotControlStatus {
    /// 停止済みになるのを妨げている項目。
    pub fn blocking(&self) -> impl Iterator<Item = &BotUnresolvedView> {
        let pausing = self.phase == BotPhase::Pausing;
        self.unresolved
            .iter()
            .filter(move |u| pausing && u.blocks_pause != Some(false))
    }

    /// 残っているが、停止済みになるのは妨げない項目。
    pub fn remaining(&self) -> impl Iterator<Item = &BotUnresolvedView> {
        let pausing = self.phase == BotPhase::Pausing;
        self.unresolved
            .iter()
            .filter(move |u| !pausing || u.blocks_pause == Some(false))
    }

    /// 停止を取り消したあとに残って、bot を止めたままにしている範囲（引き渡しを除く）。
    pub fn held_scopes(&self) -> Vec<BotScope> {
        widest(
            self.exclusions
                .iter()
                .filter(|e| e.source != HANDOFF)
                .map(|e| &e.scope),
        )
    }

    /// 前に取り消した停止で残った保護があれば、再開や取り消しのあとも止まったままになること。
    fn held_text(&self) -> Option<String> {
        let held = self.held_scopes();
        (!held.is_empty()).then(|| {
            format!(
                "前に取り消した停止の保護が残っているので、このあとも {} では bot は止まったままです。",
                scope_names(&held)
            )
        })
    }

    /// いま停止を取り消すと、残る保護の範囲。
    pub fn cancel_scopes(&self) -> Vec<BotScope> {
        widest(self.blocking().map(|u| &u.scope))
    }

    /// 解放していない引き渡し。残っている間は再開できない。
    pub fn open_handoffs(&self) -> Vec<BotScope> {
        self.handoffs
            .iter()
            .filter(|h| !matches!(h.state.as_str(), "released" | "cancelled"))
            .map(|h| h.scope.clone())
            .collect()
    }

    /// 画面と CLI から、いま始められる操作。
    pub fn operation(&self) -> Option<BotOperation> {
        match self.phase {
            BotPhase::Running => Some(BotOperation::Pause),
            BotPhase::Pausing => Some(BotOperation::CancelPause),
            BotPhase::Paused if self.open_handoffs().is_empty() => Some(BotOperation::Resume),
            BotPhase::Paused | BotPhase::Resuming => None,
        }
    }

    /// いまの状態の見出し。取り消しで Deck 全体の保護が残っていれば、動いているとは言わない。
    pub fn headline(&self) -> String {
        let held = self.held_scopes();
        match self.phase {
            BotPhase::Running if has_instance(&held) => {
                "bot は、止めたのを取り消したあとも、Deck 全体で止まったままです".into()
            }
            BotPhase::Running if !held.is_empty() => format!(
                "bot は動いていますが、{} では止まったままです",
                scope_names(&held)
            ),
            phase => phase.label().into(),
        }
    }

    /// だれがどこから止めたか。止めていなければ `None`。
    pub fn stopped_by(&self) -> Option<String> {
        if self.phase == BotPhase::Running {
            return None;
        }
        let place = match self.origin.as_deref()? {
            "web" => "画面",
            "cli" => "deck-cli",
            _ => "API",
        };
        let actor = self.actor.as_deref().unwrap_or_default();
        let (role, name) = actor.split_once(':').unwrap_or(("", actor));
        Some(match (role, name) {
            // トークンで入った要求は、だれかまでは分からない。
            ("owner", "deck") | (_, "") => place.into(),
            ("operator", name) => format!("{place}（{name}、運用管理者）"),
            (_, name) => format!("{place}（{name}）"),
        })
    }

    /// `conditions` のうち、人が読む文。コードだけのものは、段階と項目の表示で足りるので出さない。
    pub fn condition_texts(&self) -> Vec<String> {
        self.conditions
            .iter()
            .filter_map(|condition| match condition.as_str() {
                "ledger_unreadable" => Some(
                    "GitHub への書き込みの記録を読めないので、残りがあるかを確かめられません"
                        .into(),
                ),
                code if code.chars().all(is_code_char) => None,
                code if code.starts_with("release_handoff:") => None,
                // 文の先頭の理由コードは落とす。
                text => Some(match text.split_once(": ") {
                    Some((code, rest)) if code.chars().all(is_code_char) => rest.into(),
                    _ => text.into(),
                }),
            })
            .collect()
    }

    /// 止めている間も、画面からできること（#1455）。画面から操作できない Deck（`read_only`）では言わない。
    pub fn still_yours(&self) -> Option<&'static str> {
        (self.phase != BotPhase::Running && self.read_only.is_none()).then_some(
            "止まるのは bot だけです。あなたは、画面から作業を始めたり、自分の会話を続けたりできます。",
        )
    }

    /// 確かめていない、再起動の前の実行についての注意（停止済みだけ。停止済みを妨げないので、別に出す）。
    pub fn unknown_boots_text(&self) -> Option<String> {
        let unknown = self.prior_boots.as_ref()?.unknown;
        (self.phase == BotPhase::Paused && unknown > 0).then(|| {
            format!(
                "Deck の過去の起動のうち {unknown} 回分は、実行が残っていないかを確かめていません"
            )
        })
    }

    /// `resolve_handoff` で閉じる前に出す確かめの文。まだ状態を見ていないか、読めなかったものは `None`。
    pub fn confirm_close(&self, target: &str) -> Option<BotConfirm> {
        let item = self.unresolved.iter().find(|u| u.target == target)?;
        let closing = item.closing.as_ref()?;
        let seen = closing.seen.as_ref().filter(|seen| !seen.failed)?;
        Some(BotConfirm {
            title: "この書き込みを、確かめたものとして閉じますか",
            parts: vec![
                BotConfirmPart {
                    title: Some("閉じる書き込み"),
                    lines: vec![format!("{}（{}）", item.detail, item.scope.label())],
                },
                BotConfirmPart {
                    title: Some("GitHub で見た今の状態"),
                    lines: vec![seen.text.clone()],
                },
                BotConfirmPart {
                    title: Some("閉じると"),
                    lines: vec![
                        "Deck は、この書き込みの結果を待つのをやめます。GitHub には何も書きません。".into(),
                        format!("{}。", closing.risk),
                    ],
                },
            ],
            button: "閉じる",
        })
    }

    /// 残った保護 `item_id` を解く前に出す確かめの文。
    pub fn confirm_release(&self, item_id: &str) -> Option<BotConfirm> {
        let item = self
            .unresolved
            .iter()
            .find(|u| u.is_hold() && u.item_id.as_deref() == Some(item_id))?;
        let checks = match item.outside.as_slice() {
            [] => vec![
                "その作業が終わっていることを、先に確かめてください。この PC に残っていれば、Deck は解きません。\
                 別の端末（ssh）で動かした分は、Deck からは確かめられません。"
                    .to_owned(),
            ],
            far => vec![
                format!(
                    "接続先で、作業が終わっていることを見ましたか（会話 {}）。Deck は接続先を確かめずに、まとめて\
                     解きます。残っていれば、bot と同じところに書き込むことがあります。",
                    far.join("、")
                ),
                "この PC に残っている分は Deck が確かめ、残っていれば解きません。".to_owned(),
            ],
        };
        Some(BotConfirm {
            title: "この保護を解きますか",
            parts: vec![BotConfirmPart {
                title: None,
                lines: std::iter::once(format!(
                    "ほかに保護がなければ、{} で bot がまた動き出します。",
                    item.scope.label()
                ))
                .chain(checks)
                .collect(),
            }],
            button: "解く",
        })
    }

    /// `op` を送る前に出す確かめの文。画面と CLI が出さない操作は `None`。
    pub fn confirm(&self, op: BotOperation) -> Option<BotConfirm> {
        let part = |title, lines: &[&str]| BotConfirmPart {
            title,
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        };
        Some(match op {
            BotOperation::Pause => BotConfirm {
                title: "bot を止めますか",
                parts: vec![
                    part(
                        Some("止まるもの"),
                        &[
                            "bot の返事と判断、bot が始める作業（動いている分は、終わるのを待ちます）",
                            "マージキューに新しく入れること、予定、おやすみモードの代わりの答え",
                        ],
                    ),
                    part(
                        Some("続くもの"),
                        &[
                            "自動レビュー、クラウドと窓口のエージェント",
                            "あなたが画面から始める作業と、あなたの会話（bot が仕事を頼んだ会話は、手が空くと終わり、再開するまで起こせません）",
                            "開いているターミナルと、その中で動いているコマンド（エージェントが開いた分も残ります。画面の「その他」にある「ターミナル」で閉じられます）",
                            "もう自動マージが有効な PR の merge",
                            "利用枠切れで止まった会話の24時間の数え（過ぎると、再開しても自動では続けません）",
                        ],
                    ),
                ],
                button: "止める",
            },
            BotOperation::Resume => BotConfirm {
                title: "bot を再開しますか",
                parts: vec![BotConfirmPart {
                    title: None,
                    lines: vec![
                        self.held_text()
                            .unwrap_or_else(|| "bot がすぐに動き出します。".into()),
                        "Deck の外で進めている作業（直接動かした Claude Code など）が、同じリポジトリに残っていないことを確かめてください。".into(),
                    ],
                }],
                button: "再開する",
            },
            BotOperation::CancelPause => {
                let scopes = self.cancel_scopes();
                let mut lines = vec![
                    "急がなければ、停止中になるのを待ってから再開するほうが安全です。新しい保護が残りません。"
                        .to_owned(),
                ];
                if scopes.is_empty() {
                    lines.push(
                        "いま残っている実行や書き込みは見つかっていません。取り消すときに、結果の分からない書き込みが見つかれば、その範囲で bot は止まったままになります。"
                            .into(),
                    );
                } else {
                    lines.push(format!(
                        "取り消しても、{} では bot は止まったままになります。自動では解けないことがあります。",
                        scope_names(&scopes)
                    ));
                }
                if has_instance(&scopes) {
                    lines.push("Deck 全体が入るので、bot はほとんど動けません。".into());
                }
                lines.extend(self.held_text());
                lines.push("Deck の外の作業を、まだ始めていないことを確かめてください。".into());
                BotConfirm {
                    title: "停止を取り消しますか",
                    parts: vec![BotConfirmPart { title: None, lines }],
                    button: "取り消す",
                }
            }
            _ => return None,
        })
    }

    /// `op` の要求。版と世代は、この状態のものを使う。
    pub fn command(
        &self,
        op: BotOperation,
        request_id: String,
        note: Option<String>,
    ) -> BotControlCommand {
        let mut command = BotControlCommand::new(op, request_id, self.revision);
        match op {
            BotOperation::Pause => {
                command.handoff_mode = Some(BotHandoffMode::Without);
                command.note = note;
            }
            BotOperation::Resume => command.confirm = true,
            BotOperation::CancelPause => {
                command.confirm = true;
                // 停止の途中は、停止世代は稼働世代と同じ。
                command.stop_generation = Some(self.generation);
            }
            _ => {}
        }
        command
    }

    /// 残った保護 `item_id` を解く要求。項目がなければ `None`。
    pub fn release_command(
        &self,
        item_id: &str,
        request_id: String,
        evidence: String,
    ) -> Option<BotControlCommand> {
        let item = self
            .unresolved
            .iter()
            .find(|u| u.item_id.as_deref() == Some(item_id))?;
        let mut command =
            BotControlCommand::new(BotOperation::ResolveLocalHold, request_id, self.revision);
        command.hold_id = Some(item_id.into());
        command.stop_generation = item.origin_generation;
        command.evidence_ref = Some(evidence);
        Some(command)
    }

    /// 結果の分からない書き込み `target` の、GitHub の今の状態を見る要求。`evidence` があれば、見せた状態のまま
    /// 閉じる要求。見せるものがなければ `None`。
    pub fn close_command(
        &self,
        target: &str,
        request_id: String,
        evidence: Option<String>,
    ) -> Option<BotControlCommand> {
        let item = self.unresolved.iter().find(|u| u.target == target)?;
        let closing = item.closing.as_ref()?;
        let mut command =
            BotControlCommand::new(BotOperation::ResolveHandoff, request_id, self.revision);
        command.operation_id = Some(closing.operation_id.clone());
        command.confirm = evidence.is_some();
        command.evidence_ref = evidence;
        Some(command)
    }

    /// この状態を見て送った `op` が、版の違いで断られたあと、読み直した状態が `now` だったとき。
    pub fn after_conflict(&self, op: BotOperation, now: &BotControlStatus) -> BotAfterConflict {
        if self.phase != now.phase || self.generation != now.generation {
            return BotAfterConflict::Moved;
        }
        let widened = op == BotOperation::CancelPause && self.widens(now);
        match widened {
            true => BotAfterConflict::Widened,
            false => BotAfterConflict::Resend,
        }
    }

    /// `now` で取り消すと残る範囲に、この状態で見せた範囲に入らないものがあるか。
    pub fn widens(&self, now: &BotControlStatus) -> bool {
        let shown = self.cancel_scopes();
        now.cancel_scopes()
            .iter()
            .any(|scope| !shown.iter().any(|s| s.covers(scope)))
    }

    /// `op` が目当ての段階に進んでいるか（届いたか分からない要求が、届いていたかを見る）。
    pub fn reached(&self, op: BotOperation) -> bool {
        match op {
            BotOperation::Pause => matches!(self.phase, BotPhase::Pausing | BotPhase::Paused),
            BotOperation::Resume => matches!(self.phase, BotPhase::Resuming | BotPhase::Running),
            BotOperation::CancelPause => self.phase == BotPhase::Running,
            _ => false,
        }
    }
}

fn is_code_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl BotControlCommand {
    /// 操作と版だけの要求。使う欄は、操作ごとに足す。
    pub fn new(op: BotOperation, request_id: String, expected_revision: i64) -> Self {
        Self {
            op,
            request_id,
            expected_revision,
            stop_generation: None,
            reason: None,
            note: None,
            handoff_mode: None,
            scopes: Vec::new(),
            handoff_id: None,
            operation_id: None,
            hold_id: None,
            execution_id: None,
            execution_generation: None,
            run_id: None,
            run_attempt: None,
            approval_id: None,
            approval_kind: None,
            evidence_ref: None,
            link: None,
            confirm: false,
            grant_operation: None,
            subject: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BotExclusionView, BotHandoffView, BotPriorBootsView, Timestamp};

    fn scope(repo: Option<&str>) -> BotScope {
        BotScope {
            kind: repo.map_or(BotScopeKind::InstanceAll, |_| BotScopeKind::RepoAll),
            repo: repo.map(Into::into),
            partition: None,
        }
    }

    fn item(repo: Option<&str>, code: &str, blocks: Option<bool>) -> BotUnresolvedView {
        BotUnresolvedView {
            code: code.into(),
            target: "run-1".into(),
            scope: scope(repo),
            detail: "まだ終わっていない".into(),
            item_id: Some("item-1".into()),
            origin_generation: Some(3),
            blocks_pause: blocks,
            sessions: vec![],
            outside: vec![],
            closing: None,
        }
    }

    fn held(repo: Option<&str>, source: &str) -> BotExclusionView {
        BotExclusionView {
            exclusion_id: "excl-1".into(),
            scope: scope(repo),
            origin_generation: 3,
            source: source.into(),
        }
    }

    fn status(phase: BotPhase) -> BotControlStatus {
        BotControlStatus {
            phase,
            revision: 7,
            generation: 4,
            reason: None,
            note: None,
            origin: Some("web".into()),
            actor: Some("owner:deck".into()),
            since: None,
            handoff_mode: None,
            handoffs: vec![],
            unresolved: vec![],
            exclusions: vec![],
            conditions: vec![],
            prior_boots: None,
            withdrawn: vec![],
            late_auto_merge: vec![],
            not_withdrawn: vec![],
            external_work_ready: false,
            cancelled_unconfirmed: false,
            overlong: false,
            checked_at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
            read_only: None,
        }
    }

    const A: Option<&str> = Some("example/a");
    const B: Option<&str> = Some("example/b");

    #[test]
    fn each_phase_offers_one_operation() {
        assert_eq!(
            status(BotPhase::Running).operation(),
            Some(BotOperation::Pause)
        );
        assert_eq!(
            status(BotPhase::Pausing).operation(),
            Some(BotOperation::CancelPause)
        );
        assert_eq!(
            status(BotPhase::Paused).operation(),
            Some(BotOperation::Resume)
        );
        assert_eq!(status(BotPhase::Resuming).operation(), None);
    }

    #[test]
    fn a_handoff_that_is_not_released_keeps_resume_away() {
        let mut paused = status(BotPhase::Paused);
        let handoff = |state: &str| BotHandoffView {
            handoff_id: "handoff-1".into(),
            scope: scope(A),
            state: state.into(),
        };
        paused.handoffs = vec![handoff("released"), handoff("active")];
        assert_eq!(paused.operation(), None);
        assert_eq!(paused.open_handoffs(), [scope(A)]);
        paused.handoffs.pop();
        assert_eq!(paused.operation(), Some(BotOperation::Resume));
    }

    #[test]
    fn only_items_that_block_are_counted_while_pausing() {
        let mut now = status(BotPhase::Pausing);
        now.unresolved = vec![
            item(A, LEDGER, Some(true)),
            item(B, MANUAL_HOLD, Some(false)),
            // 欄を知らないサービスの項目は、妨げるとみなす。
            item(None, LEDGER, None),
        ];
        assert_eq!(now.blocking().count(), 2);
        assert_eq!(now.remaining().count(), 1);
        now.phase = BotPhase::Running;
        assert_eq!(now.blocking().count(), 0);
        assert_eq!(now.remaining().count(), 3);
    }

    /// ターミナルは bot の実行ではないので、停止では閉じない（docs/github.md の「停止済みが言えること」）。
    #[test]
    fn stopping_tells_that_terminals_stay_open() {
        let confirm = status(BotPhase::Running)
            .confirm(BotOperation::Pause)
            .unwrap();
        let goes_on = confirm.parts.iter().find(|p| p.title == Some("続くもの"));
        let lines = goes_on.unwrap().lines.join("\n");
        assert!(lines.contains("ターミナル") && lines.contains("エージェントが開いた分も"));
    }

    #[test]
    fn cancel_names_the_scopes_that_stay_held() {
        let mut now = status(BotPhase::Pausing);
        let text = |now: &BotControlStatus| {
            now.confirm(BotOperation::CancelPause).unwrap().parts[0]
                .lines
                .join("\n")
        };
        assert!(text(&now).contains("見つかっていません"));
        now.unresolved = vec![item(A, LEDGER, Some(true)), item(B, LEDGER, Some(false))];
        assert!(text(&now).contains("取り消しても、example/a では"));
        assert!(!text(&now).contains("ほとんど動けません"));
        now.unresolved.push(item(None, MANUAL_HOLD, Some(true)));
        assert!(text(&now).contains("取り消しても、Deck 全体 では"));
        assert!(text(&now).contains("ほとんど動けません"));
        assert!(text(&now).contains("まだ始めていないこと"));
    }

    #[test]
    fn a_hold_left_by_an_earlier_stop_is_told_before_starting_again() {
        let text = |now: &BotControlStatus, op| now.confirm(op).unwrap().parts[0].lines.join("\n");
        let mut paused = status(BotPhase::Paused);
        assert!(text(&paused, BotOperation::Resume).contains("すぐに動き出します"));
        paused.exclusions = vec![held(None, "local_hold")];
        let resume = text(&paused, BotOperation::Resume);
        assert!(resume.contains("Deck 全体 では bot は止まったまま"));
        assert!(!resume.contains("すぐに動き出します"));
        let mut pausing = status(BotPhase::Pausing);
        pausing.exclusions = vec![held(A, "ledger")];
        assert!(text(&pausing, BotOperation::CancelPause).contains("このあとも example/a では"));
    }

    #[test]
    fn a_running_bot_with_held_scopes_is_not_called_running_everywhere() {
        let mut now = status(BotPhase::Running);
        assert_eq!(now.headline(), "bot は動いています");
        now.exclusions = vec![held(A, HANDOFF)];
        assert!(now.held_scopes().is_empty(), "引き渡しは別に出す");
        now.exclusions = vec![held(A, "ledger"), held(A, "local_hold")];
        assert_eq!(
            now.headline(),
            "bot は動いていますが、example/a では止まったままです"
        );
        now.exclusions.push(held(None, "local_hold"));
        assert_eq!(now.held_scopes(), [scope(None)]);
        assert!(!now.headline().contains("動いています"));
    }

    #[test]
    fn who_stopped_it_is_told_only_as_far_as_it_is_known() {
        let mut now = status(BotPhase::Paused);
        assert_eq!(now.stopped_by().as_deref(), Some("画面"));
        now.actor = Some("owner:a@example.com".into());
        assert_eq!(now.stopped_by().as_deref(), Some("画面（a@example.com）"));
        now.actor = Some("operator:a@example.com".into());
        now.origin = Some("api".into());
        assert_eq!(
            now.stopped_by().as_deref(),
            Some("API（a@example.com、運用管理者）")
        );
        now.phase = BotPhase::Running;
        assert_eq!(now.stopped_by(), None);
    }

    #[test]
    fn conditions_show_only_sentences() {
        let mut now = status(BotPhase::Pausing);
        now.conditions = [
            "bot_pause_stop_evidence_timeout",
            "bot_pause_handoff_scope_held: example/a は Deck 全体 と重なる",
            "release_handoff:handoff-0001",
            "cancel_pause",
            "ledger_unreadable",
        ]
        .map(String::from)
        .to_vec();
        let shown = now.condition_texts();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert_eq!(shown[0], "example/a は Deck 全体 と重なる");
        assert!(shown[1].contains("記録を読めない"));
    }

    #[test]
    fn what_stays_yours_is_told_while_stopped_unless_the_screen_cannot_act() {
        for (phase, told) in [
            (BotPhase::Running, false),
            (BotPhase::Pausing, true),
            (BotPhase::Paused, true),
            (BotPhase::Resuming, true),
        ] {
            let mut now = status(phase);
            assert_eq!(now.still_yours().is_some(), told, "{phase:?}");
            now.read_only = Some("トークンがない".into());
            assert_eq!(now.still_yours(), None);
        }
    }

    #[test]
    fn unknown_boots_are_told_only_once_paused() {
        let mut now = status(BotPhase::Paused);
        now.prior_boots = Some(BotPriorBootsView {
            ended: 3,
            unknown: 2,
            detail: String::new(),
        });
        assert!(now.unknown_boots_text().unwrap().contains("2 回分"));
        now.phase = BotPhase::Pausing;
        assert_eq!(now.unknown_boots_text(), None);
    }

    #[test]
    fn a_conflict_is_resent_only_when_nothing_the_person_saw_changed() {
        let seen = status(BotPhase::Running);
        let mut now = seen.clone();
        now.revision += 1;
        let after = |op, now: &BotControlStatus| seen.after_conflict(op, now);
        assert_eq!(after(BotOperation::Pause, &now), BotAfterConflict::Resend);
        // 別の端末が止めて再開した。段階は同じでも世代が違う。
        now.generation += 2;
        assert_eq!(after(BotOperation::Pause, &now), BotAfterConflict::Moved);
        now.generation = seen.generation;
        now.phase = BotPhase::Pausing;
        assert_eq!(after(BotOperation::Pause, &now), BotAfterConflict::Moved);
    }

    #[test]
    fn a_cancel_is_not_resent_when_it_would_hold_more() {
        let mut seen = status(BotPhase::Pausing);
        let mut now = seen.clone();
        now.unresolved = vec![item(None, MANUAL_HOLD, Some(true))];
        let op = BotOperation::CancelPause;
        assert_eq!(seen.after_conflict(op, &now), BotAfterConflict::Widened);
        // Deck 全体と見せたあとに A だけになったのは、減ったほう。
        seen.unresolved = now.unresolved.clone();
        now.unresolved = vec![item(A, LEDGER, Some(true))];
        assert_eq!(seen.after_conflict(op, &now), BotAfterConflict::Resend);
        seen.unresolved = vec![item(B, LEDGER, Some(true))];
        assert_eq!(seen.after_conflict(op, &now), BotAfterConflict::Widened);
        // 妨げない項目は、取り消しても保護を足さない。
        now.unresolved = vec![item(A, LEDGER, Some(false))];
        assert_eq!(seen.after_conflict(op, &now), BotAfterConflict::Resend);
    }

    #[test]
    fn commands_carry_the_revision_and_generation_they_were_built_from() {
        let now = status(BotPhase::Pausing);
        let cancel = now.command(BotOperation::CancelPause, "r".into(), None);
        assert_eq!((cancel.expected_revision, cancel.confirm), (7, true));
        assert_eq!(cancel.stop_generation, Some(4));
        let pause = now.command(BotOperation::Pause, "r".into(), Some("メモ".into()));
        assert_eq!(pause.handoff_mode, Some(BotHandoffMode::Without));
        assert_eq!(pause.note.as_deref(), Some("メモ"));
        assert!(!pause.confirm);
    }

    #[test]
    fn a_release_uses_the_generation_of_the_item_not_of_the_bot() {
        let mut now = status(BotPhase::Running);
        now.unresolved = vec![item(None, MANUAL_HOLD, None)];
        let release = |id| now.release_command(id, "r".into(), "見た".into());
        let command = release("item-1").unwrap();
        assert_eq!(command.stop_generation, Some(3));
        assert_eq!(command.hold_id.as_deref(), Some("item-1"));
        assert!(release("item-2").is_none());
        let confirm = now.confirm_release("item-1").unwrap();
        assert!(confirm.parts[0].lines[0].contains("また動き出します"));
        assert!(confirm.parts[0].lines[1].contains("この PC に残っていれば、Deck は解きません"));
        assert_eq!(now.confirm_release("item-9"), None);
        assert!(
            !item(A, LEDGER, None).remedy().unwrap().contains("release"),
            "台帳の保護は release では解けない"
        );
    }

    /// 別の端末の作業は Deck が確かめずに解くので、確かめるとは言わない。
    #[test]
    fn a_run_on_another_machine_is_never_said_to_be_checked() {
        let mut now = status(BotPhase::Running);
        now.unresolved = vec![item(None, MANUAL_HOLD, None)];
        now.unresolved[0].outside = vec!["far".into(), "far2".into()];
        let hold = &now.unresolved[0];
        assert!(hold.explain().contains("（会話 far、far2）"));
        let lines = &now.confirm_release("item-1").unwrap().parts[0].lines;
        assert!(lines[1].contains("（会話 far、far2）"), "{lines:?}");
        assert!(lines[1].contains("接続先を確かめずに"), "{lines:?}");
        // この PC の分も残っていることがある。
        for code in [
            UNSUPERVISED,
            "bot_pause_prior_boot_unverified",
            "bot_pause_prior_boot_alive",
            "bot_pause_stop_evidence_timeout",
        ] {
            let mut far = item(None, code, Some(true));
            far.outside = vec!["far".into()];
            let text = far.explain();
            assert!(text.contains("待っても停止中になりません"), "{code}");
            assert!(text.contains("停止を取り消し"), "{code}");
            assert!(!text.contains("再起動"), "{code}");
        }
    }

    /// 停止を妨げる理由は、待てばよいのか、何かするのかが分かる、ふだんの言葉で出す。
    #[test]
    fn what_blocks_the_stop_is_told_in_plain_words() {
        let codes = [
            "bot_pause_stop_evidence_timeout",
            "bot_pause_prior_boot_alive",
            "bot_pause_stop_registration_missing",
            "bot_pause_stop_registration_failed",
            "bot_pause_supervision_unsupported",
            "bot_pause_prior_boot_unverified",
            MANUAL_HOLD,
        ];
        for code in codes {
            let mut item = item(None, code, None);
            item.detail = "書き込み能力の失効を証明できない".into();
            assert!(!item.title().starts_with("bot_pause"), "{code}");
            assert!(!item.explain().contains("失効"), "{code}");
        }
        // 書き込みと、知らない理由は、対象が分かるように中身を出す。
        for code in [LEDGER, "bot_pause_later"] {
            let mut item = item(None, code, None);
            item.detail = "PR #7 のラベル".into();
            assert_eq!(item.explain(), "PR #7 のラベル");
        }
        // 利用者の Codex は、どの会話を終わらせるかを、サービスが書いた文のまま出す。
        let codex = item(None, BOT_PAUSE_CODEX_OPEN, None);
        assert!(codex.title().contains("Codex の会話が開いている"));
        assert_eq!(codex.explain(), codex.detail);
        // 取り消したあとに残った分も、保護として解け、解き方はサービスの文になる。
        let held = item(Some("h"), BOT_PAUSE_HOLD_CODEX_OPEN, None);
        let claude = item(Some("h"), MANUAL_HOLD, None);
        assert!(held.is_hold() && held.title() == claude.title());
        assert_eq!(held.remedy().as_ref(), Some(&held.detail));
        assert!(claude.remedy().unwrap().contains("15分ほど"));
    }
}
