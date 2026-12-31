use std::{net::SocketAddr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use hyper_util::client::proxy::matcher::Matcher;
use niuma_core::model::{ClientFrame, OwnerFrame};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

use crate::{Commit, Error, FileChange, Hub, StreamEvent, owner_stream, stream::owner_stream_with};

async fn soon<T>(future: impl Future<Output = T>) -> T {
    time::timeout(Duration::from_secs(10), future)
        .await
        .expect("finishes in time")
}

async fn listen() -> (TcpListener, Hub) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    (listener, Hub::new(&url, Some("token".to_owned())))
}

/// Answers one HTTP request and returns what was asked.
async fn answer(listener: TcpListener, status: &str, body: &str) -> String {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    loop {
        let mut chunk = [0; 4096];
        let read = socket.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "the request ended early");
        request.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&request);
        let Some((head, sent)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        if sent.len() >= length {
            break;
        }
    }
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    String::from_utf8(request).unwrap()
}

async fn accept(listener: &TcpListener) -> WebSocketStream<TcpStream> {
    let (socket, _) = listener.accept().await.unwrap();
    accept_async(socket).await.unwrap()
}

async fn text(socket: &mut WebSocketStream<TcpStream>) -> String {
    match socket.next().await {
        Some(Ok(Message::Text(text))) => text.as_str().to_owned(),
        other => panic!("expected a text frame, got {other:?}"),
    }
}

/// A `CONNECT` proxy whose one tunnel leads to `upstream`, whatever is asked
/// for. Returns what was asked.
async fn connect_proxy(listener: TcpListener, upstream: SocketAddr) -> String {
    let (mut client, _) = listener.accept().await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(client.read_u8().await.unwrap());
    }
    let mut server = TcpStream::connect(upstream).await.unwrap();
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .unwrap();
    tokio::spawn(async move { tokio::io::copy_bidirectional(&mut client, &mut server).await });
    String::from_utf8(head).unwrap()
}

