//! 注意予算と生成側の背圧（#272、設計 v2.7）の、状態遷移の純関数。入出力を持たない。
//!
//! - [`apply_put`]：新 PUT の本文を、保存済みの状態と実効旧上限に当てて、候補の状態を作る（§2.3・§4.1 の
//!   ①〜⑤）。どれかに失敗すれば `Err`（HTTP の 422 `invalid_pressure_policy`）で、呼ぶ側は何も保存しない。
//! - [`apply_legacy_change`]：旧 POST で実効旧上限が変わったときの互換処理（§4.1）。
//! - [`next_since`]：段の入り・維持・解除（発火値以上で入り、解除値以下で解除、その間は直前の状態）。
//! - [`decide`]：任意生成の入場の判定（L1・L2・L3 の止めるものと、L2 の P3／P4 固定）。

use deck_api::{
    GeneratorKind, Mode, Patch, PressureRecord, Priority, ReleaseSource, SetPressurePolicyRequest,
    Stage, StageConfig, Timestamp,
};

/// 参考警告・enforce の既定の解除値 `max(0, trigger - 2)`。
pub(super) fn default_release(trigger: u32) -> u32 {
    trigger.saturating_sub(2)
}

/// 解除値の単段の範囲。`trigger >= 2` は `0..=trigger-2`、発火値1は 0 のみ。
fn release_in_range(trigger: u32, release: u32) -> bool {
    if trigger <= 1 {
        release == 0
    } else {
        release <= trigger - 2
    }
}

fn explicit(release: u32) -> (Option<u32>, Option<ReleaseSource>) {
    (Some(release), Some(ReleaseSource::Explicit))
}

fn apply_release(stage: &mut StageConfig, release: Patch<u32>) {
    match release {
        Patch::Absent => {}
        Patch::Null => {
            stage.release = None;
            stage.source = None;
        }
        Patch::Value(value) => (stage.release, stage.source) = explicit(value),
    }
}

/// 1つのL1・L2への入力を当てる。無効印付きの段の表は §4.1（発火欄 × 解除欄の6通り）。
fn patch_stage(
    name: &str,
    stage: &mut Option<StageConfig>,
    blocked: &mut bool,
    trigger: Patch<u32>,
    release: Patch<u32>,
    confirmed: bool,
) -> Result<(), String> {
    if stage.is_some() && *blocked {
        // 無効印付きの段は下書きとして編集できない。保持・削除・復帰のどれかだけ。
        return match (trigger, release) {
            (Patch::Absent, Patch::Absent) => Ok(()),
            (Patch::Null, Patch::Absent) => {
                *stage = None;
                *blocked = false;
                Ok(())
            }
            (Patch::Null, _) => Err(format!(
                "{name}: 削除する段に解除欄は送れない（明示 null も不可）"
            )),
            (Patch::Value(value), release) if release.is_present() => {
                if !confirmed {
                    return Err(format!(
                        "{name}: 無効段の復帰には、現在の実効旧上限と一致する confirmed_hold_limit の明示が必要"
                    ));
                }
                let mut restored = StageConfig {
                    trigger: value,
                    release: None,
                    source: None,
                };
                apply_release(&mut restored, release);
                *stage = Some(restored);
                *blocked = false;
                Ok(())
            }
            _ => Err(format!(
                "{name}: 無効段の復帰には発火値と解除欄（数値または明示 null）の両方を明示する"
            )),
        };
    }
    match (*stage, trigger) {
        (Some(mut current), trigger) => {
            match trigger {
                Patch::Absent => apply_release(&mut current, release),
                Patch::Null => {
                    if release.is_present() {
                        return Err(format!(
                            "{name}: 削除する段に解除欄は送れない（明示 null も不可）"
                        ));
                    }
                    *stage = None;
                    return Ok(());
                }
                Patch::Value(value) => {
                    let changed = value != current.trigger;
                    if changed && current.release.is_some() && release.is_absent() {
                        return Err(format!(
                            "{name}: 保存済みの解除値がある段の発火値を変えるときは、解除欄（数値または明示 null）を送る"
                        ));
                    }
                    current.trigger = value;
                    apply_release(&mut current, release);
                }
            }
            *stage = Some(current);
            Ok(())
        }
        (None, Patch::Absent | Patch::Null) => {
            if release.is_present() {
                Err(format!("{name}: 未設定の段に解除欄だけは送れない"))
            } else {
                Ok(())
            }
        }
        (None, Patch::Value(value)) => {
            let mut created = StageConfig {
                trigger: value,
                release: None,
                source: None,
            };
            match release {
                // 新規の段で解除欄が省略なら、既定の解除値を `default` として補う。
                Patch::Absent => {
                    created.release = Some(default_release(value));
                    created.source = Some(ReleaseSource::Default);
                }
                other => apply_release(&mut created, other),
            }
            *stage = Some(created);
            Ok(())
        }
    }
}

/// 有効な段（設定があり、無効印がなく、解除値が確定している）の `(発火値, 解除値)`。L1・L2・L3 の順。
/// L3 の発火値は実効旧上限で、解除値が未確定（再確認待ちを含む）なら無効。
pub(super) fn valid_stages(record: &PressureRecord, hold_limit: u32) -> [Option<(u32, u32)>; 3] {
    let stage = |config: Option<StageConfig>, blocked: bool| {
        config
            .filter(|_| !blocked)
            .and_then(|c| c.release.map(|release| (c.trigger, release)))
    };
    [
        stage(record.l1, record.blocked_l1),
        stage(record.l2, record.blocked_l2),
        record
            .l3_release
            .filter(|_| !record.needs_hold_limit_confirmation)
            .map(|release| (hold_limit, release)),
    ]
}

