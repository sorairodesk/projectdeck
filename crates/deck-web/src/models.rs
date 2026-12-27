//! 「モデルと推論」の画面に出す値。ブラウザなしで試験できる。
//!
//! 選べるモデルと推論の強さは、サービスの応答（[`AgentDefaults`]）だけから作り、ここには一覧を持たない。

use deck_api::{
    AgentDefaults, AgentSession, BindingTarget, Effort, HarnessRef, HarnessesResponse, ProjectId,
    RoleModel, RoleModelSource, RoleModels, SessionRole, SettingsTarget, StateSnapshot,
};

use crate::chat::role_label;

/// 企画1つの設定。`None` は「既定のまま」。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

/// 保存してある企画の設定。設定がなければ、どちらも「既定のまま」。
pub fn saved(snapshot: &StateSnapshot, project: &ProjectId) -> Choice {
    snapshot
        .agent_settings
        .iter()
        .find(|s| matches!(&s.target, SettingsTarget::Project(id) if id == project))
        .map(|s| Choice {
            model: s.model.clone(),
            effort: s.effort,
        })
        .unwrap_or_default()
}

/// モデルの選択肢。一覧にないモデルを保存してあるとき（API で直接保存した値など）は、それも足す。
pub fn model_options(defaults: &AgentDefaults, current: Option<&str>) -> Vec<String> {
    let mut options: Vec<String> = defaults.models.iter().map(|m| m.model.clone()).collect();
    if let Some(current) = current
        && !options.iter().any(|m| m == current)
    {
        options.push(current.into());
    }
    options
}

/// `model` を選んでいるときに選べる推論の強さ。モデルを指定しないときと、一覧にないモデルのときは、
/// サービスが返した共通の選択肢を使う。
fn allowed_efforts<'a>(defaults: &'a AgentDefaults, model: Option<&str>) -> &'a [Effort] {
    model
        .and_then(|model| defaults.models.iter().find(|m| m.model == model))
        .map_or(&defaults.efforts, |m| &m.efforts)
}

/// 推論の強さの選択肢。今の値が選択肢にないときは、それも足す。
pub fn effort_options(defaults: &AgentDefaults, choice: &Choice) -> Vec<Effort> {
    let mut options = allowed_efforts(defaults, choice.model.as_deref()).to_vec();
    if let Some(current) = choice.effort
        && !options.contains(&current)
    {
        options.push(current);
    }
    options
}

/// モデルを選び直す。新しいモデルで選べない推論の強さは「既定のまま」に戻す。
pub fn with_model(defaults: &AgentDefaults, choice: &Choice, model: Option<String>) -> Choice {
    let effort = choice
        .effort
        .filter(|effort| allowed_efforts(defaults, model.as_deref()).contains(effort));
    Choice { model, effort }
}

/// `<select>` の値（`Effort::as_str`）を推論の強さにする。空（既定のまま）は `None`。
pub fn parse_effort(value: &str) -> Option<Effort> {
    Effort::ALL.into_iter().find(|e| e.as_str() == value)
}

/// 推論の強さを指定しないときの表示。Claude Code の既定の強さになる（#359）。
pub const EFFORT_UNSET: &str = "Claude Code の既定";

/// 企画の指定で「指定しない」の選択肢。役割ごとの既定を使う。役割の既定の「指定しない」
/// （[`EFFORT_UNSET`]）と言い分ける（#359）。
pub const INHERIT: &str = "役割の既定のまま";

/// よく使うモデルの別名の短い説明。サービスが返す選択肢の名前から引き、知らない名前は `None`（#359）。
pub fn model_note(model: &str) -> Option<&'static str> {
    match model {
        "fable" => Some("opus より上のモデル。いちばん賢いが、使用量の減りが opus よりずっと速い"),
        "opus" => Some("大きく賢いモデル。込み入った作業や統括に向く"),
        "sonnet" => Some("速さと賢さの釣り合いがよいモデル。普段の作業に向く"),
        "haiku" => Some("速く軽いモデル。簡単な作業に向く"),
        _ => None,
    }
}

/// 役割の既定で、画面で保存してある値（#407）。保存していない項目は `None`。
pub fn role_saved(role: &RoleModel) -> Choice {
    Choice {
        model: (role.source == RoleModelSource::Screen).then(|| role.model.clone()),
        effort: role.effort,
    }
}

/// 応答の中の、`role` の保存してある値。
pub fn role_choice(models: &RoleModels, role: SessionRole) -> Choice {
    let found = models.roles.iter().find(|r| r.role == role);
    found.map(role_saved).unwrap_or_default()
}

