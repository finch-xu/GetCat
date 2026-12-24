//! 需要在发送阶段（而不是 `prepare` 阶段）完成的鉴权：Digest 要先拿到 challenge，
//! 签名类要覆盖最终发出的请求头与请求体。
pub mod digest;
pub mod jwt;
pub mod oauth2;
pub mod oauth2_flow;
pub mod sigv4;
