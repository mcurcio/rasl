//! An in-process MQTT broker (rumqttd) for the tests, with a plain listener, one that asks for
//! a login, and one over TLS with a certificate from a CA made for the test run; a TCP relay
//! in front of it that can be cut and restored, one that can hold the broker's replies; and a
//! second client that publishes and reads retained messages.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, QoS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// The in-process broker's listeners.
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
        let (plain, auth, tls) = (free_port(), free_port(), free_port());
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
        for port in [plain, auth, tls] {
            for _ in 0..200 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Broker {
            plain,
            auth,
            tls,
            ca,
            other_ca,
        }
    })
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
    pub async fn to(upstream: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refusing = Arc::new(AtomicBool::new(false));
        let pipes: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        let (r, p) = (Arc::clone(&refusing), Arc::clone(&pipes));
        let accept = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                if r.load(Ordering::SeqCst) {
                    continue; // dropped: closed at once
                }
                let pipe = tokio::spawn(async move {
                    if let Ok(mut outbound) = TcpStream::connect(("127.0.0.1", upstream)).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
                p.lock().unwrap().push(pipe);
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

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
        self.cut();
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
    let (client, mut eventloop) = AsyncClient::new(options, 10);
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
    let _ = client.disconnect().await;
    let _ = tokio::time::timeout(Duration::from_millis(200), eventloop.poll()).await;
    found
}

/// Publish from another client, through `port`, and wait for the broker's acknowledgement.
pub async fn publish_on(port: u16, topic: &str, payload: &[u8], retain: bool) {
    let mut options = MqttOptions::new(unique("peer"), "127.0.0.1", port);
    options.set_max_packet_size(1024 * 1024, 1024 * 1024);
    let (client, mut eventloop) = AsyncClient::new(options, 10);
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
    let _ = client.disconnect().await;
    let _ = tokio::time::timeout(Duration::from_millis(200), eventloop.poll()).await;
}
