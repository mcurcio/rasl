//! What the MQTT session logs about a subscription the broker refuses. In its own test binary:
//! tracing decides once for the whole process whether a log line is wanted, so a test that
//! reads the log cannot share one with tests that run beside it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_devices::mqtt::{BrokerConfig, MqttSession, RumqttcSession};

mod common;
use common::scripted::ScriptedBroker;

/// The `event` and `reason` of each log line about a subscription.
#[derive(Default, Clone)]
struct SubscribeLog(Arc<Mutex<Vec<String>>>);

impl tracing::field::Visit for SubscribeLog {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "reason" || value.starts_with("mqtt_subscribe") {
            self.0.lock().unwrap().push(value.to_string());
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl tracing::Subscriber for SubscribeLog {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("rasl_devices")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_run_of_refusals_is_logged_once_and_its_end_once() {
    let log = SubscribeLog::default();
    tracing::subscriber::set_global_default(log.clone()).unwrap();
    let broker = ScriptedBroker::new().await;
    let client_id = "refused";
    let topic = format!("{client_id}/switch");
    broker.refuse(&topic, 2);
    let config = BrokerConfig {
        host: "127.0.0.1".into(),
        port: broker.port,
        tls: None,
        login: None,
        client_id: client_id.into(),
    };
    let session = RumqttcSession::open(&config).await.unwrap();
    let _subscription = session.subscribe(&topic, Arc::new(|_| {})).unwrap();
    for _ in 0..500 {
        if log.0.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *log.0.lock().unwrap(),
        [
            "mqtt_subscribe_failed",
            "refused_by_broker",
            "mqtt_subscribe_recovered"
        ]
    );
    session.close().await;
}
