//! 配置服务：内存快照（RwLock）+ 写穿存储 + revision 多播。
//!
//! 写路径顺序：校验 → 落库（同事务 bump revision，返回新值）→
//! 更新快照（revision 单调守卫：并发写时陈旧结果不回写）→ broadcast。
//! 读路径全部走内存，纳秒级；公开下发、admin 列表、304/SSE 基准都出自快照。

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::{RwLock, broadcast};

use crate::{
    NewRemoteConfig, RemoteConfig, RemoteConfigError, RemoteConfigStore, validate,
};

/// 全量快照：revision + 条目（按 key 排序）。
#[derive(Debug, Clone)]
pub struct ConfigSnapshot {
    pub revision: i64,
    pub items: BTreeMap<String, RemoteConfig>,
}

pub struct RemoteConfigService {
    store: Arc<dyn RemoteConfigStore>,
    snapshot: RwLock<ConfigSnapshot>,
    /// 每次写操作后的新 revision 多播（容量 64；无订阅者时 send 错误忽略）。
    sender: broadcast::Sender<i64>,
}

impl RemoteConfigService {
    /// 启动：load_all 回填快照。
    pub async fn load(store: Arc<dyn RemoteConfigStore>) -> Result<Self, RemoteConfigError> {
        let (items, revision) = store.load_all().await?;
        let (sender, _) = broadcast::channel(64);
        Ok(Self {
            store,
            snapshot: RwLock::new(ConfigSnapshot {
                revision,
                items: items.into_iter().map(|i| (i.key.clone(), i)).collect(),
            }),
            sender,
        })
    }

    /// 测试/本地开发：进程内存储实例（语义与 PG 实现一致）。
    pub fn in_memory_for_test() -> Self {
        let (sender, _) = broadcast::channel(64);
        Self {
            store: Arc::new(InMemoryStore::default()),
            snapshot: RwLock::new(ConfigSnapshot {
                revision: 0,
                items: BTreeMap::new(),
            }),
            sender,
        }
    }

    pub async fn revision(&self) -> i64 {
        self.snapshot.read().await.revision
    }

    /// admin 列表用全量快照（含 disabled）。
    pub async fn snapshot(&self) -> ConfigSnapshot {
        self.snapshot.read().await.clone()
    }

    /// SSE 订阅：收到新 revision 后回拉 GET。
    pub fn subscribe(&self) -> broadcast::Receiver<i64> {
        self.sender.subscribe()
    }

    /// 公开下发：仅 enabled 且平台匹配（条目 platform 为 "all" 或等于请求平台）。
    /// 未知平台只拿到 platform=all 的项——天然安全。
    pub async fn values_for_platform(
        &self,
        platform: &str,
    ) -> (i64, BTreeMap<String, String>) {
        let snap = self.snapshot.read().await;
        let values = snap
            .items
            .values()
            .filter(|i| i.enabled && (i.platform == "all" || i.platform == platform))
            .map(|i| (i.key.clone(), i.value.clone()))
            .collect();
        (snap.revision, values)
    }

    /// admin 写入：校验（含条目数上限）→ 落库 → 快照 → 广播。返回新 revision。
    pub async fn upsert(
        &self,
        new: &NewRemoteConfig,
        updated_by: &str,
    ) -> Result<i64, RemoteConfigError> {
        let item = validate(new)?;
        {
            let snap = self.snapshot.read().await;
            if !snap.items.contains_key(&item.key) && snap.items.len() >= crate::MAX_ITEMS {
                return Err(RemoteConfigError::Validation(format!(
                    "remote config count limit reached ({})",
                    crate::MAX_ITEMS
                )));
            }
        }
        let revision = self.store.upsert(&item, updated_by).await?;
        self.apply_upsert(
            revision,
            RemoteConfig {
                key: item.key.clone(),
                value: item.value.clone(),
                value_type: item.value_type,
                platform: item.platform,
                group_name: item.group_name,
                description: item.description,
                enabled: item.enabled,
                updated_by: updated_by.to_string(),
                updated_at: Utc::now(),
            },
        )
        .await;
        Ok(revision)
    }

