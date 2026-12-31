//! 回帖用例：发布 / 列表 / 软删（reply_to 同帖校验在此）。

use uuid::Uuid;

use crate::domain::{CommunityError, NewReply, NewReplyInput, ReplyStatus, ReplyView};

use super::CommunityService;

impl CommunityService {
    /// 发布回帖。主帖必须可见且未删；reply_to 必须属于同一主帖
    /// （FK 只能保证目标存在，同帖约束在服务层）。
    pub async fn create_reply(
        &self,
        author: Uuid,
        post_id: Uuid,
        input: NewReplyInput,
    ) -> Result<ReplyView, CommunityError> {
        // 主帖可见性检查（不可见 = 与不存在同形，不泄露存在性）
        self.posts
            .visible_post(author, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;

        if let Some(target_id) = input.reply_to_reply_id {
            let target = self
                .replies
                .find_by_id(target_id)
                .await?
                .ok_or(CommunityError::ReplyTargetMismatch)?;
            if target.post_id != post_id {
                return Err(CommunityError::ReplyTargetMismatch);
            }
            // 允许回复已软删的回帖：链条继续，@目标渲染"已删除"
        }

        super::validate_reply_payload(&input.content, &input.media)?;
        self.reply_limiter
            .check(&author.to_string())
            .map_err(CommunityError::RateLimited)?;

        let mention_ids = self.resolve_mentions(&input.content).await?;
        self.replies
            .insert(&NewReply {
                post_id,
                author_user_id: author,
                reply_to_reply_id: input.reply_to_reply_id,
                content: input.content,
                media: input.media,
                mention_user_ids: mention_ids,
            })
            .await
    }

    /// 帖内回帖列表（先过主帖可见性，再取扁平分页）。
    pub async fn list_replies(
        &self,
        viewer: Uuid,
        post_id: Uuid,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<ReplyView>, bool), CommunityError> {
        self.posts
            .visible_post(viewer, post_id)
            .await?
            .ok_or(CommunityError::PostNotFound)?;
        self.replies
            .list_by_post(viewer, post_id, cursor, limit.clamp(1, 100))
            .await
    }

    /// 软删：作者→AuthorDeleted，管理员→AdminRemoved；否则 403。
    pub async fn delete_reply(
        &self,
        actor: Uuid,
        reply_id: Uuid,
        is_admin: bool,
    ) -> Result<(), CommunityError> {
        let reply = self
            .replies
            .find_by_id(reply_id)
            .await?
            .ok_or(CommunityError::ReplyNotFound)?;
        let status = if reply.author_user_id == actor {
            ReplyStatus::AuthorDeleted
        } else if is_admin {
            ReplyStatus::AdminRemoved
        } else {
            return Err(CommunityError::NotAuthor);
        };
        self.replies.set_status(reply_id, status.as_i16()).await
    }
}
