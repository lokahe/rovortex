//! 社区仓储契约 —— 依赖倒置：实现方 `storage_pg`（生产）与 [`crate::in_memory`]（测试）。
//!
//! 约定（实现方必须保证）：
//! 1. 计数器增减与行插入/删除**同一事务**；
//! 2. 所有列表/详情查询带可见性过滤（visibility 谓词 + status=0），
//!    不可见 = 与不存在同形（None），不泄露存在性；
//! 3. 游标分页取 limit+1 判 has_more，游标为最后一条的 id（UUIDv7 时间序）；
//! 4. 插入/更新返回带作者信息的完整视图（调用方没有用户仓储，拿不到 join 结果）。

use async_trait::async_trait;
use uuid::Uuid;

use crate::domain::{
    AuthorView, CommunityError, NewPost, NewReply, Post, PostDetail, PostView, Reply, ReplyView,
    Tag,
};
pub use crate::domain::PostQuery;

/// @ 解析（窄接口）：组合根用 users 仓储适配，本 crate 不依赖 users。
#[async_trait]
pub trait UsernameResolver: Send + Sync {
    /// 批量解析用户名 → id（大小写不敏感，与登录规则一致）。
    /// 未命中的名字不出现在返回值中（提及未知用户 = 不落行）。
    async fn resolve_usernames(
        &self,
        usernames: &[String],
    ) -> Result<Vec<(String, Uuid)>, CommunityError>;
}

#[async_trait]
pub trait PostRepository: Send + Sync {
    /// 单事务落全部载荷：post 行 + tags upsert 关联 + media + mentions。
    /// 返回完整详情视图（含作者）。
    async fn insert(&self, new_post: &NewPost) -> Result<PostDetail, CommunityError>;

    /// 单事务替换正文载荷：title/content/visibility/edited_at + tags/media/mentions 全量重建。
    /// 调用方保证已完成所有权校验。
    #[allow(clippy::too_many_arguments)]
    async fn update(
        &self,
        post_id: Uuid,
        title: Option<String>,
        content: &str,
        visibility: crate::domain::PostVisibility,
        tags: &[String],
        media: &[crate::domain::NewMedia],
        mention_user_ids: &[Uuid],
    ) -> Result<PostDetail, CommunityError>;

    /// 详情（含 tags/media/liked/favorited/作者）。不可见或不存在 → None。
    async fn detail(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<Option<PostDetail>, CommunityError>;

    /// 可见性探测（回帖/互动前置检查；只取 status=0 且过谓词的帖子本体）。
    async fn visible_post(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<Option<Post>, CommunityError>;

    /// 裸查询（不过可见性、不过 status）：软删所有权判定用。
    async fn find_raw(&self, post_id: Uuid) -> Result<Option<Post>, CommunityError>;

    /// feed（公开/tag/作者/following 复用）。返回 (items, has_more)。
    async fn list(&self, query: &PostQuery) -> Result<(Vec<PostView>, bool), CommunityError>;

    /// 软删（status 置位）。作者删=1，管理员删=2。
    async fn set_status(&self, post_id: Uuid, status: i16) -> Result<(), CommunityError>;

    /// 计数器重算（users purge 的 CASCADE 绕过计数事务，事后对齐真实行数）。
    async fn recompute_counters(&self) -> Result<(), CommunityError>;
}

#[async_trait]
pub trait ReplyRepository: Send + Sync {
    /// 单事务：reply 行 + media + reply_mentions + post.reply_count+1。
    /// 返回完整视图（含作者）。
    async fn insert(&self, new_reply: &NewReply) -> Result<ReplyView, CommunityError>;

    /// 裸查询（不过可见性、不过 status）：删除判定 / 同帖校验用。
    async fn find_by_id(&self, reply_id: Uuid) -> Result<Option<Reply>, CommunityError>;

    /// 软删 + post.reply_count−1（同事务）。行不存在返回 Err(ReplyNotFound)。
    async fn set_status(&self, reply_id: Uuid, status: i16) -> Result<(), CommunityError>;

    /// 帖内扁平列表（含 @目标作者；目标被删 → reply_to_username=None）。
    async fn list_by_post(
        &self,
        viewer: Uuid,
        post_id: Uuid,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<ReplyView>, bool), CommunityError>;
}

#[async_trait]
pub trait TagRepository: Send + Sync {
    /// 标签列表（q 为前缀过滤，归一化后匹配）。
    async fn list(&self, q: Option<&str>, limit: i64) -> Result<Vec<Tag>, CommunityError>;
}

#[async_trait]
pub trait ReactionRepository: Send + Sync {
    /// 点赞（幂等：重复点赞不报错、计数不重复增加）。
    async fn like_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;
    async fn unlike_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;
    async fn like_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;
    async fn unlike_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;

    async fn favorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;
    async fn unfavorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError>;

    /// 我的收藏（按收藏时间倒序；帖子按**当前**可见性过滤——失去访问权的不出现）。
    /// 返回 (items, 下一页复合游标)。
    async fn list_favorites(
        &self,
        user_id: Uuid,
        cursor: Option<(chrono::DateTime<chrono::Utc>, Uuid)>,
        limit: i64,
    ) -> Result<(Vec<PostView>, Option<(chrono::DateTime<chrono::Utc>, Uuid)>), CommunityError>;
}

#[async_trait]
pub trait FollowRepository: Send + Sync {
    /// 幂等：已关注不报错。自关注由服务层预检（SelfFollow）。
    async fn follow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError>;
    async fn unfollow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError>;

    async fn list_following(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError>;
    async fn list_followers(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError>;
}

#[async_trait]
pub trait MentionRepository: Send + Sync {
    /// mention 例外可见性检查：followers-only 帖被 @ 者放行。
    async fn post_mentions_user(
        &self,
        post_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, CommunityError>;
}
