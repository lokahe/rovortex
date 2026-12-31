//! replies 仓储 PG 实现：单事务（reply 行 + media + mentions + 主帖计数+1）/
//! 同帖校验裸查询 / 软删减计数 / 帖内游标分页。

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;

use rovortex_community::domain::{CommunityError, NewReply, Reply, ReplyView};
use rovortex_community::repository::ReplyRepository;

use super::{
    REPLY_VIEW_SELECT, PgCommunityStore, insert_carrier_media, insert_reply_mentions,
    load_reply_view, map_reply, map_reply_view, storage_err,
};

#[async_trait]
impl ReplyRepository for PgCommunityStore {
    async fn insert(&self, new_reply: &NewReply) -> Result<ReplyView, CommunityError> {
        let reply_id = Uuid::now_v7();
        let mut tx = self.pool.begin().await.map_err(storage_err)?;

        // 主帖存在性（in_memory 同形：PostNotFound；service 已过可见性预检）
        let post_exists: Option<Uuid> =
            sqlx::query("SELECT id FROM posts WHERE id = $1")
                .bind(new_reply.post_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage_err)?
                .map(|r| r.get("id"));
        if post_exists.is_none() {
            return Err(CommunityError::PostNotFound);
        }

        sqlx::query(
            "INSERT INTO post_replies (id, post_id, author_user_id, reply_to_reply_id, content) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(reply_id)
        .bind(new_reply.post_id)
        .bind(new_reply.author_user_id)
        .bind(new_reply.reply_to_reply_id)
        .bind(&new_reply.content)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;

        insert_carrier_media(&mut tx, None, Some(reply_id), &new_reply.media).await?;
        insert_reply_mentions(&mut tx, reply_id, &new_reply.mention_user_ids).await?;

        sqlx::query("UPDATE posts SET reply_count = reply_count + 1 WHERE id = $1")
            .bind(new_reply.post_id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;

        tx.commit().await.map_err(storage_err)?;
        load_reply_view(&self.pool, new_reply.author_user_id, reply_id)
            .await?
            .ok_or(CommunityError::ReplyNotFound)
    }

    async fn find_by_id(&self, reply_id: Uuid) -> Result<Option<Reply>, CommunityError> {
        let row = sqlx::query("SELECT * FROM post_replies WHERE id = $1")
            .bind(reply_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(row.map(|r| map_reply(&r)))
    }

    /// 仅可见行可删（重复删 = ReplyNotFound）且同事务减主帖计数。
    async fn set_status(&self, reply_id: Uuid, status: i16) -> Result<(), CommunityError> {
        let result = sqlx::query(
            "WITH upd AS ( \
                 UPDATE post_replies SET status = $2 WHERE id = $1 AND status = 0 RETURNING post_id \
             ) \
             UPDATE posts SET reply_count = GREATEST(reply_count - 1, 0) \
             FROM upd WHERE posts.id = upd.post_id",
        )
        .bind(reply_id)
        .bind(status)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        if result.rows_affected() == 0 {
            return Err(CommunityError::ReplyNotFound);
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
        // $1=viewer（liked 标志） $2=post_id $3=cursor $4=limit+1
        let sql = format!(
            "{REPLY_VIEW_SELECT} \
             WHERE r.post_id = $2 AND r.status = 0 AND ($3::uuid IS NULL OR r.id < $3) \
             ORDER BY r.id DESC LIMIT $4"
        );
        let rows = sqlx::query(&sql)
            .bind(viewer)
            .bind(post_id)
            .bind(cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;

        let has_more = rows.len() > limit as usize;
        let items: Vec<ReplyView> = rows.iter().take(limit as usize).map(map_reply_view).collect();
        Ok((items, has_more))
    }
}