#[tokio::test]
async fn the_stream_tunnels_through_an_http_proxy() {
    let worker = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://owner:secret@{}", proxy.local_addr().unwrap());
    let matcher = Matcher::builder().all(address).build_lossy();
    // No resolver knows this name, so only the tunnel leads anywhere.
    let hub = Hub::routed("http://worker.invalid:8787", None, &matcher);
    let tunnel = tokio::spawn(connect_proxy(proxy, worker.local_addr().unwrap()));
    let mut stream = owner_stream(hub);
    let mut server = soon(accept(&worker)).await;
    let asked = soon(tunnel).await.unwrap();
    assert!(
        asked.starts_with("CONNECT worker.invalid:8787 HTTP/1.1\r\n"),
        "{asked}"
    );
    assert!(
        asked.contains("\r\nProxy-Authorization: Basic b3duZXI6c2VjcmV0\r\n"),
        "{asked}"
    );
    server
        .send(Message::text(r#"{"type":"settings_changed"}"#))
        .await
        .unwrap();
    assert_eq!(soon(stream.recv()).await, Some(StreamEvent::Connected));
    assert_eq!(
        soon(stream.recv()).await,
        Some(StreamEvent::Frame(OwnerFrame::SettingsChanged))
    );
}

#[test]
fn no_proxy_and_loopback_are_direct() {
    let matcher = Matcher::builder()
        .all("http://127.0.0.1:9")
        .no("example.com")
        .build_lossy();
    let proxied = |url| Hub::routed(url, None, &matcher).proxy().is_some();
    assert!(proxied("https://worker.invalid"));
    assert!(!proxied("https://niuma.example.com"));
    assert!(!proxied("http://127.0.0.1:8787"));
    assert!(!proxied("http://localhost:8787"));
    assert!(!proxied("http://[::1]:8787"));
}

#[tokio::test]
async fn status_401_is_unauthorized() {
    let (listener, hub) = listen().await;
    let body = r#"{"error":"unauthorized","message":"sign in"}"#;
    let server = tokio::spawn(answer(listener, "401 Unauthorized", body));
    let result = soon(hub.status()).await;
    assert!(matches!(result, Err(Error::Unauthorized)), "{result:?}");
    let request = soon(server).await.unwrap().to_lowercase();
    assert!(request.starts_with("get /api/status http/1.1"));
    assert!(request.contains("authorization: bearer token"));
}

#[tokio::test]
async fn a_commit_conflict_names_the_paths() {
    let (listener, hub) = listen().await;
    let body = r#"{"conflicts":["tasks/inbox/T-0001.md"]}"#;
    let server = tokio::spawn(answer(listener, "409 Conflict", body));
    let changes = [
        FileChange {
            path: "tasks/inbox/T-0001.md".to_owned(),
            base_version: 2,
            content: None,
        },
        FileChange {
            path: "tasks/active/T-0001.md".to_owned(),
            base_version: 0,
            content: Some(b"hi".to_vec()),
        },
    ];
    let result = soon(hub.commit("claim", &changes)).await.unwrap();
    assert_eq!(
        result,
        Commit::Conflicts(vec!["tasks/inbox/T-0001.md".to_owned()])
    );
    let request = soon(server).await.unwrap();
    let (_, sent) = request.split_once("\r\n\r\n").unwrap();
    let sent: serde_json::Value = serde_json::from_str(sent).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({
            "msg": "claim",
            "changes": [
                {"path": "tasks/inbox/T-0001.md", "base_version": 2, "deleted": true},
                {"path": "tasks/active/T-0001.md", "base_version": 0, "content": "aGk="},
            ],
        })
    );
}

#[tokio::test]
async fn a_reconnect_sends_the_watch_again() {
    let (listener, hub) = listen().await;
    let mut stream = owner_stream(hub);
    stream.send(ClientFrame::Watch {
        tasks: vec!["T-0001".to_owned(), "T-0002".to_owned()],
    });
    let watch = r#"{"type":"watch","tasks":["T-0001","T-0002"]}"#;

    let mut first = soon(accept(&listener)).await;
    assert_eq!(soon(text(&mut first)).await, watch);
    assert_eq!(soon(stream.recv()).await, Some(StreamEvent::Connected));
    drop(first);
    let lost = soon(stream.recv()).await;
    assert!(
        matches!(lost, Some(StreamEvent::Disconnected(_))),
        "{lost:?}"
    );

    let mut second = soon(accept(&listener)).await;
    assert_eq!(soon(text(&mut second)).await, watch);
    assert_eq!(soon(stream.recv()).await, Some(StreamEvent::Connected));
}

#[tokio::test]
async fn a_frame_of_an_unknown_type_is_skipped() {
    let (listener, hub) = listen().await;
    let mut stream = owner_stream(hub);
    let mut server = soon(accept(&listener)).await;
    for frame in [
        r#"{"type":"from_a_newer_worker","data":{}}"#,
        r#"{"type":"settings_changed"}"#,
    ] {
        server.send(Message::text(frame)).await.unwrap();
    }
    assert_eq!(soon(stream.recv()).await, Some(StreamEvent::Connected));
    assert_eq!(
        soon(stream.recv()).await,
        Some(StreamEvent::Frame(OwnerFrame::SettingsChanged))
    );
}

#[tokio::test]
async fn the_pong_that_answers_a_ping_is_not_surfaced() {
    let (listener, hub) = listen().await;
    let mut stream = owner_stream_with(hub, Duration::from_millis(20));
    let mut server = soon(accept(&listener)).await;
    assert_eq!(soon(text(&mut server)).await, "ping");
    server.send(Message::text("pong")).await.unwrap();
    server
        .send(Message::text(r#"{"type":"settings_changed"}"#))
        .await
        .unwrap();
    assert_eq!(soon(stream.recv()).await, Some(StreamEvent::Connected));
    assert_eq!(
        soon(stream.recv()).await,
        Some(StreamEvent::Frame(OwnerFrame::SettingsChanged))
    );
}
