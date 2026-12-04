//! 集合运行器：按顺序批量发送一个文件夹里的请求（迭代、数据驱动、失败即停），app 与 CLI 共用。

pub mod data;
pub mod plan;

pub use data::DataError;
pub use plan::{RunItem, find_folder_by_path, plan_folder, skipped_non_http};
pub mod merge;
pub mod report;
pub mod run;

pub use merge::merge_variable_changes;
pub use run::{RequestResult, RunEnv, RunEvent, RunOptions, RunSummary, run};
