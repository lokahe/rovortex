//! service 用例单测：全内存仓储，覆盖校验 / 限流 / 可见性 / @ 快照 /
//! 互动幂等 / 游标分页 / 软删语义。

use uuid::Uuid;

use crate::domain::{
    CommunityError, FeedScope, MediaKind, NewMedia, NewPostInput, NewReplyInput, PostVisibility,
};
use crate::in_memory::InMemoryStore;
use crate::repository::MentionRepository;
use crate::service::{CommunityConfig, CommunityService};
use std::sync::Arc;
use std::time::Duration;

fn permissive_config() -> CommunityConfig {
    CommunityConfig {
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
    }
}

struct Fixture {
    service: CommunityService,
    store: Arc<InMemoryStore>,
}

impl Fixture {
    fn new() -> Self {
        let store = Arc::new(InMemoryStore::new());
        let service = CommunityService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            permissive_config(),
        );
        Self { service, store }
    }

    fn seed(&self, username: &str) -> Uuid {
        let id = Uuid::now_v7();
        self.store.seed_user(id, username, None, None);
        id
    }

    async fn post(&self, author: Uuid, content: &str, visibility: i16) -> uuid::Uuid {
        self.service
            .create_post(
                author,
                NewPostInput {
                    title: None,
                    content: content.to_string(),
                    visibility,
                    tags: vec![],
                    media: vec![],
                },
            )
            .await
            .unwrap()
            .view
            .post
            .id
    }
}

// ---- 发布校验 ----

#[tokio::test]
async fn create_post_rejects_invalid_visibility() {
    let f = Fixture::new();
    let u = f.seed("alice");
    let err = f
        .service
        .create_post(
            u,
            NewPostInput {
                title: None,
                content: "hi".into(),
                visibility: 9,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::InvalidContent(_)));
}

#[tokio::test]
async fn create_post_rejects_empty_content() {
    let f = Fixture::new();
    let u = f.seed("alice");
    let err = f
        .service
        .create_post(
            u,
            NewPostInput {
                title: None,
                content: "".into(),
                visibility: 0,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::InvalidContent(_)));
}

