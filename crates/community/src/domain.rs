//! 社区领域模型：实体、输入、状态枚举与校验规则。

use chrono::{DateTime, Utc};
use uuid::Uuid;

// ---- 内容上限（写入校验共用；客户端同值预检）----
pub const TITLE_MAX_LEN: usize = 200;
pub const CONTENT_MAX_LEN: usize = 10_000;
pub const REPLY_CONTENT_MAX_LEN: usize = 2_000;
pub const TAGS_MAX: usize = 5;
pub const TAG_MAX_LEN: usize = 64;
pub const MEDIA_MAX: usize = 9;
pub const URL_MAX_LEN: usize = 2048;

/// 帖子可见性（posts.visibility）。
///
/// 回帖/媒体无独立可见性，一律继承主帖。受众全是**已有关系的谓词**：
/// - Public：所有人
/// - Followers：作者的粉丝（bot 作者 = 关注该 bot 的人，P2 语义自洽）
/// - Owner：作者本人（bot 作者 = 其主人，"bot 汇报帖"即此档）
///
/// mention 例外：followers-only 帖被 @ 者可见（post_mentions 存在性检查）。
/// 自定义名单（ACL 表）将来真要再做 additive 扩展。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostVisibility {
    Public = 0,
    Followers = 1,
    Owner = 2,
}

impl PostVisibility {
    pub fn from_i16(v: i16) -> Option<Self> {
        match v {
            0 => Some(Self::Public),
            1 => Some(Self::Followers),
            2 => Some(Self::Owner),
            _ => None,
        }
    }

    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

/// 帖子状态：0 可见 / 1 作者删（软删，原文保留）/ 2 管理员删。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostStatus {
    Visible = 0,
    AuthorDeleted = 1,
    AdminRemoved = 2,
}

impl PostStatus {
    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

/// 回帖状态：同 posts。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyStatus {
    Visible = 0,
    AuthorDeleted = 1,
    AdminRemoved = 2,
}

impl ReplyStatus {
    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

/// 作者类型：0=user（1=bot，P2 预留；加值即可，无需迁移结构）。
pub const AUTHOR_KIND_USER: i16 = 0;

/// 媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image = 0,
    Video = 1,
    Audio = 2,
    Link = 3,
}

impl MediaKind {
    pub fn from_i16(v: i16) -> Option<Self> {
        match v {
            0 => Some(Self::Image),
            1 => Some(Self::Video),
            2 => Some(Self::Audio),
            3 => Some(Self::Link),
            _ => None,
        }
    }

    pub fn as_i16(self) -> i16 {
        self as i16
    }
}

#[derive(Debug, Clone)]
pub struct Post {
    pub id: Uuid,
    pub author_user_id: Uuid,
    pub author_kind: i16,
    pub title: Option<String>,
    pub content: String,
    pub visibility: i16,
    pub status: i16,
    pub reply_count: i32,
    pub like_count: i32,
    pub favorite_count: i32,
    pub edited_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub id: Uuid,
    pub post_id: Uuid,
    pub author_user_id: Uuid,
    /// @目标（必须同主帖，服务层校验）。被硬删清理后为 None。
    pub reply_to_reply_id: Option<Uuid>,
    pub content: String,
    pub status: i16,
    pub like_count: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Tag {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct MediaItem {
    pub id: Uuid,
    pub post_id: Option<Uuid>,
    pub reply_id: Option<Uuid>,
    pub kind: i16,
    pub url: String,
    pub position: i16,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct Follow {
    pub follower_user_id: Uuid,
    pub followee_user_id: Uuid,
    pub created_at: DateTime<Utc>,
}

// ---- 输入 ----

#[derive(Debug, Clone)]
pub struct NewMedia {
    pub kind: MediaKind,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

/// 发帖输入（service 校验归一化后传给仓储；提及 id 由 @ 解析产出）。
#[derive(Debug, Clone)]
pub struct NewPost {
    pub author_user_id: Uuid,
    pub title: Option<String>,
    pub content: String,
    pub visibility: PostVisibility,
    pub tags: Vec<String>,
    pub media: Vec<NewMedia>,
    pub mention_user_ids: Vec<Uuid>,
}

/// HTTP 层的发帖载荷（编辑复用；PATCH 语义字段全量替换）。
#[derive(Debug, Clone, Default)]
pub struct NewPostInput {
    pub title: Option<String>,
    pub content: String,
    pub visibility: i16,
    pub tags: Vec<String>,
    pub media: Vec<NewMedia>,
}

#[derive(Debug, Clone)]
pub struct UpdatePostInput {
    pub title: Option<String>,
    pub content: String,
    pub visibility: i16,
    pub tags: Vec<String>,
    pub media: Vec<NewMedia>,
}

#[derive(Debug, Clone)]
pub struct NewReply {
    pub post_id: Uuid,
    pub author_user_id: Uuid,
    pub reply_to_reply_id: Option<Uuid>,
    pub content: String,
    pub media: Vec<NewMedia>,
    pub mention_user_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Default)]
pub struct NewReplyInput {
    pub reply_to_reply_id: Option<Uuid>,
    pub content: String,
    pub media: Vec<NewMedia>,
}

// ---- 视图（列表/详情带作者与当前用户标志）----

#[derive(Debug, Clone)]
pub struct AuthorView {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PostView {
    pub post: Post,
    pub author: AuthorView,
    pub liked: bool,
    pub favorited: bool,
}

#[derive(Debug, Clone)]
pub struct PostDetail {
    pub view: PostView,
    pub tags: Vec<Tag>,
    pub media: Vec<MediaItem>,
}

#[derive(Debug, Clone)]
pub struct ReplyView {
    pub reply: Reply,
    pub author: AuthorView,
    /// @目标作者（快照渲染用）；目标被软删/硬删时为 None → 客户端渲染"已删除"。
    pub reply_to_user_id: Option<Uuid>,
    pub reply_to_username: Option<String>,
    pub liked: bool,
}

/// feed 过滤范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedScope {
    All,
    Following,
}

/// feed 查询（游标分页；仓储取 limit+1 判 has_more）。
#[derive(Debug, Clone)]
pub struct PostQuery {
    pub viewer: Uuid,
    pub cursor: Option<Uuid>,
    pub limit: i64,
    /// 归一化后的标签名。
    pub tag: Option<String>,
    pub author: Option<Uuid>,
    pub scope: FeedScope,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum CommunityError {
    #[error("post not found")]
    PostNotFound,
    #[error("reply not found")]
    ReplyNotFound,
    #[error("not the author of this content")]
    NotAuthor,
    #[error("no permission to access this content")]
    Forbidden,
    #[error("invalid content: {0}")]
    InvalidContent(String),
    #[error("invalid media: {0}")]
    InvalidMedia(String),
    #[error("reply target does not belong to the same post")]
    ReplyTargetMismatch,
    #[error("cannot follow yourself")]
    SelfFollow,
    #[error("rate limit exceeded: {0}")]
    RateLimited(&'static str),
    #[error("storage error: {0}")]
    Storage(String),
}
