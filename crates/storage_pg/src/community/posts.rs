//! posts 仓储 PG 实现：单事务落全部载荷 / 可见性谓词查询 / 游标分页 / 计数重算。

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;

use rovortex_community::domain::{
    CommunityError, FeedScope, NewMedia, NewPost, Post, PostDetail, PostView, PostVisibility,
    AUTHOR_KIND_USER,
};
use rovortex_community::repository::{PostQuery, PostRepository};

use super::{
    POST_VIEW_COLS, POST_VIEW_FROM, VISIBILITY_SQL, PgCommunityStore, insert_carrier_media,
    insert_post_mentions, load_detail, map_post, map_post_view, storage_err, upsert_post_tags,
};

#[async_trait]
impl PostRepository for PgCommunityStore {
    async fn insert(&self, new_post: &NewPost) -> Result<PostDetail, CommunityError> {
        let post_id = Uuid::now_v7();
        let mut tx = self.pool.begin().await.map_err(storage_err)?;

        sqlx::query(
            "INSERT INTO posts (id, author_user_id, author_kind, title, content, visibility) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(post_id)
        .bind(new_post.author_user_id)
        .bind(AUTHOR_KIND_USER)
        .bind(&new_post.title)
        .bind(&new_post.content)
        .bind(new_post.visibility.as_i16())
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;

        upsert_post_tags(&mut tx, post_id, &new_post.tags).await?;
        insert_carrier_media(&mut tx, Some(post_id), None, &new_post.media).await?;
        insert_post_mentions(&mut tx, post_id, &new_post.mention_user_ids).await?;

        tx.commit().await.map_err(storage_err)?;
        load_detail(&self.pool, new_post.author_user_id, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)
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
        let mut tx = self.pool.begin().await.map_err(storage_err)?;

        let author: Uuid = sqlx::query(
            "UPDATE posts SET title = $2, content = $3, visibility = $4, edited_at = now() \
             WHERE id = $1 RETURNING author_user_id",
        )
        .bind(post_id)
        .bind(&title)
        .bind(content)
        .bind(visibility.as_i16())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_err)?
        .map(|r| r.get("author_user_id"))
        .ok_or(CommunityError::PostNotFound)?;

        // 全量重建载荷（PATCH 语义）
        sqlx::query("DELETE FROM post_tags WHERE post_id = $1")
            .bind(post_id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        sqlx::query("DELETE FROM post_media WHERE post_id = $1")
            .bind(post_id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        sqlx::query("DELETE FROM post_mentions WHERE post_id = $1")
            .bind(post_id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;

        upsert_post_tags(&mut tx, post_id, tags).await?;
        insert_carrier_media(&mut tx, Some(post_id), None, media).await?;
        insert_post_mentions(&mut tx, post_id, mention_user_ids).await?;

        tx.commit().await.map_err(storage_err)?;
        load_detail(&self.pool, author, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)
    }

    async fn detail(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<Option<PostDetail>, CommunityError> {
        load_detail(&self.pool, viewer, post_id).await
    }

    async fn visible_post(
        &self,
        viewer: Uuid,
        post_id: Uuid,
    ) -> Result<Option<Post>, CommunityError> {
        let row = sqlx::query(&format!(
            "SELECT p.* FROM posts p WHERE p.id = $2 AND {VISIBILITY_SQL}"
        ))
        .bind(viewer)
        .bind(post_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(row.map(|r| map_post(&r)))
    }

    async fn find_raw(&self, post_id: Uuid) -> Result<Option<Post>, CommunityError> {
        let row = sqlx::query("SELECT * FROM posts WHERE id = $1")
            .bind(post_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(row.map(|r| map_post(&r)))
    }

    async fn list(&self, query: &PostQuery) -> Result<(Vec<PostView>, bool), CommunityError> {
        // 参数约定：$1=viewer（谓词+标志） $2=cursor $3=author $4=tag
        // $5=scope(Following?) $6=limit+1
        let sql = format!(
            "SELECT {POST_VIEW_COLS}{POST_VIEW_FROM} \
             WHERE {VISIBILITY_SQL} \
             AND ($2::uuid IS NULL OR p.id < $2) \
             AND ($3::uuid IS NULL OR p.author_user_id = $3) \
             AND ($4::text IS NULL OR EXISTS ( \
                 SELECT 1 FROM post_tags pt JOIN tags tg ON tg.id = pt.tag_id \
                 WHERE pt.post_id = p.id AND tg.name = $4)) \
             AND ($5::bool = false OR EXISTS ( \
                 SELECT 1 FROM user_follows f2 \
                 WHERE f2.follower_user_id = $1 AND f2.followee_user_id = p.author_user_id)) \
             ORDER BY p.id DESC LIMIT $6"
        );
        let rows = sqlx::query(&sql)
            .bind(query.viewer)
            .bind(query.cursor)
            .bind(query.author)
            .bind(query.tag.clone())
            .bind(query.scope == FeedScope::Following)
            .bind(query.limit + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;

        let has_more = rows.len() > query.limit as usize;
        let items: Vec<PostView> = rows
            .iter()
            .take(query.limit as usize)
            .map(map_post_view)
            .collect();
        Ok((items, has_more))
    }

    async fn set_status(&self, post_id: Uuid, status: i16) -> Result<(), CommunityError> {
        let result = sqlx::query("UPDATE posts SET status = $2 WHERE id = $1")
            .bind(post_id)
            .bind(status)
            .execute(&self.pool)
            .await
            .map_err(storage_err)?;
        if result.rows_affected() == 0 {
            return Err(CommunityError::PostNotFound);
        }
        Ok(())
    }

    /// users purge 的 CASCADE 绕过计数事务 → cron 事后对齐真实行数。
    async fn recompute_counters(&self) -> Result<(), CommunityError> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        sqlx::query(
            "UPDATE posts p SET \
             reply_count = (SELECT count(*) FROM post_replies r WHERE r.post_id = p.id AND r.status = 0), \
             like_count = (SELECT count(*) FROM post_likes pl WHERE pl.post_id = p.id), \
             favorite_count = (SELECT count(*) FROM post_favorites pf WHERE pf.post_id = p.id)",
        )
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "UPDATE post_replies r SET \
             like_count = (SELECT count(*) FROM reply_likes rl WHERE rl.reply_id = r.id)",
        )
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(())
    }
}