/// 選んでいる途中の、役割の既定（#1686）。3つの役割は1つの応答を共有し、別の役割を保存しても新しくなるので、選び始めた
/// ときに見ていた値を、行ごとに覚えておく。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleEdit {
    pub choice: Choice,
    /// 選び始めたとき（知らせたか保存したあとは、そのとき）に保存してあった値。
    pub base: Choice,
}

/// 保存する前に取り直した値から、どうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleCheck {
    Write,
    /// もう選んだ値になっている。ほかの画面で同じ値を選んでいたか、前の保存の応答だけが届かなかった。
    Saved,
    /// 選び始めたあとに、ほかの画面で変わった。上書きせずに知らせる。
    Moved,
}

impl RoleEdit {
    /// `choice` を選んだ。選んでいた値が保存してある値と同じなら、ここから選び始めたとみなす。
    pub fn pick(edit: Option<Self>, saved: Choice, choice: Choice) -> Self {
        let base = match edit {
            Some(edit) if edit.choice != saved => edit.base,
            _ => saved,
        };
        Self { choice, base }
    }

    pub fn check(&self, now: &Choice) -> RoleCheck {
        if *now == self.choice {
            RoleCheck::Saved
        } else if *now == self.base {
            RoleCheck::Write
        } else {
            RoleCheck::Moved
        }
    }
}

/// 開いている間に、ほかの画面でその役割の既定が変わっていたとき。
pub const ROLE_MOVED: &str = "ほかの画面で変わっていたので、まだ保存していません。今の値を確かめて、もう一度保存してください";

/// 役割の今の既定と、そのモデルがどこで決まったか。
pub fn role_line(role: &RoleModel) -> String {
    format!(
        "今は モデル {}（{}）・推論の強さ {}",
        role.model,
        source_label(role.source),
        role.effort.map_or(EFFORT_UNSET, Effort::as_str),
    )
}

/// 役割の既定のモデルを「指定しない」ときの選択肢。画面で保存した値を外すと何になるかを書く。
pub fn role_unset(role: &RoleModel) -> String {
    format!(
        "指定しない：{}（{}）",
        role.base_model,
        source_label(role.base_source)
    )
}

fn source_label(source: RoleModelSource) -> &'static str {
    match source {
        RoleModelSource::Screen => "画面で保存した値",
        RoleModelSource::Config => "設定ファイルの値",
        RoleModelSource::BuiltIn => "組み込みの既定",
    }
}

/// セッションが実際に使っているモデルと推論の強さの1行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionRow {
    pub id: String,
    pub name: String,
    /// 紐づいた企画と役割。分からないものは入れない。
    pub origin: String,
    pub model: String,
    pub effort: &'static str,
}

/// 紐づけの先が属する企画。
fn project_of<'a>(snapshot: &'a StateSnapshot, target: &'a BindingTarget) -> Option<&'a ProjectId> {
    match target {
        BindingTarget::Project(id) => Some(id),
        BindingTarget::Work(work) => Some(&work.project),
        BindingTarget::Track(id) => snapshot
            .tracks
            .iter()
            .find(|card| &card.track.id == id)
            .map(|card| &card.track.project),
    }
}

fn origin(snapshot: &StateSnapshot, session: &AgentSession) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for binding in snapshot.bindings.iter().filter(|b| b.session == session.id) {
        let name = project_of(snapshot, &binding.target)
            .and_then(|id| snapshot.projects.iter().find(|p| &p.id == id))
            .map(|p| p.name.as_str());
        if let Some(name) = name
            && !parts.contains(&name)
        {
            parts.push(name);
        }
    }
    parts.extend(session.role.map(|role| role_label(Some(role))));
    parts.join(" · ")
}

/// モデルか推論の強さが分かっているセッション（Swift のアプリと同じ）。スナップショットの順に並べる。
pub fn session_rows(snapshot: &StateSnapshot) -> Vec<SessionRow> {
    snapshot
        .sessions
        .iter()
        .filter(|s| s.model.is_some() || s.effort.is_some())
        .map(|s| SessionRow {
            id: s.id.0.clone(),
            name: s.name.clone().unwrap_or_else(|| s.id.0.clone()),
            origin: origin(snapshot, s),
            model: s.model.clone().unwrap_or_else(|| "未確認".into()),
            effort: s.effort.map_or("記録なし", Effort::as_str),
        })
        .collect()
}

/// ハーネスを選んでいないときの表示（Deck に組み込みのハーネスで動く）。
pub const BUILT_IN_HARNESS: &str = "組み込み";

/// ハーネスの選択肢1つ。`value` は `<select>` の値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessOption {
    pub harness: HarnessRef,
    pub value: String,
    pub label: String,
}

fn harness_value(harness: &HarnessRef) -> String {
    format!("{}/{}", harness.repo, harness.name)
}

