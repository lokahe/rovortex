//! Refresh token 仓储抽象。
//!
//! 安全约定：**领域层只接受/返回 token 的 SHA-256 哈希**，明文 token
//! 只在签发瞬间存在于内存，仓储与数据库永远不接触明文。
//!
//! 轮换事务（[`RefreshTokenRepository::consume_and_rotate`]）完全内聚在
//! 仓储实现里：条件 UPDATE 原子消费 + 同事务查用户 + 同事务插新 token。
//! 仓储实现需要读 users 表（跨表事务是轮换原子性的前提），这是
//! 仓储层内部的实现自由，不破坏"业务层不接触 SQL"的分层。

use async_trait::async_trait;
use uuid::Uuid;

use crate::domain::UserError;

#[derive(Debug, Clone)]
pub struct NewRefreshToken {
    pub id: Uuid,
    pub user_id: Uuid,
    pub token_hash: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// 设备标签（客户端自报或 UA 解析结果），仅用于"人认设备"。
    pub device_label: Option<String>,
    /// UA 解析结果（如 "Chrome 130 · Windows"），不存原始 UA 串。
    pub ua: Option<String>,
    /// 粗粒度 IP（前两段），完整 IP 不落库。
    pub ip: Option<String>,
    /// 明文 token：仅在业务层与仓储之间的传参瞬间存在，仓储不落库不记日志。
    /// `Default`/手写构造必须保证此字段被正确填充——否则轮换会发出空 token。
    pub raw: String,
}

/// 会话列表条目（/me/sessions）。
#[derive(Debug, Clone)]
pub struct SessionView {
    pub id: Uuid,
    pub device_label: Option<String>,
    pub ua: Option<String>,
    pub ip: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// 同一事务内的轮换结果：消费到的用户 + 新 token 明文（仅在返回瞬间存在）。
#[derive(Debug, Clone)]
pub struct ConsumedSession {
    pub user: crate::domain::User,
    pub new_refresh_token: String,
    pub refresh_expires_at: chrono::DateTime<chrono::Utc>,
}

#[async_trait]
pub trait RefreshTokenRepository: Send + Sync {
    /// 存入新 token（哈希）。
    async fn insert(&self, token: NewRefreshToken) -> Result<(), UserError>;

    /// 按哈希查找有效 token：存在且未吊销未过期则返回 (user_id, token_hash)。
    async fn find_active_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<(Uuid, String)>, UserError>;

    /// 原子消费旧 token 并在同一事务内完成轮换签发（issue #14）。
    ///
    /// 实现要求（单事务，任一步失败整体回滚、旧 token 保持未消费）：
    /// 1. 条件 UPDATE（`WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()`
    ///    `RETURNING user_id`）——判定即消费，行锁串行化并发，0 行 = 被抢先/无效；
    /// 2. 同事务查用户；用户不存在 → 回滚并返回 `Err(UserNotFound)`；
    /// 3. 同事务插入 `new_token`（user_id 以第 1 步 RETURNING 的为准——并发/陈旧
    ///    场景下与传入值可能不同，实现方负责覆盖）。
    ///
    /// `Ok(None)` 统一表示"不可消费"（不存在 / 已吊销 / 已过期 / 被并发抢先）。
    async fn consume_and_rotate(
        &self,
        token_hash: &str,
        new_token: NewRefreshToken,
    ) -> Result<Option<ConsumedSession>, UserError>;

    /// 吊销单个 token（登出）。
    async fn revoke_by_hash(&self, token_hash: &str) -> Result<(), UserError>;

    /// 吊销某用户全部有效 token（改密码 / 封禁）。
    async fn revoke_all_for_user(&self, user_id: Uuid) -> Result<u64, UserError>;

    /// 某用户的全部有效会话（未吊销且未过期），按创建时间倒序。
    async fn list_active_for_user(&self, user_id: Uuid) -> Result<Vec<SessionView>, UserError>;

    /// 吊销指定会话（校验归属）。返回是否确有此有效会话。
    async fn revoke_by_id(&self, user_id: Uuid, id: Uuid) -> Result<bool, UserError>;

    /// 硬删 expires_at 早于 cutoff 的 token（cron 清理），返回删除数。
    async fn purge_expired_before(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, UserError>;
}
