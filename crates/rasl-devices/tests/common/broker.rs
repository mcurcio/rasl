//! An in-process MQTT broker (rumqttd) for the tests, with a plain listener, one that asks for
//! a login, and one over TLS with a certificate from a CA made for the test run, each reached
//! through a front (below); a TCP relay to it that can be cut and restored, one that can hold
//! the broker's replies; and a second client that publishes and reads retained messages.
//!
//! The fronts work around a rumqttd 0.20.0 bug. The router frees a connection's id when it
//! takes the client's DISCONNECT (`src/router/routing.rs:869`), and its slab gives the id to
//! the next connection; if the broker read the client's TCP close before the router dropped the
//! link, the old connection's task then sends `Event::Disconnect` with the old id
//! (`src/server/broker.rs:599`), which disconnects the new connection. When that one is still
//! connecting, its task returns with its will handler left behind (`broker.rs:566`), and the
//! next connect with its client id panics in `try_send(..).unwrap()` (`broker.rs:544`) holding
//! `will_handlers`: the poisoned lock then fails every later connect (`broker.rs:538`). So no
//! client's close reaches the broker once it can have connected: a front, and a [`Relay`],
//! keep the broker's side open until the broker closes it (after a DISCONNECT, at once), and
//! only [`Relay::cut`] closes it first. Their connections run on the broker's runtime, so a
//! test's end closes none of them. A client that leaves without a DISCONNECT stays connected
//! until the broker's keep-alive runs out: a test that wants the last will cuts a [`Relay`].

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rumqttc::{AsyncClient, Event, EventLoop, Incoming, MqttOptions, NetworkOptions, QoS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// The in-process broker's listeners, each through a front.
pub struct Broker {
    /// The plain listener.
    pub plain: u16,
    /// The listener that asks for [`USER`] and [`PASSWORD`].
    pub auth: u16,
    /// The TLS listener, for [`TLS_HOST`], which asks for [`USER`] and [`PASSWORD`].
    pub tls: u16,
    /// The CA (PEM file) that signed the TLS listener's certificate.
    pub ca: PathBuf,
    /// A CA (PEM file) that did not.
    pub other_ca: PathBuf,
    /// The broker's own plain listener, with no front: for [`Relay`] only.
    direct: u16,
    /// Runs the fronts' and relays' connections, for the whole test binary.
    runtime: tokio::runtime::Runtime,
}

/// The name the TLS listener's certificate is for.
pub const TLS_HOST: &str = "localhost";

/// A CA, and a certificate for [`TLS_HOST`] (and 127.0.0.1) that it signs, written as PEM
/// files to `dir`: (CA, certificate, key).
fn certificates(dir: &std::path::Path, name: &str) -> (PathBuf, PathBuf, PathBuf) {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, format!("rasl test CA {name}"));
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let server = CertificateParams::new(vec![TLS_HOST.to_string(), "127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let path = |file: &str| dir.join(format!("{name}-{file}.pem"));
    std::fs::write(path("ca"), ca.pem()).unwrap();
    std::fs::write(path("cert"), server.pem()).unwrap();
    std::fs::write(path("key"), key.serialize_pem()).unwrap();
    (path("ca"), path("cert"), path("key"))
}

pub const USER: &str = "rasl";
pub const PASSWORD: &str = "test-password";

pub fn free_port() -> u16 {
    StdTcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// One broker for the whole test binary, on its own threads (rumqttd runs until the process
/// ends). Tests keep apart by client id and topics.
pub fn broker() -> &'static Broker {
    static BROKER: OnceLock<Broker> = OnceLock::new();
    BROKER.get_or_init(|| {
        use rumqttd::{Config, ConnectionSettings, RouterConfig, ServerSettings, TlsConfig};
        // The fronts' listeners and then the broker's ports, all bound at once: no two the same
        let listen = || StdTcpListener::bind("127.0.0.1:0").unwrap();
        let fronts = [listen(), listen(), listen()];
        let [plain, auth, tls] =
            [listen(), listen(), listen()].map(|l| l.local_addr().unwrap().port());
        let [front_plain, front_auth, front_tls] =
            fronts.each_ref().map(|l| l.local_addr().unwrap().port());
        let fronts = fronts
            .into_iter()
            .zip([(plain, false), (auth, false), (tls, true)]);
        let dir = std::env::temp_dir().join(format!("rasl-mqtt-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ca, cert, key) = certificates(&dir, "broker");
        let (other_ca, _, _) = certificates(&dir, "other");
        let server = |name: &str,
                      port: u16,
                      auth: Option<HashMap<String, String>>,
                      tls: Option<TlsConfig>| ServerSettings {
            name: name.into(),
            listen: SocketAddr::from(([127, 0, 0, 1], port)),
            tls,
            next_connection_delay_ms: 0,
            connections: ConnectionSettings {
                connection_timeout_ms: 5000,
                max_payload_size: 1024 * 1024,
                max_inflight_count: 100,
                auth,
                external_auth: None,
                dynamic_filters: true,
            },
        };
        let users = HashMap::from([(USER.to_string(), PASSWORD.to_string())]);
        let config = Config {
            router: RouterConfig {
                max_connections: 1000,
                max_outgoing_packet_count: 200,
                max_segment_size: 100 * 1024 * 1024,
                max_segment_count: 10,
                ..RouterConfig::default()
            },
            v4: Some(HashMap::from([
                ("plain".to_string(), server("plain", plain, None, None)),
                (
                    "auth".to_string(),
                    server("auth", auth, Some(users.clone()), None),
                ),
                (
                    "tls".to_string(),
                    server(
                        "tls",
                        tls,
                        Some(users),
                        Some(TlsConfig::Rustls {
                            capath: None,
                            certpath: cert.to_string_lossy().into_owned(),
                            keypath: key.to_string_lossy().into_owned(),
                        }),
                    ),
                ),
            ])),
            ..Config::default()
        };
        std::thread::spawn(move || {
            let mut broker = rumqttd::Broker::new(config);
            broker.start().expect("the broker runs");
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        for (listener, (upstream, tls)) in fronts {
            listener.set_nonblocking(true).unwrap();
            runtime.spawn(async move {
                front(TcpListener::from_std(listener).unwrap(), upstream, tls).await;
            });
        }
        for port in [plain, auth, tls] {
            for _ in 0..200 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Broker {
            plain: front_plain,
            auth: front_auth,
            tls: front_tls,
            ca,
            other_ca,
            direct: plain,
            runtime,
        }
    })
}

/// Accept connections for the broker's listener on `upstream` (`tls`: its TLS one), and pass
/// each one with [`pipe`].
async fn front(listener: TcpListener, upstream: u16, tls: bool) {
    while let Ok((client, _)) = listener.accept().await {
        tokio::spawn(async move {
            if let Ok(broker) = TcpStream::connect(("127.0.0.1", upstream)).await {
                let handshake = tls.then(TlsHandshake::default);
                pipe(client, broker, handshake).await;
            }
        });
    }
}

/// Pass bytes both ways between `client` and `broker` until the broker closes. The client's
/// close (or reset) is not passed on: the broker's side stays open until the broker closes it.
/// Over TLS (`handshake`), a close before the client has finished its handshake passes at
/// once: rumqttd makes the handshake in its accept loop (`src/server/broker.rs:403`), so one
/// that waits for a client that is gone stops the listener.
async fn pipe(client: TcpStream, broker: TcpStream, mut handshake: Option<TlsHandshake>) {
    // Passed on as they come: no added wait for an acknowledgement (Nagle)
    for stream in [&client, &broker] {
        stream.set_nodelay(true).unwrap();
    }
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_broker, mut to_broker) = broker.into_split();
    // Passes on what the client sends; once it closes, whether to hold the broker's side open
    let up = async {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n @ 1..) = from_client.read(&mut buf).await {
            if let Some(handshake) = &mut handshake {
                handshake.read(&buf[..n]);
            }
            if to_broker.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        handshake.is_none_or(|h| h.finished)
    };
    // Reads the broker to its close, even once the client is gone
    let down = async {
        let mut buf = vec![0u8; 64 * 1024];
        let mut client_open = true;
        while let Ok(n @ 1..) = from_broker.read(&mut buf).await {
            if client_open && to_client.write_all(&buf[..n]).await.is_err() {
                client_open = false;
            }
        }
    };
    tokio::pin!(down);
    tokio::select! {
        () = &mut down => {}
        hold = up => {
            if hold {
                down.await;
            }
        }
    }
}

/// What a TLS client has sent, record by record: whether it has finished its handshake, which
/// it has once it sends an application-data record (in TLS 1.3 its Finished is one).
#[derive(Default)]
struct TlsHandshake {
    finished: bool,
    /// The record header read so far.
    header: Vec<u8>,
    /// What is left of the record's body.
    body: usize,
}

impl TlsHandshake {
    fn read(&mut self, mut bytes: &[u8]) {
        const APPLICATION_DATA: u8 = 23;
        while !self.finished && !bytes.is_empty() {
            if self.body > 0 {
                let n = self.body.min(bytes.len());
                self.body -= n;
                bytes = &bytes[n..];
                continue;
            }
            self.header.push(bytes[0]);
            bytes = &bytes[1..];
            if let [kind, _, _, high, low] = self.header[..] {
                self.finished = kind == APPLICATION_DATA;
                self.body = usize::from(u16::from_be_bytes([high, low]));
                self.header.clear();
            }
        }
    }
}

/// A relay for one connection to the broker that passes the broker's first reply (the
/// CONNACK) and then holds everything else the broker sends until [`HoldingRelay::release`]:
/// the client is connected, and waits for the broker to acknowledge what it sent next.
pub struct HoldingRelay {
    pub port: u16,
    /// Told when the client sends something after the CONNACK reached it.
    pub spoke_after_connack: Arc<Notify>,
    release: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl HoldingRelay {
    pub async fn to(upstream: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let spoke_after_connack = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (spoke, released) = (Arc::clone(&spoke_after_connack), Arc::clone(&release));
        let task = tokio::spawn(async move {
            let (inbound, _) = listener.accept().await.unwrap();
            let outbound = TcpStream::connect(("127.0.0.1", upstream)).await.unwrap();
            let (mut from_client, mut to_client) = inbound.into_split();
            let (mut from_broker, mut to_broker) = outbound.into_split();
            let connacked = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&connacked);
            let up = tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                while let Ok(n @ 1..) = from_client.read(&mut buf).await {
                    if seen.load(Ordering::SeqCst) {
                        spoke.notify_one();
                    }
                    if to_broker.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            });
            let mut buf = vec![0u8; 64 * 1024];
            if let Ok(n @ 1..) = from_broker.read(&mut buf).await {
                // Marked first: the client answers the CONNACK only once it has it
                connacked.store(true, Ordering::SeqCst);
                to_client.write_all(&buf[..n]).await.unwrap();
                released.notified().await;
                while let Ok(n @ 1..) = from_broker.read(&mut buf).await {
                    if to_client.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
            up.abort();
        });
        Self {
            port,
            spoke_after_connack,
            release,
            task,
        }
    }

    /// Pass what the broker sends from now on.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

impl Drop for HoldingRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A TCP relay to the broker that can be cut (every connection dropped, new ones refused)
/// and restored.
pub struct Relay {
    pub port: u16,
    pub refusing: Arc<AtomicBool>,
    pipes: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl Relay {
    /// A relay to the broker's plain listener, on the broker's runtime.
    pub async fn new() -> Self {
        let upstream = broker().direct;
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let refusing = Arc::new(AtomicBool::new(false));
        let pipes: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        let (r, p) = (Arc::clone(&refusing), Arc::clone(&pipes));
        let accept = broker().runtime.spawn(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            while let Ok((inbound, _)) = listener.accept().await {
                if r.load(Ordering::SeqCst) {
                    continue; // dropped: closed at once
                }
                let task = tokio::spawn(async move {
                    if let Ok(outbound) = TcpStream::connect(("127.0.0.1", upstream)).await {
                        pipe(inbound, outbound, None).await;
                    }
                });
                p.lock().unwrap().push(task);
            }
        });
        Self {
            port,
            refusing,
            pipes,
            accept,
        }
    }

    /// Drop every connection without a goodbye and refuse new ones.
    pub fn cut(&self) {
        self.refusing.store(true, Ordering::SeqCst);
        for pipe in self.pipes.lock().unwrap().drain(..) {
            pipe.abort();
        }
    }

    /// Accept connections again.
    pub fn restore(&self) {
        self.refusing.store(false, Ordering::SeqCst);
    }
}

/// Stops accepting; each connection ends when the broker closes it.
impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

/// A client id no other test uses.
pub fn unique(prefix: &str) -> String {
    format!("{prefix}{}", NEXT_ID.fetch_add(1, Ordering::SeqCst))
}

/// The retained message on `topic`, as a new subscriber sees it, asked through `port`.
pub async fn retained_on(port: u16, topic: &str) -> Option<Vec<u8>> {
    let mut options = MqttOptions::new(unique("peer"), "127.0.0.1", port);
    options.set_keep_alive(Duration::from_secs(5));
    let (client, mut eventloop) = peer(options);
    client.subscribe(topic, QoS::AtLeastOnce).await.unwrap();
    let found = tokio::time::timeout(Duration::from_secs(2), async {
        let mut subscribed = false;
        loop {
            let wait = if subscribed {
                Duration::from_millis(300)
            } else {
                Duration::from_secs(2)
            };
            match tokio::time::timeout(wait, eventloop.poll()).await {
                Ok(Ok(Event::Incoming(Incoming::SubAck(_)))) => subscribed = true,
                Ok(Ok(Event::Incoming(Incoming::Publish(p)))) if p.retain => {
                    return Some(p.payload.to_vec())
                }
                Ok(Ok(_)) => {}
                Ok(Err(_)) | Err(_) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten();
    sign_off(&client, &mut eventloop).await;
    found
}

/// Publish from another client, through `port`, and wait for the broker's acknowledgement.
pub async fn publish_on(port: u16, topic: &str, payload: &[u8], retain: bool) {
    let mut options = MqttOptions::new(unique("peer"), "127.0.0.1", port);
    options.set_max_packet_size(1024 * 1024, 1024 * 1024);
    let (client, mut eventloop) = peer(options);
    client
        .publish(topic, QoS::AtLeastOnce, retain, payload.to_vec())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Incoming::PubAck(_))) => return,
                Ok(_) => {}
                Err(e) => panic!("the peer cannot publish: {e}"),
            }
        }
    })
    .await
    .expect("acknowledged");
    sign_off(&client, &mut eventloop).await;
}

/// A second client, with `options`, that sends each packet at once (no Nagle).
fn peer(options: MqttOptions) -> (AsyncClient, EventLoop) {
    let (client, mut eventloop) = AsyncClient::new(options, 10);
    let mut network = NetworkOptions::new();
    network.set_tcp_nodelay(true);
    eventloop.set_network_options(network);
    (client, eventloop)
}

/// Disconnect cleanly: send the DISCONNECT and read on until the broker closes the connection
/// (at most 2 s), as the session does.
async fn sign_off(client: &AsyncClient, eventloop: &mut EventLoop) {
    let _ = client.disconnect().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while eventloop.poll().await.is_ok() {}
    })
    .await;
}
