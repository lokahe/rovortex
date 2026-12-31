//! 应用状态：依赖注入容器（组合根）。
//!
//! 职责：读配置 → 建立唯一一个连接池（含启动迁移）→ 组装依赖图。
//! 全项目只有这里知道具体实现（PgUserRepository / TokenSigner / ResendSender）。

use std::sync::Arc;

use infra_mail::ResendSender;
use rovortex_users::{AdminService, DbBrowser, TokenSigner, UserService, UserServiceConfig};
use sqlx::PgPool;
use storage_pg::{
    PgAuditRepository, PgCommunityStore, PgCrashReportRepository, PgDbBrowser,
    PgEmailVerificationRepository, PgOauthIdentityRepository, PgRefreshTokenRepository,
    PgRemoteConfigStore, PgSettingsStore, PgUserRepository,
};

use crate::rate_limit::InMemoryLoginGuard;

/// 运行配置：全部来自环境变量。
struct Config {
    dsn: String,
    jwt_secret: String,
    mail_from: String,
    /// Resend API key；缺省时邮件发送退化为日志输出（本地无外部依赖开发）。
    resend_api_key: Option<String>,
    /// GitHub OAuth App 凭据；两者都配置时才启用 GitHub 登录路由。
    oauth_github: Option<(String, String)>,
    /// Google OAuth Client 凭据；两者都配置时才启用 Google 登录路由。
    oauth_google: Option<(String, String)>,
    /// Microsoft OAuth Client 凭据；两者都配置时才启用 Microsoft 登录路由。
    oauth_microsoft: Option<(String, String)>,
    /// Discord OAuth App 凭据；两者都配置时才启用 Discord 登录路由。
    oauth_discord: Option<(String, String)>,
    /// 验证邮件里确认链接的前缀。
    verify_url_base: String,
    /// 逗号分隔的管理员邮箱名单；启动时对已有账号提升 is_admin。
    admin_emails: Vec<String>,
    /// 业务时序参数（refresh TTL / 验证链接 TTL / 注销冷静期 / 密码长度）。
    users: UserServiceConfig,
}

impl Config {
    /// 系统边界校验：缺关键配置时快速失败（fail fast）。
    fn from_env() -> Self {
        Self {
            dsn: std::env::var("ROVORTEX_DB_URL")
                .unwrap_or_else(|_| "postgres://localhost:5432/rovortex".to_string()),
            // issue #17：缺失/空白/占位/过短密钥在 config 层校验，弱密钥拒绝启动。
            jwt_secret: crate::config::jwt_secret_from_env(),
            mail_from: std::env::var("ROVORTEX_MAIL_FROM")
                .unwrap_or_else(|_| "onboarding@resend.dev".to_string()),
            // compose 的 ${VAR:-} 会注入空串：空 key 视同未配置，走日志降级。
            resend_api_key: std::env::var("RESEND_API_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            oauth_github: match (
                std::env::var("OAUTH_GITHUB_CLIENT_ID")
                    .ok()
                    .filter(|s| !s.is_empty()),
                std::env::var("OAUTH_GITHUB_CLIENT_SECRET")
                    .ok()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(secret)) => Some((id, secret)),
                _ => None,
            },
            oauth_google: match (
                std::env::var("OAUTH_GOOGLE_CLIENT_ID")
                    .ok()
                    .filter(|s| !s.is_empty()),
                std::env::var("OAUTH_GOOGLE_CLIENT_SECRET")
                    .ok()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(secret)) => Some((id, secret)),
                _ => None,
            },
            oauth_microsoft: match (
                std::env::var("OAUTH_MICROSOFT_CLIENT_ID")
                    .ok()
                    .filter(|s| !s.is_empty()),
                std::env::var("OAUTH_MICROSOFT_CLIENT_SECRET")
                    .ok()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(secret)) => Some((id, secret)),
                _ => None,
            },
            oauth_discord: match (
                std::env::var("OAUTH_DISCORD_CLIENT_ID")
                    .ok()
                    .filter(|s| !s.is_empty()),
                std::env::var("OAUTH_DISCORD_CLIENT_SECRET")
                    .ok()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(secret)) => Some((id, secret)),
                _ => None,
            },
            verify_url_base: std::env::var("ROVORTEX_VERIFY_URL_BASE")
                .unwrap_or_else(|_| "http://localhost:8080".to_string()),
            admin_emails: std::env::var("ROVORTEX_ADMIN_EMAILS")
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            users: crate::config::users_service_config(),
        }
    }
}

