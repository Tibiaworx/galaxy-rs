//! The user's owned games, via embed.gog.com's paginated product list.

use serde::{Deserialize, Serialize};

use crate::error::{check, Result};

const PRODUCTS_URL: &str = "https://embed.gog.com/account/getFilteredProducts";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Game {
    pub id: u64,
    pub title: String,
    /// Cover art URL (absolute, https).
    pub image: String,
    /// Store page path, e.g. `/game/witcher_3`.
    pub url: String,
    pub category: String,
    pub platforms: Platforms,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Platforms {
    pub windows: bool,
    pub mac: bool,
    pub linux: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProductPage {
    total_pages: u32,
    products: Vec<RawProduct>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProduct {
    id: u64,
    title: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    works_on: RawWorksOn,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct RawWorksOn {
    #[serde(default)]
    windows: bool,
    #[serde(default)]
    mac: bool,
    #[serde(default)]
    linux: bool,
}

impl From<RawProduct> for Game {
    fn from(p: RawProduct) -> Self {
        Game {
            id: p.id,
            title: p.title,
            // The API gives a protocol-relative base like `//images-1.gog.com/<hash>`.
            image: if p.image.is_empty() {
                String::new()
            } else {
                format!("https:{}_392.jpg", p.image)
            },
            url: p.url,
            category: p.category,
            platforms: Platforms {
                windows: p.works_on.windows,
                mac: p.works_on.mac,
                linux: p.works_on.linux,
            },
        }
    }
}

pub struct Library<'a> {
    http: &'a reqwest::Client,
    token: &'a str,
}

impl<'a> Library<'a> {
    pub fn new(http: &'a reqwest::Client, token: &'a str) -> Self {
        Self { http, token }
    }

    /// All owned games (mediaType=1 excludes movies), sorted by title.
    pub async fn owned_games(&self) -> Result<Vec<Game>> {
        let mut games = Vec::new();
        let mut page = 1;
        loop {
            let resp = self
                .http
                .get(PRODUCTS_URL)
                .bearer_auth(self.token)
                .query(&[("mediaType", "1"), ("page", &page.to_string())])
                .send()
                .await?;
            let data: ProductPage = check(resp).await?.json().await?;
            games.extend(data.products.into_iter().map(Game::from));
            if page >= data.total_pages {
                break;
            }
            page += 1;
        }
        games.sort_by_key(|g| g.title.to_lowercase());
        Ok(games)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_product_page() {
        let json = r#"{
            "totalPages": 1,
            "products": [{
                "id": 1207658924, "title": "Unreal Tournament 2004",
                "image": "//images-2.gog.com/abc", "url": "/game/ut2004",
                "category": "Shooter",
                "worksOn": {"Windows": true, "Mac": false, "Linux": true}
            }]
        }"#;
        let page: ProductPage = serde_json::from_str(json).unwrap();
        let game = Game::from(page.products.into_iter().next().unwrap());
        assert_eq!(game.image, "https://images-2.gog.com/abc_392.jpg");
        assert!(game.platforms.windows && game.platforms.linux && !game.platforms.mac);
    }
}