/// 企画が選んでいるハーネス。選んでいなければ `None`（組み込み）。
pub fn selected_harness(harnesses: &HarnessesResponse, project: &ProjectId) -> Option<HarnessRef> {
    harnesses
        .selected
        .iter()
        .find(|s| &s.project == project)
        .map(|s| s.harness.clone())
}

/// ハーネスの選択肢（組み込みのほか）。選んであるものが今は読めない（選べるものにない）ときは、それも
/// 足し、作業が始まらないことを書く。
pub fn harness_options(
    harnesses: &HarnessesResponse,
    current: Option<&HarnessRef>,
) -> Vec<HarnessOption> {
    let mut options: Vec<HarnessOption> = harnesses
        .choices
        .iter()
        .map(|choice| {
            let value = harness_value(&choice.harness);
            let commit = &choice.commit[..choice.commit.len().min(12)];
            let label = match &choice.description {
                Some(description) => format!("{value}：{description}（{commit}）"),
                None => format!("{value}（{commit}）"),
            };
            HarnessOption {
                harness: choice.harness.clone(),
                value,
                label,
            }
        })
        .collect();
    if let Some(current) = current
        && !options.iter().any(|o| &o.harness == current)
    {
        let value = harness_value(current);
        options.push(HarnessOption {
            harness: current.clone(),
            label: format!("{value}（今は読めないので、この企画の作業は始まりません）"),
            value,
        });
    }
    options
}

