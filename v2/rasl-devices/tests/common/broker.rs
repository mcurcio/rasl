//! An in-process MQTT broker (rumqttd) for the tests, a TCP relay in front of it that can be
//! cut and restored, and a second client that publishes and reads retained messages.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, QoS};
use tokio::net::{TcpListener, TcpStream};

/// The in-process broker's ports: plain, and one that asks for a user and password.
pub struct Broker {
    /// The plain listener.
    pub plain: u16,
    /// The listener that asks for [`USER`] and [`PASSWORD`].
    pub auth: u16,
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
        use rumqttd::{Config, ConnectionSettings, RouterConfig, ServerSettings};
        let (plain, auth) = (free_port(), free_port());
        let server =
            |name: &str, port: u16, auth: Option<HashMap<String, String>>| ServerSettings {
                name: name.into(),
                listen: SocketAddr::from(([127, 0, 0, 1], port)),
                tls: None,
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
                ("plain".to_string(), server("plain", plain, None)),
                ("auth".to_string(), server("auth", auth, Some(users))),
            ])),
            ..Config::default()
        };
        std::thread::spawn(move || {
            let mut broker = rumqttd::Broker::new(config);
            broker.start().expect("the broker runs");
        });
        for port in [plain, auth] {
            for _ in 0..200 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Broker { plain, auth }
    })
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