    /// admin 删除。返回是否确有此条目（false = key 不存在，路由层 404）。
    pub async fn delete(&self, key: &str) -> Result<bool, RemoteConfigError> {
        match self.store.delete(key).await? {
            Some(revision) => {
                self.apply_remove(key, revision).await;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn apply_upsert(&self, revision: i64, item: RemoteConfig) {
        let mut snap = self.snapshot.write().await;
        if revision < snap.revision {
            // 并发写竞态：本结果已陈旧（存储里更新的写入已回写过快照），丢弃。
            // 快照与存储的最终一致由下一次写或重启 load 兜底。
            return;
        }
        snap.revision = revision;
        snap.items.insert(item.key.clone(), item);
        drop(snap);
        let _ = self.sender.send(revision);
    }

    async fn apply_remove(&self, key: &str, revision: i64) {
        let mut snap = self.snapshot.write().await;
        if revision < snap.revision {
            return;
        }
        snap.revision = revision;
        snap.items.remove(key);
        drop(snap);
        let _ = self.sender.send(revision);
    }
}

// ---- 进程内存储（in_memory_for_test 背后的实现）----

/// (载荷, 写入人, 写入时间)
type StoredItem = (NewRemoteConfig, String, chrono::DateTime<Utc>);

#[derive(Default)]
struct InMemoryStore {
    items: std::sync::Mutex<BTreeMap<String, StoredItem>>,
    revision: std::sync::Mutex<i64>,
}

#[async_trait::async_trait]
impl RemoteConfigStore for InMemoryStore {
    async fn load_all(&self) -> Result<(Vec<RemoteConfig>, i64), RemoteConfigError> {
        let items = self
            .items
            .lock()
            .unwrap()
            .iter()
            .map(|(key, (new, updated_by, updated_at))| RemoteConfig {
                key: key.clone(),
                value: new.value.clone(),
                value_type: new.value_type,
                platform: new.platform.clone(),
                group_name: new.group_name.clone(),
                description: new.description.clone(),
                enabled: new.enabled,
                updated_by: updated_by.clone(),
                updated_at: *updated_at,
            })
            .collect();
        Ok((items, *self.revision.lock().unwrap()))
    }

    async fn upsert(
        &self,
        item: &NewRemoteConfig,
        updated_by: &str,
    ) -> Result<i64, RemoteConfigError> {
        self.items.lock().unwrap().insert(
            item.key.clone(),
            (item.clone(), updated_by.to_string(), Utc::now()),
        );
        let mut rev = self.revision.lock().unwrap();
        *rev += 1;
        Ok(*rev)
    }

    async fn delete(&self, key: &str) -> Result<Option<i64>, RemoteConfigError> {
        let removed = self.items.lock().unwrap().remove(key).is_some();
        if !removed {
            return Ok(None);
        }
        let mut rev = self.revision.lock().unwrap();
        *rev += 1;
        Ok(Some(*rev))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigValueType, PLATFORMS};

    fn new_cfg(key: &str, value: &str, ty: ConfigValueType, platform: &str) -> NewRemoteConfig {
        NewRemoteConfig {
            key: key.into(),
            value: value.into(),
            value_type: ty,
            platform: platform.into(),
            group_name: "general".into(),
            description: String::new(),
            enabled: true,
        }
    }

    #[tokio::test]
    async fn upsert_bumps_revision_and_broadcasts() {
        let svc = RemoteConfigService::in_memory_for_test();
        let mut rx = svc.subscribe();
        assert_eq!(svc.revision().await, 0);

        let rev = svc
            .upsert(&new_cfg("crash.breadcrumbs", "true", ConfigValueType::Bool, "android"), "admin-1")
            .await
            .unwrap();
        assert_eq!(rev, 1);
        assert_eq!(rx.recv().await.unwrap(), 1);
        assert_eq!(svc.revision().await, 1);

        let snap = svc.snapshot().await;
        let item = &snap.items["crash.breadcrumbs"];
        assert_eq!(item.value, "true");
        assert_eq!(item.updated_by, "admin-1");
    }

    #[tokio::test]
    async fn platform_filter_and_disabled() {
        let svc = RemoteConfigService::in_memory_for_test();
        svc.upsert(&new_cfg("a.android_only", "1", ConfigValueType::Int, "android"), "a")
            .await
            .unwrap();
        svc.upsert(&new_cfg("b.all", "2", ConfigValueType::Int, "all"), "a")
            .await
            .unwrap();
        let mut disabled = new_cfg("c.off", "3", ConfigValueType::Int, "all");
        disabled.enabled = false;
        svc.upsert(&disabled, "a").await.unwrap();

        let (_, android) = svc.values_for_platform("android").await;
        assert!(android.contains_key("a.android_only"));
        assert!(android.contains_key("b.all"));
        assert!(!android.contains_key("c.off"));

        // 未知/其他平台只拿到 all 项
        let (_, web) = svc.values_for_platform("web").await;
        assert!(!web.contains_key("a.android_only"));
        assert!(web.contains_key("b.all"));
        let (_, unknown) = svc.values_for_platform("whatever").await;
        assert!(unknown.contains_key("b.all"));
        assert!(!unknown.contains_key("c.off"));
    }

    #[tokio::test]
    async fn delete_bumps_only_when_exists() {
        let svc = RemoteConfigService::in_memory_for_test();
        svc.upsert(&new_cfg("k", "v", ConfigValueType::String, "all"), "a")
            .await
            .unwrap();
        let mut rx = svc.subscribe();

        assert!(svc.delete("k").await.unwrap());
        assert_eq!(rx.recv().await.unwrap(), 2);
        assert!(svc.snapshot().await.items.get("k").is_none());

        assert!(!svc.delete("k").await.unwrap());
        assert_eq!(svc.revision().await, 2); // 不 bump
        // 无新事件
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn validation_rejects_bad_input() {
        let ok = new_cfg("a.b_c", "x", ConfigValueType::String, "all");
        assert!(validate(&ok).is_ok());

        // key：空段 / 首尾点 / 超长（大写会先归一化为合法小写，见下方 norm 用例）
        for key in ["a..b", ".a", "a.", "", &"a".repeat(129)] {
            assert!(validate(&new_cfg(key, "x", ConfigValueType::String, "all")).is_err(), "key: {key}");
        }

        // 值类型不匹配
        assert!(validate(&new_cfg("k", "nope", ConfigValueType::Int, "all")).is_err());
        assert!(validate(&new_cfg("k", "yes", ConfigValueType::Bool, "all")).is_err());
        assert!(validate(&new_cfg("k", "{not json", ConfigValueType::Json, "all")).is_err());
        // 合法值
        assert!(validate(&new_cfg("k", "42", ConfigValueType::Int, "all")).is_ok());
        assert!(validate(&new_cfg("k", "false", ConfigValueType::Bool, "all")).is_ok());
        assert!(validate(&new_cfg("k", r#"{"a":1}"#, ConfigValueType::Json, "all")).is_ok());
        // 值超长
        let long = "x".repeat(crate::MAX_VALUE_LEN + 1);
        assert!(validate(&new_cfg("k", &long, ConfigValueType::String, "all")).is_err());

        // 平台不在白名单
        assert!(validate(&new_cfg("k", "x", ConfigValueType::String, "linux")).is_err());
        for p in PLATFORMS {
            assert!(validate(&new_cfg("k", "x", ConfigValueType::String, p)).is_ok(), "platform: {p}");
        }

        // group/description 边界
        let mut g = new_cfg("k", "x", ConfigValueType::String, "all");
        g.group_name = "".into();
        assert!(validate(&g).is_err());
        g.group_name = "ui.flags".into();
        assert!(validate(&g).is_ok());
        // 大写同样归一化
        g.group_name = "UiFlags".into();
        let ng = validate(&g).unwrap();
        assert_eq!(ng.group_name, "uiflags");
        g.description = "x".repeat(513);
        assert!(validate(&g).is_err());

        // 归一化：trim + 小写
        let norm = validate(&new_cfg("  Key.X  ", "x", ConfigValueType::String, " ANDROID ")).unwrap();
        assert_eq!(norm.key, "key.x");
        assert_eq!(norm.platform, "android");
    }

    #[tokio::test]
    async fn count_limit_enforced() {
        let svc = RemoteConfigService::in_memory_for_test();
        for i in 0..crate::MAX_ITEMS {
            svc.upsert(&new_cfg(&format!("k{i}"), "v", ConfigValueType::String, "all"), "a")
                .await
                .unwrap();
        }
        let err = svc
            .upsert(&new_cfg("one_more", "v", ConfigValueType::String, "all"), "a")
            .await
            .unwrap_err();
        assert!(matches!(err, RemoteConfigError::Validation(_)));
        // 已有 key 的更新不受上限影响
        assert!(svc.upsert(&new_cfg("k0", "v2", ConfigValueType::String, "all"), "a").await.is_ok());
    }
}