/// `<select>` の値からハーネスを引く。空（組み込み）や知らない値は `None`。
pub fn parse_harness(options: &[HarnessOption], value: &str) -> Option<HarnessRef> {
    options
        .iter()
        .find(|o| o.value == value)
        .map(|o| o.harness.clone())
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AgentSettings, HarnessChoice, ModelChoice, ProjectHarness, RoleDefault, Timestamp,
    };

    use super::*;

    fn defaults() -> AgentDefaults {
        let role = |model: &str| RoleDefault {
            model: model.into(),
            effort: None,
        };
        AgentDefaults {
            chat: role("a"),
            work: role("a"),
            coordinator: role("b"),
            models: vec![
                ModelChoice {
                    model: "a".into(),
                    efforts: vec![Effort::Low, Effort::High],
                },
                ModelChoice {
                    model: "b".into(),
                    efforts: vec![Effort::Max],
                },
            ],
            efforts: vec![Effort::Low, Effort::High, Effort::Max],
        }
    }

    fn choice(model: Option<&str>, effort: Option<Effort>) -> Choice {
        Choice {
            model: model.map(Into::into),
            effort,
        }
    }

    #[test]
    fn options_come_from_the_service_response() {
        let d = defaults();
        assert_eq!(model_options(&d, None), ["a", "b"]);
        assert_eq!(model_options(&d, Some("old")), ["a", "b", "old"]);
        assert_eq!(effort_options(&d, &choice(None, None)), d.efforts);
        assert_eq!(
            effort_options(&d, &choice(Some("a"), None)),
            [Effort::Low, Effort::High]
        );
        assert_eq!(effort_options(&d, &choice(Some("old"), None)), d.efforts);
        assert_eq!(
            effort_options(&d, &choice(Some("b"), Some(Effort::Low))),
            [Effort::Max, Effort::Low]
        );
    }

    #[test]
    fn changing_the_model_drops_an_effort_it_does_not_offer() {
        let d = defaults();
        let current = choice(Some("a"), Some(Effort::High));
        assert_eq!(
            with_model(&d, &current, Some("b".into())),
            choice(Some("b"), None)
        );
        assert_eq!(
            with_model(&d, &current, None),
            choice(None, Some(Effort::High))
        );
    }

    #[test]
    fn effort_values_round_trip_through_the_select() {
        for effort in Effort::ALL {
            assert_eq!(parse_effort(effort.as_str()), Some(effort));
        }
        assert_eq!(parse_effort(""), None);
    }

    #[test]
    fn reads_the_saved_project_setting() {
        let mut snapshot: StateSnapshot = serde_json::from_str(include_str!(
            "../../../tests/fixtures/api/state_snapshot.json"
        ))
        .unwrap();
        let project = ProjectId("p".into());
        snapshot.agent_settings = vec![AgentSettings {
            target: SettingsTarget::Project(project.clone()),
            model: Some("a".into()),
            effort: None,
        }];
        assert_eq!(saved(&snapshot, &project), choice(Some("a"), None));
        assert_eq!(saved(&snapshot, &ProjectId("q".into())), Choice::default());
    }

    #[test]
    fn a_role_default_says_where_it_was_decided() {
        let built_in = RoleModel {
            role: SessionRole::Work,
            model: "sonnet".into(),
            source: RoleModelSource::BuiltIn,
            effort: None,
            base_model: "sonnet".into(),
            base_source: RoleModelSource::BuiltIn,
        };
        assert_eq!(role_saved(&built_in), Choice::default());
        assert_eq!(
            role_line(&built_in),
            "今は モデル sonnet（組み込みの既定）・推論の強さ Claude Code の既定"
        );
        assert_eq!(
            role_unset(&built_in),
            "指定しない：sonnet（組み込みの既定）"
        );
        let saved = RoleModel {
            model: "opus".into(),
            source: RoleModelSource::Screen,
            effort: Some(Effort::High),
            base_model: "haiku".into(),
            base_source: RoleModelSource::Config,
            ..built_in
        };
        assert_eq!(role_saved(&saved), choice(Some("opus"), Some(Effort::High)));
        assert_eq!(
            role_line(&saved),
            "今は モデル opus（画面で保存した値）・推論の強さ high"
        );
        assert_eq!(role_unset(&saved), "指定しない：haiku（設定ファイルの値）");
        assert_ne!(EFFORT_UNSET, INHERIT);
    }

    /// ほかの画面で同じ値を選んでいたときと、保存の応答だけが落ちて押し直したとき（#1686）。
    #[test]
    fn a_role_already_at_the_picked_value_counts_as_saved() {
        let (unset, opus) = (Choice::default(), choice(Some("opus"), None));
        let edit = RoleEdit::pick(None, unset.clone(), opus.clone());
        assert_eq!(edit.check(&unset), RoleCheck::Write);
        assert_eq!(edit.check(&opus), RoleCheck::Saved);
        let other = choice(Some("opus"), Some(Effort::High));
        assert_eq!(edit.check(&other), RoleCheck::Moved);
    }

    /// 選んでいる間に、別の役割の保存で手元の値が新しくなっても、選び始めたときの値と比べる（#1686）。
    #[test]
    fn a_role_is_compared_with_the_value_seen_when_the_pick_began() {
        let (unset, opus) = (Choice::default(), choice(Some("opus"), None));
        let moved = choice(None, Some(Effort::High));
        let first = RoleEdit::pick(None, unset.clone(), choice(Some("haiku"), None));
        let edit = RoleEdit::pick(Some(first), moved.clone(), opus.clone());
        assert_eq!(edit.check(&moved), RoleCheck::Moved);
        assert_eq!(edit.check(&unset), RoleCheck::Write);
        // 選んでいた値が保存してある値と同じになっていたら、そこから選び始める。
        let again = RoleEdit::pick(Some(edit), opus.clone(), moved.clone());
        assert_eq!(again.check(&opus), RoleCheck::Write);
        assert_eq!(again.check(&unset), RoleCheck::Moved);
    }

    #[test]
    fn known_models_have_a_note() {
        for model in ["fable", "opus", "sonnet", "haiku"] {
            assert!(model_note(model).is_some(), "{model}");
        }
        assert_eq!(model_note("claude-x"), None);
    }

    fn pick(repo: &str, name: &str) -> HarnessRef {
        HarnessRef {
            repo: repo.into(),
            name: name.into(),
        }
    }

    #[test]
    fn harness_options_show_the_commit_and_a_selection_that_cannot_be_read() {
        let harnesses = HarnessesResponse {
            choices: vec![
                HarnessChoice {
                    harness: pick("skills", "loop"),
                    commit: "abcdef0123456789abcdef".into(),
                    description: Some("回して直す".into()),
                },
                HarnessChoice {
                    harness: pick("skills", "graph"),
                    commit: "0123456789abcdef".into(),
                    description: None,
                },
            ],
            selected: vec![ProjectHarness {
                project: ProjectId("p".into()),
                harness: pick("skills", "gone"),
                updated_at: Timestamp::from_unix_secs(0).unwrap(),
            }],
        };
        let p = ProjectId("p".into());
        let current = selected_harness(&harnesses, &p);
        assert_eq!(current, Some(pick("skills", "gone")));
        assert_eq!(selected_harness(&harnesses, &ProjectId("q".into())), None);
        let options = harness_options(&harnesses, current.as_ref());
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "skills/loop：回して直す（abcdef012345）",
                "skills/graph（0123456789ab）",
                "skills/gone（今は読めないので、この企画の作業は始まりません）",
            ]
        );
        assert_eq!(
            parse_harness(&options, "skills/graph"),
            Some(pick("skills", "graph"))
        );
        assert_eq!(parse_harness(&options, ""), None);
        assert_eq!(parse_harness(&options, "other/x"), None);
        assert_eq!(harness_options(&harnesses, None).len(), 2);
    }
}