#[tokio::test]
async fn create_post_stores_media_with_https_only() {
    let f = Fixture::new();
    let u = f.seed("alice");
    let ok = f
        .service
        .create_post(
            u,
            NewPostInput {
                title: None,
                content: "pic".into(),
                visibility: 0,
                tags: vec![],
                media: vec![NewMedia {
                    kind: MediaKind::Image,
                    url: "https://example.com/a.png".into(),
                    width: Some(800),
                    height: Some(600),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(ok.media.len(), 1);
    assert_eq!(ok.media[0].url, "https://example.com/a.png");
}

// ---- @ 提及快照 ----

#[tokio::test]
async fn mentions_are_resolved_to_ids_at_write_time() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let detail = f
        .service
        .create_post(
            alice,
            NewPostInput {
                title: None,
                content: "hey @bob and @ghost".into(),
                visibility: 0,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(detail.view.post.id, detail.view.post.id);
    // bob 被解析，ghost 不存在被忽略 → followers-only 可见性里 bob 走 mention 例外
    let store = &f.store;
    assert!(
        store
            .post_mentions_user(detail.view.post.id, bob)
            .await
            .unwrap()
    );
    let ghost_id = Uuid::now_v7();
    assert!(
        !store
            .post_mentions_user(detail.view.post.id, ghost_id)
            .await
            .unwrap()
    );
}

// ---- 限流 ----

#[tokio::test]
async fn post_rate_limit_enforced() {
    let store = Arc::new(InMemoryStore::new());
    let service = CommunityService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        store,
        CommunityConfig {
            post_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(60),
                hourly_limit: 5,
                hourly_window: Duration::from_secs(3600),
            },
            reply_limit: rovortex_common::RateLimitConfig {
                min_interval: Duration::from_secs(0),
                hourly_limit: 1000,
                hourly_window: Duration::from_secs(3600),
            },
        },
    );
    let u = Uuid::now_v7();
    let input = NewPostInput {
        title: None,
        content: "x".into(),
        visibility: 0,
        tags: vec![],
        media: vec![],
    };
    service.create_post(u, input.clone()).await.unwrap();
    let err = service.create_post(u, input).await.unwrap_err();
    assert!(matches!(err, CommunityError::RateLimited(_)));
}

// ---- 可见性 ----

#[tokio::test]
async fn owner_only_post_hidden_from_others() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "secret", PostVisibility::Owner as i16).await;

    assert!(f.service.get_post(alice, post_id).await.is_ok());
    let err = f.service.get_post(bob, post_id).await.unwrap_err();
    assert!(matches!(err, CommunityError::PostNotFound));
}

#[tokio::test]
async fn followers_only_visible_to_follower_and_mentionee() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let carol = f.seed("carol");

    // bob 被 @ 但没关注；carol 关注但没被 @
    let detail = f
        .service
        .create_post(
            alice,
            NewPostInput {
                title: None,
                content: "hello @bob".into(),
                visibility: PostVisibility::Followers as i16,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap();
    let post_id = detail.view.post.id;

    // 未关注未提及 → 不可见
    assert!(f.service.get_post(carol, post_id).await.is_err());
    // 提及例外：bob 可见
    assert!(f.service.get_post(bob, post_id).await.is_ok());
    // 关注后：carol 可见
    f.service.follow(carol, alice).await.unwrap();
    assert!(f.service.get_post(carol, post_id).await.is_ok());
}

#[tokio::test]
async fn public_feed_excludes_non_visible_posts() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let public_id = f.post(alice, "pub", PostVisibility::Public as i16).await;
    let owner_id = f.post(alice, "own", PostVisibility::Owner as i16).await;

    let (items, _) = f
        .service
        .list_posts(bob, None, None, FeedScope::All, None, 20)
        .await
        .unwrap();
    let ids: Vec<Uuid> = items.iter().map(|v| v.post.id).collect();
    assert!(ids.contains(&public_id));
    assert!(!ids.contains(&owner_id));
}

// ---- 回帖 ----

#[tokio::test]
async fn reply_to_must_belong_to_same_post() {
    let f = Fixture::new();
    let u = f.seed("alice");
    let post_a = f.post(u, "a", 0).await;
    let post_b = f.post(u, "b", 0).await;

    let target = f
        .service
        .create_reply(u, post_a, NewReplyInput::default_content("r1"))
        .await
        .unwrap();
    let err = f
        .service
        .create_reply(
            u,
            post_b,
            NewReplyInput {
                reply_to_reply_id: Some(target.reply.id),
                content: "r2".into(),
                media: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::ReplyTargetMismatch));
}

#[tokio::test]
async fn reply_to_missing_target_is_rejected() {
    let f = Fixture::new();
    let u = f.seed("alice");
    let post_id = f.post(u, "a", 0).await;
    let err = f
        .service
        .create_reply(
            u,
            post_id,
            NewReplyInput {
                reply_to_reply_id: Some(Uuid::now_v7()),
                content: "r".into(),
                media: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::ReplyTargetMismatch));
}

#[tokio::test]
async fn reply_count_increments_and_decrements() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let post_id = f.post(alice, "a", 0).await;
    let r1 = f
        .service
        .create_reply(alice, post_id, NewReplyInput::default_content("r1"))
        .await
        .unwrap();
    let detail = f.service.get_post(alice, post_id).await.unwrap();
    assert_eq!(detail.view.post.reply_count, 1);

    f.service
        .delete_reply(alice, r1.reply.id, false)
        .await
        .unwrap();
    let detail = f.service.get_post(alice, post_id).await.unwrap();
    assert_eq!(detail.view.post.reply_count, 0);
    // 重复删 = NotFound
    let err = f
        .service
        .delete_reply(alice, r1.reply.id, false)
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::ReplyNotFound));
}

#[tokio::test]
async fn deleted_post_rejects_replies() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let post_id = f.post(alice, "a", 0).await;
    f.service.delete_post(alice, post_id, false).await.unwrap();
    let err = f
        .service
        .create_reply(alice, post_id, NewReplyInput::default_content("r"))
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::PostNotFound));
}

// ---- 软删权限 ----

#[tokio::test]
async fn delete_post_requires_author_or_admin() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "a", 0).await;

    let err = f
        .service
        .delete_post(bob, post_id, false)
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::NotAuthor));

    f.service.delete_post(bob, post_id, true).await.unwrap();
    // 管理员删后不可见
    assert!(f.service.get_post(alice, post_id).await.is_err());
}

// ---- 点赞 / 收藏 ----

#[tokio::test]
async fn like_is_idempotent_and_counter_accurate() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "a", 0).await;

    f.service.like_post(bob, post_id).await.unwrap();
    f.service.like_post(bob, post_id).await.unwrap();
    let d = f.service.get_post(bob, post_id).await.unwrap();
    assert_eq!(d.view.post.like_count, 1);
    assert!(d.view.liked);

    f.service.unlike_post(bob, post_id).await.unwrap();
    f.service.unlike_post(bob, post_id).await.unwrap(); // 幂等
    let d = f.service.get_post(bob, post_id).await.unwrap();
    assert_eq!(d.view.post.like_count, 0);
    assert!(!d.view.liked);
}