/// 通过 `State<AppState>` 提取器在各 handler 间共享。
#[derive(Clone)]
pub struct AppState {
    pub users: Arc<UserService>,
    /// 管理业务（列表/详情聚合/封禁/统计/首个 admin 提升）。
    pub admin: Arc<AdminService>,
    pub tokens: Arc<TokenSigner>,
    /// 进程内 HTTP 指标（/metrics 暴露）。
    pub metrics: Arc<crate::metrics::Metrics>,
    /// 进程内日志环形缓冲（admin 日志页：历史 + SSE 实时流）。
    pub log_buffer: crate::log_buffer::LogBuffer,
    /// GitHub OAuth 凭据；None = 未配置，路由返回 404。
    pub oauth_github: Option<crate::routes::oauth::GithubOAuthConfig>,
    /// Google OAuth Client 凭据；None = 未配置，路由返回 404。
    pub oauth_google: Option<crate::routes::oauth::GoogleOAuthConfig>,
    /// Microsoft OAuth Client 凭据；None = 未配置，路由返回 404。
    pub oauth_microsoft: Option<crate::routes::oauth::MicrosoftOAuthConfig>,
    /// Discord OAuth App 凭据；None = 未配置，路由返回 404。
    pub oauth_discord: Option<crate::routes::oauth::DiscordOAuthConfig>,
    /// 管理端数据库浏览（只读旁路的业务层抽象，不再暴露裸连接池）。
    pub db_browser: Arc<dyn DbBrowser>,
    /// 审计日志仓储（admin db 增删改的证据链写入点）。
    pub audit: Arc<dyn rovortex_common::AuditRepository>,
    /// 发信频率限制（magic link / 找回密码 / 注销恢复共用一个实例）。
    pub mail_limiter: Arc<crate::mail_rate_limit::MailRateLimiter>,
    /// 运行期键值设置（任务开关/参数；内存缓存 + PG 持久化）。
    pub settings: Arc<rovortex_common::AppSettings>,
    /// 定时任务句柄（管理端点读写状态；spawn_all 启动循环）。
    pub jobs: Arc<Vec<Arc<crate::jobs::JobHandle>>>,
    /// 注册验证码确认尝试限流（6 位码爆破防线）。
    pub confirm_code_limiter: Arc<crate::routes::signup::ConfirmCodeLimiter>,
    /// 崩溃报告仓储（POST /api/crash 接收 rustkv 遗言上报）。
    pub crash_reports: Arc<dyn rovortex_monitor::CrashReportRepository>,
    /// 崩溃上报限流（每 IP 防崩溃风暴打爆库）。
    pub crash_limiter: Arc<crate::routes::crash::CrashRateLimiter>,
    /// 远程配置服务（内存快照 + revision 广播；storage_pg 持久化）。
    pub remote_config: Arc<rovortex_remote_config::RemoteConfigService>,
    /// 公开 SSE 每 IP 并发上限。
    pub config_sse_limiter: Arc<crate::routes::public_config::SseConcurrencyLimiter>,
    /// App 深链 scheme（EMAIL_APP_LINK_SCHEME，如 "rovortex"）；None/空 = /link 中转页不跳转。
    pub app_link_scheme: Option<String>,
    /// App 包名（EMAIL_APP_LINK_PACKAGE）；配置后中转页按钮走 intent:// 唤起。
    pub app_link_package: Option<String>,
    /// 社区业务（帖子/回帖/互动/社交；storage_pg 持久化）。
    pub community: Arc<rovortex_community::CommunityService>,
    /// 就绪探针用：DB 连接池。None = 测试构造（/ready 报 not ready）。
    pub db_pool: Option<PgPool>,
}

