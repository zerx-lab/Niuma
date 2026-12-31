//! The two WebSockets. Each is a task that keeps one connection open for as
//! long as its handle lives.

use std::{
    future,
    hash::{BuildHasher, RandomState},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use niuma_core::model::{ClientFrame, HostFrame, LiveFrame, OwnerFrame};
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    net::TcpStream,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{self, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};

use crate::{Hub, api::HOST_HEADER, proxy};

const PING: Duration = Duration::from_secs(25);
/// A connection without any frame for this long is dead.
const SILENCE: Duration = Duration::from_secs(60);
const CONNECT: Duration = Duration::from_secs(30);
const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);
/// Frames waiting in either direction.
const QUEUE: usize = 256;

/// Names its crypto provider: rustls panics when it has to pick one and the
/// program's other dependencies have enabled a second.
pub(crate) static TLS: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("the provider has suites for the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
});

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What a stream tells its owner.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent<F> {
    Connected,
    Frame(F),
    /// Why; the stream connects again by itself.
    Disconnected(String),
    /// The token is refused. The stream has ended.
    Unauthorized,
}

/// The stream's task, stopped with the handle.
struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `/api/stream`, the app's socket.
pub struct OwnerStream {
    events: mpsc::Receiver<StreamEvent<OwnerFrame>>,
    watch: watch::Sender<Option<ClientFrame>>,
    _task: Task,
}

impl OwnerStream {
    /// The next event; none after [`StreamEvent::Unauthorized`]. Cancel safe.
    pub async fn recv(&mut self) -> Option<StreamEvent<OwnerFrame>> {
        self.events.recv().await
    }

    /// Sends the frame now or once connected, and again after every
    /// reconnect. Only the newest one is kept.
    pub fn send(&self, frame: ClientFrame) {
        self.watch.send_replace(Some(frame));
    }
}

/// `/api/host/stream`, a machine's socket.
pub struct HostStream {
    events: mpsc::Receiver<StreamEvent<HostFrame>>,
    live: mpsc::Sender<LiveFrame>,
    connected: Arc<AtomicBool>,
    _task: Task,
}

impl HostStream {
    /// The next event; none after [`StreamEvent::Unauthorized`]. Cancel safe.
    pub async fn recv(&mut self) -> Option<StreamEvent<HostFrame>> {
        self.events.recv().await
    }

    /// Whether the frame is on its way. It is dropped when disconnected or
    /// when the socket cannot keep up.
    pub fn send(&self, frame: LiveFrame) -> bool {
        self.connected.load(Ordering::Acquire) && self.live.try_send(frame).is_ok()
    }
}

/// Opens the app's stream. Needs a Tokio runtime.
pub fn owner_stream(hub: Hub) -> OwnerStream {
    owner_stream_with(hub, PING)
}

pub(crate) fn owner_stream_with(hub: Hub, ping: Duration) -> OwnerStream {
    let (events_tx, events) = mpsc::channel(QUEUE);
    let (watch, outgoing) = watch::channel(None);
    let connected = Arc::default();
    let task = tokio::spawn(run(
        hub,
        "/api/stream",
        ping,
        events_tx,
        outgoing,
        connected,
    ));
    OwnerStream {
        events,
        watch,
        _task: Task(task),
    }
}

/// Opens a machine's stream. Needs a Tokio runtime.
pub fn host_stream(hub: Hub) -> HostStream {
    let (events_tx, events) = mpsc::channel(QUEUE);
    let (live, outgoing) = mpsc::channel(QUEUE);
    let connected = Arc::<AtomicBool>::default();
    let task = tokio::spawn(run(
        hub,
        "/api/host/stream",
        PING,
        events_tx,
        outgoing,
        connected.clone(),
    ));
    HostStream {
        events,
        live,
        connected,
        _task: Task(task),
    }
}

/// What a stream sends.
trait Outgoing: Send + 'static {
    /// What a new connection starts with.
    fn opened(&mut self) -> Option<String>;

    /// The next frame to send. Cancel safe.
    fn next(&mut self) -> impl Future<Output = String> + Send;
}

fn encode(frame: &impl Serialize) -> String {
    serde_json::to_string(frame).expect("wire frames have only string keys")
}

impl Outgoing for watch::Receiver<Option<ClientFrame>> {
    fn opened(&mut self) -> Option<String> {
        self.borrow_and_update().as_ref().map(encode)
    }

    async fn next(&mut self) -> String {
        while self.changed().await.is_ok() {
            if let Some(text) = self.opened() {
                return text;
            }
        }
        future::pending().await
    }
}

impl Outgoing for mpsc::Receiver<LiveFrame> {
    fn opened(&mut self) -> Option<String> {
        // Left over from a lost connection: the transcript has moved on.
        while self.try_recv().is_ok() {}
        None
    }

    async fn next(&mut self) -> String {
        match self.recv().await {
            Some(frame) => encode(&frame),
            None => future::pending().await,
        }
    }
}

enum ConnectError {
    Unauthorized,
    Failed(String),
}

