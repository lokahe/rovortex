//! 社区接口：帖子 / 回帖 / 互动 / 关注 / 标签（全部要求登录）。
//!
//! 协议约定：
//! - 游标分页：响应 `has_more` + `next_cursor`；帖子/回帖游标 = 最后一条的 id
//!   （UUIDv7），收藏游标 = `收藏毫秒时间戳:post_id` 复合格式。
//! - 不可见 = 404 not_found（与不存在同形，不泄露存在性）。
//! - 删除：作者或管理员（管理员路径走 users 的 admin 判定，删后帖子标记
//!   AdminRemoved）。

use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::{DateTime, Utc};
use rovortex_community::domain::{
    FeedScope, MediaKind, NewMedia, NewPostInput, NewReplyInput, PostView, ReplyView,
    UpdatePostInput,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::state::AppState;

// ---- DTO ----

#[derive(Debug, Serialize)]
pub struct AuthorDto {
    user_id: Uuid,
    username: String,
    display_name: Option<String>,
    avatar_url: Option<String>,
}

impl From<rovortex_community::domain::AuthorView> for AuthorDto {
    fn from(a: rovortex_community::domain::AuthorView) -> Self {
        Self {
            user_id: a.user_id,
            username: a.username,
            display_name: a.display_name,
            avatar_url: a.avatar_url,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PostDto {
    id: Uuid,
    author: AuthorDto,
    title: Option<String>,
    content: String,
    visibility: i16,
    reply_count: i32,
    like_count: i32,
    favorite_count: i32,
    edited_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    liked: bool,
    favorited: bool,
}

impl From<PostView> for PostDto {
    fn from(v: PostView) -> Self {
        Self {
            id: v.post.id,
            author: v.author.into(),
            title: v.post.title,
            content: v.post.content,
            visibility: v.post.visibility,
            reply_count: v.post.reply_count,
            like_count: v.post.like_count,
            favorite_count: v.post.favorite_count,
            edited_at: v.post.edited_at,
            created_at: v.post.created_at,
            liked: v.liked,
            favorited: v.favorited,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MediaDto {
    id: Uuid,
    kind: i16,
    url: String,
    position: i16,
    width: Option<i32>,
    height: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct TagDto {
    id: Uuid,
    name: String,
}

#[derive(Debug, Serialize)]
pub struct PostDetailDto {
    post: PostDto,
    tags: Vec<TagDto>,
    media: Vec<MediaDto>,
}

#[derive(Debug, Serialize)]
pub struct FeedResponse {
    items: Vec<PostDto>,
    has_more: bool,
    next_cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReplyDto {
    id: Uuid,
    post_id: Uuid,
    author: AuthorDto,
    reply_to_reply_id: Option<Uuid>,
    /// @目标作者（目标可见才有值，否则客户端渲染"已删除"）
    reply_to_user_id: Option<Uuid>,
    reply_to_username: Option<String>,
    content: String,
    like_count: i32,
    created_at: DateTime<Utc>,
    liked: bool,
}

impl From<ReplyView> for ReplyDto {
    fn from(v: ReplyView) -> Self {
        Self {
            id: v.reply.id,
            post_id: v.reply.post_id,
            author: v.author.into(),
            reply_to_reply_id: v.reply.reply_to_reply_id,
            reply_to_user_id: v.reply_to_user_id,
            reply_to_username: v.reply_to_username,
            content: v.reply.content,
            like_count: v.reply.like_count,
            created_at: v.reply.created_at,
            liked: v.liked,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RepliesResponse {
    items: Vec<ReplyDto>,
    has_more: bool,
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MediaRequest {
    /// 0=image 1=video 2=audio 3=link
    kind: i16,
    url: String,
    width: Option<i32>,
    height: Option<i32>,
}

impl MediaRequest {
    fn into_domain(self) -> Result<NewMedia, ApiError> {
        let kind = MediaKind::from_i16(self.kind).ok_or_else(|| {
            ApiError::bad_request("media kind must be 0..=3".to_string())
        })?;
        Ok(NewMedia {
            kind,
            url: self.url,
            width: self.width,
            height: self.height,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct CreatePostRequest {
    title: Option<String>,
    content: String,
    #[serde(default)]
    visibility: i16,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    media: Vec<MediaRequest>,
}

#[derive(Debug, Deserialize)]
pub struct CreateReplyRequest {
    reply_to_reply_id: Option<Uuid>,
    content: String,
    #[serde(default)]
    media: Vec<MediaRequest>,
}

#[derive(Debug, Deserialize)]
pub struct FeedParams {
    cursor: Option<Uuid>,
    limit: Option<i64>,
    tag: Option<String>,
    author: Option<Uuid>,
    /// "following" = 关注流；其余 = 全站
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReplyListParams {
    cursor: Option<Uuid>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct FavoritesParams {
    /// "毫秒时间戳:post_id" 复合游标
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct TagListParams {
    q: Option<String>,
    limit: Option<i64>,
}

fn parse_favorites_cursor(raw: &str) -> Result<Option<(DateTime<Utc>, Uuid)>, ApiError> {
    let (millis, post_id) = raw
        .split_once(':')
        .ok_or_else(|| ApiError::bad_request("cursor must be '<millis>:<post_id>'".into()))?;
    let millis: i64 = millis
        .parse()
        .map_err(|_| ApiError::bad_request("cursor millis must be i64".into()))?;
    let post_id: Uuid = post_id
        .parse()
        .map_err(|_| ApiError::bad_request("cursor post_id must be uuid".into()))?;
    let at = DateTime::from_timestamp_millis(millis)
        .ok_or_else(|| ApiError::bad_request("cursor millis out of range".into()))?;
    Ok(Some((at, post_id)))
}

// ---- 帖子 ----

pub async fn create_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<CreatePostRequest>,
) -> Result<Json<PostDetailDto>, ApiError> {
    let media = req
        .media
        .into_iter()
        .map(MediaRequest::into_domain)
        .collect::<Result<Vec<_>, _>>()?;
    let detail = state
        .community
        .create_post(
            auth.user_id,
            NewPostInput {
                title: req.title,
                content: req.content,
                visibility: req.visibility,
                tags: req.tags,
                media,
            },
        )
        .await?;
    Ok(Json(to_detail_dto(detail)))
}

fn to_detail_dto(
    detail: rovortex_community::domain::PostDetail,
) -> PostDetailDto {
    PostDetailDto {
        post: detail.view.into(),
        tags: detail
            .tags
            .into_iter()
            .map(|t| TagDto { id: t.id, name: t.name })
            .collect(),
        media: detail
            .media
            .into_iter()
            .map(|m| MediaDto {
                id: m.id,
                kind: m.kind,
                url: m.url,
                position: m.position,
                width: m.width,
                height: m.height,
            })
            .collect(),
    }
}

pub async fn feed(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<FeedParams>,
) -> Result<Json<FeedResponse>, ApiError> {
    let scope = match params.scope.as_deref() {
        Some("following") => FeedScope::Following,
        _ => FeedScope::All,
    };
    let (items, has_more) = state
        .community
        .list_posts(
            auth.user_id,
            params.tag,
            params.author,
            scope,
            params.cursor,
            params.limit.unwrap_or(20),
        )
        .await?;
    let next_cursor = items.last().map(|v| v.post.id.to_string());
    Ok(Json(FeedResponse {
        items: items.into_iter().map(Into::into).collect(),
        has_more,
        next_cursor: if has_more { next_cursor } else { None },
    }))
}

pub async fn post_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<PostDetailDto>, ApiError> {
    let detail = state.community.get_post(auth.user_id, post_id).await?;
    Ok(Json(to_detail_dto(detail)))
}

pub async fn edit_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
    Json(req): Json<CreatePostRequest>,
) -> Result<Json<PostDetailDto>, ApiError> {
    let media = req
        .media
        .into_iter()
        .map(MediaRequest::into_domain)
        .collect::<Result<Vec<_>, _>>()?;
    let detail = state
        .community
        .update_post(
            auth.user_id,
            post_id,
            UpdatePostInput {
                title: req.title,
                content: req.content,
                visibility: req.visibility,
                tags: req.tags,
                media,
            },
        )
        .await?;
    Ok(Json(to_detail_dto(detail)))
}

/// 作者删或管理员删（is_admin 由 users 侧判定；非作者非管理员 → 403）。
pub async fn delete_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    let is_admin = state.users.ensure_active_admin(auth.user_id).await.is_ok();
    state
        .community
        .delete_post(auth.user_id, post_id, is_admin)
        .await?;
    Ok(Json(()))
}

// ---- 回帖 ----

pub async fn create_reply(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
    Json(req): Json<CreateReplyRequest>,
) -> Result<Json<ReplyDto>, ApiError> {
    let media = req
        .media
        .into_iter()
        .map(MediaRequest::into_domain)
        .collect::<Result<Vec<_>, _>>()?;
    let view = state
        .community
        .create_reply(
            auth.user_id,
            post_id,
            NewReplyInput {
                reply_to_reply_id: req.reply_to_reply_id,
                content: req.content,
                media,
            },
        )
        .await?;
    Ok(Json(view.into()))
}

pub async fn list_replies(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
    Query(params): Query<ReplyListParams>,
) -> Result<Json<RepliesResponse>, ApiError> {
    let (items, has_more) = state
        .community
        .list_replies(auth.user_id, post_id, params.cursor, params.limit.unwrap_or(50))
        .await?;
    let next_cursor = items.last().map(|v| v.reply.id.to_string());
    Ok(Json(RepliesResponse {
        items: items.into_iter().map(Into::into).collect(),
        has_more,
        next_cursor: if has_more { next_cursor } else { None },
    }))
}

pub async fn delete_reply(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(reply_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    let is_admin = state.users.ensure_active_admin(auth.user_id).await.is_ok();
    state
        .community
        .delete_reply(auth.user_id, reply_id, is_admin)
        .await?;
    Ok(Json(()))
}

// ---- 互动 ----

pub async fn like_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.like_post(auth.user_id, post_id).await?;
    Ok(Json(()))
}

pub async fn unlike_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.unlike_post(auth.user_id, post_id).await?;
    Ok(Json(()))
}

pub async fn like_reply(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(reply_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.like_reply(auth.user_id, reply_id).await?;
    Ok(Json(()))
}

pub async fn unlike_reply(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(reply_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.unlike_reply(auth.user_id, reply_id).await?;
    Ok(Json(()))
}

pub async fn favorite_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.favorite(auth.user_id, post_id).await?;
    Ok(Json(()))
}

pub async fn unfavorite_post(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(post_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.unfavorite(auth.user_id, post_id).await?;
    Ok(Json(()))
}

pub async fn list_favorites(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<FavoritesParams>,
) -> Result<Json<FeedResponse>, ApiError> {
    let cursor = match &params.cursor {
        Some(raw) => parse_favorites_cursor(raw)?,
        None => None,
    };
    let (items, next) = state
        .community
        .list_favorites(auth.user_id, cursor, params.limit.unwrap_or(20))
        .await?;
    Ok(Json(FeedResponse {
        items: items.into_iter().map(Into::into).collect(),
        has_more: next.is_some(),
        next_cursor: next.map(|(at, id)| format!("{}:{id}", at.timestamp_millis())),
    }))
}

// ---- 关注 / 标签 ----

pub async fn follow(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(user_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    // 目标存在且未封禁/未注销（404/403 语义由 users 侧映射）
    state.users.ensure_active(user_id).await?;
    state.community.follow(auth.user_id, user_id).await?;
    Ok(Json(()))
}

pub async fn unfollow(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(user_id): Path<Uuid>,
) -> Result<Json<()>, ApiError> {
    state.community.unfollow(auth.user_id, user_id).await?;
    Ok(Json(()))
}

pub async fn following(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(user_id): Path<Uuid>,
    Query(params): Query<TagListParams>,
) -> Result<Json<Vec<AuthorDto>>, ApiError> {
    let limit = params.limit.unwrap_or(50);
    let items = state.community.list_following(user_id, limit).await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

pub async fn followers(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(user_id): Path<Uuid>,
    Query(params): Query<TagListParams>,
) -> Result<Json<Vec<AuthorDto>>, ApiError> {
    let limit = params.limit.unwrap_or(50);
    let items = state.community.list_followers(user_id, limit).await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

pub async fn tags(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(params): Query<TagListParams>,
) -> Result<Json<Vec<TagDto>>, ApiError> {
    let items = state
        .community
        .list_tags(params.q.as_deref(), params.limit.unwrap_or(50))
        .await?;
    Ok(Json(items
        .into_iter()
        .map(|t| TagDto { id: t.id, name: t.name })
        .collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    /// 守卫桩 + 种好用户的社区内存存储（handler 直调，不经过 HTTP）。
    fn seeded_state(alice: Uuid, bob: Uuid) -> AppState {
        let mut state = AppState::for_guard_test_stub_users();
        let store = Arc::new(rovortex_community::InMemoryStore::new());
        store.seed_user(alice, "alice", None, None);
        store.seed_user(bob, "bob", None, None);
        let permissive = rovortex_community::CommunityConfig {
            post_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(0),
                hourly_limit: 1000,
                hourly_window: Duration::from_secs(3600),
            },
            reply_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(0),
                hourly_limit: 1000,
                hourly_window: Duration::from_secs(3600),
            },
        };
        state.community = Arc::new(rovortex_community::CommunityService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store,
            permissive,
        ));
        state
    }

    #[tokio::test]
    async fn post_roundtrip_create_like_favorite_reply_feed() {
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();
        let state = seeded_state(alice, bob);

        // alice 发帖（带 tag + 媒体）
        let created = create_post(
            State(state.clone()),
            AuthUser { user_id: alice },
            Json(CreatePostRequest {
                title: None,
                content: "hello world".into(),
                visibility: 0,
                tags: vec!["rust".into()],
                media: vec![MediaRequest {
                    kind: 0,
                    url: "https://example.com/a.png".into(),
                    width: Some(10),
                    height: Some(10),
                }],
            }),
        )
        .await
        .unwrap()
        .0;
        let post_id = created.post.id;
        assert_eq!(created.post.author.username, "alice");
        assert_eq!(created.tags.len(), 1);
        assert_eq!(created.media.len(), 1);

        // bob 点赞 + 收藏 + 回帖
        let _ = like_post(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
        )
        .await
        .unwrap();
        let _ = favorite_post(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
        )
        .await
        .unwrap();
        let reply = create_reply(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
            Json(CreateReplyRequest {
                reply_to_reply_id: None,
                content: "nice".into(),
                media: vec![],
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply.author.username, "bob");

        let detail = post_detail(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(detail.post.like_count, 1);
        assert!(detail.post.liked);
        assert!(detail.post.favorited);
        assert_eq!(detail.post.reply_count, 1);

        // bob 视角的 tag feed 包含该帖
        let feed = feed(
            State(state.clone()),
            AuthUser { user_id: bob },
            Query(FeedParams {
                cursor: None,
                limit: Some(10),
                tag: Some("rust".into()),
                author: None,
                scope: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(feed.items.len(), 1);
        assert_eq!(feed.items[0].id, post_id);

        // 回帖列表
        let replies = list_replies(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
            Query(ReplyListParams { cursor: None, limit: None }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(replies.items.len(), 1);
        assert_eq!(replies.items[0].author.username, "bob");
        assert!(!replies.items[0].liked);
    }

    #[tokio::test]
    async fn owner_only_post_404_for_stranger() {
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();
        let state = seeded_state(alice, bob);

        let created = create_post(
            State(state.clone()),
            AuthUser { user_id: alice },
            Json(CreatePostRequest {
                title: None,
                content: "secret".into(),
                visibility: 2, // owner-only
                tags: vec![],
                media: vec![],
            }),
        )
        .await
        .unwrap()
        .0;
        let post_id = created.post.id;

        // 作者可见
        assert!(
            post_detail(
                State(state.clone()),
                AuthUser { user_id: alice },
                Path(post_id)
            )
            .await
            .is_ok()
        );
        // 陌生人 = 404（not_found，不泄露存在性）
        let err = post_detail(
            State(state.clone()),
            AuthUser { user_id: bob },
            Path(post_id),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Community(rovortex_community::CommunityError::PostNotFound)
        ));

        // bob 的 feed 里没有这条
        let feed = feed(
            State(state.clone()),
            AuthUser { user_id: bob },
            Query(FeedParams {
                cursor: None,
                limit: Some(10),
                tag: None,
                author: None,
                scope: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(feed.items.is_empty());
    }
}