impl AppState {
    /// 测试专用：守卫中间件单测用（真 TokenSigner + stub 用户服务，
    /// 不连 DB、不读环境变量）。正常路径一律走 [`AppState::with_log_buffer`]。
    #[cfg(test)]
    pub fn for_guard_test(tokens: rovortex_users::TokenSigner, users: Arc<UserService>) -> Self {
        use test_support::*;

        Self {
            users,
            admin: Arc::new(AdminService::new(
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
            )),
            tokens: Arc::new(tokens),
            metrics: Arc::new(crate::metrics::Metrics::new()),
            log_buffer: crate::log_buffer::LogBuffer::new(16),
            oauth_github: None,
            oauth_google: None,
            oauth_microsoft: None,
            oauth_discord: None,
            db_browser: Arc::new(NullRepo),
            audit: Arc::new(NullRepo),
            mail_limiter: Arc::new(crate::mail_rate_limit::MailRateLimiter::with_config(
                crate::config::mail_rate_limit_config(),
            )),
            settings: Arc::new(rovortex_common::AppSettings::in_memory_for_test()),
            jobs: Arc::new(Vec::new()),
            confirm_code_limiter: Arc::new(crate::routes::signup::ConfirmCodeLimiter::new()),
            crash_reports: Arc::new(NullCrashRepo),
            crash_limiter: crate::routes::crash::default_crash_limiter(),
            remote_config: Arc::new(rovortex_remote_config::RemoteConfigService::in_memory_for_test()),
            config_sse_limiter: Arc::new(crate::routes::public_config::SseConcurrencyLimiter::new(5)),
            app_link_scheme: None,
            app_link_package: None,
            community: Arc::new(rovortex_community::CommunityService::for_test()),
            db_pool: None,
        }
    }

    /// 测试专用（不触达 users 业务）：/ready 探针单测用——db_pool=None 断言 503。
    #[cfg(test)]
    pub fn for_guard_test_stub_users() -> Self {
        use test_support::*;

        Self {
            users: Arc::new(UserService::new(
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                "http://localhost:8080".to_string(),
            )),
            admin: Arc::new(AdminService::new(
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
                Arc::new(NullRepo),
            )),
            tokens: Arc::new(rovortex_users::TokenSigner::new(
                "test-secret-key-at-least-32-chars-long!!",
            )),
            metrics: Arc::new(crate::metrics::Metrics::new()),
            log_buffer: crate::log_buffer::LogBuffer::new(16),
            oauth_github: None,
            oauth_google: None,
            oauth_microsoft: None,
            oauth_discord: None,
            db_browser: Arc::new(NullRepo),
            audit: Arc::new(NullRepo),
            mail_limiter: Arc::new(crate::mail_rate_limit::MailRateLimiter::with_config(
                crate::config::mail_rate_limit_config(),
            )),
            settings: Arc::new(rovortex_common::AppSettings::in_memory_for_test()),
            jobs: Arc::new(Vec::new()),
            confirm_code_limiter: Arc::new(crate::routes::signup::ConfirmCodeLimiter::new()),
            crash_reports: Arc::new(NullCrashRepo),
            crash_limiter: crate::routes::crash::default_crash_limiter(),
            remote_config: Arc::new(rovortex_remote_config::RemoteConfigService::in_memory_for_test()),
            config_sse_limiter: Arc::new(crate::routes::public_config::SseConcurrencyLimiter::new(5)),
            app_link_scheme: None,
            app_link_package: None,
            community: Arc::new(rovortex_community::CommunityService::for_test()),
            db_pool: None,
        }
    }

