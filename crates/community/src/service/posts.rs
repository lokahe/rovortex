//! 帖子用例：发布 / 编辑 / 软删 / feed / 详情。

use uuid::Uuid;

use crate::domain::{
    CommunityError, FeedScope, NewPost, NewPostInput, PostDetail, PostStatus, PostVisibility,
    PostQuery, UpdatePostInput,
};

use super::CommunityService;

impl CommunityService {
    /// 发布帖子。校验 → 限流 → @ 解析 → 事务落地。
    pub async fn create_post(
        &self,
        author: Uuid,
        input: NewPostInput,
    ) -> Result<PostDetail, CommunityError> {
        let visibility = PostVisibility::from_i16(input.visibility).ok_or(
            CommunityError::InvalidContent(format!(
                "visibility must be 0 (public), 1 (followers) or 2 (owner), got {}",
                input.visibility
            )),
        )?;
        let (title, tags) = super::validate_post_payload(&input)?;

        self.post_limiter
            .check(&author.to_string())
            .map_err(CommunityError::RateLimited)?;

        let mention_ids = self.resolve_mentions(&input.content).await?;
        let detail = self
            .posts
            .insert(&NewPost {
                author_user_id: author,
                title,
                content: input.content,
                visibility,
                tags,
                media: input.media,
                mention_user_ids: mention_ids,
            })
            .await?;
        Ok(detail)
    }

    /// 编辑帖子（全量替换正文载荷）。所有权校验在此；置 edited_at。
    pub async fn update_post(
        &self,
        editor: Uuid,
        post_id: Uuid,
        input: UpdatePostInput,
    ) -> Result<PostDetail, CommunityError> {
        let post = self
            .posts
            .find_raw(post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        if post.author_user_id != editor {
            return Err(CommunityError::NotAuthor);
        }
        let visibility = PostVisibility::from_i16(input.visibility).ok_or(
            CommunityError::InvalidContent(format!(
                "visibility must be 0 (public), 1 (followers) or 2 (owner), got {}",
                input.visibility
            )),
        )?;
        let (title, tags) = super::validate_post_payload(&NewPostInput {
            title: input.title.clone(),
            content: input.content.clone(),
            visibility: input.visibility,
            tags: input.tags.clone(),
            media: input.media.clone(),
        })?;

        let mention_ids = self.resolve_mentions(&input.content).await?;
        self.posts
            .update(
                post_id,
                title,
                &input.content,
                visibility,
                &tags,
                &input.media,
                &mention_ids,
            )
            .await
    }

    /// 软删：作者→AuthorDeleted，管理员→AdminRemoved；否则 403。
    pub async fn delete_post(
        &self,
        actor: Uuid,
        post_id: Uuid,
        is_admin: bool,
    ) -> Result<(), CommunityError> {
        let post = self
            .posts
            .find_raw(post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        let status = if post.author_user_id == actor {
            PostStatus::AuthorDeleted
        } else if is_admin {
            PostStatus::AdminRemoved
        } else {
            return Err(CommunityError::NotAuthor);
        };
        self.posts.set_status(post_id, status.as_i16()).await
    }

    /// 详情（不可见 = 不存在，不泄露存在性）。
    pub async fn get_post(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<PostDetail, CommunityError> {
        self.posts
            .detail(viewer, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)
    }

    /// feed：公开时间线 / 标签页 / 作者主页 / following。
    pub async fn list_posts(
        &self,
        viewer: Uuid,
        tag: Option<String>,
        author: Option<Uuid>,
        scope: FeedScope,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<crate::domain::PostView>, bool), CommunityError> {
        let tag = super::normalize_tags(&[tag.unwrap_or_default()])?
            .into_iter()
            .next();
        let query = PostQuery {
            viewer,
            cursor,
            limit: limit.clamp(1, 50),
            tag,
            author,
            scope,
        };
        self.posts.list(&query).await
    }
}
