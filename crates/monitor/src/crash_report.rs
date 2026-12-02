//! 崩溃报告接收：rustkv 客户端遗言上报的领域层。
//!
//! 数据流：rustkv `build_report()` 产出的 JSON（crash_event/timeline/
//! final_state/app 四段）→ POST /api/crash → 指纹去重 → 落库。
//!
//! 指纹 = payload 原文 SHA-256 hex。服务端去重保证同一崩溃现场只存一份；
//! 客户端侧（rustkv HttpReporter）拿 200/409 都视为已上报，清遗言区。
//!
//! 归属：monitor 模块（客户端可观测性数据面）——崩溃报告与用户域无关，
//! user_id 只是可选关联字段。

use serde_json::Value;
use sha2::{Digest, Sha256};

/// 收到的崩溃报告（协议解耦：handler 从 JSON 解出摘要，本体原样存）。
#[derive(Debug, Clone)]
pub struct NewCrashReport {
    /// payload 原文 SHA-256 hex（64 字符）。
    pub fingerprint: String,
    /// 完整 JSON。
    pub payload: Value,
    /// app 段摘要（列表页免解 JSON）；空串表示客户端没带。
    pub app_name: String,
    pub app_version: String,
    /// 上报者关联的注册用户（可选；匿名崩溃为 None）。
    pub user_id: Option<uuid::Uuid>,
    pub client_ip: String,
}

/// 崩溃报告仓储（storage_pg 实现）。
#[async_trait::async_trait]
pub trait CrashReportRepository: Send + Sync {
    /// 插入报告。指纹冲突（重复上报）返回 Ok(false) 表示已存在、未写入。
    /// 写入失败吞掉并只记日志（崩溃接收路径不该因存储故障打 500 雪崩）。
    async fn insert(&self, report: &NewCrashReport) -> Result<bool, String>;

    /// admin 列表：按收到时间倒序分页。
    async fn list(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<CrashReportSummary>, String>;

    /// 取单份完整 JSON（admin 详情）。
    async fn get_payload(&self, id: uuid::Uuid) -> Result<Option<Value>, String>;

    async fn count(&self) -> Result<i64, String>;
}

/// admin 列表视图。
#[derive(Debug, Clone, serde::Serialize)]
pub struct CrashReportSummary {
    pub id: uuid::Uuid,
    pub fingerprint: String,
    pub app_name: String,
    pub app_version: String,
    pub client_ip: String,
    pub user_id: Option<uuid::Uuid>,
    pub received_at: chrono::DateTime<chrono::Utc>,
    /// crash_event 段条数（列表页一眼看出是否真的崩了）。
    pub crash_event_count: i64,
}

/// 从 payload JSON 计算指纹（对原文紧凑序列化后 SHA-256）。
pub fn fingerprint_of(payload: &Value) -> String {
    let canonical = serde_json::to_string(payload).unwrap_or_default();
    let mut h = Sha256::new();
    h.update(canonical.as_bytes());
    hex_encode(&h.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 从 payload 提取 app 段摘要（rustkv build_report 的 app: [{key,value}]）。
pub fn extract_app_summary(payload: &Value) -> (String, String) {
    let mut name = String::new();
    let mut version = String::new();
    if let Some(arr) = payload.get("app").and_then(|v| v.as_array()) {
        for item in arr {
            let key = item.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let value = item.get("value").and_then(|v| v.as_str()).unwrap_or("");
            match key {
                "name" | "app_name" => name = value.to_string(),
                "ver" | "version" | "app_version" => version = value.to_string(),
                _ => {}
            }
        }
    }
    (name, version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fingerprint_is_stable_and_hex64() {
        let p = json!({"crash_event": [{"seq": 0, "text": "SIG 0000000b"}]});
        let f1 = fingerprint_of(&p);
        let f2 = fingerprint_of(&p);
        assert_eq!(f1, f2);
        assert_eq!(f1.len(), 64);
        assert!(f1.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn fingerprint_differs_for_different_payload() {
        let f1 = fingerprint_of(&json!({"a": 1}));
        let f2 = fingerprint_of(&json!({"a": 2}));
        assert_ne!(f1, f2);
    }

    #[test]
    fn app_summary_extracted_from_rustkv_shape() {
        let payload = json!({
            "crash_event": [],
            "timeline": [],
            "final_state": [],
            "app": [{"key": "name", "value": "rovortex-android"}, {"key": "ver", "value": "1.2.3"}]
        });
        let (name, ver) = extract_app_summary(&payload);
        assert_eq!(name, "rovortex-android");
        assert_eq!(ver, "1.2.3");
    }

    #[test]
    fn app_summary_tolerates_missing_section() {
        let (name, ver) = extract_app_summary(&json!({}));
        assert_eq!(name, "");
        assert_eq!(ver, "");
    }
}