async fn connect(hub: &Hub, path: &str) -> Result<Socket, ConnectError> {
    let failed = |error: &dyn std::fmt::Display| ConnectError::Failed(error.to_string());
    // `http` becomes `ws` and `https` becomes `wss`.
    let base = hub.base();
    let url = format!("ws{}{path}", base.strip_prefix("http").unwrap_or(base));
    let mut request = url.into_client_request().map_err(|e| failed(&e))?;
    if let Some(token) = hub.token() {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| ConnectError::Unauthorized)?;
        request.headers_mut().insert(AUTHORIZATION, value);
    }
    if let Some(host) = hub.host() {
        request.headers_mut().insert(HOST_HEADER, host.clone());
    }
    let uri = request.uri();
    let host = uri
        .host()
        .ok_or_else(|| failed(&"the Worker's address has no host"))?
        .to_owned();
    let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("ws") {
        80
    } else {
        443
    });
    let handshake = async {
        let socket = proxy::dial(hub.proxy(), &host, port)
            .await
            .map_err(tungstenite::Error::Io)?;
        let tls = Connector::Rustls(Arc::clone(&TLS));
        client_async_tls_with_config(request, socket, None, Some(tls)).await
    };
    match time::timeout(CONNECT, handshake).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(tungstenite::Error::Http(response))) if response.status().as_u16() == 401 => {
            Err(ConnectError::Unauthorized)
        }
        Ok(Err(error)) => Err(failed(&error)),
        Err(elapsed) => Err(failed(&elapsed)),
    }
}

/// Connects, serves the connection, and connects again until the token is
/// refused or the handle is gone.
async fn run<F, O>(
    hub: Hub,
    path: &'static str,
    ping: Duration,
    events: mpsc::Sender<StreamEvent<F>>,
    mut outgoing: O,
    connected: Arc<AtomicBool>,
) where
    F: DeserializeOwned + Send + 'static,
    O: Outgoing,
{
    let mut delay = FIRST_DELAY;
    loop {
        let reason = match connect(&hub, path).await {
            Ok(mut socket) => {
                let first = outgoing.opened();
                connected.store(true, Ordering::Release);
                if events.send(StreamEvent::Connected).await.is_err() {
                    return;
                }
                let reason =
                    serve(&mut socket, first, ping, &events, &mut outgoing, &mut delay).await;
                connected.store(false, Ordering::Release);
                reason
            }
            Err(ConnectError::Unauthorized) => {
                // Nobody is left to tell when this fails.
                let _ = events.send(StreamEvent::Unauthorized).await;
                return;
            }
            Err(ConnectError::Failed(reason)) => reason,
        };
        if events
            .send(StreamEvent::Disconnected(reason))
            .await
            .is_err()
        {
            return;
        }
        time::sleep(jittered(delay)).await;
        delay = (delay * 2).min(MAX_DELAY);
    }
}

/// Between three quarters of `delay` and all of it, so machines cut off
/// together do not come back together.
fn jittered(delay: Duration) -> Duration {
    // A new `RandomState` has random keys: randomness without a dependency.
    let random = RandomState::new().hash_one(0u8) % 1000;
    delay * 3 / 4 + delay / 4 * random as u32 / 1000
}

/// Moves frames until the connection ends, and says why it did.
async fn serve<F: DeserializeOwned>(
    socket: &mut Socket,
    first: Option<String>,
    ping: Duration,
    events: &mpsc::Sender<StreamEvent<F>>,
    outgoing: &mut impl Outgoing,
    delay: &mut Duration,
) -> String {
    if let Some(text) = first
        && let Err(reason) = write(socket, Message::text(text)).await
    {
        return reason;
    }
    let mut pings = time::interval_at(Instant::now() + ping, ping);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut dead = Instant::now() + SILENCE;
    loop {
        let send = tokio::select! {
            message = socket.next() => {
                let text = match message {
                    None | Some(Ok(Message::Close(_))) => {
                        return "the Worker closed the connection".to_owned();
                    }
                    Some(Err(error)) => return error.to_string(),
                    Some(Ok(Message::Text(text))) => Some(text),
                    Some(Ok(_)) => None,
                };
                // The Worker answers, so the next loss is a new one.
                *delay = FIRST_DELAY;
                if let Some(text) = text
                    && text.as_str() != "pong"
                {
                    match serde_json::from_str(&text) {
                        Ok(frame) => {
                            if events.send(StreamEvent::Frame(frame)).await.is_err() {
                                return "the handle is gone".to_owned();
                            }
                        }
                        // A newer Worker may send types this version does not know.
                        Err(error) => tracing::warn!("skipping a frame: {error}"),
                    }
                }
                // Counted from here: a slow reader is not a dead connection.
                dead = Instant::now() + SILENCE;
                continue;
            }
            text = outgoing.next() => Message::text(text),
            _ = pings.tick() => Message::text("ping"),
            () = time::sleep_until(dead) => return "no frame for 60 s".to_owned(),
        };
        if let Err(reason) = write(socket, send).await {
            return reason;
        }
    }
}

/// A peer that stops reading must not block the stream for good.
async fn write(socket: &mut Socket, message: Message) -> Result<(), String> {
    match time::timeout(SILENCE, socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("the connection does not take data".to_owned()),
    }
}
