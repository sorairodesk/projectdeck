use deck_api::{
    AnswerIdeaRequest, IdeaAnswer, IdeaJudgmentList, ProjectId, StartIdeaJudgmentRequest,
    idea_judgment_paths,
};

use super::{ClientError, json_call, json_text};
use crate::idea_judgments;

/// 企画の Idea の判定の一覧と進み具合（`GET /v2/idea-judgments?project=…`、#163）。
pub async fn fetch_idea_judgments(project: &ProjectId) -> Result<IdeaJudgmentList, ClientError> {
    json_call("GET", &idea_judgments::api_path(project), None).await
}

/// 判定を裏で始める（`POST /v2/idea-judgments`）。
pub async fn start_idea_judgment(project: &ProjectId) -> Result<IdeaJudgmentList, ClientError> {
    let body = json_text(&StartIdeaJudgmentRequest {
        project: project.clone(),
    })?;
    json_call("POST", idea_judgment_paths::IDEA_JUDGMENTS, Some(body)).await
}

/// 要相談に答える（`POST /v2/idea-judgments/answers`）。サービスが Issue にコメントを書く。結果の
/// 分からない送り直しには同じ `idempotency_key` を渡す（[`crate::base::RetryKey`]）。
pub async fn answer_idea(request: &AnswerIdeaRequest) -> Result<IdeaAnswer, ClientError> {
    let body = json_text(request)?;
    json_call(
        "POST",
        idea_judgment_paths::IDEA_JUDGMENT_ANSWERS,
        Some(body),
    )
    .await
}
