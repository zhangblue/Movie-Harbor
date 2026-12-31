use std::collections::BTreeMap;

use crate::content::{ContentRuleError, Patch};
use sea_orm::DbErr;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_CREDITS_PER_ROLE: usize = 20;

/// 一个演员及其可选角色，名单顺序由录入者决定。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CastMember {
    pub name: String,
    pub character: Option<String>,
}

/// 电影和整剧可选的展示资料，供后台、公开详情与 MCP 共用。
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenInfo {
    pub douban_rating: Option<f64>,
    pub douban_url: Option<String>,
    pub directors: Vec<String>,
    pub writers: Vec<String>,
    pub cast: Vec<CastMember>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub credit_photos: BTreeMap<String, String>,
    pub credits_source_url: Option<String>,
}

/// 仅更新调用者提交的展示资料，显式空值清除相应字段。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenInfoPatch {
    douban_rating: Patch<f64>,
    douban_url: Patch<String>,
    directors: Patch<Vec<String>>,
    writers: Patch<Vec<String>>,
    cast: Patch<Vec<CastMember>>,
    credit_photos: Patch<BTreeMap<String, String>>,
    credits_source_url: Patch<String>,
}

impl ScreenInfo {
    /// 创建内容前校验并编码资料，整组未填时保持数据库空值。
    pub fn encode(self) -> Result<Option<Value>, ContentRuleError> {
        let rating = self.douban_rating;
        if rating.is_some_and(|value| {
            let tenths = value * 10.0;
            !(0.0..=10.0).contains(&value) || (tenths - tenths.round()).abs() > 1e-9
        }) {
            return Err(ContentRuleError::Invalid);
        }
        let douban_url = source_url(self.douban_url, true)?;
        let credits_source_url = source_url(self.credits_source_url, false)?;
        let directors = names(self.directors)?;
        let writers = names(self.writers)?;
        let cast = self
            .cast
            .into_iter()
            .take(MAX_CREDITS_PER_ROLE)
            .map(|member| {
                Ok(CastMember {
                    name: required_name(&member.name)?,
                    character: member
                        .character
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(required_name)
                        .transpose()?,
                })
            })
            .collect::<Result<Vec<_>, ContentRuleError>>()?;
        let mut credit_photos = BTreeMap::new();
        for (name, url) in self.credit_photos {
            let name = name.trim();
            if (directors
                .iter()
                .chain(&writers)
                .any(|person| person == name)
                || cast.iter().any(|person| person.name == name))
                && let Some(url) = credit_photo(url)?
            {
                credit_photos.insert(name.to_owned(), url);
            }
        }
        if rating.is_none()
            && douban_url.is_none()
            && directors.is_empty()
            && writers.is_empty()
            && cast.is_empty()
            && credits_source_url.is_none()
        {
            return Ok(None);
        }
        serde_json::to_value(Self {
            douban_rating: rating,
            douban_url,
            directors,
            writers,
            cast,
            credit_photos,
            credits_source_url,
        })
        .map(Some)
        .map_err(|_| ContentRuleError::Invalid)
    }
}

/// 将数据库资料转换成受控响应字段，空值兼容升级前已有的记录。
pub fn decode(data: Option<Value>) -> Result<Option<ScreenInfo>, DbErr> {
    data.map(serde_json::from_value)
        .transpose()
        .map_err(|_| DbErr::Custom("invalid stored screen info".into()))
}

/// 使用行锁内读取的资料合并局部修改，防止只补评分时清空已有名单。
pub fn apply(
    stored: &mut Option<Value>,
    patch: Patch<ScreenInfoPatch>,
) -> Result<(), ContentRuleError> {
    *stored = match patch {
        Patch::Missing => return Ok(()),
        Patch::Null => None,
        Patch::Value(patch) => {
            let mut info = decode(stored.clone())
                .map_err(|_| ContentRuleError::Invalid)?
                .unwrap_or_default();
            patch_option(&mut info.douban_rating, patch.douban_rating);
            patch_option(&mut info.douban_url, patch.douban_url);
            patch_option(&mut info.credits_source_url, patch.credits_source_url);
            match patch.credit_photos {
                Patch::Missing => {}
                Patch::Null => info.credit_photos.clear(),
                Patch::Value(photos) => info.credit_photos = photos,
            }
            patch_list(&mut info.directors, patch.directors);
            patch_list(&mut info.writers, patch.writers);
            patch_list(&mut info.cast, patch.cast);
            info.encode()?
        }
    };
    Ok(())
}

