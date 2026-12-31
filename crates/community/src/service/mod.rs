//! 社区业务服务：用例编排（发帖/回帖/互动/社交）+ 写入校验 + 限流 + @ 解析。
//!
//! 编排原则与 users crate 一致：领域规则（校验/归一化/提及解析）在本层，
//! 仓储只做事务性落地；限流器内核来自 common（mail 共用实现，各自配参）。

pub mod mentions;
mod posts;
mod reactions;
mod replies;
mod social;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use rovortex_common::RateLimiter;
use uuid::Uuid;

use crate::domain::{
    CommunityError, NewMedia, NewPostInput, CONTENT_MAX_LEN, MEDIA_MAX, REPLY_CONTENT_MAX_LEN,
    TAG_MAX_LEN, TAGS_MAX, TITLE_MAX_LEN, URL_MAX_LEN,
};
use crate::repository::{
    FollowRepository, PostRepository, ReactionRepository, ReplyRepository, TagRepository,
    UsernameResolver,
};

/// 社区业务参数（限流默认值：发帖 30s 间隔 / 10 每小时；回帖 5s / 60）。
/// 环境读取在组合根（gateway config.rs）。
#[derive(Debug, Clone)]
pub struct CommunityConfig {
    pub post_limit: rovortex_common::RateLimitConfig,
    pub reply_limit: rovortex_common::RateLimitConfig,
}

impl Default for CommunityConfig {
    fn default() -> Self {
        Self {
            post_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(30),
                hourly_limit: 10,
                hourly_window: Duration::from_secs(3600),
            },
            reply_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(5),
                hourly_limit: 60,
                hourly_window: Duration::from_secs(3600),
            },
        }
    }
}

/// 社区业务服务。持有仓储抽象，具体实现在组合根注入。
pub struct CommunityService {
    posts: Arc<dyn PostRepository>,
    replies: Arc<dyn ReplyRepository>,
    tags: Arc<dyn TagRepository>,
    reactions: Arc<dyn ReactionRepository>,
    follows: Arc<dyn FollowRepository>,
    resolver: Arc<dyn UsernameResolver>,
    post_limiter: RateLimiter,
    reply_limiter: RateLimiter,
}

impl CommunityService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        posts: Arc<dyn PostRepository>,
        replies: Arc<dyn ReplyRepository>,
        tags: Arc<dyn TagRepository>,
        reactions: Arc<dyn ReactionRepository>,
        follows: Arc<dyn FollowRepository>,
        resolver: Arc<dyn UsernameResolver>,
        config: CommunityConfig,
    ) -> Self {
        Self {
            posts,
            replies,
            tags,
            reactions,
            follows,
            resolver,
            post_limiter: RateLimiter::with_config(config.post_limit),
            reply_limiter: RateLimiter::with_config(config.reply_limit),
        }
    }

    /// 测试/守卫单测专用：全内存仓储 + 默认限流（组合根 AppState 测试桩复用）。
    pub fn for_test() -> Self {
        let store = Arc::new(crate::in_memory::InMemoryStore::new());
        Self::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store,
            CommunityConfig::default(),
        )
    }

    /// @ 提及解析（写入时快照）：提取 token → 批量解析 id。未知名字不落行。
    async fn resolve_mentions(&self, content: &str) -> Result<Vec<Uuid>, CommunityError> {
        let names = mentions::extract_mention_names(content);
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let pairs = self.resolver.resolve_usernames(&names).await?;
        Ok(pairs.into_iter().map(|(_, id)| id).collect())
    }
}

/// 发帖载荷校验与归一化：标题 trim（空→None）、tags 归一化去重、
/// 媒体 https + 数量上限。返回 (title, tags)。
pub(crate) fn validate_post_payload(
    input: &NewPostInput,
) -> Result<(Option<String>, Vec<String>), CommunityError> {
    let title = match &input.title {
        Some(t) => {
            let t = t.trim();
            if t.is_empty() {
                None
            } else {
                if t.chars().count() > TITLE_MAX_LEN {
                    return Err(CommunityError::InvalidContent(format!(
                        "title must be at most {TITLE_MAX_LEN} characters"
                    )));
                }
                Some(t.to_string())
            }
        }
        None => None,
    };

    let content_len = input.content.chars().count();
    if content_len == 0 {
        return Err(CommunityError::InvalidContent(
            "content must not be empty".into(),
        ));
    }
    if content_len > CONTENT_MAX_LEN {
        return Err(CommunityError::InvalidContent(format!(
            "content must be at most {CONTENT_MAX_LEN} characters"
        )));
    }

    let tags = normalize_tags(&input.tags)?;
    validate_media(&input.media)?;
    Ok((title, tags))
}