    /// `log_buffer` 由 main.rs 先构造（要装进 tracing subscriber）再传入，
    /// 保证 admin 日志页与 BufferLayer 写的是同一个实例。
    pub async fn with_log_buffer(log_buffer: crate::log_buffer::LogBuffer) -> Self {
        let config = Config::from_env();
        let pool = prepare_pool(&config.dsn).await;

        let repo = Arc::new(PgUserRepository::from_pool(pool.clone()));
        let refresh_repo = Arc::new(PgRefreshTokenRepository::from_pool(pool.clone()));
        let email_verif_repo = Arc::new(PgEmailVerificationRepository::from_pool(pool.clone()));
        let audit_repo = Arc::new(PgAuditRepository::from_pool(pool.clone()));
        let identity_repo = Arc::new(PgOauthIdentityRepository::from_pool(pool.clone()));

        // 邮件发送：有 RESEND_API_KEY 用 Resend；没有则退化为日志（本地开发）。
        let mail: Arc<dyn rovortex_common::MailSender> = match &config.resend_api_key {
            Some(key) => Arc::new(ResendSender::new(key, &config.mail_from)),
            None => Arc::new(LogMailSender),
        };

        let users_service = Arc::new(UserService::with_config(
            repo.clone(),
            refresh_repo.clone(),
            email_verif_repo,
            mail,
            Arc::new(InMemoryLoginGuard::with_config(
                crate::config::login_guard_config(),
            )),
            audit_repo.clone(),
            identity_repo.clone(),
            config.verify_url_base,
            config.users.clone(),
        ));

        let admin_service = Arc::new(AdminService::new(
            repo,
            refresh_repo,
            audit_repo.clone(),
            identity_repo,
        ));

        // 首个 admin 的唯一入口：启动时按邮箱名单提升（幂等，账号不存在则下次启动再试）。
        if !config.admin_emails.is_empty() {
            if let Err(e) = admin_service.promote_admins(&config.admin_emails).await {
                tracing::warn!("admin promotion failed: {e}");
            }
        }

        // 运行期设置：load_all 回填缓存（迁移 0012 建表）。
        let settings = match rovortex_common::AppSettings::load(Arc::new(
            PgSettingsStore::from_pool(pool.clone()),
        ))
        .await
        {
            Ok(s) => Arc::new(s),
            Err(e) => panic!("failed to load app settings: {e}"),
        };

        // 定时任务：注册句柄 + 启动循环（开关/interval 从 settings 加载）。
        let community = {
            // 同一个连接池实现全部社区契约（含 @ 用户名解析）
            let store = Arc::new(PgCommunityStore::from_pool(pool.clone()));
            Arc::new(rovortex_community::CommunityService::new(
                store.clone(),
                store.clone(),
                store.clone(),
                store.clone(),
                store.clone(),
                store,
                crate::config::community_config(),
            ))
        };
        let jobs = Arc::new(crate::jobs::spawn_all(crate::jobs::JobCtx {
            users: users_service.clone(),
            settings: settings.clone(),
            audit: audit_repo.clone(),
            community: community.clone(),
        }));

        // 远程配置：load_all 回填快照（迁移 0014 建表；SSE 广播只推 revision）。
        let remote_config = match rovortex_remote_config::RemoteConfigService::load(Arc::new(
            PgRemoteConfigStore::from_pool(pool.clone()),
        ))
        .await
        {
            Ok(s) => Arc::new(s),
            Err(e) => panic!("failed to load remote configs: {e}"),
        };

        Self {
            users: users_service,
            admin: admin_service,
            tokens: Arc::new(TokenSigner::new(&config.jwt_secret)),
            metrics: Arc::new(crate::metrics::Metrics::new()),
            log_buffer,
            oauth_github: config.oauth_github.map(|(client_id, client_secret)| {
                crate::routes::oauth::GithubOAuthConfig {
                    client_id,
                    client_secret,
                }
            }),
            oauth_google: config.oauth_google.map(|(client_id, client_secret)| {
                crate::routes::oauth::GoogleOAuthConfig {
                    client_id,
                    client_secret,
                }
            }),
            oauth_microsoft: config.oauth_microsoft.map(|(client_id, client_secret)| {
                crate::routes::oauth::MicrosoftOAuthConfig {
                    client_id,
                    client_secret,
                }
            }),
            oauth_discord: config.oauth_discord.map(|(client_id, client_secret)| {
                crate::routes::oauth::DiscordOAuthConfig {
                    client_id,
                    client_secret,
                }
            }),
            db_browser: Arc::new(PgDbBrowser::from_pool(pool.clone())),
            audit: audit_repo.clone(),
            mail_limiter: Arc::new(crate::mail_rate_limit::MailRateLimiter::with_config(
                crate::config::mail_rate_limit_config(),
            )),
            settings,
            jobs,
            confirm_code_limiter: Arc::new(crate::routes::signup::ConfirmCodeLimiter::new()),
            crash_reports: Arc::new(PgCrashReportRepository::from_pool(pool.clone())),
            crash_limiter: crate::routes::crash::default_crash_limiter(),
            remote_config,
            config_sse_limiter: Arc::new(crate::routes::public_config::SseConcurrencyLimiter::new(5)),
            app_link_scheme: config.users.email_channels.app_link_scheme.clone(),
            app_link_package: config.users.email_channels.app_link_package.clone(),
            community,
            db_pool: Some(pool.clone()),
        }
    }
}