/// 新 PUT を当てた候補の状態。失敗は人向けの説明（422 `invalid_pressure_policy`）。
/// 世代とランタイム欄（`since`）は呼ぶ側が決める。
pub(super) fn apply_put(
    current: &PressureRecord,
    hold_limit: u32,
    request: &SetPressurePolicyRequest,
) -> Result<PressureRecord, String> {
    let enforce = request.mode == Mode::Enforce;
    for (name, trigger) in [
        ("l1_trigger", request.l1_trigger),
        ("l2_trigger", request.l2_trigger),
    ] {
        if trigger == Patch::Value(0) {
            return Err(format!("{name} は 1 以上にする（0 は不可。削除は null）"));
        }
    }
    if request.max_concurrent_auto_generations == Patch::Value(0) {
        return Err("max_concurrent_auto_generations は 1 以上にする".into());
    }
    let confirmed = match request.confirmed_hold_limit {
        Patch::Value(value) if value != hold_limit => {
            return Err(format!(
                "confirmed_hold_limit が現在の実効旧上限（{hold_limit}）と違う"
            ));
        }
        Patch::Value(_) => true,
        Patch::Absent | Patch::Null => false,
    };

    let mut next = current.clone();
    // ② 設定パッチ。無効段は保持・削除・復帰のどれか。
    patch_stage(
        "l1",
        &mut next.l1,
        &mut next.blocked_l1,
        request.l1_trigger,
        request.l1_release_below_or_at,
        confirmed,
    )?;
    patch_stage(
        "l2",
        &mut next.l2,
        &mut next.blocked_l2,
        request.l2_trigger,
        request.l2_release_below_or_at,
        confirmed,
    )?;

    // ③④ L3 の再確認。入力そのものに明示数値と確認値があるかを見る（既定補完は数えない）。
    let pending = current.needs_hold_limit_confirmation;
    let l3 = request.l3_release_below_or_at;
    let mut reconfirmed = false;
    if pending {
        let attempt = confirmed && matches!(l3, Patch::Value(_));
        if enforce || attempt {
            let Patch::Value(value) = l3 else {
                return Err(
                    "再確認には、現在の実効旧上限と一致する confirmed_hold_limit と、数値の l3_release_below_or_at の両方が必要"
                        .into(),
                );
            };
            if !confirmed {
                return Err(
                    "再確認には、現在の実効旧上限と一致する confirmed_hold_limit が必要".into(),
                );
            }
            (next.l3_release, next.l3_source) = explicit(value);
            reconfirmed = true;
        } else if matches!(l3, Patch::Value(_)) {
            return Err(
                "再確認待ちの L3 に数値を送るには、確認値（confirmed_hold_limit）が必要".into(),
            );
        }
        // 通常の observe 編集：L3 は null のまま再確認待ちを維持する。
    } else {
        if enforce && current.mode != Mode::Enforce && !confirmed {
            return Err(
                "enforce にするには、現在の実効旧上限と一致する confirmed_hold_limit が必要".into(),
            );
        }
        match l3 {
            Patch::Absent => {}
            Patch::Null => (next.l3_release, next.l3_source) = (None, None),
            Patch::Value(value) => (next.l3_release, next.l3_source) = explicit(value),
        }
    }
    next.needs_hold_limit_confirmation = pending && !reconfirmed;

    // 無効印の残る候補は、enforce にも再確認にもできない。
    if (enforce || reconfirmed) && (next.blocked_l1 || next.blocked_l2) {
        return Err("無効段が残っているので enforce・再確認にできない（復帰か削除が必要）".into());
    }

    // ⑤ 他の解除値の補完（enforce の有効段の未確定値）。
    if enforce {
        for stage in [&mut next.l1, &mut next.l2].into_iter().flatten() {
            if stage.release.is_none() {
                stage.release = Some(default_release(stage.trigger));
                stage.source = Some(ReleaseSource::Default);
            }
        }
        if next.l3_release.is_none() && !next.needs_hold_limit_confirmation {
            next.l3_release = Some(default_release(hold_limit));
            next.l3_source = Some(ReleaseSource::Default);
        }
    }

    // 範囲・隣接閾値・昇順・非減少の検証。
    let mut adjacent = false;
    let triggers = valid_triggers(&next, hold_limit);
    for (name, config, blocked) in [
        ("l1", next.l1, next.blocked_l1),
        ("l2", next.l2, next.blocked_l2),
    ] {
        let Some(config) = config.filter(|_| !blocked) else {
            continue;
        };
        let StageConfig {
            trigger, release, ..
        } = config;
        if let Some(release) = release
            && !release_in_range(trigger, release)
        {
            return Err(format!(
                "{name} の解除値 {release} は範囲外（発火値 {trigger} に対し 0 以上 {}）",
                trigger.saturating_sub(2)
            ));
        }
        adjacent |= trigger == 1;
    }
    if let Some(release) = next.l3_release
        && !release_in_range(hold_limit, release)
    {
        return Err(format!(
            "l3 の解除値 {release} は範囲外（発火値 {hold_limit} に対し 0 以上 {}）",
            hold_limit.saturating_sub(2)
        ));
    }
    adjacent |= hold_limit == 1;
    if triggers.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err("有効な段の発火値は厳密な昇順にする（L1 < L2 < L3＝実効旧上限）".into());
    }
    let releases: Vec<u32> = valid_stages(&next, hold_limit)
        .into_iter()
        .flatten()
        .map(|(_, release)| release)
        .collect();
    if releases.windows(2).any(|pair| pair[0] > pair[1]) {
        return Err("有効かつ解除値が数値の段の解除値は、段の順に非減少にする".into());
    }
    if enforce && adjacent && !request.accept_adjacent_threshold {
        return Err(
            "発火値1の有効段を enforce にするには accept_adjacent_threshold: true が必要".into(),
        );
    }

    match request.max_concurrent_auto_generations {
        Patch::Absent => {}
        Patch::Null => next.max_concurrent_auto_generations = None,
        Patch::Value(value) => next.max_concurrent_auto_generations = Some(value),
    }
    next.mode = request.mode;
    // 確認つきの PUT は、確認した実効旧上限を残す（のちに前の版が旧上限だけを変えたことを見つけるため）。
    // 未設定の企画には残さない（設定のない企画は、旧上限が変わっても何も掛けない）。
    if let Patch::Value(value) = request.confirmed_hold_limit {
        next.confirmed_hold_limit = Some(value);
    }
    if next.is_unconfigured() {
        next.confirmed_hold_limit = None;
    }
    Ok(next)
}

