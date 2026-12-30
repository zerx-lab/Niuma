//! The TCP connection under a WebSocket, through the proxy that the REST calls
//! use. reqwest does this itself; `tokio-tungstenite` connects directly.

use std::io;

use hyper_util::client::proxy::matcher::Intercept;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, lookup_host},
};
use tokio_socks::{IntoTargetAddr, TargetAddr, tcp::Socks5Stream};

/// The longest answer to `CONNECT` that is read.
const MAX_HEAD: usize = 8192;

/// A connection to `host:port`, direct without a proxy. An IPv6 `host` is in
/// brackets, as in a URL.
pub(crate) async fn dial(
    proxy: Option<&Intercept>,
    host: &str,
    port: u16,
) -> io::Result<TcpStream> {
    let bare = host.trim_matches(['[', ']']);
    let Some(proxy) = proxy else {
        return TcpStream::connect((bare, port)).await;
    };
    let scheme = proxy.uri().scheme_str().unwrap_or("http");
    let default_port = match scheme {
        "http" => 80,
        "socks5" | "socks5h" => 1080,
        // Connecting directly instead would disagree with the REST calls.
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("the stream cannot use a {scheme} proxy"),
            ));
        }
    };
    let server = proxy
        .uri()
        .host()
        .ok_or_else(|| io::Error::other("the proxy address has no host"))?;
    let server = (
        server.trim_matches(['[', ']']),
        proxy.uri().port_u16().unwrap_or(default_port),
    );
    let socket = TcpStream::connect(server).await?;
    if scheme == "http" {
        let auth = proxy.basic_auth().map(|value| value.as_bytes());
        return tunnel(socket, &format!("{host}:{port}"), auth).await;
    }
    // `socks5` resolves the name here, `socks5h` leaves it to the proxy.
    let target = if scheme == "socks5" {
        let address = lookup_host((bare, port)).await?.next();
        TargetAddr::Ip(address.ok_or_else(|| io::Error::other("the name has no address"))?)
    } else {
        (bare, port).into_target_addr().map_err(io::Error::other)?
    };
    let stream = match proxy.raw_auth() {
        Some((user, password)) => {
            Socks5Stream::connect_with_password_and_socket(socket, target, user, password).await
        }
        None => Socks5Stream::connect_with_socket(socket, target).await,
    };
    Ok(stream.map_err(io::Error::other)?.into_inner())
}

/// Asks an HTTP proxy to pass `socket` on to `authority`.
async fn tunnel(
    mut socket: TcpStream,
    authority: &str,
    auth: Option<&[u8]>,
) -> io::Result<TcpStream> {
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n").into_bytes();
    if let Some(auth) = auth {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(auth);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    socket.write_all(&request).await?;
    // Byte by byte: what follows the head belongs to the tunnel.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == MAX_HEAD {
            return Err(io::Error::other("the proxy's answer is too long"));
        }
        head.push(socket.read_u8().await?);
    }
    let status = head.split(|&byte| byte == b' ').nth(1);
    if status.is_some_and(|status| status.starts_with(b"2")) {
        return Ok(socket);
    }
    let line = head.split(|&byte| byte == b'\r').next().unwrap_or_default();
    Err(io::Error::other(format!(
        "the proxy refused the tunnel: {}",
        String::from_utf8_lossy(line)
    )))
}