/// 无 API key 时的降级实现：把邮件内容打到日志，方便本地开发看验证链接。
struct LogMailSender;

#[async_trait::async_trait]
impl rovortex_common::MailSender for LogMailSender {
    async fn send(
        &self,
        to: &str,
        subject: &str,
        html: &str,
    ) -> Result<(), rovortex_common::MailError> {
        tracing::warn!(
            to,
            subject,
            "MAIL NOT SENT (no RESEND_API_KEY); body: {}",
            html
        );
        Ok(())
    }
}

/// 建立全应用唯一的连接池，并在其上执行迁移（已执行的自动跳过）。
async fn prepare_pool(dsn: &str) -> PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect(dsn)
        .await
        .expect("failed to connect to PostgreSQL");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("failed to run database migrations");
    pool
}

impl Default for AppState {
    fn default() -> Self {
        // Default 只能在同步上下文构造；正常路径走 main 里的 async new()。
        panic!("use AppState::new().await in async context")
    }
}

/// [`AppState::for_guard_test`] 的空实现桩：守卫单测不触达这些仓储，
/// 全部 unimplemented!（误触达即测试失败，fail loudly）。
#[cfg(test)]
pub(crate) mod test_support {
    use async_trait::async_trait;
    use rovortex_common::{AuditError, AuditRepository, LoginGuard, LoginGuardError, MailError, MailSender, NewAuditLog};
    use rovortex_users::{
        DbBrowseError, DbBrowser, EmailVerificationRepository, ExternalIdentity,
        NewEmailVerification, NewExternalIdentity,
        NewRefreshToken, OauthIdentityRepository, ProfilePatch, RefreshTokenRepository, SessionView,
        User, UserError, VerificationPurpose,
    };
    use uuid::Uuid;

    /// 单一空壳：实现全部守卫测试外围 trait（仅 append 有真实 no-op 行为，
    /// 其余 unimplemented!）。
    pub struct NullRepo;