/// 有効な段（無効印なし）の発火値。L1・L2（設定があるもの）と L3（実効旧上限）の順。
fn valid_triggers(record: &PressureRecord, hold_limit: u32) -> Vec<u32> {
    let mut triggers = Vec::new();
    if !record.blocked_l1 {
        triggers.extend(record.l1.map(|c| c.trigger));
    }
    if !record.blocked_l2 {
        triggers.extend(record.l2.map(|c| c.trigger));
    }
    triggers.push(hold_limit);
    triggers
}

/// 旧 POST で実効旧上限が変わったときの互換処理。変えるべきことがなければ `None`。
///
/// 新ポリシーがある企画だけが対象。同じトランザクションで observe に戻し、実効 hold（段のランタイム欄）を
/// 解除し、L3 の解除値・由来を破棄して再確認待ちにする。新 L3 以上になった最初の設定段と、後続の設定段に無効印を
/// 足す（途中に既存の無効印があれば後続も無効）。L1・L2 の数値と由来は復帰時の参照用に残す。
pub(super) fn apply_legacy_change(
    current: &PressureRecord,
    old_hold_limit: u32,
    new_hold_limit: u32,
) -> Option<PressureRecord> {
    if old_hold_limit == new_hold_limit || current.is_unconfigured() {
        return None;
    }
    let mut next = current.clone();
    next.mode = Mode::Observe;
    // 新しい実効旧上限は、まだ確認されていない。
    next.confirmed_hold_limit = None;
    next.since = [None; 3];
    next.l3_release = None;
    next.l3_source = None;
    next.needs_hold_limit_confirmation = true;
    let mut cascade = false;
    for (stage, blocked) in [
        (&next.l1, &mut next.blocked_l1),
        (&next.l2, &mut next.blocked_l2),
    ] {
        let Some(config) = stage else { continue };
        if *blocked || cascade || config.trigger >= new_hold_limit {
            *blocked = true;
            cascade = true;
        }
    }
    Some(next)
}

/// 確認したときの実効旧上限が、今の実効旧上限と違うとき（前の版が旧上限だけを変えた）の互換処理。
/// [`apply_legacy_change`] と同じ処理を、確認した上限から今の上限への変更として掛ける。掛けることが
/// なければ `None`。世代は呼ぶ側が進める。
pub(super) fn detect_foreign_limit_change(
    current: &PressureRecord,
    hold_limit: u32,
) -> Option<PressureRecord> {
    let confirmed = current.confirmed_hold_limit.filter(|c| *c != hold_limit)?;
    apply_legacy_change(current, confirmed, hold_limit)
}

/// 各段の入っている時刻の更新。`admission` が欠測なら、新しく入らず、入っていた段は解除しない。
pub(super) fn next_since(
    record: &PressureRecord,
    hold_limit: u32,
    admission: Option<u64>,
    now: Timestamp,
) -> [Option<Timestamp>; 3] {
    let stages = valid_stages(record, hold_limit);
    let mut since = [None; 3];
    for (index, stage) in stages.into_iter().enumerate() {
        // 無効段・解除値が未確定の段は、設定上の無効化として状態を消す（欠測とは別）。
        let Some((trigger, release)) = stage else {
            continue;
        };
        since[index] = match admission {
            None => record.since[index],
            Some(count) if count >= u64::from(trigger) => record.since[index].or(Some(now)),
            Some(count) if count <= u64::from(release) => None,
            Some(_) => record.since[index],
        };
    }
    since
}

/// 入っている段のうち最も高いもの（L0 は入っている段なし）。
pub(super) fn highest(since: &[Option<Timestamp>; 3]) -> Stage {
    match since {
        [_, _, Some(_)] => Stage::L3,
        [_, Some(_), _] => Stage::L2,
        [Some(_), _, _] => Stage::L1,
        _ => Stage::L0,
    }
}

/// 任意生成の経路が持つ優先度の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityState {
    /// サービスが確定した正規の優先度（PR #780 の P0〜P4）。
    Known(Priority),
    /// 欠損・競合・認識不能。P3／P4 に変換しない。
    Unknown,
}

/// 入場の判定の結果の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionEffect {
    Allow,
    /// enforce で保留する。
    Held,
    /// observe で、保留したであろう（警告だけ）。
    Warn,
}

/// 保留の理由の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionBasis {
    /// 件数の段（`queue_pressure`）。
    Stage(Stage),
    /// L2 の追加制限が該当する局面で優先度を確定できない（`measurement_unavailable`、`stage=L2`）。
    PriorityUnknown,
    /// enforce の必須計測が欠けた（`measurement_unavailable`）。
    MeasurementMissing,
}

