//! PostgreSQL 持久化实现：`rovortex-users` 的仓储契约落地版本。

pub mod audit;
pub mod community;
pub mod crash_reports;
pub mod db_browse;
pub mod email_verifications;
pub mod oauth_identities;
pub mod refresh_tokens;
pub mod remote_configs;
pub mod repository;
pub mod settings;

pub use audit::PgAuditRepository;
pub use community::PgCommunityStore;
pub use crash_reports::PgCrashReportRepository;
pub use db_browse::PgDbBrowser;
pub use email_verifications::PgEmailVerificationRepository;
pub use oauth_identities::PgOauthIdentityRepository;
pub use refresh_tokens::PgRefreshTokenRepository;
pub use remote_configs::PgRemoteConfigStore;
pub use repository::PgUserRepository;
pub use settings::PgSettingsStore;