/// 应用可空标量补丁，省略时保留已有值。
fn patch_option<T>(value: &mut Option<T>, patch: Patch<T>) {
    match patch {
        Patch::Value(next) => *value = Some(next),
        Patch::Null => *value = None,
        Patch::Missing => {}
    }
}

/// 应用人员名单补丁，显式清空恢复为空列表。
fn patch_list<T>(value: &mut Vec<T>, patch: Patch<Vec<T>>) {
    match patch {
        Patch::Value(next) => *value = next,
        Patch::Null => value.clear(),
        Patch::Missing => {}
    }
}

/// 在保存前限制姓名和角色长度，清理首尾空白并排除控制字符。
fn required_name(value: &str) -> Result<String, ContentRuleError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 120 || value.chars().any(char::is_control) {
        return Err(ContentRuleError::Invalid);
    }
    Ok(value.to_owned())
}

/// 在保存导演和编剧名单时校验每个人名并保留原始顺序。
fn names(value: Vec<String>) -> Result<Vec<String>, ContentRuleError> {
    value
        .iter()
        .take(MAX_CREDITS_PER_ROLE)
        .map(|name| required_name(name))
        .collect()
}

/// 管理后台提交缩略图，入库也可以提供经过核实的 HTTPS 照片地址。
fn credit_photo(value: String) -> Result<Option<String>, ContentRuleError> {
    if let Some(encoded) = value.strip_prefix("data:image/jpeg;base64,") {
        let body = encoded.trim_end_matches('=');
        if value.len() <= 18 * 1024
            && encoded.len() % 4 == 0
            && encoded.len() - body.len() <= 2
            && body.starts_with("/9j/")
            && body
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        {
            return Ok(Some(value));
        }
        return Err(ContentRuleError::Invalid);
    }
    source_url(Some(value), false)
}

/// 验证用户录入的来源链接，不访问外部网站；评分只接受正规的豆瓣条目地址。
fn source_url(value: Option<String>, douban: bool) -> Result<Option<String>, ContentRuleError> {
    let Some(value) = value
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    else {
        return Ok(None);
    };
    if value.len() > 2048 || value.chars().any(char::is_whitespace) {
        return Err(ContentRuleError::Invalid);
    }
    let url = url::Url::parse(value).map_err(|_| ContentRuleError::Invalid)?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ContentRuleError::Invalid);
    }
    if douban {
        let valid_subject = url.path().strip_prefix("/subject/").is_some_and(|path| {
            let id = path.strip_suffix('/').unwrap_or(path);
            !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
        });
        if url.host_str() != Some("movie.douban.com") || url.port().is_some() || !valid_subject {
            return Err(ContentRuleError::Invalid);
        }
    }
    Ok(Some(value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_photos_for_saved_people_and_rejects_other_data_urls() {
        let thumbnail = "data:image/jpeg;base64,/9j/AAAA";
        let info = ScreenInfo {
            directors: vec!["甲".into()],
            credit_photos: BTreeMap::from([
                ("甲".into(), thumbnail.into()),
                ("未录入".into(), "https://example.com/unlisted.jpg".into()),
            ]),
            ..Default::default()
        };
        let saved = decode(info.encode().unwrap()).unwrap().unwrap();
        assert_eq!(
            saved.credit_photos,
            BTreeMap::from([("甲".into(), thumbnail.into())])
        );
        assert!(credit_photo("data:image/svg+xml;base64,AAAA".into()).is_err());
    }

    #[test]
    fn stores_only_the_first_twenty_credits_per_role() {
        let people = (1..=21)
            .map(|index| format!("姓名{index}"))
            .collect::<Vec<_>>();
        let info = ScreenInfo {
            directors: people.clone(),
            writers: people.clone(),
            cast: people
                .iter()
                .map(|name| CastMember {
                    name: name.clone(),
                    character: None,
                })
                .collect(),
            ..Default::default()
        };
        let saved = decode(info.encode().unwrap()).unwrap().unwrap();
        assert_eq!(saved.directors, people[..20]);
        assert_eq!(saved.writers, people[..20]);
        assert_eq!(
            saved
                .cast
                .iter()
                .map(|member| &member.name)
                .collect::<Vec<_>>(),
            people[..20].iter().collect::<Vec<_>>()
        );
    }
}
