//! 全内存仓储实现：service 单测与 gateway 守卫单测的数据面。
//!
//! 忠实镜像 storage_pg 的语义约定：可见性谓词（含 mention 例外）、status=0
//! 过滤、游标 id 倒序、计数器与行变更同"事务"（同一把锁内完成）、
//! 不可见 = 不存在（None）。改动语义必须两边同步。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::{
    AuthorView, CommunityError, FeedScope, Follow, MediaItem, NewMedia, NewPost, NewReply, Post,
    PostDetail, PostQuery, PostStatus, PostView, PostVisibility, Reply, ReplyStatus, ReplyView,
    Tag,
};
use crate::repository::{
    FollowRepository, MentionRepository, PostRepository, ReactionRepository, ReplyRepository,
    TagRepository, UsernameResolver,
};

#[derive(Default)]
struct Inner {
    posts: BTreeMap<Uuid, Post>,
    replies: BTreeMap<Uuid, Reply>,
    /// 标签名（归一化）→ 实体。
    tags: BTreeMap<String, Tag>,
    /// post_id → tag ids（保持插入顺序）。
    post_tags: HashMap<Uuid, Vec<Uuid>>,
    /// 载体 id（post 或 reply）→ 媒体（position 升序）。
    media: HashMap<Uuid, Vec<MediaItem>>,
    post_likes: HashSet<(Uuid, Uuid)>,
    reply_likes: HashSet<(Uuid, Uuid)>,
    /// (user, fav_time, post_id)，收藏时间可并列 → 复合游标。
    favorites: Vec<(Uuid, DateTime<Utc>, Uuid)>,
    /// (follower, followee, time)。
    follows: Vec<Follow>,
    post_mentions: HashSet<(Uuid, Uuid)>,
    reply_mentions: HashSet<(Uuid, Uuid)>,
    /// user_id → (username, display_name, avatar_url)。
    users: HashMap<Uuid, (String, Option<String>, Option<String>)>,
    /// lowercase username → user_id（与 PG username_key 语义一致）。
    username_index: HashMap<String, Uuid>,
}

/// 可见性谓词（与 storage_pg SQL 片段语义一一对应）。
fn visible(inner: &Inner, post: &Post, viewer: Uuid) -> bool {
    if post.status != 0 {
        return false;
    }
    match PostVisibility::from_i16(post.visibility) {
        Some(PostVisibility::Public) => true,
        Some(PostVisibility::Owner) => post.author_user_id == viewer,
        Some(PostVisibility::Followers) => {
            post.author_user_id == viewer
                || is_following(inner, viewer, post.author_user_id)
                || inner.post_mentions.contains(&(post.id, viewer))
        }
        None => false,
    }
}

fn is_following(inner: &Inner, follower: Uuid, followee: Uuid) -> bool {
    inner
        .follows
        .iter()
        .any(|f| f.follower_user_id == follower && f.followee_user_id == followee)
}

fn author_view(inner: &Inner, user_id: Uuid) -> AuthorView {
    let (username, display_name, avatar_url) = inner
        .users
        .get(&user_id)
        .cloned()
        .unwrap_or_else(|| ("unknown".to_string(), None, None));
    AuthorView {
        user_id,
        username,
        display_name,
        avatar_url,
    }
}

fn reply_to_fields(inner: &Inner, target_id: Option<Uuid>) -> (Option<Uuid>, Option<String>) {
    match target_id.and_then(|id| inner.replies.get(&id)) {
        Some(t) if t.status == 0 => {
            let author = author_view(inner, t.author_user_id);
            (Some(author.user_id), Some(author.username))
        }
        // 目标被软删/硬删 → 客户端渲染"已删除"
        _ => (None, None),
    }
}

fn post_view(inner: &Inner, post: &Post, viewer: Uuid) -> PostView {
    PostView {
        post: post.clone(),
        author: author_view(inner, post.author_user_id),
        liked: inner.post_likes.contains(&(post.id, viewer)),
        favorited: inner
            .favorites
            .iter()
            .any(|(u, _, p)| *u == viewer && *p == post.id),
    }
}

