-- 远程配置：面向客户端下发的运行期参数（功能开关、阈值、策略）。
-- 与 app_settings 的分工：app_settings 是服务端内部参数（job.* 等），
-- 本表经公开 GET /api/config 下发给各端，admin 增删改即生效
-- （内存快照 + 同事务 revision+1 + SSE 广播）。
-- 不承接 secret / 连接串——那类留在 .env，由 /api/admin/config 管理。
CREATE TABLE remote_configs (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    value_type  TEXT NOT NULL DEFAULT 'string',  -- string|int|bool|json
    platform    TEXT NOT NULL DEFAULT 'all',     -- all|android|web|admin|ios
    group_name  TEXT NOT NULL DEFAULT 'general',
    description TEXT NOT NULL DEFAULT '',
    enabled     BOOLEAN NOT NULL DEFAULT true,
    updated_by  TEXT NOT NULL DEFAULT '',        -- 最后写入的 admin user id
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 全局单调版本号（单行表）：每次写操作同事务 +1 RETURNING。
-- 客户端只比 revision 决定是否拉取，不逐 key diff；
-- 304 协商与 SSE 推送都以它为基准。
CREATE TABLE remote_config_meta (
    id       INT PRIMARY KEY CHECK (id = 1),
    revision BIGINT NOT NULL DEFAULT 0
);
INSERT INTO remote_config_meta (id, revision) VALUES (1, 0);
