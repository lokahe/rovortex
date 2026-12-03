-- 崩溃报告：rustkv 客户端遗言上报（POST /api/crash）。
-- 只追加；fingerprint（payload CRC32）唯一索引做服务端去重，
-- 同一崩溃现场重复上报直接 200 跳过。
CREATE TABLE crash_reports (
    id            UUID PRIMARY KEY,
    user_id       UUID REFERENCES users(id) ON DELETE SET NULL,
    fingerprint   TEXT NOT NULL,
    -- JSON 原文（crash_event / timeline / final_state / app 四段结构）
    payload       JSONB NOT NULL,
    -- 客户端从 app 段解析出的摘要列，供列表页免解 JSON
    app_name      TEXT NOT NULL DEFAULT '',
    app_version   TEXT NOT NULL DEFAULT '',
    client_ip     TEXT NOT NULL DEFAULT '',
    received_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 去重的关键：同指纹只存一份
CREATE UNIQUE INDEX idx_crash_reports_fingerprint ON crash_reports (fingerprint);
-- admin 列表页：按时间倒序翻页
CREATE INDEX idx_crash_reports_received_at ON crash_reports (received_at DESC);
