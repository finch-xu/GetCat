//! reqwest 连接器的两处埋点：DNS 解析器与连接器层。只计时、原样转发，见 [`super::trace`]。

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::trace;

/// 系统解析器（getaddrinfo，与 reqwest 默认的 GaiResolver 同源），前后记 DNS 阶段。
#[derive(Debug, Clone, Default)]
pub struct TracingResolver;

impl Resolve for TracingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            trace::dns_start();
            // 端口无关紧要：连接器会换成 URL 里的端口
            let result = tokio::net::lookup_host((host.as_str(), 0)).await;
            trace::dns_end();
            let addrs: Vec<SocketAddr> = result?.collect();
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// 包住 reqwest 的整个连接器（DNS + TCP + 代理 + TLS），记建连的开始与结束。
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingLayer;

impl<S> tower_layer::Layer<S> for TracingLayer {
    type Service = TracingConnector<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TracingConnector(inner)
    }
}

#[derive(Debug, Clone)]
pub struct TracingConnector<S>(S);

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S, Req> tower_service::Service<Req> for TracingConnector<S>
where
    S: tower_service::Service<Req>,
    S::Future: Send + 'static,
    S::Response: 'static,
    S::Error: 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<S::Response, S::Error>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        let fut = self.0.call(req);
        Box::pin(async move {
            trace::connect_start();
            let result = fut.await;
            trace::connect_end(result.is_ok());
            result
        })
    }
}
