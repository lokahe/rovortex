//! 极简 Prometheus 指标（无第三方依赖，1C1G 单实例够用）。
//!
//! 统计维度：route 模板 × method × status 的请求计数与总耗时。
//! 另有按分钟聚合的时间序列（admin 折线图）：内存 ring buffer，重启清零。
//! 文本格式见 https://prometheus.io/docs/instrumenting/exposition_formats/

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

#[derive(Clone, PartialEq, Eq, Hash)]
struct LabelKey {
    route: String,
    method: String,
    status: u16,
}

#[derive(Default)]
struct Sample {
    count: u64,
    total_ms: u64,
}

/// 分钟桶：当前分钟内存活聚合，滚动后进入 history。
#[derive(Default)]
struct MinuteBucket {
    /// 分钟起点（unix 秒，60 对齐）。
    ts: i64,
    count: u64,
    client_errors: u64,
    server_errors: u64,
    total_ms: u64,
    /// 延迟直方图（对数桶，单位 ms）。
    buckets: LatencyHist,
}

/// 对数延迟直方图：桶边界 1,2,4,...,16384ms（15 桶）+ 溢出。
/// 分位数 = 线性扫描累计计数，精度对 1C1G 排障够用，零依赖。
#[derive(Default)]
struct LatencyHist {
    counts: [u64; 16],
}

impl LatencyHist {
    fn record(&mut self, ms: u64) {
        // 0ms 归入 1ms 桶；>=16384 归入最后一桶。
        let idx = if ms == 0 {
            0
        } else {
            ((63 - ms.leading_zeros()) as usize).min(15)
        };
        self.counts[idx] += 1;
    }

    fn total(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// 分位数（0-100）：命中桶取中点。对数桶无法还原精确值，
    /// 中点在稀疏尾部比下界更接近真值，且不会给出假精度的小数。
    fn percentile(&self, p: u64) -> u64 {
        let total = self.total();
        if total == 0 {
            return 0;
        }
        let target = (total * p).div_ceil(100).max(1);
        let mut acc: u64 = 0;
        for (i, &c) in self.counts.iter().enumerate() {
            if acc + c >= target {
                let lo = if i == 0 { 1u64 } else { 1u64 << i };
                let hi = 1u64 << (i + 1);
                return lo + (hi - lo) / 2;
            }
            acc += c;
        }
        1 << 16
    }
}

/// 对外的时间序列点。
#[derive(Debug, Clone, serde::Serialize)]
pub struct HistoryPoint {
    pub ts: i64,
    pub total: u64,
    pub errors: u64,
    pub avg_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    /// 4xx 客户端错误数。
    pub client_errors: u64,
    /// 5xx 服务端错误数。
    pub server_errors: u64,
}

/// 保留 24 小时（1440 分钟桶）。
const HISTORY_CAPACITY: usize = 1440;

#[derive(Default)]
pub struct Metrics {
    samples: Mutex<HashMap<LabelKey, Sample>>,
    /// 已完成的历史桶（旧→新）+ 当前正在累加的桶。
    history: Mutex<History>,
}

#[derive(Default)]
struct History {
    done: VecDeque<HistoryPoint>,
    current: MinuteBucket,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&self, route: &str, method: &str, status: u16, elapsed_ms: u64) {
        let key = LabelKey {
            route: route.to_string(),
            method: method.to_string(),
            status,
        };
        let mut map = self.samples.lock().unwrap();
        let s = map.entry(key).or_default();
        s.count += 1;
        s.total_ms += elapsed_ms;
        drop(map);

        // 分钟桶累加：桶过期则滚动（顺带在这里做，省一个独立定时任务）。
        let mut h = self.history.lock().unwrap();
        let now_min = chrono::Utc::now().timestamp() / 60 * 60;
        if h.current.ts != now_min {
            roll(&mut h, now_min);
        }
        h.current.count += 1;
        if status >= 500 {
            h.current.server_errors += 1;
        } else if status >= 400 {
            h.current.client_errors += 1;
        }
        h.current.total_ms += elapsed_ms;
        h.current.buckets.record(elapsed_ms);
    }

    /// admin 折线图：最近 minutes 分钟的点（旧→新），不足处补零点。
    pub fn history(&self, minutes: u32) -> Vec<HistoryPoint> {
        let minutes = minutes.clamp(1, HISTORY_CAPACITY as u32) as i64;
        let h = self.history.lock().unwrap();
        let now_min = chrono::Utc::now().timestamp() / 60 * 60;
        let start_min = now_min - (minutes - 1) * 60;
        let by_ts: HashMap<i64, &HistoryPoint> = h.done.iter().map(|p| (p.ts, p)).collect();

        let mut out = Vec::with_capacity(minutes as usize);
        for i in 0..minutes {
            let ts = start_min + i * 60;
            match by_ts.get(&ts) {
                Some(p) => out.push((*p).clone()),
                None => out.push(HistoryPoint {
                    ts,
                    total: 0,
                    errors: 0,
                    avg_ms: 0,
                    p50_ms: 0,
                    p95_ms: 0,
                    p99_ms: 0,
                    client_errors: 0,
                    server_errors: 0,
                }),
            }
        }
        // 当前未完成桶也给出（前端实时点）。
        if h.current.ts >= start_min {
            out.push(point_from_bucket(&h.current));
        }
        out
    }

    /// SSE live 快照：当前分钟桶增量。
    pub fn current(&self) -> HistoryPoint {
        let h = self.history.lock().unwrap();
        point_from_bucket(&h.current)
    }

