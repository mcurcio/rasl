//! A small scripted MQTT broker, for what rumqttd cannot be made to do: refuse a subscription
//! (SUBACK return code 0x80). It knows exact topics only (no wildcards), and acknowledges
//! every publish without passing it on: a test sends with [`ScriptedBroker::send`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use bytes::BytesMut;
use rumqttc::{
    ConnAck, ConnectReturnCode, Packet, PubAck, Publish, QoS, SubAck, SubscribeReasonCode, UnsubAck,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// Refuse a filter every time it is asked for ([`ScriptedBroker::refuse`]).
pub const ALWAYS: usize = usize::MAX;

const MAX_PACKET: usize = 1024 * 1024;

#[derive(Default)]
struct Script {
    /// Subscribes still to refuse, by filter.
    refusals: BTreeMap<String, usize>,
    /// Retained messages, by topic.
    retained: BTreeMap<String, Vec<u8>>,
    /// Every filter asked for, in order, over all connections.
    asked: Vec<String>,
    /// Filters granted on the newest connection.
    granted: BTreeSet<String>,
    /// Connections accepted so far.
    connections: usize,
    /// Messages to the newest connection.
    outgoing: Option<mpsc::UnboundedSender<Publish>>,
}

/// The broker; dropping it ends it.
pub struct ScriptedBroker {
    /// The port it listens on, on 127.0.0.1.
    pub port: u16,
    script: Arc<Mutex<Script>>,
    task: tokio::task::JoinHandle<()>,
}

impl ScriptedBroker {
    /// A broker that grants everything until told otherwise.
    pub async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let script: Arc<Mutex<Script>> = Arc::default();
        let shared = Arc::clone(&script);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared)));
            }
        });
        Self { port, script, task }
    }

    /// Refuse the next `times` subscribes to `filter`.
    pub fn refuse(&self, filter: &str, times: usize) {
        let mut script = self.script.lock().unwrap();
        script.refusals.insert(filter.into(), times);
    }

    /// Keep `payload` as `topic`'s retained message, and send it to the client now if the
    /// client is subscribed.
    pub fn send(&self, topic: &str, payload: &[u8]) {
        let mut script = self.script.lock().unwrap();
        script.retained.insert(topic.into(), payload.to_vec());
        if script.granted.contains(topic) {
            let live = Publish::new(topic, QoS::AtMostOnce, payload);
            let _ = script.outgoing.as_ref().unwrap().send(live);
        }
    }

    /// How often `filter` was asked for.
    pub fn asked(&self, filter: &str) -> usize {
        let script = self.script.lock().unwrap();
        script.asked.iter().filter(|f| *f == filter).count()
    }

    /// Whether the client is subscribed to `topic`.
    pub fn holds(&self, topic: &str) -> bool {
        self.script.lock().unwrap().granted.contains(topic)
    }

    /// How many connections were made.
    pub fn connections(&self) -> usize {
        self.script.lock().unwrap().connections
    }
}

impl Drop for ScriptedBroker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve one client until it leaves.
async fn serve(mut stream: TcpStream, script: Arc<Mutex<Script>>) {
    stream.set_nodelay(true).unwrap();
    let (sender, mut outgoing) = mpsc::unbounded_channel();
    {
        let mut script = script.lock().unwrap();
        script.connections += 1;
        script.granted.clear();
        script.outgoing = Some(sender);
    }
    let mut input = BytesMut::new();
    loop {
        let mut replies = Vec::new();
        tokio::select! {
            read = stream.read_buf(&mut input) => {
                if !matches!(read, Ok(1..)) {
                    return;
                }
                while let Ok(packet) = Packet::read(&mut input, MAX_PACKET) {
                    if packet == Packet::Disconnect {
                        return;
                    }
                    answer(packet, &mut script.lock().unwrap(), &mut replies);
                }
            }
            Some(live) = outgoing.recv() => replies.push(Packet::Publish(live)),
        }
        let mut output = BytesMut::new();
        for reply in replies {
            reply.write(&mut output, MAX_PACKET).unwrap();
        }
        if stream.write_all(&output).await.is_err() {
            return;
        }
    }
}

/// What the broker sends back for `packet`.
fn answer(packet: Packet, script: &mut Script, replies: &mut Vec<Packet>) {
    match packet {
        Packet::Connect(_) => {
            let ack = ConnAck::new(ConnectReturnCode::Success, false);
            replies.push(Packet::ConnAck(ack));
        }
        Packet::Publish(p) => replies.push(Packet::PubAck(PubAck::new(p.pkid))),
        Packet::PingReq => replies.push(Packet::PingResp),
        Packet::Unsubscribe(u) => {
            for topic in &u.topics {
                script.granted.remove(topic);
            }
            replies.push(Packet::UnsubAck(UnsubAck::new(u.pkid)));
        }
        Packet::Subscribe(s) => {
            let mut codes = Vec::new();
            let mut retained = Vec::new();
            for filter in s.filters {
                script.asked.push(filter.path.clone());
                let left = script.refusals.entry(filter.path.clone()).or_default();
                if *left > 0 {
                    if *left != ALWAYS {
                        *left -= 1;
                    }
                    codes.push(SubscribeReasonCode::Failure);
                    continue;
                }
                codes.push(SubscribeReasonCode::Success(filter.qos));
                if let Some(payload) = script.retained.get(&filter.path) {
                    let mut publish =
                        Publish::new(&filter.path, QoS::AtMostOnce, payload.as_slice());
                    publish.retain = true;
                    retained.push(Packet::Publish(publish));
                }
                script.granted.insert(filter.path);
            }
            replies.push(Packet::SubAck(SubAck::new(s.pkid, codes)));
            replies.append(&mut retained);
        }
        _ => {}
    }
}
