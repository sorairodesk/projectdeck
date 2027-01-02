//! 予算に届いたときの振る舞い（#223）。`<data_dir>/budget-policy.json` に決まりを並べておくと、新しく
//! 始める作業セッションの前に、上から順に見て最初に当たった決まりの振る舞いをする。
//!
//! - ファイルがなければ何もしない。読めない・形が違うときも何もせず、journal に1行出す。
//! - 決まりは、範囲（企画か全部。モデルで絞ってもよい）・測るもの（5時間の枠の見込みが上限の目安の
//!   何%か、または直近7日の費用が何ドルか）・振る舞い（`warn`・`downgrade`・`stop`）・下げる順で書く。
//! - 測るものは読むだけ：5時間の枠は稼働状況の `claude_usage`（いまのブロックの `projected_tokens`
//!   と、終わったブロックの最大 `largest_finished_tokens` を上限の目安にする）、費用は費用の台帳
//!   （[`super::costs`]、直近7日）。
//! - 5時間の枠の `stop` は、ブロックの最初の使用から最後の使用までが [`PROJECTION_SETTLE_SECS`] に
//!   満たない間、見込みではなく実際に使った量で見る（#3130。使い始めは速さが大きく出るため）。
//!   `warn` と `downgrade` は、いつも見込みで見る。
//! - 下げるのは新しく始める作業セッションだけ。統括の dot・会話用・動いているセッションは変えない。
//!   起動の要求（と fork の元）で決まったモデルは下げずに知らせるだけ。Track・企画・ハーネス・役割の
//!   既定で決まったものは、下げる順（既定 `opus` → `sonnet`。`haiku` は書いたときだけ）の次へ。
//! - 止めるときは、開始を理由つきで断り、判断待ちを1つ出す（ID は
//!   `budget:<企画>:<決まりの印>:<期間の始まり>`。同じ組がもうあれば重ねない）。選択肢は「止めたまま
//!   にする」（推す）・「今回の1回だけ始める」・「この企画のこの決まりを24時間外す」。答えは
//!   `<data_dir>/budget-overrides.json` に残し、期限が過ぎた「外す」は数えない。
//! - 黙って質を落とさない：`warn`・`downgrade` でも、知らせるだけの判断待ちを決まりと期間ごとに1つ出す
//!   （開いた判断待ちは、ほかと同じく ntfy に1通届き、おやすみモードの夜は朝のまとめに回る）。下げた
//!   起動は journal に「予算の決まり <印> で <元> から <先> へ」と出し、起動の記録に下げる前のモデルを
//!   残す（[`LaunchStamp::budget_downgraded_from`]、#721）。
//!
//! 期間の始まりは、5時間の枠ならいまのブロックの始まり、7日の費用なら今日（UTC）の始まり。全部の企画
//! にかかる決まりでも、判断待ちと「外す」は始めようとした作業の企画ごとにする（企画のない作業は `all`）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::bot_control::fenced;
use super::*;

/// 決まりのファイル（`<data_dir>` の下）。
pub(crate) const POLICY_FILE: &str = "budget-policy.json";
/// 「今回だけ」「24時間外す」の答えを残すファイル（`<data_dir>` の下）。
pub(crate) const OVERRIDES_FILE: &str = "budget-overrides.json";
/// 止めたときの判断待ちの ID の頭。
pub(crate) const BUDGET_PREFIX: &str = "budget:";
/// 知らせるだけの判断待ちの ID の頭（止めたときのものと重ならないように分ける）。
pub(crate) const NOTE_PREFIX: &str = "budget-note:";

/// 企画のない作業の、判断待ちと「外す」の企画の名前（企画の ID には使えない形にする）。
const ALL_PROJECTS: &str = "-all";
/// 決まりに下げる順がないときの順。`haiku` は書いたときだけにする。
const DEFAULT_ORDER: [&str; 2] = ["opus", "sonnet"];
/// 「外す」の長さと、「今回だけ」を使わずに置いておける長さ（24時間）。
const SKIP_SECS: i64 = 24 * 60 * 60;
/// 7日の費用を数える長さ（台帳の既定と同じ）。
const DAY_SECS: i64 = 24 * 60 * 60;
/// 5時間の枠の見込みを `stop` に使い始めるまでの、ブロックの最初の使用から最後の使用までの長さ（30分）。
/// 見込みは「使った量 ×（1 + 残り時間 ÷ この長さ）」なので、短いほど大きく振れる。30分なら、残りが
/// 長くても使った量の10倍までに収まる。
const PROJECTION_SETTLE_SECS: i64 = 30 * 60;

/// 推す選択肢：止めたままにする。
const KEEP_OPTION: &str = "止めたままにする";
/// 今回の1回だけ始める。
const ONCE_OPTION: &str = "今回の1回だけ始める";
/// この企画のこの決まりを24時間外す。
const SKIP_OPTION: &str = "この企画のこの決まりを24時間外す";

