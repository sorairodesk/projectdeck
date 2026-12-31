//! `Ideas` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: IdeaRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        headers,
        payload,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        IdeaRoute::ListIdeas => with_etag(headers, &service.ideas()?),
        IdeaRoute::CreateIdea => json(service.create_idea(body(headers, payload)?)?),
        IdeaRoute::PromoteIdea => {
            let id = IdeaId(param(0));
            json(service.promote_idea(&id, body(headers, payload)?)?)
        }
        IdeaRoute::GetIdea => json(service.get_idea(&IdeaId(param(0)))?),
        IdeaRoute::CreateIdeaDraft => json(service.create_idea_draft(&IdeaId(param(0)))?),
        IdeaRoute::UpdateIdea => {
            let id = IdeaId(param(0));
            json(service.update_idea(&id, body(headers, payload)?)?)
        }
        IdeaRoute::DeleteIdea => json(service.delete_idea(&IdeaId(param(0)))?),
        IdeaRoute::SetIdeaIssueSetting => {
            json(service.set_idea_issue_setting(body(headers, payload)?)?)
        }
        // 型とルートだけを先に入れた（#3014）。保存と読み出しは #203 の実装で入れる。
        IdeaRoute::GetIdeaConfidenceSettings | IdeaRoute::SetIdeaConfidenceSetting => {
            Err(crate::service::api_error(
                ApiErrorKind::Conflict,
                "確度のしきい値の設定は、まだ対応していない",
            ))
        }
    }
}
