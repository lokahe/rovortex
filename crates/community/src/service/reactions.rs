//! 互动用例：点赞 / 收藏（可见即可互动；unlike 不再检查可见性）。

use uuid::Uuid;

use crate::domain::CommunityError;

use super::CommunityService;

impl CommunityService {
    pub async fn like_post(&self, user: Uuid, post_id: Uuid) -> Result<(), CommunityError> {
        self.posts
            .visible_post(user, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        self.reactions.like_post(post_id, user).await
    }

    pub async fn unlike_post(&self, user: Uuid, post_id: Uuid) -> Result<(), CommunityError> {
        // 取消不需要可见性：可能先点赞后失去访问权
        self.reactions.unlike_post(post_id, user).await
    }

    pub async fn like_reply(&self, user: Uuid, reply_id: Uuid) -> Result<(), CommunityError> {
        let reply = self
            .replies
            .find_by_id(reply_id)
            .await?
            .ok_or(CommunityError::ReplyNotFound)?;
        self.posts
            .visible_post(user, reply.post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        self.reactions.like_reply(reply_id, user).await
    }

    pub async fn unlike_reply(&self, user: Uuid, reply_id: Uuid) -> Result<(), CommunityError> {
        self.reactions.unlike_reply(reply_id, user).await
    }

    pub async fn favorite(&self, user: Uuid, post_id: Uuid) -> Result<(), CommunityError> {
        self.posts
            .visible_post(user, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        self.reactions.favorite(post_id, user).await
    }

    pub async fn unfavorite(&self, user: Uuid, post_id: Uuid) -> Result<(), CommunityError> {
        self.reactions.unfavorite(post_id, user).await
    }

    /// 我的收藏（复合游标 "created_at_millis:post_id"；失去访问权的帖子不再出现）。
    pub async fn list_favorites(
        &self,
        user: Uuid,
        cursor: Option<(chrono::DateTime<chrono::Utc>, Uuid)>,
        limit: i64,
    ) -> Result<
        (
            Vec<crate::domain::PostView>,
            Option<(chrono::DateTime<chrono::Utc>, Uuid)>,
        ),
        CommunityError,
    > {
        self.reactions
            .list_favorites(user, cursor, limit.clamp(1, 50))
            .await
    }
}