/// 振る舞い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    /// 知らせるだけ。
    Warn,
    /// 新しい作業セッションのモデルを、下げる順の次へ。
    Downgrade,
    /// 新しい作業セッションを始めない。
    Stop,
}

/// 決まり1つ（ファイルの書き方）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    five_hour_percent: Option<u32>,
    #[serde(default)]
    week_cost_usd: Option<f64>,
    action: Action,
    #[serde(default)]
    downgrade_order: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    rules: Vec<RawRule>,
}

/// 測るもの。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Measure {
    /// 5時間の枠の見込みが、上限の目安の何%以上か。
    FiveHourPercent(u32),
    /// 直近7日の費用が何ドル以上か（100万分の1ドル）。
    WeekCost(i64),
}

/// 確かめた決まり1つ。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rule {
    /// 決まりの印（企画の ID と同じ形：英数字と `-`・`_`・`.`、頭は英数字か `_`）。
    pub id: String,
    /// 省くと全部の企画。
    pub project: Option<ProjectId>,
    /// 省くとどのモデルでも。書いたときは、決まったモデルの名前にこの文字が入るもの（大文字小文字は
    /// 見ない）。
    pub model: Option<String>,
    pub measure: Measure,
    pub action: Action,
    /// 下げる順（2つ以上）。
    pub order: Vec<String>,
}

/// 決まりの印と企画の名前に使ってよい形か（判断待ちの ID と URL の道のりにそのまま置く）。企画の ID と
/// 同じ決まり（`:` と `/` を含まず、頭が `-` でない）。
fn plain_name(text: &str) -> bool {
    deck_api::is_plain_id(text)
}

/// ファイルの中身を読んで確かめる。どこか1つでもおかしければ、全体を使わない（理由を返す）。
pub(crate) fn parse_policy(text: &str) -> Result<Vec<Rule>, String> {
    let raw: RawPolicy = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut rules = Vec::new();
    for (index, rule) in raw.rules.into_iter().enumerate() {
        let at = index + 1;
        if !plain_name(&rule.id) {
            return Err(format!(
                "{at} 番目の決まりの id は英数字と - _ . だけにする（頭は英数字か _）"
            ));
        }
        if rules.iter().any(|r: &Rule| r.id == rule.id) {
            return Err(format!("決まりの id {} が重なっている", rule.id));
        }
        if let Some(project) = &rule.project
            && !plain_name(project)
        {
            return Err(format!("決まり {} の project の形が違う", rule.id));
        }
        if rule.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
            return Err(format!("決まり {} の model が空", rule.id));
        }
        let measure = match (rule.five_hour_percent, rule.week_cost_usd) {
            (Some(percent), None) if (1..=1000).contains(&percent) => {
                Measure::FiveHourPercent(percent)
            }
            (None, Some(usd)) if usd.is_finite() && usd > 0.0 => {
                Measure::WeekCost(super::costs::micro_usd(usd))
            }
            (Some(_), None) => {
                return Err(format!(
                    "決まり {} の five_hour_percent は 1〜1000 にする",
                    rule.id
                ));
            }
            (None, Some(_)) => {
                return Err(format!(
                    "決まり {} の week_cost_usd は 0 より大きくする",
                    rule.id
                ));
            }
            _ => {
                return Err(format!(
                    "決まり {} には five_hour_percent か week_cost_usd のどちらか1つを書く",
                    rule.id
                ));
            }
        };
        let order = match rule.downgrade_order {
            None => DEFAULT_ORDER.iter().map(|m| (*m).to_string()).collect(),
            Some(order) if order.len() >= 2 && order.iter().all(|m| !m.trim().is_empty()) => order,
            Some(_) => {
                return Err(format!(
                    "決まり {} の downgrade_order は空でないモデルを2つ以上並べる",
                    rule.id
                ));
            }
        };
        rules.push(Rule {
            id: rule.id,
            project: rule.project.map(ProjectId),
            model: rule.model,
            measure,
            action: rule.action,
            order,
        });
    }
    Ok(rules)
}

/// `dir` の決まりを読む。ファイルがなければ `Ok(None)`。
pub(crate) fn read_policy(dir: &Path) -> Result<Option<Vec<Rule>>, String> {
    let path = dir.join(POLICY_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => parse_policy(&text).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// モデルの名前に、決まりに書いた文字が入るか（大文字小文字は見ない）。
fn model_matches(model: &str, family: &str) -> bool {
    model
        .to_ascii_lowercase()
        .contains(&family.trim().to_ascii_lowercase())
}

/// 下げる順の次。今のモデルが順にないか、もう最後なら `None`。
pub(crate) fn next_model(order: &[String], model: &str) -> Option<String> {
    let at = order
        .iter()
        .position(|family| model_matches(model, family))?;
    order.get(at + 1).cloned()
}

/// 「外す」1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Skip {
    project: String,
    rule: String,
    until: Timestamp,
}

/// 「今回だけ」1つ。次の1回の開始で使い切る。答えてから24時間使わなければ捨てる（何日も後に同じ決まり
/// に届いたとき、黙って通さない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Once {
    project: String,
    rule: String,
    until: Timestamp,
}

