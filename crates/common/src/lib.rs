//! Rovortex 横切契约层 —— 各业务模块共享的仓储抽象与设施。
//!
//! 本 crate 刻意不依赖任何 Web 框架 / 数据库驱动，只包含跨模块的 port：
//!
//! - [`audit`]：审计日志（append-only 证据链，全平台通用）
//! - [`settings`]：运行期键值设置（内存缓存 + 写穿持久化）
//! - [`mail`]：邮件发送抽象（业务层只声明「要发信」）
//! - [`login_guard`]：登录限流抽象（防暴力破解）
//!
//! 依赖方向：业务模块（users / 未来 billing 等）→ common；
//! 基础设施（storage_pg / infra_mail）实现这里的 trait。
//! common 永远不依赖任何业务模块。

pub mod audit;
pub mod login_guard;
pub mod mail;
pub mod rate_limit;
pub mod settings;

pub use audit::{AuditAction, AuditEntry, AuditError, AuditRepository, NewAuditLog};
pub use login_guard::{LoginGuard, LoginGuardError, guard_key};
pub use mail::{MailError, MailSender};
pub use rate_limit::{RateLimiter, RateLimitConfig};
pub use settings::{AppSettings, SettingsError, SettingsStore};