    /// Prometheus 文本格式输出。
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP rovortex_http_requests_total Total HTTP requests.\n");
        out.push_str("# TYPE rovortex_http_requests_total counter\n");
        out.push_str("# HELP rovortex_http_request_duration_ms_sum Total request duration in milliseconds.\n");
        out.push_str("# TYPE rovortex_http_request_duration_ms_sum counter\n");

        let map = self.samples.lock().unwrap();
        // 稳定输出顺序，便于肉眼比对与 diff。
        let mut keys: Vec<_> = map.keys().collect();
        keys.sort_by(|a, b| (&a.route, &a.method).cmp(&(&b.route, &b.method)));
        for k in keys {
            let s = &map[k];
            let labels = format!(
                "route=\"{}\",method=\"{}\",status=\"{}\"",
                escape(&k.route),
                escape(&k.method),
                k.status
            );
            out.push_str(&format!(
                "rovortex_http_requests_total{{{labels}}} {}\n",
                s.count
            ));
            out.push_str(&format!(
                "rovortex_http_request_duration_ms_sum{{{labels}}} {}\n",
                s.total_ms
            ));
        }
        let h = self.history.lock().unwrap();
        out.push_str("# HELP rovortex_http_requests_client_errors_total Total 4xx responses.\n");
        out.push_str("# TYPE rovortex_http_requests_client_errors_total counter\n");
        out.push_str(&format!(
            "rovortex_http_requests_client_errors_total {}\n",
            h.done.iter().map(|p| p.client_errors).sum::<u64>() + h.current.client_errors
        ));
        out.push_str("# HELP rovortex_http_requests_server_errors_total Total 5xx responses.\n");
        out.push_str("# TYPE rovortex_http_requests_server_errors_total counter\n");
        out.push_str(&format!(
            "rovortex_http_requests_server_errors_total {}\n",
            h.done.iter().map(|p| p.server_errors).sum::<u64>() + h.current.server_errors
        ));
        out
    }
}

/// 把过期桶固化进 done；新桶从 ts 重新计数。
fn roll(h: &mut History, now_min: i64) {
    let c = &h.current;
    if c.ts > 0 {
        h.done.push_back(point_from_bucket(c));
        while h.done.len() > HISTORY_CAPACITY {
            h.done.pop_front();
        }
    }
    h.current = MinuteBucket {
        ts: now_min,
        ..Default::default()
    };
}

fn point_from_bucket(c: &MinuteBucket) -> HistoryPoint {
    HistoryPoint {
        ts: c.ts,
        total: c.count,
        errors: c.client_errors + c.server_errors,
        avg_ms: if c.count > 0 { c.total_ms / c.count } else { 0 },
        p50_ms: c.buckets.percentile(50),
        p95_ms: c.buckets.percentile(95),
        p99_ms: c.buckets.percentile(99),
        client_errors: c.client_errors,
        server_errors: c.server_errors,
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_accumulates_per_minute() {
        let m = Metrics::new();
        m.observe("/health", "GET", 200, 5);
        m.observe("/health", "GET", 200, 15);
        m.observe("/x", "GET", 500, 100);
        let cur = m.current();
        assert_eq!(cur.total, 3);
        assert_eq!(cur.errors, 1);
        assert_eq!(cur.avg_ms, 40);
        assert_eq!(cur.client_errors, 0);
        assert_eq!(cur.server_errors, 1);
    }

    #[test]
    fn status_classes_split() {
        let m = Metrics::new();
        m.observe("/a", "GET", 404, 1);
        m.observe("/b", "GET", 404, 1);
        m.observe("/c", "GET", 503, 1);
        let cur = m.current();
        assert_eq!(cur.client_errors, 2);
        assert_eq!(cur.server_errors, 1);
    }

    #[test]
    fn latency_percentiles() {
        let m = Metrics::new();
        // 100 个请求：90 个 10ms、5 个 100ms、4 个 1000ms、1 个 10000ms。
        for _ in 0..90 {
            m.observe("/a", "GET", 200, 10);
        }
        for _ in 0..5 {
            m.observe("/a", "GET", 200, 100);
        }
        for _ in 0..4 {
            m.observe("/a", "GET", 200, 1000);
        }
        m.observe("/a", "GET", 200, 10000);
        let cur = m.current();
        // 对数桶（中点）：10ms→桶[8,16)中点12，100ms→[64,128)中点96，1000ms→[512,1024)中点768。
        assert_eq!(cur.p50_ms, 12);
        assert_eq!(cur.p95_ms, 96);
        assert_eq!(cur.p99_ms, 768);
    }

    #[test]
    fn latency_hist_edge_cases() {
        let mut h = LatencyHist::default();
        assert_eq!(h.percentile(99), 0);
        h.record(0);
        h.record(20000);
        // 2 个点 P50 = 第 1 个 = 1ms 桶（[1,2) 中点 1）。
        assert_eq!(h.percentile(50), 1);
        // P100 = 最后一个 = 16384+ 溢出桶（[16384,32768) 中点 24576）。
        assert_eq!(h.percentile(100), 24576);
    }

    #[test]
    fn history_pads_missing_minutes() {
        let m = Metrics::new();
        m.observe("/health", "GET", 200, 10);
        let pts = m.history(5);
        assert_eq!(pts.len(), 6); // 5 个补零 + 当前桶
        // 只有最后一个（当前桶）非零。
        assert!(pts[..5].iter().all(|p| p.total == 0));
        assert_eq!(pts[5].total, 1);
    }
}
