//! 集合运行器：按顺序批量发送一个文件夹里的请求（迭代、数据驱动、失败即停、流控、并发压测），app 与 CLI 共用。

pub mod data;
pub mod loadtest;
pub mod merge;
pub mod plan;
pub mod report;
pub mod run;

pub use data::DataError;
pub use loadtest::{LoadTestOptions, LoadTestSummary, run_load_test};
pub use merge::merge_variable_changes;
pub use plan::{
    RunItem, find_folder_by_path, is_grpc_streaming, plan_folder, skipped_grpc_streaming,
    skipped_non_http,
};
pub use run::{
    MAX_STEPS_PER_ITERATION, RequestResult, RunEnv, RunEvent, RunOptions, RunSummary, run,
};