/// 入場の判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub effect: AdmissionEffect,
    pub bases: Vec<AdmissionBasis>,
}

/// 種類ごとに、ある段で保留するか。L1：調査・探索・追加サーベイ。L2：L1 に加え、P3／P4 の新規自動 Track・
/// 通常キューへの任意昇格・追加並列展開。L3：管理下の非緊急な新規自動作業・通常の判断生成をすべて。
fn held_at(stage: Stage, kind: GeneratorKind, priority: PriorityState) -> Option<AdmissionBasis> {
    let by_stage = |at: Stage| (stage >= at).then_some(AdmissionBasis::Stage(stage));
    match kind {
        GeneratorKind::Survey => by_stage(Stage::L1),
        GeneratorKind::NewWork => by_stage(Stage::L3),
        GeneratorKind::LowPriority => {
            if stage >= Stage::L3 {
                return Some(AdmissionBasis::Stage(Stage::L3));
            }
            if stage < Stage::L2 {
                return None;
            }
            match priority {
                PriorityState::Known(Priority::P3 | Priority::P4) => {
                    Some(AdmissionBasis::Stage(Stage::L2))
                }
                PriorityState::Known(_) => None,
                PriorityState::Unknown => Some(AdmissionBasis::PriorityUnknown),
            }
        }
    }
}

/// 任意生成の入場の判定。`active` は実効の段（enforce の入っている段、observe は L0）、`would` は
/// observe を含む参考の段（欠測は `None`）。
pub(super) fn decide(
    mode: Mode,
    active: Stage,
    would: Option<Stage>,
    measurement_needed_and_missing: bool,
    kind: GeneratorKind,
    priority: PriorityState,
) -> Admission {
    let mut bases = Vec::new();
    let judged = match mode {
        Mode::Enforce => Some(active),
        Mode::Observe => would,
    };
    if let Some(stage) = judged {
        bases.extend(held_at(stage, kind, priority));
    }
    if measurement_needed_and_missing && mode == Mode::Enforce && bases.is_empty() {
        bases.push(AdmissionBasis::MeasurementMissing);
    }
    let effect = match (bases.is_empty(), mode) {
        (true, _) => AdmissionEffect::Allow,
        (false, Mode::Enforce) => AdmissionEffect::Held,
        (false, Mode::Observe) => AdmissionEffect::Warn,
    };
    Admission { effect, bases }
}

#[cfg(test)]
mod tests {
    use deck_api::IdempotencyKey;

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn request(mode: Mode) -> SetPressurePolicyRequest {
        SetPressurePolicyRequest::new(mode, "k")
    }

    fn stage(trigger: u32, release: Option<u32>, source: Option<ReleaseSource>) -> StageConfig {
        StageConfig {
            trigger,
            release,
            source,
        }
    }

    /// L1=5、L2=8 を observe で作った、再確認待ちなしの状態。
    fn l1_5_l2_8() -> PressureRecord {
        let mut put = request(Mode::Observe);
        put.l1_trigger = Patch::Value(5);
        put.l2_trigger = Patch::Value(8);
        apply_put(&PressureRecord::default(), 10, &put).unwrap()
    }

    /// 旧上限が 10→6→10 と動いたあとの状態（L2 に無効印、L3 再確認待ち、observe）。
    fn after_legacy_round_trip() -> PressureRecord {
        let mut record = l1_5_l2_8();
        record.mode = Mode::Enforce;
        record.l3_release = Some(8);
        record.l3_source = Some(ReleaseSource::Explicit);
        let down = apply_legacy_change(&record, 10, 6).unwrap();
        apply_legacy_change(&down, 6, 10).unwrap_or(down)
    }

    #[test]
    fn new_observe_stage_defaults_the_release_two_below_and_explicit_null_leaves_it_unset() {
        let record = l1_5_l2_8();
        assert_eq!(
            record.l1,
            Some(stage(5, Some(3), Some(ReleaseSource::Default)))
        );
        assert_eq!(
            record.l2,
            Some(stage(8, Some(6), Some(ReleaseSource::Default)))
        );
        assert_eq!(record.mode, Mode::Observe);

        let mut null = request(Mode::Observe);
        null.l1_trigger = Patch::Value(5);
        null.l1_release_below_or_at = Patch::Null;
        let record = apply_put(&PressureRecord::default(), 10, &null).unwrap();
        assert_eq!(record.l1, Some(stage(5, None, None)));
        // 既に null なら、次の省略でも null のまま（補完しない）。
        let keep = request(Mode::Observe);
        assert_eq!(apply_put(&record, 10, &keep).unwrap().l1, record.l1);
    }

    #[test]
    fn trigger_zero_is_rejected_in_both_modes_and_null_is_the_only_delete() {
        for mode in [Mode::Observe, Mode::Enforce] {
            for stage in 1..=2 {
                let mut put = request(mode);
                put.confirmed_hold_limit = Patch::Value(10);
                if stage == 1 {
                    put.l1_trigger = Patch::Value(0);
                } else {
                    put.l2_trigger = Patch::Value(0);
                }
                assert!(
                    apply_put(&PressureRecord::default(), 10, &put).is_err(),
                    "{mode:?} L{stage}"
                );
            }
        }
        let mut delete = request(Mode::Observe);
        delete.l1_trigger = Patch::Null;
        let record = apply_put(&l1_5_l2_8(), 10, &delete).unwrap();
        assert_eq!(record.l1, None);
        // 削除する段・未設定段に解除欄を送ると、null でも 422。
        let mut with_release = delete;
        with_release.l1_release_below_or_at = Patch::Null;
        assert!(apply_put(&l1_5_l2_8(), 10, &with_release).is_err());
        let mut unset = request(Mode::Observe);
        unset.l1_release_below_or_at = Patch::Null;
        assert!(apply_put(&PressureRecord::default(), 10, &unset).is_err());
    }

