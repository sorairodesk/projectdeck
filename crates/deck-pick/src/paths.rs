//! 呼び出すルートの、パスと問い合わせ文字列。

use deck_api::{IdempotencyKey, ProjectId, UiNoteId, UiPickRoute, percent_encode};

pub fn context(page_url: &str) -> String {
    format!(
        "{}?url={}",
        UiPickRoute::GetPickContext.path(),
        percent_encode(page_url)
    )
}

pub fn upload_image(project: &ProjectId, key: &IdempotencyKey) -> String {
    let path = UiPickRoute::UploadPickImage
        .path()
        .replace("{project}", &percent_encode(&project.0));
    format!("{path}?idempotency_key={}", percent_encode(&key.0))
}

pub fn create_note(project: &ProjectId) -> String {
    UiPickRoute::CreateUiNote
        .path()
        .replace("{project}", &percent_encode(&project.0))
}

pub fn resend_note(note: &UiNoteId) -> String {
    UiPickRoute::ResendUiNote
        .path()
        .replace("{note}", &percent_encode(&note.0))
}

pub fn create_issue(note: &UiNoteId) -> String {
    UiPickRoute::CreateUiNoteIssue
        .path()
        .replace("{note}", &percent_encode(&note.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_encode_their_values() {
        assert_eq!(
            context("http://h:1/web/#/projects/p 1"),
            "/v2/ui-pick/context?url=http%3A%2F%2Fh%3A1%2Fweb%2F%23%2Fprojects%2Fp%201"
        );
        assert_eq!(
            upload_image(&ProjectId("a/b".into()), &IdempotencyKey("k&1".into())),
            "/v2/projects/a%2Fb/ui-pick-images?idempotency_key=k%261"
        );
        assert_eq!(
            create_note(&ProjectId("p1".into())),
            "/v2/projects/p1/ui-notes"
        );
        assert_eq!(
            resend_note(&UiNoteId("un1-2".into())),
            "/v2/ui-notes/un1-2/resend"
        );
        assert_eq!(
            create_issue(&UiNoteId("un 1".into())),
            "/v2/ui-notes/un%201/issue"
        );
    }
}
