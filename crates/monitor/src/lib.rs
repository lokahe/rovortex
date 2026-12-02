//! Rovortex 监控模块 —— 客户端可观测性数据的接收与存储（框架无关）。
//!
//! 数据面（随客户端生态扩张）：
//! - [`crash_report`]：rustkv 崩溃遗言上报（已上线）
//! - 客户端日志上报、API 请求监控（预留，后续按需添加子模块）
//!
//! 依赖方向：`gateway_api → monitor → common`；
//! 持久化实现由 storage_pg 提供（实现 [`crash_report::CrashReportRepository`]）。

pub mod crash_report;

pub use crash_report::{
    CrashReportRepository, CrashReportSummary, NewCrashReport, extract_app_summary, fingerprint_of,
};