    #[test]
    fn changing_a_trigger_needs_the_release_field_when_a_release_is_saved() {
        let base = PressureRecord {
            l1: Some(stage(10, Some(8), Some(ReleaseSource::Explicit))),
            ..PressureRecord::default()
        };
        let l3_room = 20;
        for new_trigger in [12, 6] {
            let mut put = request(Mode::Observe);
            put.l1_trigger = Patch::Value(new_trigger);
            assert!(
                apply_put(&base, l3_room, &put).is_err(),
                "{new_trigger}: 解除欄の省略は 422"
            );
        }
        let mut twelve = request(Mode::Observe);
        twelve.l1_trigger = Patch::Value(12);
        twelve.l1_release_below_or_at = Patch::Value(8);
        assert_eq!(
            apply_put(&base, l3_room, &twelve).unwrap().l1,
            Some(stage(12, Some(8), Some(ReleaseSource::Explicit)))
        );
        let mut six = request(Mode::Observe);
        six.l1_trigger = Patch::Value(6);
        six.l1_release_below_or_at = Patch::Value(8);
        assert!(
            apply_put(&base, l3_room, &six).is_err(),
            "6 で明示 8 は範囲外"
        );
        // 同じ発火値の送り直しは変更ではないので、解除欄を省略できる。
        let mut same = request(Mode::Observe);
        same.l1_trigger = Patch::Value(10);
        assert_eq!(apply_put(&base, l3_room, &same).unwrap().l1, base.l1);
    }

    #[test]
    fn enforce_picks_the_default_for_an_explicit_null_and_checks_the_order_after_filling() {
        let mut put = request(Mode::Enforce);
        put.confirmed_hold_limit = Patch::Value(10);
        put.l1_trigger = Patch::Value(6);
        put.l1_release_below_or_at = Patch::Null;
        let record = apply_put(&PressureRecord::default(), 10, &put).unwrap();
        assert_eq!(
            record.l1,
            Some(stage(6, Some(4), Some(ReleaseSource::Default)))
        );
        assert_eq!(record.l3_release, Some(8), "L3 も既定の 8 を補う");

        // L1=4（既定 2）、L2=6 の明示 1 は、単段の範囲は満たすが 2 > 1 で 422。
        let mut order = request(Mode::Observe);
        order.l1_trigger = Patch::Value(4);
        order.l2_trigger = Patch::Value(6);
        order.l2_release_below_or_at = Patch::Value(1);
        assert!(apply_put(&PressureRecord::default(), 10, &order).is_err());
    }

    #[test]
    fn trigger_one_needs_the_adjacent_acceptance_only_for_enforce() {
        let mut observe = request(Mode::Observe);
        observe.l1_trigger = Patch::Value(1);
        let record = apply_put(&PressureRecord::default(), 10, &observe).unwrap();
        assert_eq!(
            record.l1,
            Some(stage(1, Some(0), Some(ReleaseSource::Default))),
            "新設 L1 の解除欄省略は既定 0"
        );
        let mut explicit_zero = request(Mode::Observe);
        explicit_zero.l1_trigger = Patch::Value(1);
        explicit_zero.l1_release_below_or_at = Patch::Value(0);
        assert_eq!(
            apply_put(&PressureRecord::default(), 10, &explicit_zero)
                .unwrap()
                .l1,
            Some(stage(1, Some(0), Some(ReleaseSource::Explicit)))
        );
        let mut unset = request(Mode::Observe);
        unset.l1_trigger = Patch::Value(1);
        unset.l1_release_below_or_at = Patch::Null;
        assert_eq!(
            apply_put(&PressureRecord::default(), 10, &unset)
                .unwrap()
                .l1,
            Some(stage(1, None, None))
        );
        // 発火値1の解除値は 0 のみ。
        let mut bad = request(Mode::Observe);
        bad.l1_trigger = Patch::Value(1);
        bad.l1_release_below_or_at = Patch::Value(1);
        assert!(apply_put(&PressureRecord::default(), 10, &bad).is_err());

        // enforce：解除欄の null・明示 0・省略のどれでも、承認がなければ 422。承認があれば通る。
        for release in [Patch::Null, Patch::Value(0), Patch::Absent] {
            let mut put = request(Mode::Enforce);
            put.confirmed_hold_limit = Patch::Value(10);
            put.l1_trigger = Patch::Value(1);
            put.l1_release_below_or_at = release;
            assert!(apply_put(&PressureRecord::default(), 10, &put).is_err());
            put.accept_adjacent_threshold = true;
            assert!(apply_put(&PressureRecord::default(), 10, &put).is_ok());
        }
    }

    #[test]
    fn an_effective_hold_limit_of_one_makes_l3_need_the_adjacent_acceptance() {
        let mut put = request(Mode::Enforce);
        put.confirmed_hold_limit = Patch::Value(1);
        assert!(apply_put(&PressureRecord::default(), 1, &put).is_err());
        put.accept_adjacent_threshold = true;
        let record = apply_put(&PressureRecord::default(), 1, &put).unwrap();
        assert_eq!(record.l3_release, Some(0));
        // observe では承認は要らない。
        assert!(apply_put(&PressureRecord::default(), 1, &request(Mode::Observe)).is_ok());
    }