fn post_detail(inner: &Inner, post: &Post, viewer: Uuid) -> PostDetail {
    let tags = inner
        .post_tags
        .get(&post.id)
        .map(|ids| {
            ids.iter()
                .filter_map(|id| {
                    inner
                        .tags
                        .values()
                        .find(|t| t.id == *id)
                        .cloned()
                })
                .collect()
        })
        .unwrap_or_default();
    let media = inner
        .media
        .get(&post.id)
        .cloned()
        .unwrap_or_default();
    PostDetail {
        view: post_view(inner, post, viewer),
        tags,
        media,
    }
}

fn reply_view(inner: &Inner, reply: &Reply, viewer: Uuid) -> ReplyView {
    let (reply_to_user_id, reply_to_username) = reply_to_fields(inner, reply.reply_to_reply_id);
    ReplyView {
        reply: reply.clone(),
        author: author_view(inner, reply.author_user_id),
        reply_to_user_id,
        reply_to_username,
        liked: inner.reply_likes.contains(&(reply.id, viewer)),
    }
}

/// 全内存社区存储。一个类型实现全部社区仓储契约。
pub struct InMemoryStore {
    inner: Mutex<Inner>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
        }
    }

    /// 种用户（供 resolver 解析与作者视图渲染）。
    pub fn seed_user(
        &self,
        id: Uuid,
        username: &str,
        display_name: Option<&str>,
        avatar_url: Option<&str>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner
            .users
            .insert(id, (username.to_string(), display_name.map(str::to_string), avatar_url.map(str::to_string)));
        inner
            .username_index
            .insert(username.to_lowercase(), id);
    }

    fn insert_media(inner: &mut Inner, carrier: Uuid, is_post: bool, media: &[NewMedia]) {
        let items: Vec<MediaItem> = media
            .iter()
            .enumerate()
            .map(|(i, m)| MediaItem {
                id: Uuid::now_v7(),
                post_id: is_post.then_some(carrier),
                reply_id: (!is_post).then_some(carrier),
                kind: m.kind.as_i16(),
                url: m.url.clone(),
                position: i as i16,
                width: m.width,
                height: m.height,
            })
            .collect();
        inner.media.insert(carrier, items);
    }

    fn upsert_tags(inner: &mut Inner, post_id: Uuid, tags: &[String]) {
        inner.post_tags.remove(&post_id);
        let mut ids = Vec::new();
        for name in tags {
            let tag = inner
                .tags
                .entry(name.clone())
                .or_insert_with(|| Tag {
                    id: Uuid::now_v7(),
                    name: name.clone(),
                })
                .clone();
            ids.push(tag.id);
        }
        inner.post_tags.insert(post_id, ids);
    }
}

