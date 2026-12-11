//! 企画の mod（UI pick）の設定の欄の値。ブラウザなしで試験できる。
//!
//! 欄が持つのは入力中の値だけで、画面の持ち主の決め方や重なりの検査はサービスが行う。

use deck_api::{
    ModConfig, PageMatch, ProjectMod, SetProjectModRequest, UiPickConfig, UrlPageMatch,
};

/// 別のオリジンの画面1件の入力欄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlRow {
    /// 欄を並べ直さないための番号。保存しない。
    pub key: u32,
    pub origin: String,
    pub path_prefix: String,
}

/// UI pick の mod の設定の欄。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiPickForm {
    pub enabled: bool,
    /// このサービスが配る deck-web（`/web/`）を当てはめるか。
    pub deck_web: bool,
    pub urls: Vec<UrlRow>,
}

impl UiPickForm {
    /// 保存してある設定を欄にする。設定がなければ、無効で画面もない欄にする。
    pub fn from_saved(mods: &[ProjectMod]) -> Self {
        let mut form = Self::default();
        // 設定は mod の種類ごとに1件で、いまの種類は UI pick だけである。
        let saved = mods.first().map(|m| match &m.config {
            ModConfig::UiPick(config) => (m.enabled, config),
        });
        let Some((enabled, config)) = saved else {
            return form;
        };
        form.enabled = enabled;
        for page in &config.pages {
            match page {
                PageMatch::DeckWeb => form.deck_web = true,
                PageMatch::Url(url) => form.push_url(&url.origin, &url.path_prefix),
            }
        }
        form
    }

    /// 別のオリジンの画面の欄を1つ足す。
    pub fn push_url(&mut self, origin: &str, path_prefix: &str) {
        let key = self.urls.iter().map(|row| row.key + 1).max().unwrap_or(0);
        self.urls.push(UrlRow {
            key,
            origin: origin.to_owned(),
            path_prefix: path_prefix.to_owned(),
        });
    }

    pub fn remove_url(&mut self, key: u32) {
        self.urls.retain(|row| row.key != key);
    }

    /// 保存の要求。前後の空白は落とし、両方が空の欄は送らない。
    pub fn request(&self) -> SetProjectModRequest {
        let mut pages = Vec::new();
        if self.deck_web {
            pages.push(PageMatch::DeckWeb);
        }
        pages.extend(self.urls.iter().filter_map(|row| {
            let origin = row.origin.trim();
            let path_prefix = row.path_prefix.trim();
            (!origin.is_empty() || !path_prefix.is_empty()).then(|| {
                PageMatch::Url(UrlPageMatch {
                    origin: origin.to_owned(),
                    path_prefix: path_prefix.to_owned(),
                })
            })
        }));
        SetProjectModRequest {
            enabled: self.enabled,
            config: ModConfig::UiPick(UiPickConfig { pages }),
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{ProjectId, Timestamp};

    use super::*;

    fn saved(enabled: bool, pages: Vec<PageMatch>) -> ProjectMod {
        ProjectMod {
            project: ProjectId("p1".to_owned()),
            enabled,
            config: ModConfig::UiPick(UiPickConfig { pages }),
            updated_at: Timestamp::from_unix_secs(1_000).unwrap(),
        }
    }

    fn url(origin: &str, path_prefix: &str) -> PageMatch {
        PageMatch::Url(UrlPageMatch {
            origin: origin.to_owned(),
            path_prefix: path_prefix.to_owned(),
        })
    }

    #[test]
    fn unsaved_mod_is_disabled_without_pages() {
        let form = UiPickForm::from_saved(&[]);
        assert_eq!(form, UiPickForm::default());
        assert!(!form.request().enabled);
    }

    #[test]
    fn saved_settings_round_trip() {
        let pages = vec![PageMatch::DeckWeb, url("http://127.0.0.1:8000", "/report/")];
        let request = UiPickForm::from_saved(&[saved(true, pages.clone())]).request();
        assert!(request.enabled);
        assert_eq!(request.config, ModConfig::UiPick(UiPickConfig { pages }));
    }

    #[test]
    fn request_trims_inputs_and_drops_empty_rows() {
        let mut form = UiPickForm::default();
        form.push_url("", "  ");
        form.push_url(" http://127.0.0.1:8000 ", " / ");
        // 片方だけの欄は送り、断る理由はサービスに任せる。
        form.push_url("http://127.0.0.1:9000", "");
        assert_eq!(
            form.request().config,
            ModConfig::UiPick(UiPickConfig {
                pages: vec![
                    url("http://127.0.0.1:8000", "/"),
                    url("http://127.0.0.1:9000", ""),
                ],
            })
        );
    }

    #[test]
    fn row_keys_stay_unique_after_removal() {
        let mut form = UiPickForm::default();
        form.push_url("a", "/");
        form.push_url("b", "/");
        form.remove_url(0);
        form.push_url("c", "/");
        let keys: Vec<_> = form.urls.iter().map(|row| row.key).collect();
        assert_eq!(keys, [1, 2]);
    }
}
