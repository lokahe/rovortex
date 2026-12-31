//! 社交用例：关注 / 粉丝列表 / 标签列表 / 计数器重算（purge cron 调用）。

use uuid::Uuid;

use crate::domain::{AuthorView, CommunityError, FeedScope, PostView, Tag};

use super::CommunityService;

impl CommunityService {
    /// 关注（幂等；自关注拒绝）。
    pub async fn follow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        if follower == followee {
            return Err(CommunityError::SelfFollow);
        }
        self.follows.follow(follower, followee).await
    }

    pub async fn unfollow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        self.follows.unfollow(follower, followee).await
    }

    pub async fn list_following(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        self.follows.list_following(user_id, limit.clamp(1, 100)).await
    }

    pub async fn list_followers(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        self.follows.list_followers(user_id, limit.clamp(1, 100)).await
    }

    /// 标签列表（前缀过滤）。
    pub async fn list_tags(&self, q: Option<&str>, limit: i64) -> Result<Vec<Tag>, CommunityError> {
        let q = q
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        self.tags.list(q.as_deref(), limit.clamp(1, 100)).await
    }

    /// following feed（scope=Following 的便捷入口；谓词在仓储层）。
    pub async fn list_following_feed(
        &self,
        viewer: Uuid,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<PostView>, bool), CommunityError> {
        self.list_posts(viewer, None, None, FeedScope::Following, cursor, limit)
            .await
    }

    /// 计数器重算：users purge 的 CASCADE 绕过计数事务，purge cron 删完人后对齐。
    pub async fn recompute_counters(&self) -> Result<(), CommunityError> {
        self.posts.recompute_counters().await
    }
}