impl Default for InMemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PostRepository for InMemoryStore {
    async fn insert(&self, new_post: &NewPost) -> Result<PostDetail, CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        let post = Post {
            id: Uuid::now_v7(),
            author_user_id: new_post.author_user_id,
            author_kind: crate::domain::AUTHOR_KIND_USER,
            title: new_post.title.clone(),
            content: new_post.content.clone(),
            visibility: new_post.visibility.as_i16(),
            status: PostStatus::Visible.as_i16(),
            reply_count: 0,
            like_count: 0,
            favorite_count: 0,
            edited_at: None,
            created_at: Utc::now(),
        };
        let id = post.id;
        Self::upsert_tags(&mut inner, id, &new_post.tags);
        Self::insert_media(&mut inner, id, true, &new_post.media);
        for uid in &new_post.mention_user_ids {
            inner.post_mentions.insert((id, *uid));
        }
        inner.posts.insert(id, post.clone());
        Ok(post_detail(&inner, &post, new_post.author_user_id))
    }

    async fn update(
        &self,
        post_id: Uuid,
        title: Option<String>,
        content: &str,
        visibility: PostVisibility,
        tags: &[String],
        media: &[NewMedia],
        mention_user_ids: &[Uuid],
    ) -> Result<PostDetail, CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        let Some(post) = inner.posts.get_mut(&post_id) else {
            return Err(CommunityError::PostNotFound);
        };
        post.title = title;
        post.content = content.to_string();
        post.visibility = visibility.as_i16();
        post.edited_at = Some(Utc::now());
        let post = post.clone();
        Self::upsert_tags(&mut inner, post_id, tags);
        Self::insert_media(&mut inner, post_id, true, media);
        inner
            .post_mentions
            .retain(|(pid, _)| *pid != post_id);
        for uid in mention_user_ids {
            inner.post_mentions.insert((post_id, *uid));
        }
        Ok(post_detail(&inner, &post, post.author_user_id))
    }

    async fn detail(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<Option<PostDetail>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .posts
            .get(&post_id)
            .filter(|p| visible(&inner, p, viewer))
            .map(|p| post_detail(&inner, p, viewer)))
    }

    async fn visible_post(&self, viewer: Uuid, post_id: Uuid) -> Result<Option<Post>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .posts
            .get(&post_id)
            .filter(|p| visible(&inner, p, viewer))
            .cloned())
    }

    async fn find_raw(&self, post_id: Uuid) -> Result<Option<Post>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner.posts.get(&post_id).cloned())
    }

    async fn list(&self, query: &PostQuery) -> Result<(Vec<PostView>, bool), CommunityError> {
        let inner = self.inner.lock().unwrap();
        let tag_id = match &query.tag {
            Some(name) => inner.tags.get(name).map(|t| t.id),
            None => None,
        };
        let following_of: Option<Vec<Uuid>> = (query.scope == FeedScope::Following)
            .then(|| {
                inner
                    .follows
                    .iter()
                    .filter(|f| f.follower_user_id == query.viewer)
                    .map(|f| f.followee_user_id)
                    .collect()
            });

        let mut items: Vec<PostView> = inner
            .posts
            .values()
            .rev()
            .filter(|p| {
                p.status == 0
                    && visible(&inner, p, query.viewer)
                    && query.cursor.is_none_or(|c| p.id < c)
                    && query.author.is_none_or(|a| p.author_user_id == a)
                    && tag_id.is_none_or(|id| {
                        inner
                            .post_tags
                            .get(&p.id)
                            .is_some_and(|ids| ids.contains(&id))
                    })
                    && following_of
                        .as_ref()
                        .is_none_or(|list| list.contains(&p.author_user_id))
            })
            .map(|p| post_view(&inner, p, query.viewer))
            .collect();

        let has_more = items.len() > query.limit as usize;
        items.truncate(query.limit as usize);
        Ok((items, has_more))
    }

    async fn set_status(&self, post_id: Uuid, status: i16) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        let Some(post) = inner.posts.get_mut(&post_id) else {
            return Err(CommunityError::PostNotFound);
        };
        post.status = status;
        Ok(())
    }

    async fn recompute_counters(&self) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        // 先全部算完再写，避免同时借 inner 的读写冲突
        let reply_counts: HashMap<Uuid, i32> = inner
            .replies
            .values()
            .filter(|r| r.status == 0)
            .fold(HashMap::new(), |mut acc, r| {
                *acc.entry(r.post_id).or_insert(0) += 1;
                acc
            });
        let post_likes: HashMap<Uuid, i32> = inner
            .post_likes
            .iter()
            .fold(HashMap::new(), |mut acc, (pid, _)| {
                *acc.entry(*pid).or_insert(0) += 1;
                acc
            });
        let favorites: HashMap<Uuid, i32> = inner
            .favorites
            .iter()
            .fold(HashMap::new(), |mut acc, (_, _, pid)| {
                *acc.entry(*pid).or_insert(0) += 1;
                acc
            });
        let reply_likes: HashMap<Uuid, i32> = inner
            .reply_likes
            .iter()
            .fold(HashMap::new(), |mut acc, (rid, _)| {
                *acc.entry(*rid).or_insert(0) += 1;
                acc
            });
        for post in inner.posts.values_mut() {
            post.reply_count = reply_counts.get(&post.id).copied().unwrap_or(0);
            post.like_count = post_likes.get(&post.id).copied().unwrap_or(0);
            post.favorite_count = favorites.get(&post.id).copied().unwrap_or(0);
        }
        for reply in inner.replies.values_mut() {
            reply.like_count = reply_likes.get(&reply.id).copied().unwrap_or(0);
        }
        Ok(())
    }
}