    #[test]
    fn the_adjacent_acceptance_is_needed_on_every_enforce_put_with_a_trigger_one_stage() {
        // §2.3「enforce の PUT では accept_adjacent_threshold = true が必須」の文言どおり、enforce 内の
        // 編集でも、発火値1の有効段が候補に残る限り毎回要る。
        let mut first = request(Mode::Enforce);
        first.confirmed_hold_limit = Patch::Value(10);
        first.l1_trigger = Patch::Value(1);
        first.accept_adjacent_threshold = true;
        let record = apply_put(&PressureRecord::default(), 10, &first).unwrap();
        let again = request(Mode::Enforce);
        assert!(apply_put(&record, 10, &again).is_err());
        let mut accepted = request(Mode::Enforce);
        accepted.accept_adjacent_threshold = true;
        assert!(apply_put(&record, 10, &accepted).is_ok());
    }

    #[test]
    fn enforce_needs_the_confirmation_only_when_entering_it() {
        let enforce = request(Mode::Enforce);
        assert!(
            apply_put(&PressureRecord::default(), 10, &enforce).is_err(),
            "初回 enforce は確認値が必須（旧設定行なしの既定 10 でも）"
        );
        let mut confirmed = request(Mode::Enforce);
        confirmed.confirmed_hold_limit = Patch::Value(10);
        let record = apply_put(&PressureRecord::default(), 10, &confirmed).unwrap();
        assert_eq!(record.mode, Mode::Enforce);
        // enforce のままの編集は確認値を省ける。送ったなら一致が必要。
        assert!(apply_put(&record, 10, &enforce).is_ok());
        let mut wrong = request(Mode::Enforce);
        wrong.confirmed_hold_limit = Patch::Value(9);
        assert!(apply_put(&record, 10, &wrong).is_err());
        // enforce → observe は確認値なしで、値と由来を維持する。
        let back = apply_put(&record, 10, &request(Mode::Observe)).unwrap();
        assert_eq!(back.l3_release, record.l3_release);
        assert_eq!(back.l3_source, record.l3_source);
    }

    #[test]
    fn a_legacy_limit_change_blocks_the_stages_from_the_first_one_at_or_above_the_new_limit() {
        let mut record = l1_5_l2_8();
        record.mode = Mode::Enforce;
        record.l3_release = Some(8);
        record.l3_source = Some(ReleaseSource::Explicit);
        record.since = [Some(at(1)), Some(at(2)), Some(at(3))];
        let down = apply_legacy_change(&record, 10, 6).unwrap();
        assert_eq!(down.mode, Mode::Observe);
        assert_eq!(down.since, [None; 3]);
        assert_eq!((down.l3_release, down.l3_source), (None, None));
        assert!(down.needs_hold_limit_confirmation);
        assert_eq!(down.blocked_stages(), [Stage::L2]);
        assert_eq!(down.l2, record.l2, "数値と由来は復帰の参照用に残す");
        // 6→10 に戻しても無効印は残り、再確認待ちも続く。
        let up = apply_legacy_change(&down, 6, 10).unwrap();
        assert_eq!(up.blocked_stages(), [Stage::L2]);
        assert!(up.needs_hold_limit_confirmation);
        // 途中に既存の無効印があれば、後続の設定段も無効になる。
        let mut mid = l1_5_l2_8();
        mid.blocked_l1 = true;
        let blocked = apply_legacy_change(&mid, 10, 12).unwrap();
        assert_eq!(blocked.blocked_stages(), [Stage::L1, Stage::L2]);
    }

    #[test]
    fn a_legacy_limit_change_does_nothing_without_a_new_policy_or_a_changed_limit() {
        assert!(apply_legacy_change(&PressureRecord::default(), 10, 6).is_none());
        assert!(apply_legacy_change(&l1_5_l2_8(), 10, 10).is_none());
        // enforce していても、実効値が同じなら何も変えない。
        let mut record = l1_5_l2_8();
        record.mode = Mode::Enforce;
        assert!(apply_legacy_change(&record, 6, 6).is_none());
    }

    #[test]
    fn blocked_stage_inputs_follow_the_six_way_table() {
        let blocked = after_legacy_round_trip();
        assert_eq!(blocked.blocked_stages(), [Stage::L2]);
        let l2 = |trigger: Patch<u32>, release: Patch<u32>, confirmed: Patch<u32>| {
            let mut put = request(Mode::Observe);
            put.l2_trigger = trigger;
            put.l2_release_below_or_at = release;
            put.confirmed_hold_limit = confirmed;
            apply_put(&blocked, 10, &put)
        };
        use Patch::{Absent, Null, Value};
        // 省略・省略：保持（確認値だけを送っても復帰しない）。
        let kept = l2(Absent, Absent, Absent).unwrap();
        assert_eq!(kept.blocked_stages(), [Stage::L2]);
        assert_eq!(
            l2(Absent, Absent, Value(10)).unwrap().blocked_stages(),
            [Stage::L2]
        );
        // null・省略：削除。確認値は要らない。再確認待ちは維持。
        let deleted = l2(Null, Absent, Absent).unwrap();
        assert_eq!(deleted.l2, None);
        assert!(deleted.blocked_stages().is_empty());
        assert!(deleted.needs_hold_limit_confirmation);
        // null・指定：422（明示 null を含む）。
        assert!(l2(Null, Value(6), Absent).is_err());
        assert!(l2(Null, Null, Absent).is_err());
        // 数値・省略、省略・指定、同じ発火値だけ：すべて 422。
        assert!(l2(Value(8), Absent, Value(10)).is_err());
        assert!(l2(Absent, Value(6), Value(10)).is_err());
        assert!(l2(Value(8), Absent, Absent).is_err());
        // 数値・指定でも、確認値の省略・null・不一致は 422。
        assert!(l2(Value(8), Value(6), Absent).is_err());
        assert!(l2(Value(8), Value(6), Null).is_err());
        assert!(l2(Value(8), Value(6), Value(9)).is_err());
        // 数値・指定と一致する確認値：復帰できる（observe なら L3 は再確認待ちのまま）。
        let restored = l2(Value(8), Value(6), Value(10)).unwrap();
        assert!(restored.blocked_stages().is_empty());
        assert_eq!(
            restored.l2,
            Some(stage(8, Some(6), Some(ReleaseSource::Explicit)))
        );
        assert!(restored.needs_hold_limit_confirmation);
        assert_eq!(restored.l3_release, None);
        // 復帰時の明示 null は、observe では解除未確定。
        assert_eq!(
            l2(Value(8), Null, Value(10)).unwrap().l2,
            Some(stage(8, None, None))
        );
    }

