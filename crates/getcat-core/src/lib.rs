//! GetCat 核心逻辑：不依赖任何 UI 框架，可独立测试。

pub mod auth;
pub mod body;
pub mod client_cert;
pub mod codegen;
pub mod cookies;
pub mod detect;
pub mod diff;
pub mod export;
pub mod folders;
pub mod fuzzy;
pub mod graphql;
pub mod history;
pub mod http;
pub mod import;
pub mod jsonpath;
pub mod model;
pub mod ops;
pub mod pipeline;
pub mod postman_env;
pub mod runner;
pub mod sse;
pub mod store;
pub mod tls;
pub mod url;
pub mod vars;
pub mod ws;