/// 回帖载荷校验（媒体同规则，正文上限不同）。
pub(crate) fn validate_reply_payload(
    content: &str,
    media: &[NewMedia],
) -> Result<(), CommunityError> {
    let n = content.chars().count();
    if n == 0 {
        return Err(CommunityError::InvalidContent(
            "content must not be empty".into(),
        ));
    }
    if n > REPLY_CONTENT_MAX_LEN {
        return Err(CommunityError::InvalidContent(format!(
            "content must be at most {REPLY_CONTENT_MAX_LEN} characters"
        )));
    }
    validate_media(media)
}

/// 标签归一化：trim + ASCII 小写，去重，上限 5 个（中文名原样保留）。
pub(crate) fn normalize_tags(raw: &[String]) -> Result<Vec<String>, CommunityError> {
    let mut tags = Vec::new();
    for t in raw {
        let t = t.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > TAG_MAX_LEN {
            return Err(CommunityError::InvalidContent(format!(
                "tag must be at most {TAG_MAX_LEN} characters"
            )));
        }
        if !tags.contains(&t) {
            tags.push(t);
        }
        if tags.len() > TAGS_MAX {
            return Err(CommunityError::InvalidContent(format!(
                "at most {TAGS_MAX} tags per post"
            )));
        }
    }
    Ok(tags)
}

/// 媒体校验：仅 https、URL 长度上限、数量上限、尺寸为正。
pub(crate) fn validate_media(media: &[NewMedia]) -> Result<(), CommunityError> {
    if media.len() > MEDIA_MAX {
        return Err(CommunityError::InvalidMedia(format!(
            "at most {MEDIA_MAX} media items per post"
        )));
    }
    for m in media {
        if !m.url.starts_with("https://") {
            return Err(CommunityError::InvalidMedia(
                "url must start with https://".into(),
            ));
        }
        if m.url.len() > URL_MAX_LEN {
            return Err(CommunityError::InvalidMedia(format!(
                "url must be at most {URL_MAX_LEN} characters"
            )));
        }
        if m.width.is_some_and(|w| w <= 0) || m.height.is_some_and(|h| h <= 0) {
            return Err(CommunityError::InvalidMedia(
                "width/height must be positive".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod validate_tests {
    use super::*;

    fn media(url: &str) -> NewMedia {
        NewMedia {
            kind: crate::domain::MediaKind::Image,
            url: url.to_string(),
            width: None,
            height: None,
        }
    }

    #[test]
    fn http_url_is_rejected() {
        let err = validate_media(&[media("http://example.com/a.png")]).unwrap_err();
        assert!(err.to_string().contains("https"));
    }

    #[test]
    fn oversized_url_is_rejected() {
        let long = format!("https://example.com/{}", "a".repeat(URL_MAX_LEN));
        assert!(validate_media(&[media(&long)]).is_err());
    }

    #[test]
    fn more_than_max_media_is_rejected() {
        let items: Vec<NewMedia> = (0..=MEDIA_MAX)
            .map(|i| media(&format!("https://example.com/{i}.png")))
            .collect();
        assert!(validate_media(&items).is_err());
    }

    #[test]
    fn tags_are_normalized_and_capped() {
        let tags = normalize_tags(&[
            " Rust ".to_string(),
            "rust".to_string(),
            "  AI ".to_string(),
        ])
        .unwrap();
        assert_eq!(tags, vec!["rust", "ai"]);
        let too_many: Vec<String> = (0..=TAGS_MAX).map(|i| format!("t{i}")).collect();
        assert!(normalize_tags(&too_many).is_err());
    }

    #[test]
    fn empty_title_becomes_none_and_oversized_rejected() {
        let input = NewPostInput {
            title: Some("   ".to_string()),
            content: "hello".to_string(),
            visibility: 0,
            tags: vec![],
            media: vec![],
        };
        let (title, _) = validate_post_payload(&input).unwrap();
        assert_eq!(title, None);

        let big = NewPostInput {
            title: Some("t".to_string()),
            content: "x".repeat(CONTENT_MAX_LEN + 1),
            visibility: 0,
            tags: vec![],
            media: vec![],
        };
        assert!(validate_post_payload(&big).is_err());
    }
}
