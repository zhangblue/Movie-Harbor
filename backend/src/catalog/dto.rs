use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    content::literal_contains_pattern, media::path::controlled_media_url, screen_info::ScreenInfo,
};

pub const DEFAULT_PAGE_SIZE: u64 = 20;
pub const MAX_PAGE_SIZE: u64 = 100;

#[derive(Debug, Default, Deserialize)]
// 承载公开目录筛选和分页参数，供目录路由解析请求。
pub struct CatalogRequest {
    pub kind: Option<String>,
    /// 去除首尾空白后的子串搜索。大小写折叠遵循数据库排序规则下 PostgreSQL 的 `lower`；
    /// LIKE 元字符会被转义，因此所有用户输入都按普通文本匹配。
    pub q: Option<String>,
    pub genres: Option<String>,
    pub year: Option<i32>,
    pub privacy: Option<String>,
    pub sort: Option<String>,
    pub page: Option<u64>,
    pub size: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
// 表示公开目录的稳定排序方式，供候选窗口与最终输出共享。
#[serde(rename_all = "snake_case")]
pub enum CatalogSort {
    #[default]
    Recent,
    YearDesc,
    YearAsc,
    NameAsc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
// 表示目录内容类型筛选，供目录查询使用。
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    All,
    Movie,
    Series,
}

impl CatalogKind {
    // 转换类型筛选为数据库查询值，供目录查询构造参数时调用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Movie => "movie",
            Self::Series => "series",
        }
    }
}

#[derive(Debug)]
// 保存已校验的目录筛选与分页条件，供目录查询使用。
pub struct CatalogFilter {
    pub kind: CatalogKind,
    pub search_pattern: Option<String>,
    pub genre_ids: Vec<Uuid>,
    pub year: Option<i32>,
    pub private_only: bool,
    pub sort: CatalogSort,
    pub page: u64,
    pub size: u64,
    pub offset: u64,
    pub window: u64,
}

impl TryFrom<CatalogRequest> for CatalogFilter {
    // 指定目录参数转换的无详情错误，供路由映射为无效请求。
    type Error = ();

    // 校验目录参数并计算分页窗口，供公开列表查询前调用。
    fn try_from(value: CatalogRequest) -> Result<Self, Self::Error> {
        let kind = match value.kind.as_deref().unwrap_or("all") {
            "all" => CatalogKind::All,
            "movie" => CatalogKind::Movie,
            "series" => CatalogKind::Series,
            _ => return Err(()),
        };
        let page = value.page.unwrap_or(1);
        let size = value.size.unwrap_or(DEFAULT_PAGE_SIZE);
        if page == 0 || size == 0 || size > MAX_PAGE_SIZE {
            return Err(());
        }
        let offset = page
            .checked_sub(1)
            .and_then(|page| page.checked_mul(size))
            .ok_or(())?;
        i64::try_from(offset).map_err(|_| ())?;
        let window = offset.checked_add(size).ok_or(())?;
        i64::try_from(window).map_err(|_| ())?;
        let search_pattern = literal_contains_pattern(value.q.as_deref());
        let mut genre_ids = match value.genres {
            None => Vec::new(),
            Some(genres) if genres.is_empty() => return Err(()),
            Some(genres) => genres
                .split(',')
                .map(Uuid::parse_str)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ())?,
        };
        genre_ids.sort_unstable_by_key(Uuid::to_string);
        genre_ids.dedup();
        if genre_ids.len() > 20 {
            return Err(());
        }
        if value.year.is_some_and(|year| !(1..=9999).contains(&year)) {
            return Err(());
        }
        let sort = match value.sort.as_deref().unwrap_or("recent") {
            "recent" => CatalogSort::Recent,
            "year_desc" => CatalogSort::YearDesc,
            "year_asc" => CatalogSort::YearAsc,
            "name_asc" => CatalogSort::NameAsc,
            _ => return Err(()),
        };
        let private_only = value.privacy.as_deref() == Some("private");
        Ok(Self {
            kind,
            search_pattern,
            genre_ids,
            year: value.year,
            private_only,
            sort,
            page,
            size,
            offset,
            window,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
// 承载公开题材标识和名称，供目录与详情响应使用。
pub struct PublicGenre {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
// 承载公开目录卡片数据，供分页列表响应使用。
pub struct CatalogCard {
    /// 目录分页只返回评分，不携带完整演职人员资料。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub douban_rating: Option<f64>,
    pub id: String,
    pub is_private: bool,
    pub kind: String,
    pub name: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub published_at: String,
    pub genres: Vec<PublicGenre>,
    pub genre_count: usize,
}

#[derive(Debug, Serialize)]
// 承载公开目录分页结果，供目录列表路由返回。
pub struct CatalogPage {
    pub page: u64,
    pub size: u64,
    pub total: u64,
    pub items: Vec<CatalogCard>,
}

#[derive(Debug, Serialize)]
// 承载当前身份可见内容实际引用的题材和年份筛选项。
pub struct CatalogFacets {
    pub genres: Vec<PublicGenre>,
    pub years: Vec<i32>,
}

#[derive(Debug, Serialize)]
// 承载公开电影详情，供电影详情路由返回。
pub struct MovieDetail {
    pub id: String,
    pub is_private: bool,
    pub kind: &'static str,
    pub name: String,
    pub synopsis: String,
    /// 公开详情展示的豆瓣评分及演职人员。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_info: Option<ScreenInfo>,
    pub year: Option<i32>,
    pub duration_seconds: Option<i32>,
    pub poster_url: Option<String>,
    pub video_url: Option<String>,
    pub subtitle_url: Option<String>,
    pub genres: Vec<PublicGenre>,
}

#[derive(Debug, Serialize)]
// 承载公开剧集及季信息，供剧集详情路由返回。
pub struct SeriesDetail {
    pub id: String,
    pub is_private: bool,
    pub kind: &'static str,
    pub name: String,
    pub synopsis: String,
    /// 公开详情展示的豆瓣评分及演职人员。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_info: Option<ScreenInfo>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub genres: Vec<PublicGenre>,
    pub seasons: Vec<PublicSeason>,
}

#[derive(Debug, Serialize)]
// 承载公开季及其单集，供剧集详情响应使用。
pub struct PublicSeason {
    pub id: String,
    pub number: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub episodes: Vec<PublicEpisode>,
}

#[derive(Debug, Serialize)]
// 承载公开单集数据，供剧集详情响应使用。
pub struct PublicEpisode {
    pub id: String,
    pub number: i32,
    pub name: String,
    pub duration_seconds: Option<i32>,
    pub video_url: Option<String>,
    pub subtitle_url: Option<String>,
}

// 从受控存储键生成媒体 URL，供目录和详情响应组装时调用。
pub(crate) fn media_url(storage_key: Option<String>, expected_kind: &str) -> Option<String> {
    storage_key.and_then(|key| controlled_media_url(&key, expected_kind))
}

// 格式化发布时间，供目录卡片响应组装时调用。
pub(crate) fn published_at_string(value: DateTime<FixedOffset>) -> String {
    value.to_rfc3339()
}

// 构建公开题材对象，供目录和详情查询结果转换时调用。
pub(crate) fn public_genre(id: Uuid, name: String) -> PublicGenre {
    PublicGenre {
        id: id.to_string(),
        name,
    }
}