#[async_trait]
impl ReplyRepository for InMemoryStore {
    async fn insert(&self, new_reply: &NewReply) -> Result<ReplyView, CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if !inner.posts.contains_key(&new_reply.post_id) {
            return Err(CommunityError::PostNotFound);
        }
        let reply = Reply {
            id: Uuid::now_v7(),
            post_id: new_reply.post_id,
            author_user_id: new_reply.author_user_id,
            reply_to_reply_id: new_reply.reply_to_reply_id,
            content: new_reply.content.clone(),
            status: ReplyStatus::Visible.as_i16(),
            like_count: 0,
            created_at: Utc::now(),
        };
        let id = reply.id;
        Self::insert_media(&mut inner, id, false, &new_reply.media);
        for uid in &new_reply.mention_user_ids {
            inner.reply_mentions.insert((id, *uid));
        }
        if let Some(post) = inner.posts.get_mut(&new_reply.post_id) {
            post.reply_count += 1;
        }
        inner.replies.insert(id, reply.clone());
        Ok(reply_view(&inner, &reply, new_reply.author_user_id))
    }

    async fn find_by_id(&self, reply_id: Uuid) -> Result<Option<Reply>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner.replies.get(&reply_id).cloned())
    }

    async fn set_status(&self, reply_id: Uuid, status: i16) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        // 与 PG 语义一致：仅可见行可删（重复删 = NotFound）
        let Some(reply) = inner
            .replies
            .get(&reply_id)
            .filter(|r| r.status == ReplyStatus::Visible.as_i16())
            .cloned()
        else {
            return Err(CommunityError::ReplyNotFound);
        };
        inner.replies.get_mut(&reply_id).unwrap().status = status;
        if let Some(post) = inner.posts.get_mut(&reply.post_id) {
            post.reply_count = post.reply_count.saturating_sub(1);
        }
        Ok(())
    }

    async fn list_by_post(
        &self,
        viewer: Uuid,
        post_id: Uuid,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<ReplyView>, bool), CommunityError> {
        let inner = self.inner.lock().unwrap();
        let mut items: Vec<ReplyView> = inner
            .replies
            .values()
            .rev()
            .filter(|r| {
                r.post_id == post_id
                    && r.status == ReplyStatus::Visible.as_i16()
                    && cursor.is_none_or(|c| r.id < c)
            })
            .map(|r| reply_view(&inner, r, viewer))
            .collect();
        let has_more = items.len() > limit as usize;
        items.truncate(limit as usize);
        Ok((items, has_more))
    }
}

#[async_trait]
impl TagRepository for InMemoryStore {
    async fn list(&self, q: Option<&str>, limit: i64) -> Result<Vec<Tag>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .tags
            .values()
            .filter(|t| q.is_none_or(|q| t.name.starts_with(q)))
            .take(limit as usize)
            .cloned()
            .collect())
    }
}