    #[test]
    fn restoring_a_blocked_stage_and_reconfirming_l3_succeeds_in_one_enforce_put() {
        let blocked = after_legacy_round_trip();
        let mut put = request(Mode::Enforce);
        put.l2_trigger = Patch::Value(8);
        put.l2_release_below_or_at = Patch::Value(6);
        put.confirmed_hold_limit = Patch::Value(10);
        put.l3_release_below_or_at = Patch::Value(8);
        let record = apply_put(&blocked, 10, &put).unwrap();
        assert_eq!(record.mode, Mode::Enforce);
        assert!(record.blocked_stages().is_empty());
        assert!(!record.needs_hold_limit_confirmation);
        assert_eq!(
            (record.l3_release, record.l3_source),
            (Some(8), Some(ReleaseSource::Explicit))
        );
        assert_eq!(record.l1.unwrap().release, Some(3));
        // L2 の削除でも、同時に解除できる。
        let mut delete = request(Mode::Enforce);
        delete.l2_trigger = Patch::Null;
        delete.confirmed_hold_limit = Patch::Value(10);
        delete.l3_release_below_or_at = Patch::Value(8);
        let record = apply_put(&blocked, 10, &delete).unwrap();
        assert!(record.blocked_stages().is_empty() && !record.needs_hold_limit_confirmation);
    }

    #[test]
    fn reconfirmation_needs_both_the_confirmed_limit_and_an_explicit_number() {
        let blocked = after_legacy_round_trip();
        let restore = |mode: Mode, l3: Patch<u32>, confirmed: Patch<u32>| {
            let mut put = request(mode);
            put.l2_trigger = Patch::Value(8);
            put.l2_release_below_or_at = Patch::Value(6);
            put.confirmed_hold_limit = confirmed;
            put.l3_release_below_or_at = l3;
            apply_put(&blocked, 10, &put)
        };
        use Patch::{Absent, Null, Value};
        // enforce へ切り替える PUT：L3 解除欄の省略・null、確認値なし・不一致は 422（既定が 8 でも）。
        assert!(restore(Mode::Enforce, Absent, Value(10)).is_err());
        assert!(restore(Mode::Enforce, Null, Value(10)).is_err());
        assert!(restore(Mode::Enforce, Value(8), Absent).is_err());
        assert!(restore(Mode::Enforce, Value(8), Value(9)).is_err());
        // observe でも、明示再確認（L3 の数値を送る）なら同じ条件。
        assert!(restore(Mode::Observe, Value(8), Absent).is_err());
        assert!(restore(Mode::Observe, Value(8), Value(9)).is_err());
        // 候補に無効段が残る（L2 を復帰しない）なら、再確認も enforce も 422。
        let mut leftover = request(Mode::Observe);
        leftover.confirmed_hold_limit = Patch::Value(10);
        leftover.l3_release_below_or_at = Patch::Value(8);
        assert!(apply_put(&blocked, 10, &leftover).is_err());
        // observe で L2 だけ復帰し、L3 解除欄を省略：L2 の無効印だけが消え、L3 は null のまま再確認待ち。
        let record = restore(Mode::Observe, Absent, Value(10)).unwrap();
        assert!(record.blocked_stages().is_empty());
        assert!(record.needs_hold_limit_confirmation);
        assert_eq!(record.l3_release, None);
        // null でも同じ。
        let record = restore(Mode::Observe, Null, Value(10)).unwrap();
        assert!(record.needs_hold_limit_confirmation);
    }

    #[test]
    fn a_pending_reconfirmation_survives_a_plain_observe_edit_but_not_a_bare_number() {
        let pending = after_legacy_round_trip();
        let plain = request(Mode::Observe);
        let record = apply_put(&pending, 10, &plain).unwrap();
        assert!(record.needs_hold_limit_confirmation);
        let mut number = request(Mode::Observe);
        number.l3_release_below_or_at = Patch::Value(8);
        assert!(
            apply_put(&pending, 10, &number).is_err(),
            "確認値のない非 null の L3 入力は 422"
        );
        let mut enforce = request(Mode::Enforce);
        enforce.confirmed_hold_limit = Patch::Value(10);
        assert!(
            apply_put(&pending, 10, &enforce).is_err(),
            "無効段が残るので enforce にできない"
        );
    }