/// `budget-overrides.json` の中身。
#[derive(Debug, Default, Serialize, Deserialize)]
struct Overrides {
    #[serde(default)]
    skips: Vec<Skip>,
    #[serde(default)]
    once: Vec<Once>,
}

impl Overrides {
    fn read(dir: &Path) -> Self {
        let path = dir.join(OVERRIDES_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                Self::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                Self::default()
            }
        }
    }

    /// 期限の過ぎた「外す」と「今回だけ」を捨てて書く。
    fn write(mut self, dir: &Path, now: Timestamp) {
        self.skips.retain(|skip| skip.until > now);
        self.once.retain(|once| once.until > now);
        let path = dir.join(OVERRIDES_FILE);
        let result = serde_json::to_string_pretty(&self)
            .map_err(io::Error::other)
            .and_then(|text| {
                fs::create_dir_all(dir)?;
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, &path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    fn skipped(&self, project: &str, rule: &str, now: Timestamp) -> bool {
        self.skips
            .iter()
            .any(|skip| skip.project == project && skip.rule == rule && skip.until > now)
    }

    fn has_once(&self, project: &str, rule: &str, now: Timestamp) -> bool {
        self.once
            .iter()
            .any(|once| once.project == project && once.rule == rule && once.until > now)
    }
}

/// 当たった決まりと、測った値。
struct Hit<'a> {
    rule: &'a Rule,
    /// 期間の始まり。
    period: Timestamp,
    /// 測った値の説明（「5時間の枠の見込みが上限の目安の 92%（決まりは 80%）」）。
    reading: String,
}

/// 止めたときの判断待ちの ID。
fn ask_id(project: &str, rule: &str, period: Timestamp) -> AttentionId {
    AttentionId(format!(
        "{BUDGET_PREFIX}{project}:{rule}:{:x}",
        period.unix_secs()
    ))
}

/// 知らせるだけの判断待ちの ID の頭（期間の前まで、`:` で終わる）。
fn note_head(project: &str, rule: &str) -> String {
    format!("{NOTE_PREFIX}{project}:{rule}:")
}

/// 知らせるだけの判断待ちの ID。
fn note_id(project: &str, rule: &str, period: Timestamp) -> AttentionId {
    AttentionId(format!(
        "{}{:x}",
        note_head(project, rule),
        period.unix_secs()
    ))
}

/// 止めたときの判断待ち（答えを受け取るもの）か。
pub(crate) fn is_budget_ask(id: &AttentionId) -> bool {
    id.0.starts_with(BUDGET_PREFIX)
}

/// 判断待ちの ID から企画と決まりの印を取り出す。
fn ask_parts(id: &AttentionId) -> Option<(&str, &str)> {
    let rest = id.0.strip_prefix(BUDGET_PREFIX)?;
    let mut parts = rest.rsplitn(3, ':');
    let _period = parts.next()?;
    let rule = parts.next()?;
    let project = parts.next()?;
    Some((project, rule))
}

/// 予算で開始を断ったときの理由の頭。自動の開始はこれで見分け、結果を残さずに次の回にもう一度見る。
const REFUSAL_HEAD: &str = "予算の決まりに届いたので、新しい作業セッションを始めない：";

/// 予算の決まりで開始を断ったときの理由か。
pub(crate) fn is_budget_refusal(message: &str) -> bool {
    message.starts_with(REFUSAL_HEAD)
}

/// 100万分の1ドルを「$12.30」にする。
fn usd(micro: i64) -> String {
    let cents = (micro.max(0) + 5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// いまのブロックの、上限の目安（終わったブロックの最大）に対する割合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FiveHour {
    /// いまのブロックの始まり。
    started_at: Timestamp,
    /// 実際に使った量の割合（%）。
    used: i64,
    /// 見込みの割合（%）。見込みを出せないときは `None`。
    projected: Option<i64>,
    /// 見込みを `stop` に使えるだけの時間（[`PROJECTION_SETTLE_SECS`]）がたったか。
    settled: bool,
}

/// 決まりの振る舞いが見る値。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FiveHourValue {
    percent: i64,
    /// 見込みの値か（`false` なら実際に使った量）。
    projected: bool,
}

impl FiveHour {
    /// `action` の決まりが比べる値。`stop` は、見込みが落ち着くまで実際に使った量を見る。`warn` と
    /// `downgrade` は見込みだけを見る（見込みがなければ当てない）。
    pub(crate) fn value_for(self, action: Action) -> Option<FiveHourValue> {
        if action == Action::Stop && !self.settled {
            return Some(FiveHourValue {
                percent: self.used,
                projected: false,
            });
        }
        self.projected.map(|percent| FiveHourValue {
            percent,
            projected: true,
        })
    }
}

/// 5時間の枠を割合にする。いまのブロックと終わったブロックの最大がそろっていなければ `None`。
pub(crate) fn five_hour(usage: &ClaudeUsage) -> Option<FiveHour> {
    let current = usage.current.as_ref()?;
    let limit = usage.largest_finished_tokens.filter(|limit| *limit > 0)?;
    let percent = |tokens: i64| tokens.saturating_mul(100) / limit;
    let span = current.last_used_at.unix_secs() - current.first_used_at.unix_secs();
    Some(FiveHour {
        started_at: current.started_at,
        used: percent(current.tokens.total()),
        projected: current.projected_tokens.map(percent),
        settled: span >= PROJECTION_SETTLE_SECS,
    })
}

/// 使う「今回だけ」。起動が済んでから [`Service::use_budget_once`] で消す。
pub(super) struct OnceUse {
    dir: PathBuf,
    project: String,
    rule: String,
}

/// 開始の前に決めたこと。
pub(super) enum Gate {
    /// このモデルで始める。`lowered_from` は、下げたときの下げる前のモデル（起動の記録に残す、#721）。
    /// `once` があれば、始められたら使い切る。
    Start {
        model: String,
        lowered_from: Option<String>,
        once: Option<OnceUse>,
    },
    /// 始めない（断る理由）。
    Refuse(String),
}

impl Gate {
    fn start(model: String) -> Self {
        Self::Start {
            model,
            lowered_from: None,
            once: None,
        }
    }
}

impl Service {
    /// 予算の決まりと答えを置くフォルダ（失敗の記録と同じデータの置き場）。記録を持たないときは見ない。
    fn budget_dir(&self) -> Option<PathBuf> {
        let incidents = lock(&self.incidents);
        Some(incidents.file()?.parent()?.to_path_buf())
    }

    /// 新しく始める作業セッションの前に、予算の決まりを見る（決まりはモジュールの説明）。`model` と
    /// `source` は決まったモデルと、それを決めた層、`by` は始める側。bot が始めるときに bot が停止していれば、
    /// 判断待ちを出さずに断る。`runtime` のロックを持ったまま、`inner` を持たずに呼ぶ。作業フォルダを用意する
    /// 前に呼ぶ（止めるときに用意しない）。`limited` は、下げたあとのモデルで枠切れかを見て断るもの。断るなら、
    /// 知らせと判断待ちを出さない（#484）。
    pub(super) fn budget_gate(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        model: String,
        source: ModelSource,
        by: StartedBy,
        limited: &dyn Fn(&str) -> Result<(), ApiError>,
    ) -> Result<Gate, ApiError> {
        let as_asked = |model: String| {
            limited(&model)?;
            Ok(Gate::start(model))
        };
        if role != SessionRole::Work {
            return as_asked(model);
        }
        let Some(dir) = self.budget_dir() else {
            return as_asked(model);
        };
        let rules = match read_policy(&dir) {
            Ok(Some(rules)) => rules,
            Ok(None) => return as_asked(model),
            Err(reason) => {
                eprintln!(
                    "deck-service: 予算の決まり {} を読めないので使わない: {reason}",
                    dir.join(POLICY_FILE).display()
                );
                return as_asked(model);
            }
        };
        let state = lock(&self.inner).store.state()?;
        let project = targets
            .first()
            .and_then(|target| project_of(target, &state.tracks))
            .cloned();
        let project_name = project
            .as_ref()
            .map_or(ALL_PROJECTS, |project| project.0.as_str())
            .to_string();
        let now = self.clock.now();
        let overrides = Overrides::read(&dir);
        let scope = Scope {
            project: project.as_ref(),
            project_name: &project_name,
            model: &model,
            overrides: &overrides,
            now,
        };
        let Some(hit) = self.first_hit(&rules, &scope, &state) else {
            return as_asked(model);
        };
        let rule = hit.rule;
        // 起動の要求（と fork の元）で決まったモデルは下げない。
        let fixed = matches!(source, ModelSource::Request | ModelSource::Parent);
        let next = (matches!(rule.action, Action::Downgrade) && !fixed)
            .then(|| next_model(&rule.order, &model))
            .flatten();
        limited(next.as_deref().unwrap_or(&model))?;
        match rule.action {
            Action::Warn => {
                self.open_budget_note(&project_name, &hit, by, now)?;
                Ok(Gate::start(model))
            }
            Action::Downgrade => {
                self.open_budget_note(&project_name, &hit, by, now)?;
                match next {
                    Some(next) => {
                        eprintln!(
                            "deck-service: 予算の決まり {} で {model} から {next} へ（企画 {project_name}）",
                            rule.id
                        );
                        Ok(Gate::Start {
                            model: next,
                            lowered_from: Some(model),
                            once: None,
                        })
                    }
                    None => {
                        eprintln!(
                            "deck-service: 予算の決まり {} に届いたが、{model} は{}ので下げない（企画 {project_name}）",
                            rule.id,
                            if fixed {
                                "始めるときの要求か fork の元で決まった"
                            } else {
                                "下げる順の最後か順にない"
                            }
                        );
                        Ok(Gate::start(model))
                    }
                }
            }
            Action::Stop if overrides.has_once(&project_name, &rule.id, now) => {
                eprintln!(
                    "deck-service: 予算の決まり {} に届いているが、「今回だけ」の答えで1回始める（企画 {project_name}）",
                    rule.id
                );
                Ok(Gate::Start {
                    model,
                    lowered_from: None,
                    once: Some(OnceUse {
                        dir,
                        project: project_name,
                        rule: rule.id.clone(),
                    }),
                })
            }
            Action::Stop => {
                let id = ask_id(&project_name, &rule.id, hit.period);
                self.open_budget_stop(&id, &project_name, &hit, by, now)?;
                Ok(Gate::Refuse(format!(
                    "{REFUSAL_HEAD}{}（{}）。判断待ちで「今回の1回だけ始める」か「24時間外す」を\
                     選ぶと始められる",
                    rule.id, hit.reading
                )))
            }
        }
    }

    /// `project` の `model` の仕事が、予算の決まりの `stop` に当たっているなら、測った値の説明。見るだけで、
    /// 判断待ちは出さない（予定で統括の dot を起こす前に見る。#843）。先に当たるのがほかの振る舞いなら止めない。
    pub(super) fn budget_stop(
        &self,
        project: &ProjectId,
        model: &str,
    ) -> Result<Option<String>, StoreError> {
        let Some(dir) = self.budget_dir() else {
            return Ok(None);
        };
        // 読めない決まりは使わない（journal には、作業を始めるときの確かめが出す）。
        let Ok(Some(rules)) = read_policy(&dir) else {
            return Ok(None);
        };
        let state = lock(&self.inner).store.state()?;
        let scope = Scope {
            project: Some(project),
            project_name: &project.0,
            model,
            overrides: &Overrides::read(&dir),
            now: self.clock.now(),
        };
        let hit = self.first_hit(&rules, &scope, &state);
        Ok(hit
            .filter(|hit| hit.rule.action == Action::Stop)
            .map(|hit| hit.reading))
    }

    /// 起動が済んだので、使った「今回だけ」を消す。
    pub(super) fn use_budget_once(&self, once: OnceUse) {
        let now = self.clock.now();
        let mut overrides = Overrides::read(&once.dir);
        if let Some(at) = overrides
            .once
            .iter()
            .position(|o| o.project == once.project && o.rule == once.rule)
        {
            overrides.once.remove(at);
            overrides.write(&once.dir, now);
        }
    }

    /// 上から順に見て、最初に当たった決まり。「外す」答えのある決まりは飛ばす。測れないものは当たらない。
    fn first_hit<'a>(
        &self,
        rules: &'a [Rule],
        scope: &Scope<'_>,
        state: &StoredState,
    ) -> Option<Hit<'a>> {
        // 測るのは要るときに1回だけ。
        let mut five_hour: Option<Option<FiveHour>> = None;
        let mut week: Option<Option<CostLedger>> = None;
        for rule in rules.iter().filter(|rule| scope.covers(rule)) {
            match rule.measure {
                Measure::FiveHourPercent(limit) => {
                    let reading = *five_hour.get_or_insert_with(|| self.five_hour_reading(state));
                    if let Some(reading) = reading
                        && let Some(value) = reading.value_for(rule.action)
                        && value.percent >= i64::from(limit)
                    {
                        let what = if value.projected {
                            "見込み"
                        } else {
                            "使った量"
                        };
                        return Some(Hit {
                            rule,
                            period: reading.started_at,
                            reading: format!(
                                "5時間の枠の{what}が上限の目安の {}%（決まりは {limit}%）",
                                value.percent
                            ),
                        });
                    }
                }
                Measure::WeekCost(limit) => {
                    let ledger = week.get_or_insert_with(|| {
                        self.cost_ledger(CostLedgerQuery {
                            since: None,
                            until: None,
                        })
                        .map_err(|error| {
                            eprintln!(
                                "deck-service: 予算の決まりで費用の台帳を数えられない: {}",
                                error.message
                            );
                        })
                        .ok()
                    });
                    let Some(ledger) = ledger else {
                        continue;
                    };
                    let spent = match &rule.project {
                        None => ledger.total.cost_micro_usd,
                        Some(project) => ledger
                            .by_project
                            .iter()
                            .filter(|row| row.project.as_ref() == Some(project))
                            .map(|row| row.tally.cost_micro_usd)
                            .sum(),
                    };
                    if spent >= limit {
                        let now = scope.now;
                        let day = now.unix_secs().div_euclid(DAY_SECS) * DAY_SECS;
                        let period = Timestamp::from_unix_secs(day).unwrap_or(now);
                        let whose = if rule.project.is_some() {
                            "この企画の"
                        } else {
                            "全部の企画の"
                        };
                        return Some(Hit {
                            rule,
                            period,
                            reading: format!(
                                "{whose}直近7日の費用が {}（決まりは {}、API の単価に直した目安）",
                                usd(spent),
                                usd(limit)
                            ),
                        });
                    }
                }
            }
        }
        None
    }

    /// 5時間の枠を読む（CPU やプロセスは測らない）。稼働状況を測るものを決めていなければ読まない。
    fn five_hour_reading(&self, state: &StoredState) -> Option<FiveHour> {
        let monitor = self.host_monitor.get()?;
        let host = self.devices.service_host().clone();
        let sessions =
            crate::host_status::SessionInfo::collect(&state.sessions, &state.bindings, &host);
        monitor
            .claude_usage(self.clock.now(), &sessions)
            .as_ref()
            .and_then(five_hour)
    }

    /// その ID の判断待ちがもうあるか（開いていても閉じていても）。
    fn budget_item_exists(&self, id: &AttentionId) -> bool {
        lock(&self.inner).store.attention(id).is_ok()
    }

    /// 知らせるだけの判断待ちを、決まりと期間ごとに1つ出す。同じ企画と決まりの前の期間のものが開いて
    /// いれば、失効させて差し替える。文面は、この期間に始める作業すべてに当てはまる書き方にする（最初の
    /// 1回の結果だけを伝えない）。
    fn open_budget_note(
        &self,
        project: &str,
        hit: &Hit<'_>,
        by: StartedBy,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let rule = hit.rule;
        let id = note_id(project, &rule.id, hit.period);
        if self.budget_item_exists(&id) {
            return Ok(());
        }
        let what = match rule.action {
            Action::Warn => {
                "新しく始める作業セッションは、そのまま始めます（知らせるだけ）。".to_string()
            }
            _ => format!(
                "この期間、新しく始める作業セッションのモデルは、下げる順（{}）で1つ下げて始めます。\
                 始めるときの要求で選んだモデルと fork の元のモデルは下げません。",
                rule.order.join(" → ")
            ),
        };
        let ask = format!(
            "予算の決まり {}（企画 {project}）に届きました：{}。{what}動いているセッションと統括の dot は\
             そのままです。この期間のあいだ、同じ決まりではもう知らせません。決まりを変えるときは \
             {POLICY_FILE} を直します。",
            rule.id, hit.reading
        );
        let head = note_head(project, &rule.id);
        let mut inner = lock(&self.inner);
        if !self.may_ask_for(by) {
            return Err(fenced());
        }
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|item| item.id.0.starts_with(&head))
            .map(|item| item.id)
            .collect();
        let mut events: Vec<DeckEvent> = open
            .iter()
            .map(|id| attention_timeout::superseded(id, now))
            .collect();
        let mut item = budget_item(id, AttentionKind::Blocked, ask, Vec::new(), None, now);
        item.replaces = open.last().cloned();
        events.push(DeckEvent::AttentionOpened(item));
        self.record_all(&mut inner, now, events)?;
        Ok(())
    }

    /// 止めたときの判断待ちを、決まりと期間ごとに1つ出す。
    fn open_budget_stop(
        &self,
        id: &AttentionId,
        project: &str,
        hit: &Hit<'_>,
        by: StartedBy,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        if self.budget_item_exists(id) {
            return Ok(());
        }
        let ask = format!(
            "予算の決まり {}（企画 {project}）に届いたので、新しい作業セッションを始めずに止めています\
             （{}）。動いているセッションと統括の dot はそのままです。「今回の1回だけ始める」は、次に\
             始める1回だけ通します（24時間のうちに使わなければ消えます）。「24時間外す」は、この企画で\
             この決まりを24時間見ません。",
            hit.rule.id, hit.reading
        );
        let options = vec![KEEP_OPTION.into(), ONCE_OPTION.into(), SKIP_OPTION.into()];
        let item = budget_item(
            id.clone(),
            AttentionKind::Decision,
            ask,
            options,
            Some(0),
            now,
        );
        let mut inner = lock(&self.inner);
        if !self.may_ask_for(by) {
            return Err(fenced());
        }
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
        eprintln!(
            "deck-service: 予算の決まり {} で作業セッションの開始を止めて聞いた（{}）",
            hit.rule.id, id.0
        );
        Ok(())
    }

    /// 止めたときの判断待ちへの答え。「今回だけ」と「24時間外す」を `budget-overrides.json` に残す。
    /// 「止めたまま」と取り下げは閉じるだけ。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn deliver_budget_answer(&self, item: &AttentionItem) {
        let Some(AttentionAnswer::Choice(choice)) = &item.answer else {
            return;
        };
        let Some((project, rule)) = ask_parts(&item.id) else {
            return;
        };
        let Some(dir) = self.budget_dir() else {
            return;
        };
        let now = self.clock.now();
        let Some(until) = Timestamp::from_unix_secs(now.unix_secs() + SKIP_SECS) else {
            return;
        };
        let mut overrides = Overrides::read(&dir);
        match choice.indexes.as_slice() {
            [1] => {
                overrides
                    .once
                    .retain(|once| !(once.project == project && once.rule == rule));
                overrides.once.push(Once {
                    project: project.into(),
                    rule: rule.into(),
                    until,
                });
            }
            [2] => {
                overrides
                    .skips
                    .retain(|skip| !(skip.project == project && skip.rule == rule));
                overrides.skips.push(Skip {
                    project: project.into(),
                    rule: rule.into(),
                    until,
                });
            }
            _ => return,
        }
        overrides.write(&dir, now);
        eprintln!(
            "deck-service: 予算の決まり {rule}（企画 {project}）への答えを残した（{}）",
            item.id.0
        );
    }
}