#[async_trait]
impl ReactionRepository for InMemoryStore {
    async fn like_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.post_likes.insert((post_id, user_id))
            && let Some(post) = inner.posts.get_mut(&post_id) {
                post.like_count += 1;
            }
        Ok(())
    }

    async fn unlike_post(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.post_likes.remove(&(post_id, user_id))
            && let Some(post) = inner.posts.get_mut(&post_id) {
                post.like_count = post.like_count.saturating_sub(1);
            }
        Ok(())
    }

    async fn like_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.reply_likes.insert((reply_id, user_id))
            && let Some(reply) = inner.replies.get_mut(&reply_id) {
                reply.like_count += 1;
            }
        Ok(())
    }

    async fn unlike_reply(&self, reply_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.reply_likes.remove(&(reply_id, user_id))
            && let Some(reply) = inner.replies.get_mut(&reply_id) {
                reply.like_count = reply.like_count.saturating_sub(1);
            }
        Ok(())
    }

    async fn favorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        let already = inner
            .favorites
            .iter()
            .any(|(u, _, p)| *u == user_id && *p == post_id);
        if !already {
            inner.favorites.push((user_id, Utc::now(), post_id));
            if let Some(post) = inner.posts.get_mut(&post_id) {
                post.favorite_count += 1;
            }
        }
        Ok(())
    }

    async fn unfavorite(&self, post_id: Uuid, user_id: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        let before = inner.favorites.len();
        inner
            .favorites
            .retain(|(u, _, p)| !(*u == user_id && *p == post_id));
        if inner.favorites.len() < before
            && let Some(post) = inner.posts.get_mut(&post_id) {
                post.favorite_count = post.favorite_count.saturating_sub(1);
            }
        Ok(())
    }

    async fn list_favorites(
        &self,
        user_id: Uuid,
        cursor: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<(Vec<PostView>, Option<(DateTime<Utc>, Uuid)>), CommunityError> {
        let inner = self.inner.lock().unwrap();
        // 按收藏时间倒序（并列时 post_id 倒序）
        let mut favs: Vec<(DateTime<Utc>, Uuid)> = inner
            .favorites
            .iter()
            .filter(|(u, _, _)| *u == user_id)
            .map(|(_, t, p)| (*t, *p))
            .collect();
        favs.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));

        let mut items = Vec::new();
        for (t, pid) in favs {
            if let Some((ct, cp)) = cursor
                && !(t < ct || (t == ct && pid < cp)) {
                    continue;
                }
            let Some(post) = inner.posts.get(&pid) else {
                continue;
            };
            // 失去访问权（被删/不可见）的帖子不再出现
            if post.status == 0 && visible(&inner, post, user_id) {
                items.push((t, pid, post_view(&inner, post, user_id)));
            }
        }
        let has_more = items.len() > limit as usize;
        items.truncate(limit as usize);
        let next = if has_more {
            items.last().map(|(t, p, _)| (*t, *p))
        } else {
            None
        };
        Ok((
            items.into_iter().map(|(_, _, v)| v).collect(),
            next,
        ))
    }
}

#[async_trait]
impl FollowRepository for InMemoryStore {
    async fn follow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        if !is_following(&inner, follower, followee) {
            inner.follows.push(Follow {
                follower_user_id: follower,
                followee_user_id: followee,
                created_at: Utc::now(),
            });
        }
        Ok(())
    }

    async fn unfollow(&self, follower: Uuid, followee: Uuid) -> Result<(), CommunityError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .follows
            .retain(|f| !(f.follower_user_id == follower && f.followee_user_id == followee));
        Ok(())
    }

    async fn list_following(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .follows
            .iter()
            .filter(|f| f.follower_user_id == user_id)
            .take(limit as usize)
            .map(|f| author_view(&inner, f.followee_user_id))
            .collect())
    }

    async fn list_followers(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AuthorView>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .follows
            .iter()
            .filter(|f| f.followee_user_id == user_id)
            .take(limit as usize)
            .map(|f| author_view(&inner, f.follower_user_id))
            .collect())
    }
}

#[async_trait]
impl MentionRepository for InMemoryStore {
    async fn post_mentions_user(
        &self,
        post_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner.post_mentions.contains(&(post_id, user_id)))
    }
}

#[async_trait]
impl UsernameResolver for InMemoryStore {
    async fn resolve_usernames(
        &self,
        usernames: &[String],
    ) -> Result<Vec<(String, Uuid)>, CommunityError> {
        let inner = self.inner.lock().unwrap();
        Ok(usernames
            .iter()
            .filter_map(|name| {
                inner
                    .username_index
                    .get(&name.to_lowercase())
                    .map(|id| (name.clone(), *id))
            })
            .collect())
    }
}
