//! 検索の質の記録（#218）：送った検索を残し、集計で読む。

use crate::common::*;

#[tokio::test]
async fn searches_are_recorded_and_counted() {
    let h = harness();
    let empty: SearchStats = read(h.get(search_log_paths::SEARCH_STATS).await).await;
    assert!(empty.surfaces.is_empty());
    assert_eq!(
        empty.since.unix_secs() + 30 * 24 * 60 * 60,
        empty.until.unix_secs()
    );

    let event = |surface, query: &str, hits, opened| SearchEvent {
        surface,
        project: None,
        query: query.to_owned(),
        hits,
        opened,
    };
    let batch = SearchLogBatch {
        events: vec![
            event(SearchSurface::Find, "Deck", 3, Some(2)),
            event(SearchSurface::Find, "nothing", 0, None),
            event(SearchSurface::Vault, "メモ", 4, None),
        ],
    };
    let sent = h.post(search_log_paths::SEARCH_LOG, &batch).await;
    assert_eq!(sent.status(), StatusCode::NO_CONTENT);
    let file = std::fs::read_to_string(h.home.path().join("search-log.jsonl")).unwrap();
    assert_eq!(file.lines().count(), 3);
    assert!(file.contains(r#""query":"deck""#), "{file}");

    let stats: SearchStats = read(h.get(search_log_paths::SEARCH_STATS).await).await;
    assert_eq!(stats.surfaces.len(), 2);
    let find = &stats.surfaces[0];
    assert_eq!((find.searches, find.zero_hits, find.opened), (2, 1, 1));
    assert_eq!(
        (find.zero_hit_rate, find.opened_rate, find.open_rank_median),
        (Some(50), Some(100), Some(2))
    );
    assert_eq!(stats.zero_hit_queries[0].query, "nothing");
    assert_eq!(stats.unopened_queries[0].query, "メモ");

    let path = format!("{}?surface=vault", search_log_paths::SEARCH_STATS);
    let vault: SearchStats = read(h.get(&path).await).await;
    assert_eq!(vault.surfaces.len(), 1);
    assert!(vault.zero_hit_queries.is_empty());

    for bad in ["days=0", "days=91", "surface=palette"] {
        let path = format!("{}?{bad}", search_log_paths::SEARCH_STATS);
        assert_eq!(
            h.get(&path).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let too_many = SearchLogBatch {
        events: vec![event(SearchSurface::Find, "x", 1, None); SEARCH_LOG_BATCH_MAX + 1],
    };
    assert_eq!(
        h.post(search_log_paths::SEARCH_LOG, &too_many)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}