    #[test]
    fn a_stage_enters_at_the_trigger_holds_in_between_and_leaves_at_the_release() {
        let mut record = PressureRecord {
            l3_release: Some(8),
            ..PressureRecord::default()
        };
        let hold = 10;
        let mut since = next_since(&record, hold, Some(9), at(1));
        assert_eq!(since, [None; 3], "9 では入らない");
        record.since = next_since(&record, hold, Some(10), at(2));
        assert_eq!(record.since[2], Some(at(2)), "10 で入る");
        since = next_since(&record, hold, Some(9), at(3));
        assert_eq!(since[2], Some(at(2)), "9 は維持域");
        assert_eq!(
            next_since(&record, hold, Some(8), at(4))[2],
            None,
            "8 で解除"
        );
        // 欠測：新しく入らず、入っていた段は解除したと見なさない。
        assert_eq!(next_since(&record, hold, None, at(5))[2], Some(at(2)));
        assert_eq!(
            next_since(&PressureRecord::default(), hold, None, at(5)),
            [None; 3]
        );
        // 解除値 null（設定上の無効化）は、欠測とは別に状態ごと消える。
        let mut nulled = record.clone();
        nulled.l3_release = None;
        assert_eq!(next_since(&nulled, hold, Some(20), at(6)), [None; 3]);
    }

    #[test]
    fn stages_can_be_skipped_when_the_count_jumps() {
        let mut record = l1_5_l2_8();
        record.l3_release = Some(8);
        let since = next_since(&record, 10, Some(10), at(1));
        assert_eq!(highest(&since), Stage::L3);
        assert_eq!(since, [Some(at(1)); 3], "飛んで上がっても低い段も入る");
        let since = next_since(&record, 10, Some(5), at(1));
        assert_eq!(highest(&since), Stage::L1);
        assert_eq!(highest(&next_since(&record, 10, Some(0), at(1))), Stage::L0);
    }

    #[test]
    fn l2_holds_only_p3_and_p4_and_an_unknown_priority_only_when_l2_applies() {
        let l2 = |mode, priority| {
            decide(
                mode,
                Stage::L2,
                Some(Stage::L2),
                false,
                GeneratorKind::LowPriority,
                priority,
            )
        };
        for held in [Priority::P3, Priority::P4] {
            let decision = l2(Mode::Enforce, PriorityState::Known(held));
            assert_eq!(decision.effect, AdmissionEffect::Held, "{held:?}");
            assert_eq!(decision.bases, [AdmissionBasis::Stage(Stage::L2)]);
        }
        for free in [Priority::P0, Priority::P1, Priority::P2] {
            let decision = l2(Mode::Enforce, PriorityState::Known(free));
            assert_eq!(decision.effect, AdmissionEffect::Allow, "{free:?}");
        }
        let unknown = l2(Mode::Enforce, PriorityState::Unknown);
        assert_eq!(unknown.effect, AdmissionEffect::Held);
        assert_eq!(unknown.bases, [AdmissionBasis::PriorityUnknown]);
        // observe では警告だけ。
        let warn = decide(
            Mode::Observe,
            Stage::L0,
            Some(Stage::L2),
            false,
            GeneratorKind::LowPriority,
            PriorityState::Unknown,
        );
        assert_eq!(warn.effect, AdmissionEffect::Warn);
        assert_eq!(warn.bases, [AdmissionBasis::PriorityUnknown]);
        // L2 の追加制限が適用されない局面（L1）では、優先度が未確定でも保留しない。
        let l1 = decide(
            Mode::Enforce,
            Stage::L1,
            Some(Stage::L1),
            false,
            GeneratorKind::LowPriority,
            PriorityState::Unknown,
        );
        assert_eq!(l1.effect, AdmissionEffect::Allow);
    }

    #[test]
    fn each_stage_holds_its_own_generators_and_l3_holds_everything_that_is_automatic() {
        let hold = |stage, kind| {
            decide(
                Mode::Enforce,
                stage,
                Some(stage),
                false,
                kind,
                PriorityState::Known(Priority::P0),
            )
            .effect
        };
        use GeneratorKind::{LowPriority, NewWork, Survey};
        assert_eq!(hold(Stage::L0, Survey), AdmissionEffect::Allow);
        assert_eq!(hold(Stage::L1, Survey), AdmissionEffect::Held);
        assert_eq!(hold(Stage::L1, LowPriority), AdmissionEffect::Allow);
        assert_eq!(hold(Stage::L2, Survey), AdmissionEffect::Held);
        assert_eq!(hold(Stage::L2, NewWork), AdmissionEffect::Allow);
        assert_eq!(hold(Stage::L3, NewWork), AdmissionEffect::Held);
        assert_eq!(hold(Stage::L3, LowPriority), AdmissionEffect::Held);
        // 測定が欠けた enforce は、必須計測が要る任意生成だけ保留する。
        let missing = decide(
            Mode::Enforce,
            Stage::L0,
            None,
            true,
            GeneratorKind::Survey,
            PriorityState::Unknown,
        );
        assert_eq!(missing.bases, [AdmissionBasis::MeasurementMissing]);
        assert_eq!(missing.effect, AdmissionEffect::Held);
    }

    #[test]
    fn the_idempotency_key_type_is_not_part_of_the_state_machine() {
        // 状態遷移の入力は本文の値だけ。キーや主体で結果が変わらない。
        let mut a = request(Mode::Observe);
        a.l1_trigger = Patch::Value(5);
        let mut b = a.clone();
        b.idempotency_key = IdempotencyKey("other".into());
        let base = PressureRecord::default();
        assert_eq!(apply_put(&base, 10, &a), apply_put(&base, 10, &b));
    }
}