/// 決まりを当てるかを決める、始めようとしている作業の範囲。
struct Scope<'a> {
    project: Option<&'a ProjectId>,
    project_name: &'a str,
    model: &'a str,
    overrides: &'a Overrides,
    now: Timestamp,
}

impl Scope<'_> {
    /// 決まりの範囲に入り、「外す」答えもないか。
    fn covers(&self, rule: &Rule) -> bool {
        rule.project
            .as_ref()
            .is_none_or(|p| Some(p) == self.project)
            && rule
                .model
                .as_deref()
                .is_none_or(|family| model_matches(self.model, family))
            && !self
                .overrides
                .skipped(self.project_name, &rule.id, self.now)
    }
}

/// 予算の判断待ち。期限はなく、答えるか取り下げるまで待つ。
fn budget_item(
    id: AttentionId,
    kind: AttentionKind,
    ask: String,
    options: Vec<String>,
    recommended: Option<u32>,
    now: Timestamp,
) -> AttentionItem {
    let stop = !options.is_empty();
    AttentionItem {
        id,
        kind,
        status: AttentionStatus::Open,
        ask,
        options,
        multi_select: false,
        recommended,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk: stop.then_some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: stop.then(|| ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some(format!("{OVERRIDES_FILE} から、その企画と決まりの行を消す")),
            until: None,
        }),
        display: None,
        suggestion: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn reads_rules_in_order_with_the_default_downgrade_order() {
        let rules = parse_policy(
            r#"{"rules":[
                {"id":"five-80","five_hour_percent":80,"action":"downgrade"},
                {"id":"deck-week","project":"deck","model":"opus","week_cost_usd":50,"action":"stop",
                 "downgrade_order":["opus","sonnet","haiku"]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].measure, Measure::FiveHourPercent(80));
        assert_eq!(rules[0].order, ["opus", "sonnet"]);
        assert_eq!(rules[0].project, None);
        assert_eq!(rules[1].measure, Measure::WeekCost(50_000_000));
        assert_eq!(rules[1].project, Some(ProjectId("deck".into())));
        assert_eq!(rules[1].action, Action::Stop);
        assert_eq!(rules[1].order, ["opus", "sonnet", "haiku"]);
    }

    #[test]
    fn refuses_files_with_any_wrong_shape() {
        let bad = [
            "not json",
            r#"{"rules":[{"id":"a","action":"warn"}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":80,"week_cost_usd":5,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":0,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"a","week_cost_usd":-1,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"a:b","five_hour_percent":80,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"-a","five_hour_percent":80,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"a","project":"x/y","five_hour_percent":80,"action":"warn"}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":80,"action":"pause"}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":80,"action":"warn","extra":1}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":80,"action":"warn","downgrade_order":["opus"]}]}"#,
            r#"{"rules":[{"id":"a","five_hour_percent":80,"action":"warn"},{"id":"a","five_hour_percent":90,"action":"stop"}]}"#,
        ];
        for text in bad {
            assert!(parse_policy(text).is_err(), "{text}");
        }
    }

    #[test]
    fn downgrades_one_step_and_haiku_only_when_written() {
        let default: Vec<String> = DEFAULT_ORDER.iter().map(|m| (*m).to_string()).collect();
        assert_eq!(next_model(&default, "opus").as_deref(), Some("sonnet"));
        assert_eq!(
            next_model(&default, "claude-opus-4-5").as_deref(),
            Some("sonnet")
        );
        assert_eq!(next_model(&default, "sonnet"), None);
        assert_eq!(next_model(&default, "gpt-5"), None);
        let written: Vec<String> = ["opus", "sonnet", "haiku"]
            .iter()
            .map(|m| (*m).to_string())
            .collect();
        assert_eq!(next_model(&written, "Sonnet").as_deref(), Some("haiku"));
    }

    #[test]
    fn ask_ids_carry_project_rule_and_period() {
        let id = ask_id("deck", "five-80", at(0x10));
        assert_eq!(id.0, "budget:deck:five-80:10");
        assert!(is_budget_ask(&id));
        assert_eq!(ask_parts(&id), Some(("deck", "five-80")));
        let note = note_id("deck", "five-80", at(0x10));
        assert_eq!(note.0, "budget-note:deck:five-80:10");
        assert!(!is_budget_ask(&note));
        assert!(!plain_name(ALL_PROJECTS), "企画の ID と重ならない");
    }

    fn block(span: i64, tokens: i64, projected: Option<i64>) -> ClaudeUsageBlock {
        ClaudeUsageBlock {
            started_at: at(3_600),
            ends_at: at(3_600 * 6),
            first_used_at: at(3_600),
            last_used_at: at(3_600 + span),
            tokens: ClaudeTokens {
                input: tokens,
                ..ClaudeTokens::default()
            },
            requests: 2,
            models: Vec::new(),
            tokens_per_minute: None,
            projected_tokens: projected,
            cost_micro_usd: 0,
            projected_cost_micro_usd: None,
            unpriced_requests: 0,
            breakdown: None,
        }
    }

    fn usage(current: Option<ClaudeUsageBlock>, largest: Option<i64>) -> ClaudeUsage {
        ClaudeUsage {
            counted_since: at(0),
            current,
            finished: Vec::new(),
            largest_finished_tokens: largest,
            range: ClaudeUsageBreakdown::default(),
        }
    }

    #[test]
    fn five_hour_needs_a_current_and_a_finished_block() {
        assert_eq!(
            five_hour(&usage(Some(block(1_800, 1, Some(9))), None)),
            None
        );
        assert_eq!(five_hour(&usage(None, Some(1_000))), None);
    }

    #[test]
    fn stop_ignores_the_projection_until_thirty_minutes_of_use() {
        let value = |span, projected, action| {
            five_hour(&usage(Some(block(span, 100, projected)), Some(1_000)))
                .unwrap()
                .value_for(action)
                .map(|value| (value.percent, value.projected))
        };
        assert_eq!(value(1_799, Some(920), Action::Stop), Some((10, false)));
        assert_eq!(value(1_800, Some(920), Action::Stop), Some((92, true)));
        assert_eq!(value(0, None, Action::Stop), Some((10, false)));
        for action in [Action::Warn, Action::Downgrade] {
            assert_eq!(value(60, Some(920), action), Some((92, true)));
            assert_eq!(value(0, None, action), None);
        }
    }

    #[test]
    fn expired_skips_do_not_count_and_are_dropped_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let overrides = Overrides {
            skips: vec![
                Skip {
                    project: "p".into(),
                    rule: "a".into(),
                    until: at(100),
                },
                Skip {
                    project: "p".into(),
                    rule: "b".into(),
                    until: at(300),
                },
            ],
            once: vec![Once {
                project: "p".into(),
                rule: "a".into(),
                until: at(150),
            }],
        };
        assert!(!overrides.has_once("p", "a", at(200)));
        assert!(!overrides.skipped("p", "a", at(200)));
        assert!(overrides.skipped("p", "b", at(200)));
        overrides.write(dir.path(), at(200));
        let read = Overrides::read(dir.path());
        assert_eq!(read.skips.len(), 1);
        assert_eq!(read.skips[0].rule, "b");
        assert!(read.once.is_empty());
    }

    /// 始めようとしている間に bot が停止したら、bot の分は判断待ちを開かずに断る。利用者の分は開く（#877）。
    #[test]
    fn a_paused_bot_opens_no_budget_asks_but_the_user_still_does() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let rule = |action| Rule {
            id: "week".into(),
            project: None,
            model: None,
            measure: Measure::WeekCost(1),
            action,
            order: vec!["opus".into(), "sonnet".into()],
        };
        let (stop, warn) = (rule(Action::Stop), rule(Action::Warn));
        let hit = |rule| Hit {
            rule,
            period: at(0),
            reading: "届いた".into(),
        };
        let ask = |by| {
            let id = ask_id("p", "week", at(0));
            [
                service.open_budget_stop(&id, "p", &hit(&stop), by, at(1)),
                service.open_budget_note("p", &hit(&warn), by, at(1)),
            ]
        };
        let open = || lock(&service.inner).store.state().unwrap().open_attention;
        service.bot_test_pause_now();
        for refused in ask(StartedBy::Bot) {
            let message = refused.unwrap_err().message;
            assert!(message.starts_with("bot_pause_fenced"), "{message}");
        }
        assert!(open().is_empty());
        for asked in ask(StartedBy::Manual) {
            asked.unwrap();
        }
        assert_eq!(open().len(), 2);
    }
}