    #[async_trait]
    impl rovortex_users::UserRepository for NullRepo {
        async fn create(&self, _: rovortex_users::NewUser) -> Result<User, UserError> {
            unimplemented!()
        }
        async fn find_by_username(&self, _: &str) -> Result<Option<User>, UserError> {
            unimplemented!()
        }
        async fn find_by_email(&self, _: &str) -> Result<Option<User>, UserError> {
            unimplemented!()
        }
        async fn find_by_login(&self, _: &str) -> Result<Option<User>, UserError> {
            unimplemented!()
        }
        async fn find_by_id(&self, _: Uuid) -> Result<Option<User>, UserError> {
            unimplemented!()
        }
        async fn update_password_hash(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn mark_email_verified(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_email(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_username(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_profile(&self, _: Uuid, _: &ProfilePatch) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn is_admin(&self, _: Uuid) -> Result<bool, UserError> {
            unimplemented!()
        }
        async fn list_users(
            &self,
            _: Option<&str>,
            _: i64,
            _: i64,
        ) -> Result<Vec<User>, UserError> {
            unimplemented!()
        }
        async fn count_users(&self, _: Option<&str>) -> Result<i64, UserError> {
            unimplemented!()
        }
        async fn set_status(&self, _: Uuid, _: i16) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn soft_delete(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn restore(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn promote_admin(&self, _: Uuid) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn count_audit_by_action(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<Vec<(String, i64)>, UserError> {
            unimplemented!()
        }
        async fn purge_deleted_before(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, UserError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl RefreshTokenRepository for NullRepo {
        async fn insert(&self, _: NewRefreshToken) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn find_active_by_hash(&self, _: &str) -> Result<Option<(Uuid, String)>, UserError> {
            unimplemented!()
        }
        async fn consume_and_rotate(
            &self,
            _: &str,
            _: NewRefreshToken,
        ) -> Result<Option<rovortex_users::ConsumedSession>, UserError> {
            unimplemented!()
        }
        async fn revoke_by_hash(&self, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn revoke_all_for_user(&self, _: Uuid) -> Result<u64, UserError> {
            unimplemented!()
        }
        async fn list_active_for_user(&self, _: Uuid) -> Result<Vec<SessionView>, UserError> {
            unimplemented!()
        }
        async fn revoke_by_id(&self, _: Uuid, _: Uuid) -> Result<bool, UserError> {
            unimplemented!()
        }
        async fn purge_expired_before(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, UserError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl EmailVerificationRepository for NullRepo {
        async fn insert(&self, _: NewEmailVerification) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn consume_by_hash(
            &self,
            _: &str,
        ) -> Result<Option<(String, VerificationPurpose, Option<Uuid>)>, UserError> {
            unimplemented!()
        }
        async fn purge_stale_before(
            &self,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, UserError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl AuditRepository for NullRepo {
        async fn append(&self, _: NewAuditLog) -> Result<(), AuditError> {
            Ok(())
        }
        async fn list_for_user(
            &self,
            _: Uuid,
            _: i64,
        ) -> Result<Vec<rovortex_common::AuditEntry>, AuditError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl OauthIdentityRepository for NullRepo {
        async fn find_by_external(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<ExternalIdentity>, UserError> {
            unimplemented!()
        }
        async fn create_for_user(
            &self,
            _: NewExternalIdentity,
        ) -> Result<ExternalIdentity, UserError> {
            unimplemented!()
        }
        async fn list_for_user(&self, _: Uuid) -> Result<Vec<ExternalIdentity>, UserError> {
            unimplemented!()
        }
        async fn remove(&self, _: Uuid, _: &str) -> Result<(), UserError> {
            unimplemented!()
        }
        async fn update_raw_profile(
            &self,
            _: Uuid,
            _: &str,
            _: Option<serde_json::Value>,
        ) -> Result<(), UserError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl MailSender for NullRepo {
        async fn send(&self, _: &str, _: &str, _: &str) -> Result<(), MailError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl LoginGuard for NullRepo {
        async fn check(&self, _: &str) -> Result<(), LoginGuardError> {
            unimplemented!()
        }
        async fn record_failure(&self, _: &str) {}
        async fn record_success(&self, _: &str) {}
    }

    #[async_trait]
    impl DbBrowser for NullRepo {
        async fn list_tables(&self) -> Result<Vec<rovortex_users::TableSummary>, DbBrowseError> {
            unimplemented!()
        }
        async fn describe(&self, _: &str) -> Result<Vec<rovortex_users::ColumnInfo>, DbBrowseError> {
            unimplemented!()
        }
        async fn browse_rows(
            &self,
            _: &rovortex_users::BrowseParams,
        ) -> Result<Vec<serde_json::Value>, DbBrowseError> {
            unimplemented!()
        }
        async fn count_rows(&self, _: &str, _: &str) -> Result<i64, DbBrowseError> {
            unimplemented!()
        }
        async fn insert_row(
            &self,
            _: &str,
            _: rovortex_users::RowWrite<'_>,
        ) -> Result<Uuid, DbBrowseError> {
            unimplemented!()
        }
        async fn update_row(
            &self,
            _: &str,
            _: Uuid,
            _: rovortex_users::RowWrite<'_>,
        ) -> Result<u64, DbBrowseError> {
            unimplemented!()
        }
        async fn delete_row(
            &self,
            _: &str,
            _: Uuid,
            _: rovortex_users::RowWrite<'_>,
        ) -> Result<u64, DbBrowseError> {
            unimplemented!()
        }
    }

    /// 崩溃报告仓储桩：守卫单测不触达 /api/crash（误触达 insert 即失败）。
    pub struct NullCrashRepo;

    #[async_trait]
    impl rovortex_monitor::CrashReportRepository for NullCrashRepo {
        async fn insert(
            &self,
            _: &rovortex_monitor::NewCrashReport,
        ) -> Result<bool, String> {
            unimplemented!()
        }
        async fn list(
            &self,
            _: i64,
            _: i64,
        ) -> Result<Vec<rovortex_monitor::CrashReportSummary>, String> {
            unimplemented!()
        }
        async fn get_payload(&self, _: Uuid) -> Result<Option<serde_json::Value>, String> {
            unimplemented!()
        }
        async fn count(&self) -> Result<i64, String> {
            unimplemented!()
        }
    }
}
