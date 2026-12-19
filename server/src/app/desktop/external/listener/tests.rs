use std::{
    convert::Infallible,
    future::pending,
    io::{ErrorKind, IoSlice},
};

use axum::{body::Body, routing::get, Router};
use tokio::{
    io::{duplex, AsyncReadExt, AsyncWriteExt},
    time::{advance, sleep, timeout, Instant},
};
use tokio_util::sync::CancellationToken;

use super::{connect, socket::WriteTimeout, DRAIN, WRITE_STALL};

const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

fn unfinished_response() -> Router {
    Router::new().route(
        "/",
        get(|| async {
            Body::from_stream(async_stream::stream! {
                yield Ok::<_, Infallible>(vec![b'x'; 8192]);
                pending::<()>().await;
            })
        }),
    )
}

#[tokio::test(start_paused = true)]
async fn a_blocked_socket_drops_the_unfinished_response_without_waiting_for_stop() {
    let (mut client, socket) = duplex(64);
    client.write_all(REQUEST).await.unwrap();
    let start = Instant::now();
    timeout(
        WRITE_STALL * 2,
        connect(socket, unfinished_response(), CancellationToken::new()),
    )
    .await
    .unwrap();
    assert!((WRITE_STALL..WRITE_STALL * 2).contains(&start.elapsed()));
    let mut response = Vec::new();
    client.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
}

#[tokio::test(start_paused = true)]
async fn explicit_stop_still_uses_the_short_drain_for_a_blocked_socket() {
    let (mut client, socket) = duplex(64);
    client.write_all(REQUEST).await.unwrap();
    let stop = CancellationToken::new();
    let serving = tokio::spawn(connect(socket, unfinished_response(), stop.clone()));
    assert_eq!(client.read_u8().await.unwrap(), b'H');
    let start = Instant::now();
    stop.cancel();
    timeout(DRAIN * 2, serving).await.unwrap().unwrap();
    assert!((DRAIN..DRAIN * 2).contains(&start.elapsed()));
}

#[tokio::test(start_paused = true)]
async fn waiting_for_the_provider_and_quiet_sse_intervals_are_not_blocked_writes() {
    let (mut client, socket) = duplex(64);
    client.write_all(REQUEST).await.unwrap();
    let router = Router::new().route(
        "/",
        get(|| async {
            sleep(WRITE_STALL * 2).await;
            let events = async_stream::stream! {
                yield Ok::<_, Infallible>("data: first\n\n");
                sleep(WRITE_STALL * 2).await;
                yield Ok("data: second\n\n");
            };
            (
                [("content-type", "text/event-stream")],
                Body::from_stream(events),
            )
        }),
    );
    let mut response = String::new();
    let ((), read) = tokio::join!(
        connect(socket, router, CancellationToken::new()),
        client.read_to_string(&mut response),
    );
    read.unwrap();
    assert!(response.contains("data: first\n\n"));
    assert!(response.contains("data: second\n\n"));
}

#[tokio::test(start_paused = true)]
async fn only_write_progress_resets_the_stall_deadline() {
    let (mut client, socket) = duplex(1);
    let mut socket = WriteTimeout::new(socket);
    socket.write_all(b"a").await.unwrap();
    let mut write = std::pin::pin!(socket.write_all(b"bc"));
    assert!(futures_util::poll!(write.as_mut()).is_pending());
    advance(WRITE_STALL * 3 / 4).await;
    assert_eq!(client.read_u8().await.unwrap(), b'a');
    assert!(futures_util::poll!(write.as_mut()).is_pending());
    advance(WRITE_STALL * 3 / 4).await;
    assert!(futures_util::poll!(write.as_mut()).is_pending());
    assert_eq!(client.read_u8().await.unwrap(), b'b');
    write.await.unwrap();
    assert_eq!(client.read_u8().await.unwrap(), b'c');
}

#[tokio::test(start_paused = true)]
async fn repolling_a_blocked_vectored_write_does_not_extend_its_deadline() {
    let (_client, socket) = duplex(1);
    let mut socket = WriteTimeout::new(socket);
    socket.write_all(b"a").await.unwrap();
    let parts = [IoSlice::new(b"b"), IoSlice::new(b"c")];
    let mut write = std::pin::pin!(socket.write_vectored(&parts));
    assert!(futures_util::poll!(write.as_mut()).is_pending());
    advance(WRITE_STALL / 2).await;
    assert!(futures_util::poll!(write.as_mut()).is_pending());
    let error = timeout(WRITE_STALL * 3 / 4, write)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}
