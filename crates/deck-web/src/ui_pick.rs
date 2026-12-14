//! UI pick（会話の右に画面の欄を開き、選んだ要素を bot との会話に引用する）の、DOM を使わない部分。
//! 画面は [`crate::view::ui_pick`] と [`crate::view::pick`]。

use deck_api::ProjectId;

use crate::route;

/// 照準のボタンから入ったときに、欄に最初に開く画面。いま見ている画面（`here`、`location.hash`）を開く。
/// bot の画面（`dot`）そのものから押したときは、欄に同じ会話を並べても選ぶものがないので、企画の看板を開く。
pub fn pane_start(here: &str, dot: &str, project: &ProjectId) -> String {
    if here.is_empty() || here == "#" || here == dot {
        route::works_href(project)
    } else {
        here.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pane_opens_the_page_being_viewed() {
        let project = ProjectId("p1".into());
        let dot = route::dot_href(&project);
        assert_eq!(
            pane_start("#/projects/p1/settings", &dot, &project),
            "#/projects/p1/settings"
        );
        assert_eq!(pane_start("#/ideas", &dot, &project), "#/ideas");
    }

    #[test]
    fn from_the_bot_page_itself_the_pane_opens_the_board() {
        let project = ProjectId("p1".into());
        let dot = route::dot_href(&project);
        assert_eq!(
            pane_start(&dot, &dot, &project),
            route::works_href(&project)
        );
        assert_eq!(pane_start("", &dot, &project), route::works_href(&project));
    }
}
