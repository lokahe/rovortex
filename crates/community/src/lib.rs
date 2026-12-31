//! 社区业务域（P1 post 系统）：帖子 / 回帖 / 标签 / 多媒体链接 / 点赞 / 收藏 / 关注 / @提及。
//!
//! 三层分工与 users crate 同构：
//! - 本 crate：domain + service + 仓储契约（trait），不依赖 sqlx / Web 框架
//! - `storage_pg`：实现契约（运行时 query，不经 .sqlx 缓存）
//! - `gateway_api`：路由协议适配 + 组合根装配（UsernameResolver 适配器在此）
//!
//! 对其他模块的耦合面：
//! - `common`：RateLimiter（发帖/回帖限流内核）
//! - @ 解析走本 crate 定义的窄 trait [`UsernameResolver`]，组合根用 users 仓储适配，
//!   本 crate 不依赖 users crate。
//! - 回帖/媒体可见性一律继承主帖；可见性判定细节见 `domain` 文档。

pub mod domain;
pub mod in_memory;
pub mod repository;
pub mod service;

pub use domain::{
    AuthorView, CommunityError, FeedScope, Follow, MediaItem, MediaKind, NewMedia, NewPost,
    NewPostInput, NewReplyInput, Post, PostDetail, PostQuery, PostStatus, PostView, PostVisibility,
    Reply, ReplyStatus, ReplyView, Tag, UpdatePostInput,
};
pub use in_memory::InMemoryStore;
pub use repository::{
    FollowRepository, MentionRepository, PostRepository, ReactionRepository, ReplyRepository,
    TagRepository, UsernameResolver,
};
pub use service::{CommunityConfig, CommunityService};
