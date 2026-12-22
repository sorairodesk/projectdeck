use deck_api::{
    Column, CreateTrackRequest, GitHubItem, IdempotencyKey, IssueNumber, ProjectId, RepoRef,
    SetTrackAfterRequest, Tag, Track, TrackId, TrackItem, TrackProvenance, TrackRoute,
    TriageDecision, TriageTrackRequest, UpdateTrackRequest,
};

use super::{ClientError, json_call, json_text, new_key};
use crate::route;

/// Track を別の列に移す（`POST /v2/tracks/{track}`）。画面には `TrackUpdated` の出来事で反映する。
pub async fn move_track(track: &TrackId, column: Column) -> Result<Track, ClientError> {
    let body = json_text(&UpdateTrackRequest {
        title: None,
        column: Some(column),
        priority: None,
        clear_priority: false,
        tags: None,
        model: None,
        clear_model: false,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::UpdateTrack, &[&track.0]),
        Some(body),
    )
    .await
}

/// Track の前の Track と、自動で始める設定を置き換える（`POST /v2/tracks/{track}/after`）。
/// 画面には `TrackUpdated` の出来事で反映する。
pub async fn set_track_after(
    track: &TrackId,
    after: Vec<TrackId>,
    auto_start: bool,
    prompt: Option<String>,
) -> Result<Track, ClientError> {
    let body = json_text(&SetTrackAfterRequest {
        after,
        auto_start,
        prompt,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::SetTrackAfter, &[&track.0]),
        Some(body),
    )
    .await
}

/// Track の作業のモデルを変える（`POST /v2/tracks/{track}`）。`None` で外して継承に戻す。
/// 画面には `TrackUpdated` の出来事で反映する。
pub async fn set_track_model(track: &TrackId, model: Option<String>) -> Result<Track, ClientError> {
    let clear_model = model.is_none();
    let body = json_text(&UpdateTrackRequest {
        title: None,
        column: None,
        priority: None,
        clear_priority: false,
        tags: None,
        model,
        clear_model,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::UpdateTrack, &[&track.0]),
        Some(body),
    )
    .await
}

/// Track のタグを差し替える（`POST /v2/tracks/{track}`）。作業の詳細で仕事の種類（#247）を選び直すとき、
/// `kind:` タグを1つだけ入れ替えたタグすべてを送る（[`crate::cards::with_track_kind`]）。
/// 画面には `TrackUpdated` の出来事で反映する。
pub async fn set_track_tags(track: &TrackId, tags: Vec<Tag>) -> Result<Track, ClientError> {
    let body = json_text(&UpdateTrackRequest {
        title: None,
        column: None,
        priority: None,
        clear_priority: false,
        tags: Some(tags),
        model: None,
        clear_model: false,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::UpdateTrack, &[&track.0]),
        Some(body),
    )
    .await
}

/// Track の出所（`GET /v2/track-provenance?track=…`、#319）：作った人と採用の記録。
pub async fn fetch_track_provenance(track: &TrackId) -> Result<TrackProvenance, ClientError> {
    json_call("GET", &crate::cards::track_provenance_path(&track.0), None).await
}

/// 企画の Track ごとの直近7日の時間の使い方（`GET /v2/time-use?project=…`、#254）。
pub async fn fetch_time_use(project: &ProjectId) -> Result<deck_api::TimeUseReport, ClientError> {
    json_call("GET", &crate::cards::time_use_path(&project.0), None).await
}

/// 企画の Track の場所（`GET /v2/track-places?project=…`、#488）：worktree・ブランチ・PR。
pub async fn fetch_track_places(
    project: &ProjectId,
) -> Result<deck_api::TrackPlacesList, ClientError> {
    json_call("GET", &crate::cards::track_places_path(&project.0), None).await
}

/// 実績からの振り分けの提案（`GET /v2/model-suggestion?kind=…&project=…`、#247 の④）。企画を省けば
/// 全部の企画の実績から。
pub async fn fetch_model_suggestion(
    kind: &str,
    project: Option<&ProjectId>,
) -> Result<deck_api::ModelSuggestion, ClientError> {
    let path = crate::cards::model_suggestion_path(kind, project.map(|p| p.0.as_str()));
    json_call("GET", &path, None).await
}

/// 外の人が書いた Issue を取り込み、Idea の Track にする（`POST /v2/tracks` に Issue の link を付ける、
/// #438）。画面には `TrackCreated` の出来事で反映する。
pub async fn take_in_issue(
    project: &ProjectId,
    repo: RepoRef,
    number: u32,
    title: String,
) -> Result<Track, ClientError> {
    let issue = TrackItem::Issue(GitHubItem::new(repo, IssueNumber(number)));
    take_in(project, title, issue, new_key()).await
}

/// 外部 PR を Idea の Track にする（#319）。Track の題は bot が読むので、PR の題は使わない
/// （[`crate::external_prs::track_title`]）。サービスは同じ PR の Track を断らないので、結果が分からずに押し直す
/// ときも同じ `key` を渡す。
pub async fn take_in_pr(
    project: &ProjectId,
    pr: GitHubItem,
    key: IdempotencyKey,
) -> Result<Track, ClientError> {
    let title = crate::external_prs::track_title(&pr);
    take_in(project, title, TrackItem::Pr(pr), key).await
}

async fn take_in(
    project: &ProjectId,
    title: String,
    item: TrackItem,
    idempotency_key: IdempotencyKey,
) -> Result<Track, ClientError> {
    let body = json_text(&CreateTrackRequest {
        project: project.clone(),
        title,
        column: Column::Idea,
        priority: None,
        tags: Vec::new(),
        links: vec![item],
        model: None,
        idempotency_key,
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::CreateTrack, &[]),
        Some(body),
    )
    .await
}

/// Idea の列の Track を保留か見送りにする（`POST /v2/tracks/{track}/triage`、#163）。サービスが
/// つないだ Issue にコメントを書き、画面には `TrackUpdated` と `WorkUpdated` の出来事で反映する。
/// 結果の分からない送り直しには同じ `idempotency_key` を渡す（[`crate::base::RetryKey`]）。
pub async fn triage_track(
    track: &TrackId,
    decision: TriageDecision,
    idempotency_key: IdempotencyKey,
) -> Result<Track, ClientError> {
    let body = json_text(&TriageTrackRequest {
        decision,
        idempotency_key,
    })?;
    json_call(
        "POST",
        &route::api_path(TrackRoute::TriageTrack, &[&track.0]),
        Some(body),
    )
    .await
}
