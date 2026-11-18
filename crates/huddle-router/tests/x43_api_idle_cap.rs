//! X43: the idle pool of the API host holds up to 64 sockets; every other host keeps 16.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt;
use huddle_config::env::Env;
use huddle_router::upstream::{
    IDLE_TIMEOUT, RequestBody, UpstreamClient, UpstreamConfig, UpstreamRequest, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use hyper::{Method, Uri};
use rustls::RootCertStore;
use tokio::task::JoinSet;
use tokio::time::timeout;

fn client() -> UpstreamClient {
    UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle: IDLE_TIMEOUT,
    })
}

fn request(uri: &Uri) -> UpstreamRequest {
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), uri, 2),
        url: uri.clone(),
        body: RequestBody::Whole(Bytes::from_static(b"{}")),
    }
}

/// Sends `count` requests at once, reads every answer to its end, then returns every socket
/// to the pool together.
async fn burst(client: &Arc<UpstreamClient>, uri: &Uri, count: usize) {
    let mut open = JoinSet::new();
    for _ in 0..count {
        let client = Arc::clone(client);
        let uri = uri.clone();
        open.spawn(async move {
            let answer = client.send(request(&uri)).await.expect("answer");
            let _ = answer.body.collect().await.expect("body");
            answer.conn
        });
    }
    let mut conns = Vec::new();
    while let Some(conn) = open.join_next().await {
        conns.push(conn.expect("task"));
    }
    for conn in conns {
        conn.finish();
    }
}

async fn idle_after(client: UpstreamClient, host: &FakeUpstream, count: usize) -> usize {
    let uri: Uri = format!("{}/v1/messages", host.url()).parse().expect("uri");
    let client = Arc::new(client);
    timeout(Duration::from_secs(30), burst(&client, &uri, count))
        .await
        .expect("burst finishes");
    client.idle_sockets(&uri)
}

async fn fake() -> FakeUpstream {
    FakeUpstream::start(|_, _| Step::answer(200, "ok")).await
}

#[tokio::test]
async fn x43_the_api_host_keeps_64_idle_connections() {
    let api = fake().await;
    let target: Uri = api.url().parse().expect("uri");
    let client = client().with_api_host(&target);
    assert_eq!(idle_after(client, &api, 70).await, 64);
}

#[tokio::test]
async fn x43_another_host_keeps_16() {
    let api = fake().await;
    let other = fake().await;
    let target: Uri = api.url().parse().expect("uri");
    let client = client().with_api_host(&target);
    assert_eq!(idle_after(client, &other, 20).await, 16);
}

#[tokio::test]
async fn x43_a_client_without_an_api_host_keeps_16() {
    let host = fake().await;
    assert_eq!(idle_after(client(), &host, 20).await, 16);
}
