//! The GOG store: browsing the catalog (catalog.gog.com) and product pages
//! (api.gog.com/v2/games). Neither needs a login.

use serde::{Deserialize, Serialize};

use crate::error::{check, Result};

const CATALOG_URL: &str = "https://catalog.gog.com/v1/catalog";
const PRODUCT_URL: &str = "https://api.gog.com/v2/games";
const USER_DATA_URL: &str = "https://embed.gog.com/userData.json";
pub const PAGE_SIZE: u32 = 48;
const LOCALE: &str = "en-US";

/// Country and currency used for prices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Region {
    pub country: String,
    pub currency: String,
}

impl Default for Region {
    fn default() -> Self {
        Self { country: "US".into(), currency: "USD".into() }
    }
}

/// The store region GOG picks for this user (by account, or by IP when `token` is None).
pub async fn region(http: &reqwest::Client, token: Option<&str>) -> Result<Region> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UserData {
        country: Option<String>,
        selected_currency: Option<Currency>,
    }
    #[derive(Deserialize)]
    struct Currency {
        code: String,
    }

    let mut req = http.get(USER_DATA_URL);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let data: UserData = check(req.send().await?).await?.json().await?;
    let default = Region::default();
    Ok(Region {
        country: data.country.unwrap_or(default.country),
        currency: data.selected_currency.map(|c| c.code).unwrap_or(default.currency),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Trending,
    Bestselling,
    New,
    Discounted,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CatalogQuery {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub sort: Sort,
    /// 1-based.
    #[serde(default = "first_page")]
    pub page: u32,
}

fn first_page() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogPage {
    pub pages: u32,
    pub total: u32,
    pub products: Vec<StoreProduct>,
}

/// A product tile in the store.
#[derive(Debug, Clone, Serialize)]
pub struct StoreProduct {
    pub id: u64,
    pub slug: String,
    pub title: String,
    pub cover: String,
    pub product_type: String,
    pub release_date: Option<String>,
    pub coming_soon: bool,
    pub developers: Vec<String>,
    pub genres: Vec<String>,
    pub os: Vec<String>,
    pub price: Option<Price>,
    /// Average review score out of 5.
    pub rating: Option<f32>,
    pub store_link: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Price {
    /// Formatted, e.g. `$17.99`.
    pub final_price: String,
    pub base_price: String,
    /// e.g. `-60%`, when discounted.
    pub discount: Option<String>,
    pub free: bool,
}

#[derive(Deserialize)]
struct RawCatalog {
    pages: u32,
    #[serde(rename = "productCount")]
    product_count: u32,
    products: Vec<RawStoreProduct>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStoreProduct {
    id: String,
    slug: String,
    title: String,
    #[serde(default)]
    cover_horizontal: Option<String>,
    #[serde(default)]
    product_type: String,
    #[serde(default)]
    product_state: String,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    developers: Vec<String>,
    #[serde(default)]
    genres: Vec<Named>,
    #[serde(default)]
    operating_systems: Vec<String>,
    #[serde(default)]
    price: Option<RawPrice>,
    #[serde(default)]
    reviews_rating: Option<u32>,
    #[serde(default)]
    store_link: String,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPrice {
    #[serde(rename = "final")]
    final_price: String,
    base: String,
    #[serde(default)]
    discount: Option<String>,
    final_money: Money,
}

#[derive(Deserialize)]
struct Money {
    amount: String,
}

impl From<RawStoreProduct> for StoreProduct {
    fn from(p: RawStoreProduct) -> Self {
        StoreProduct {
            id: p.id.parse().unwrap_or_default(),
            slug: p.slug,
            title: p.title,
            cover: p.cover_horizontal.unwrap_or_default(),
            product_type: p.product_type,
            release_date: p.release_date.map(|d| d.replace('.', "-")),
            coming_soon: p.product_state == "coming-soon",
            developers: p.developers,
            genres: p.genres.into_iter().map(|g| g.name).collect(),
            os: p.operating_systems,
            price: p.price.map(|r| Price {
                free: r.final_money.amount.parse::<f64>().is_ok_and(|a| a == 0.0),
                final_price: r.final_price,
                base_price: r.base,
                discount: r.discount.filter(|d| !d.is_empty()),
            }),
            // GOG reports 0-50.
            rating: p.reviews_rating.filter(|&r| r > 0).map(|r| r as f32 / 10.0),
            store_link: p.store_link,
        }
    }
}

pub async fn catalog(http: &reqwest::Client, region: &Region, q: &CatalogQuery) -> Result<CatalogPage> {
    let order = match q.sort {
        Sort::Trending => "desc:trending",
        Sort::Bestselling => "desc:bestselling",
        Sort::New => "desc:storeReleaseDate",
        Sort::Discounted => "desc:discount",
    };
    let page = q.page.max(1).to_string();
    let limit = PAGE_SIZE.to_string();
    let mut params = vec![
        ("limit", limit.as_str()),
        ("page", page.as_str()),
        ("productType", "in:game,pack"),
        ("countryCode", region.country.as_str()),
        ("currencyCode", region.currency.as_str()),
        ("locale", LOCALE),
    ];
    let like;
    match q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // Searches use GOG's relevance order.
        Some(s) => {
            like = format!("like:{s}");
            params.push(("query", &like));
        }
        None => params.push(("order", order)),
    }
    if q.sort == Sort::Discounted {
        params.push(("discounted", "eq:true"));
    }
    let resp = http.get(CATALOG_URL).query(&params).send().await?;
    let raw: RawCatalog = check(resp).await?.json().await?;
    Ok(CatalogPage {
        pages: raw.pages,
        total: raw.product_count,
        products: raw.products.into_iter().map(StoreProduct::from).collect(),
    })
}

/// Everything shown on a product page.
#[derive(Debug, Clone, Serialize)]
pub struct ProductDetails {
    pub id: u64,
    pub title: String,
    /// Sanitized HTML.
    pub description: String,
    pub background: Option<String>,
    pub logo: Option<String>,
    pub store_link: Option<String>,
    pub release_date: Option<String>,
    pub available_for_sale: bool,
    pub in_development: bool,
    pub developers: Vec<String>,
    pub publisher: Option<String>,
    pub series: Option<String>,
    pub tags: Vec<String>,
    pub features: Vec<String>,
    pub systems: Vec<SystemRequirements>,
    pub languages: Vec<Language>,
    /// Pairs of (thumbnail, full size) URLs.
    pub screenshots: Vec<Screenshot>,
    pub videos: Vec<Video>,
    pub age_rating: Option<String>,
    pub copyrights: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Screenshot {
    pub thumb: String,
    pub full: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Video {
    pub youtube_id: String,
    pub thumbnail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Language {
    pub name: String,
    pub audio: bool,
    pub text: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemRequirements {
    /// `windows`, `osx` or `linux`.
    pub os: String,
    pub minimum: Vec<Requirement>,
    pub recommended: Vec<Requirement>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Requirement {
    pub name: String,
    pub value: String,
}

mod raw {
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Game {
        #[serde(default)]
        pub description: String,
        #[serde(default)]
        pub in_development: Option<serde_json::Value>,
        #[serde(default)]
        pub copyrights: Option<String>,
        #[serde(rename = "_links")]
        pub links: Links,
        #[serde(rename = "_embedded")]
        pub embedded: Embedded,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Links {
        pub galaxy_background_image: Option<Href>,
        pub logo: Option<Href>,
        pub store: Option<Href>,
    }

    #[derive(Deserialize)]
    pub struct Href {
        pub href: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Embedded {
        pub product: Product,
        #[serde(default)]
        pub localizations: Vec<Localization>,
        #[serde(default)]
        pub videos: Vec<Video>,
        #[serde(default)]
        pub screenshots: Vec<Screenshot>,
        #[serde(default)]
        pub publisher: Option<Named>,
        #[serde(default)]
        pub developers: Vec<Named>,
        #[serde(default)]
        pub supported_operating_systems: Vec<SupportedOs>,
        #[serde(default)]
        pub tags: Vec<Named>,
        #[serde(default)]
        pub features: Vec<Named>,
        #[serde(default)]
        pub pegi_rating: Option<Rating>,
        #[serde(default)]
        pub esrb_rating: Option<Rating>,
        #[serde(default)]
        pub series: Option<Named>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Product {
        pub id: u64,
        pub title: String,
        #[serde(default)]
        pub is_available_for_sale: bool,
        #[serde(default)]
        pub global_release_date: Option<String>,
    }

    #[derive(Deserialize)]
    pub struct Named {
        pub name: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Localization {
        #[serde(rename = "_embedded")]
        pub embedded: LocalizationInner,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct LocalizationInner {
        pub language: Named,
        pub localization_scope: Scope,
    }

    #[derive(Deserialize)]
    pub struct Scope {
        #[serde(rename = "type")]
        pub kind: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Video {
        pub provider: String,
        pub video_id: String,
    }

    #[derive(Deserialize)]
    pub struct Screenshot {
        #[serde(rename = "_links")]
        pub links: ScreenshotLinks,
    }

    #[derive(Deserialize)]
    pub struct ScreenshotLinks {
        #[serde(rename = "self")]
        pub this: Href,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct SupportedOs {
        pub operating_system: Named,
        #[serde(default)]
        pub system_requirements: Vec<Requirements>,
    }

    #[derive(Deserialize)]
    pub struct Requirements {
        #[serde(rename = "type")]
        pub kind: String,
        #[serde(default)]
        pub requirements: Vec<Requirement>,
    }

    #[derive(Deserialize)]
    pub struct Requirement {
        pub name: String,
        pub description: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Rating {
        pub age_rating: Option<u32>,
    }
}

impl From<raw::Game> for ProductDetails {
    fn from(g: raw::Game) -> Self {
        let e = g.embedded;

        // One entry per language, merging the audio and text scopes.
        let mut languages: Vec<Language> = Vec::new();
        for l in e.localizations {
            let name = l.embedded.language.name;
            let idx = match languages.iter().position(|x| x.name == name) {
                Some(i) => i,
                None => {
                    languages.push(Language { name, audio: false, text: false });
                    languages.len() - 1
                }
            };
            match l.embedded.localization_scope.kind.as_str() {
                "audio" => languages[idx].audio = true,
                _ => languages[idx].text = true,
            }
        }

        let systems = e
            .supported_operating_systems
            .into_iter()
            .map(|os| {
                let pick = |kind: &str| {
                    os.system_requirements
                        .iter()
                        .filter(|r| r.kind == kind)
                        .flat_map(|r| &r.requirements)
                        .filter(|r| !r.description.trim().is_empty())
                        .map(|r| Requirement {
                            name: r.name.trim_end_matches(':').to_owned(),
                            value: r.description.clone(),
                        })
                        .collect()
                };
                SystemRequirements {
                    minimum: pick("minimum"),
                    recommended: pick("recommended"),
                    os: os.operating_system.name.clone(),
                }
            })
            .collect();

        let age_rating = match (e.pegi_rating.and_then(|r| r.age_rating), e.esrb_rating.and_then(|r| r.age_rating)) {
            (Some(p), _) => Some(format!("PEGI {p}")),
            (None, Some(a)) => Some(format!("ESRB {a}+")),
            _ => None,
        };

        ProductDetails {
            id: e.product.id,
            title: e.product.title,
            description: sanitize(&g.description),
            background: g.links.galaxy_background_image.map(|h| h.href),
            logo: g.links.logo.map(|h| h.href),
            store_link: g.links.store.map(|h| h.href),
            release_date: e.product.global_release_date.map(|d| d.chars().take(10).collect()),
            available_for_sale: e.product.is_available_for_sale,
            in_development: g.in_development.is_some_and(|v| v.get("active").and_then(|a| a.as_bool()).unwrap_or(false)),
            developers: e.developers.into_iter().map(|d| d.name).collect(),
            publisher: e.publisher.map(|p| p.name),
            series: e.series.map(|s| s.name),
            tags: e.tags.into_iter().map(|t| t.name).collect(),
            features: e.features.into_iter().map(|f| f.name).collect(),
            systems,
            languages,
            screenshots: e
                .screenshots
                .into_iter()
                .map(|s| {
                    let t = s.links.this.href;
                    Screenshot {
                        thumb: t.replace("{formatter}", "product_card_screenshot_748"),
                        full: t.replace("{formatter}", "1600"),
                    }
                })
                .collect(),
            videos: e
                .videos
                .into_iter()
                .filter(|v| v.provider == "youtube" && is_youtube_id(&v.video_id))
                .map(|v| Video {
                    thumbnail: format!("https://img.youtube.com/vi/{}/hqdefault.jpg", v.video_id),
                    youtube_id: v.video_id,
                })
                .collect(),
            age_rating,
            copyrights: g.copyrights.filter(|c| !c.trim().is_empty()),
        }
    }
}

pub async fn product(http: &reqwest::Client, id: u64) -> Result<ProductDetails> {
    let resp = http
        .get(format!("{PRODUCT_URL}/{id}"))
        .query(&[("locale", LOCALE)])
        .send()
        .await?;
    let raw: raw::Game = check(resp).await?.json().await?;
    Ok(raw.into())
}

pub fn is_youtube_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Store descriptions are publisher-written HTML. Keep formatting and images,
/// drop scripts, styles, event handlers and anything that isn't http(s).
fn sanitize(html: &str) -> String {
    ammonia::Builder::default()
        .url_schemes(["http", "https"].into())
        .clean(html)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_product() {
        let json = r#"{"pages": 2, "productCount": 60, "products": [{
            "id": "1274966284", "slug": "cp", "title": "Cyberpunk 2077",
            "coverHorizontal": "https://images.gog-statics.com/a.png",
            "productType": "pack", "productState": "default", "releaseDate": "2023.09.26",
            "genres": [{"name": "Action", "slug": "action"}], "operatingSystems": ["windows"],
            "price": {"final": "$31.99", "base": "$79.99", "discount": "-60%",
                      "finalMoney": {"amount": "31.99", "currency": "USD", "discount": "48.00"}},
            "reviewsRating": 43, "storeLink": "https://www.gog.com/en/game/cp"
        }]}"#;
        let raw: RawCatalog = serde_json::from_str(json).unwrap();
        let p = StoreProduct::from(raw.products.into_iter().next().unwrap());
        assert_eq!(p.id, 1274966284);
        assert_eq!(p.release_date.as_deref(), Some("2023-09-26"));
        assert_eq!(p.rating, Some(4.3));
        let price = p.price.unwrap();
        assert_eq!(price.discount.as_deref(), Some("-60%"));
        assert!(!price.free);
    }

    #[test]
    fn sanitizes_descriptions() {
        let html = r#"<p onclick="x()">Hi<script>alert(1)</script><img src="https://items.gog.com/a.png"><a href="javascript:evil()">x</a></p>"#;
        let clean = sanitize(html);
        assert!(!clean.contains("script") && !clean.contains("onclick") && !clean.contains("javascript"));
        assert!(clean.contains(r#"src="https://items.gog.com/a.png""#));
    }
}