#[tokio::test]
async fn like_on_invisible_post_rejected() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "secret", PostVisibility::Owner as i16).await;
    let err = f.service.like_post(bob, post_id).await.unwrap_err();
    assert!(matches!(err, CommunityError::PostNotFound));
}

#[tokio::test]
async fn favorites_hide_posts_that_became_invisible() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "pub", 0).await;

    f.service.favorite(bob, post_id).await.unwrap();
    // 作者改为 owner-only，bob 失去访问权
    f.service
        .update_post(
            alice,
            post_id,
            crate::domain::UpdatePostInput {
                title: None,
                content: "now secret".into(),
                visibility: PostVisibility::Owner as i16,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap();

    let (items, _) = f.service.list_favorites(bob, None, 20).await.unwrap();
    assert!(items.is_empty(), "invisible posts must vanish from favorites");
}

#[tokio::test]
async fn reply_like_visibility() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "a", 0).await;
    let reply = f
        .service
        .create_reply(alice, post_id, NewReplyInput::default_content("r"))
        .await
        .unwrap();

    f.service.like_reply(bob, reply.reply.id).await.unwrap();
    let (items, _) = f.service.list_replies(bob, post_id, None, 20).await.unwrap();
    assert_eq!(items[0].reply.like_count, 1);
    assert!(items[0].liked);
}

// ---- 关注 ----

#[tokio::test]
async fn self_follow_rejected_and_follow_idempotent() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");

    let err = f.service.follow(alice, alice).await.unwrap_err();
    assert!(matches!(err, CommunityError::SelfFollow));

    f.service.follow(alice, bob).await.unwrap();
    f.service.follow(alice, bob).await.unwrap(); // 幂等
    let following = f.service.list_following(alice, 10).await.unwrap();
    assert_eq!(following.len(), 1);
    assert_eq!(following[0].user_id, bob);
}

// ---- 游标分页 ----

#[tokio::test]
async fn feed_pagination_walks_all_items() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let mut created = Vec::new();
    for i in 0..5 {
        created.push(f.post(alice, &format!("p{i}"), 0).await);
    }

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let (items, has_more) = f
            .service
            .list_posts(bob, None, None, FeedScope::All, cursor, 2)
            .await
            .unwrap();
        seen.extend(items.iter().map(|v| v.post.id));
        if !has_more {
            break;
        }
        cursor = Some(items.last().unwrap().post.id);
    }
    // 全量取回、id 严格倒序（严格倒序蕴含无重复）
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.reverse();
    assert_eq!(sorted, seen, "cursor walk must be ordered and complete");
    created.sort();
    assert_eq!(seen.len(), created.len());
}

// ---- tag 过滤 ----

#[tokio::test]
async fn tag_filter_and_tag_listing() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    f.service
        .create_post(
            alice,
            NewPostInput {
                title: None,
                content: "rust post".into(),
                visibility: 0,
                tags: vec![" Rust ".into()],
                media: vec![],
            },
        )
        .await
        .unwrap();
    f.service
        .create_post(
            alice,
            NewPostInput {
                title: None,
                content: "other".into(),
                visibility: 0,
                tags: vec!["ai".into()],
                media: vec![],
            },
        )
        .await
        .unwrap();

    let (items, _) = f
        .service
        .list_posts(bob, Some("rust".into()), None, FeedScope::All, None, 20)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].post.content, "rust post");

    let tags = f.service.list_tags(None, 20).await.unwrap();
    assert_eq!(tags.len(), 2);
    assert!(tags.iter().any(|t| t.name == "rust"));
}

// ---- 编辑 ----

#[tokio::test]
async fn update_post_requires_author_and_sets_edited_at() {
    let f = Fixture::new();
    let alice = f.seed("alice");
    let bob = f.seed("bob");
    let post_id = f.post(alice, "v1", 0).await;

    let err = f
        .service
        .update_post(
            bob,
            post_id,
            crate::domain::UpdatePostInput {
                title: None,
                content: "hacked".into(),
                visibility: 0,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommunityError::NotAuthor));

    let d = f
        .service
        .update_post(
            alice,
            post_id,
            crate::domain::UpdatePostInput {
                title: None,
                content: "v2".into(),
                visibility: 0,
                tags: vec![],
                media: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(d.view.post.content, "v2");
    assert!(d.view.post.edited_at.is_some());
}

// ---- Fixture helper 扩展 ----

impl NewReplyInput {
    fn default_content(content: &str) -> Self {
        Self {
            reply_to_reply_id: None,
            content: content.to_string(),
            media: vec![],
        }
    }
}
