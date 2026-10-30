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
    /// `YYYY-MM-DD`, if GOG knows it.
    #[serde(default)]
    pub release_date: Option<String>,
    /// The user's rating, 0 if not rated.
    #[serde(default)]
    pub rating: u32,
    /// 0 for the most recent purchase, counting up to the oldest.
    #[serde(default)]
    pub purchase_order: usize,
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
    #[serde(default)]
    release_date: Option<RawDate>,
    #[serde(default)]
    rating: Option<u32>,
}

#[derive(Deserialize)]
struct RawDate {
    /// e.g. `2022-10-18 00:00:00.000000`
    date: String,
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
            release_date: p.release_date.and_then(|d| d.date.get(..10).map(str::to_owned)),
            rating: p.rating.unwrap_or(0),
            purchase_order: 0,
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

    /// All owned games (mediaType=1 excludes movies), sorted by title, with
    /// `purchase_order` filled in (fetched newest purchase first).
    pub async fn owned_games(&self) -> Result<Vec<Game>> {
        let mut games = Vec::new();
        let mut page = 1;
        loop {
            let resp = self
                .http
                .get(PRODUCTS_URL)
                .bearer_auth(self.token)
                .query(&[("mediaType", "1"), ("sortBy", "date_purchased"), ("page", &page.to_string())])
                .send()
                .await?;
            let data: ProductPage = check(resp).await?.json().await?;
            games.extend(data.products.into_iter().map(Game::from));
            if page >= data.total_pages {
                break;
            }
            page += 1;
        }
        for (i, g) in games.iter_mut().enumerate() {
            g.purchase_order = i;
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
                "worksOn": {"Windows": true, "Mac": false, "Linux": true},
                "releaseDate": {"date": "2004-03-16 00:00:00.000000", "timezone_type": 1, "timezone": "+02:00"},
                "rating": 4
            }]
        }"#;
        let page: ProductPage = serde_json::from_str(json).unwrap();
        let game = Game::from(page.products.into_iter().next().unwrap());
        assert_eq!(game.image, "https://images-2.gog.com/abc_392.jpg");
        assert!(game.platforms.windows && game.platforms.linux && !game.platforms.mac);
        assert_eq!(game.release_date.as_deref(), Some("2004-03-16"));
        assert_eq!(game.rating, 4);
    }
}
