//! Rovortex 远程配置 —— 面向客户端下发的运行期参数（框架无关领域 crate）。
//!
//! 与 common::AppSettings 的分工：AppSettings 是服务端内部参数（job 开关等），
//! 本 crate 的数据经公开 GET /api/config 下发给各端。admin 增删改即生效：
//! 写库（同事务 revision+1）→ 更新内存快照 → broadcast 推新 revision，
//! SSE 订阅者收到 revision 后回拉 GET——推送只是加速器，拉取是事实源。
//!
//! 依赖方向：`gateway_api → remote_config`；持久化由 storage_pg 实现
//! [`RemoteConfigStore`]。

pub mod service;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

pub use service::{ConfigSnapshot, RemoteConfigService};

/// 值类型：决定写入校验与客户端解析方式；值统一以字符串存储/下发。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigValueType {
    String,
    Int,
    Bool,
    Json,
}

impl ConfigValueType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Json => "json",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "string" => Some(Self::String),
            "int" => Some(Self::Int),
            "bool" => Some(Self::Bool),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// 一条远程配置（admin 列表与快照视图）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RemoteConfig {
    pub key: String,
    pub value: String,
    pub value_type: ConfigValueType,
    pub platform: String,
    pub group_name: String,
    pub description: String,
    pub enabled: bool,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
}

/// admin 写入载荷（key 唯一，POST 建 / PUT 改由路由区分）。
#[derive(Debug, Clone)]
pub struct NewRemoteConfig {
    pub key: String,
    pub value: String,
    pub value_type: ConfigValueType,
    pub platform: String,
    pub group_name: String,
    pub description: String,
    pub enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteConfigError {
    /// 参数校验失败（key / 值类型 / 平台 / 长度）——路由层映射 400。
    #[error("{0}")]
    Validation(String),
    /// 存储层故障——路由层映射 500。
    #[error("remote config storage error: {0}")]
    Storage(String),
}

/// 平台白名单：一个 key 只有一行一值，platform 是"谁能看见"的过滤维度
/// （不是"按平台给不同值"——不同端要不同值时拆 key，如 crash.breadcrumbs.android）。
pub const PLATFORMS: &[&str] = &["all", "android", "web", "admin", "ios"];

/// 条目总数上限：防 admin 拉取体与下发表无限膨胀。
pub const MAX_ITEMS: usize = 200;

/// 单值长度上限（字节）。
pub const MAX_VALUE_LEN: usize = 4096;

/// 持久化契约（storage_pg 实现）。
#[async_trait]
pub trait RemoteConfigStore: Send + Sync {
    /// 启动回填：全量条目 + 当前 revision。
    async fn load_all(&self) -> Result<(Vec<RemoteConfig>, i64), RemoteConfigError>;

    /// 插入或更新；同事务 revision+1，返回新 revision。
    async fn upsert(
        &self,
        item: &NewRemoteConfig,
        updated_by: &str,
    ) -> Result<i64, RemoteConfigError>;

    /// 删除；条目存在 → 同事务 revision+1 返回 Some(新 revision)；
    /// 不存在 → None（不 bump revision）。
    async fn delete(&self, key: &str) -> Result<Option<i64>, RemoteConfigError>;
}

/// 校验并归一写入载荷：trim / 小写化 / 字符集与长度 / 按类型解析值。
pub fn validate(new: &NewRemoteConfig) -> Result<NewRemoteConfig, RemoteConfigError> {
    let key = new.key.trim().to_lowercase();
    if key.is_empty() || key.len() > 128 {
        return Err(RemoteConfigError::Validation(
            "key must be 1..=128 chars".into(),
        ));
    }
    if !valid_key_chars(&key) {
        return Err(RemoteConfigError::Validation(
            "key must match [a-z0-9_]+(\\.[a-z0-9_]+)*".into(),
        ));
    }

    if new.value.len() > MAX_VALUE_LEN {
        return Err(RemoteConfigError::Validation(format!(
            "value exceeds {MAX_VALUE_LEN} bytes"
        )));
    }
    match new.value_type {
        ConfigValueType::Int => {
            if new.value.parse::<i64>().is_err() {
                return Err(RemoteConfigError::Validation(
                    "value is not a valid int".into(),
                ));
            }
        }
        ConfigValueType::Bool => {
            if !matches!(new.value.as_str(), "true" | "false") {
                return Err(RemoteConfigError::Validation(
                    "bool value must be \"true\" or \"false\"".into(),
                ));
            }
        }
        ConfigValueType::Json => {
            if serde_json::from_str::<serde_json::Value>(&new.value).is_err() {
                return Err(RemoteConfigError::Validation(
                    "value is not valid json".into(),
                ));
            }
        }
        ConfigValueType::String => {}
    }

    let platform = new.platform.trim().to_lowercase();
    if !PLATFORMS.contains(&platform.as_str()) {
        return Err(RemoteConfigError::Validation(format!(
            "platform must be one of: {}",
            PLATFORMS.join(", ")
        )));
    }

    let group_name = new.group_name.trim().to_lowercase();
    if group_name.is_empty() || group_name.len() > 64 {
        return Err(RemoteConfigError::Validation(
            "group_name must be 1..=64 chars".into(),
        ));
    }
    if !valid_key_chars(&group_name) {
        return Err(RemoteConfigError::Validation(
            "group_name must match [a-z0-9_]+(\\.[a-z0-9_]+)*".into(),
        ));
    }

    let description = new.description.trim().to_string();
    if description.len() > 512 {
        return Err(RemoteConfigError::Validation(
            "description must be at most 512 chars".into(),
        ));
    }

    Ok(NewRemoteConfig {
        key,
        value: new.value.clone(),
        value_type: new.value_type,
        platform,
        group_name,
        description,
        enabled: new.enabled,
    })
}

/// 小写字母/数字/下划线段，段间用单点分隔；不允许空段、首尾点。
fn valid_key_chars(s: &str) -> bool {
    if s.starts_with('.') || s.ends_with('.') || s.contains("..") {
        return false;
    }
    s.split('.')
        .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
}
