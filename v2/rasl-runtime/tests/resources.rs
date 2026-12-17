//! ResourceRegistry: shared, reference-counted resources that live no longer than the
//! runtime. A port of `tests/runtime/test_resources.py`; each test keeps its Python name.

use std::sync::{Arc, Mutex};

use rasl_graph::node::context::{CloseFn, OpenFn, SharedResource};
use rasl_graph::{EndOfTick, ResourceError, ResourceKey, Resources, TickContext};
use rasl_runtime::{ResourceHolder, ResourceRegistry};
use tokio::sync::Notify;

fn key(kind: &str, params: &[&str]) -> ResourceKey {
    ResourceKey {
        kind: kind.into(),
        params: params.iter().map(|p| p.to_string()).collect(),
    }
}

fn thing() -> ResourceKey {
    key("test.thing", &["a", "1"])
}

type Events = Arc<Mutex<Vec<String>>>;

/// Opens and closes named resources, recording each call in order.
#[derive(Clone, Default)]
struct Tracker {
    events: Events,
}

impl Tracker {
    fn opener(&self, name: &str) -> OpenFn {
        self.opener_with(name, None, None)
    }

    fn opener_with(&self, name: &str, wait: Option<Arc<Notify>>, fail: Option<&str>) -> OpenFn {
        let (events, name, fail) = (
            Arc::clone(&self.events),
            name.to_string(),
            fail.map(String::from),
        );
        Box::new(move || {
            Box::pin(async move {
                events.lock().unwrap().push(format!("open {name}"));
                if let Some(wait) = wait {
                    wait.notified().await;
                }
                if let Some(message) = fail {
                    return Err(ResourceError(message));
                }
                Ok(Arc::new(name) as SharedResource)
            })
        })
    }

    fn close(&self) -> CloseFn {
        let events = Arc::clone(&self.events);
        Box::new(move |value| {
            Box::pin(async move {
                let name = value.downcast_ref::<String>().cloned().unwrap_or_default();
                events.lock().unwrap().push(format!("close {name}"));
            })
        })
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

fn name(value: &SharedResource) -> String {
    value.downcast_ref::<String>().unwrap().clone()
}

#[tokio::test]
async fn test_holders_share_one_resource_and_the_last_release_closes_it() {
    let (registry, t) = (ResourceRegistry::new(), Tracker::default());
    let first = registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    let second = registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &second) && name(&first) == "thing");
    registry.release(&thing()).await;
    assert_eq!(t.events(), vec!["open thing"]);
    registry.release(&thing()).await;
    assert_eq!(t.events(), vec!["open thing", "close thing"]);
}

/// Each node holds its resources through its own [`ResourceHolder`], as each Python lease
/// is its own: a second release by one holder does nothing.
#[tokio::test]
async fn test_releasing_twice_counts_once() {
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let first = ResourceHolder::new(Arc::clone(&registry));
    let second = ResourceHolder::new(Arc::clone(&registry));
    first
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    second
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    first.release(&thing()).await;
    first.release(&thing()).await;
    assert_eq!(t.events(), vec!["open thing"]);
    second.release(&thing()).await;
    assert_eq!(t.events().last().map(String::as_str), Some("close thing"));
}

/// A holder that never acquired a key cannot release someone else's hold on it (a node's
/// `stop` after its `start` failed before acquiring).
#[tokio::test]
async fn test_a_holder_cannot_release_what_it_never_acquired() {
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let holder = ResourceHolder::new(Arc::clone(&registry));
    let stranger = ResourceHolder::new(Arc::clone(&registry));
    holder
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    stranger.release(&thing()).await;
    assert_eq!(registry.holders(&thing()), Some(1));
    assert_eq!(holder.held(), vec![(thing(), 1)]);
    holder.release(&thing()).await;
    assert!(holder.held().is_empty());
    assert_eq!(t.events(), vec!["open thing", "close thing"]);
}

#[tokio::test]
async fn test_different_keys_are_different_resources() {
    let (registry, t) = (ResourceRegistry::new(), Tracker::default());
    let a = registry
        .acquire(key("test.thing", &["1"]), t.opener("a"), t.close())
        .await
        .unwrap();
    let b = registry
        .acquire(key("test.thing", &["2"]), t.opener("b"), t.close())
        .await
        .unwrap();
    assert_eq!((name(&a), name(&b)), ("a".into(), "b".into()));
}

#[tokio::test]
async fn test_a_resource_released_during_a_swap_closes_only_if_not_taken_up_again() {
    let (registry, t) = (ResourceRegistry::new(), Tracker::default());
    let other = key("test.other", &[]);
    registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    registry
        .acquire(other.clone(), t.opener("other"), t.close())
        .await
        .unwrap();
    registry.begin_deferring();
    registry.release(&thing()).await; // the old node stops...
    registry.release(&other).await;
    assert!(!t.events().contains(&"close thing".to_string()));
    registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap(); // ...and its successor starts
    registry.end_deferring().await;
    assert_eq!(t.events(), vec!["open thing", "open other", "close other"]);
    registry.release(&thing()).await;
    assert_eq!(t.events().last().unwrap(), "close thing");
}

#[tokio::test]
async fn test_a_failed_open_reaches_every_waiter_and_the_next_acquire_retries() {
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let gate = Arc::new(Notify::new());
    let first = {
        let (registry, t, gate) = (Arc::clone(&registry), t.clone(), Arc::clone(&gate));
        tokio::spawn(async move {
            registry
                .acquire(
                    thing(),
                    t.opener_with("thing", Some(gate), Some("in use")),
                    t.close(),
                )
                .await
                .err()
                .map(|e| e.0)
        })
    };
    tokio::task::yield_now().await;
    let second = {
        let (registry, t) = (Arc::clone(&registry), t.clone());
        tokio::spawn(async move {
            registry
                .acquire(
                    thing(),
                    t.opener_with("thing", None, Some("in use")),
                    t.close(),
                )
                .await
                .err()
                .map(|e| e.0)
        })
    };
    tokio::task::yield_now().await;
    gate.notify_one();
    let errors = vec![first.await.unwrap(), second.await.unwrap()];
    assert_eq!(
        errors,
        vec![Some("in use".to_string()), Some("in use".to_string())]
    );
    assert_eq!(t.events(), vec!["open thing"]); // the second caller waited on the first open
    let again = registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    assert_eq!(name(&again), "thing");
}

#[tokio::test]
async fn test_a_cancelled_opener_does_not_cancel_its_waiters() {
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let never = Arc::new(Notify::new());
    let opener = {
        let (registry, t) = (Arc::clone(&registry), t.clone());
        tokio::spawn(async move {
            let _ = registry
                .acquire(
                    thing(),
                    t.opener_with("first", Some(never), None),
                    t.close(),
                )
                .await;
        })
    };
    tokio::task::yield_now().await;
    let waiter = {
        let (registry, t) = (Arc::clone(&registry), t.clone());
        tokio::spawn(async move {
            name(
                &registry
                    .acquire(thing(), t.opener("second"), t.close())
                    .await
                    .unwrap(),
            )
        })
    };
    tokio::task::yield_now().await;
    opener.abort();
    assert_eq!(waiter.await.unwrap(), "second");
    assert_eq!(t.events(), vec!["open first", "open second"]);
}

#[tokio::test]
async fn test_close_all_waits_for_an_open_in_progress_and_never_closes_an_unopened_value() {
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let gate = Arc::new(Notify::new());
    let opening = {
        let (registry, t, gate) = (Arc::clone(&registry), t.clone(), Arc::clone(&gate));
        tokio::spawn(async move {
            registry
                .acquire(thing(), t.opener_with("thing", Some(gate), None), t.close())
                .await
                .is_ok()
        })
    };
    tokio::task::yield_now().await;
    let finish = tokio::spawn(async move {
        tokio::task::yield_now().await;
        gate.notify_one();
    });
    registry.close_all().await;
    finish.await.unwrap();
    assert!(opening.await.unwrap());
    assert_eq!(t.events(), vec!["open thing", "close thing"]);
}

#[tokio::test]
async fn test_a_release_after_close_all_does_nothing() {
    let (registry, t) = (ResourceRegistry::new(), Tracker::default());
    registry
        .acquire(thing(), t.opener("thing"), t.close())
        .await
        .unwrap();
    registry.close_all().await;
    registry.release(&thing()).await;
    assert_eq!(t.events(), vec!["open thing", "close thing"]);
}

#[tokio::test]
async fn test_close_all_closes_a_dependent_before_what_it_depends_on() {
    // An output whose open acquires its sender opens after it, so it closes first
    let (registry, t) = (Arc::new(ResourceRegistry::new()), Tracker::default());
    let (sender, output) = (key("test.sender", &[]), key("test.output", &[]));
    // Someone else holds the sender first, so it opened earlier than the output
    registry
        .acquire(sender.clone(), t.opener("sender"), t.close())
        .await
        .unwrap();
    let open_output: OpenFn = {
        let (registry, t, sender) = (Arc::clone(&registry), t.clone(), sender.clone());
        Box::new(move || {
            Box::pin(async move {
                registry
                    .acquire(sender, t.opener("sender"), t.close())
                    .await?;
                t.events.lock().unwrap().push("open output".into());
                Ok(Arc::new("output".to_string()) as SharedResource)
            })
        })
    };
    let close_output: CloseFn = {
        let (registry, t) = (Arc::clone(&registry), t.clone());
        Box::new(move |_| {
            Box::pin(async move {
                t.events
                    .lock()
                    .unwrap()
                    .push("close output (sends termination through the sender)".into());
                registry.release(&sender).await;
            })
        })
    };
    registry
        .acquire(output, open_output, close_output)
        .await
        .unwrap();
    // the first sender hold is leaked on purpose
    registry.close_all().await;
    assert_eq!(
        t.events(),
        vec![
            "open sender",
            "open output",
            "close output (sends termination through the sender)",
            "close sender"
        ]
    );
}

#[tokio::test]
async fn test_acquiring_a_resource_that_is_closing_waits_and_opens_it_afresh() {
    let registry = Arc::new(ResourceRegistry::new());
    let events: Events = Arc::default();
    let (closing, finish_close) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let count = Arc::new(Mutex::new(0));
    let open = || -> OpenFn {
        let (events, count) = (Arc::clone(&events), Arc::clone(&count));
        Box::new(move || {
            Box::pin(async move {
                let n = {
                    let mut c = count.lock().unwrap();
                    *c += 1;
                    *c
                };
                events.lock().unwrap().push(format!("open {n}"));
                Ok(Arc::new(n) as SharedResource)
            })
        })
    };
    let close = || -> CloseFn {
        let (events, closing, finish_close) = (
            Arc::clone(&events),
            Arc::clone(&closing),
            Arc::clone(&finish_close),
        );
        Box::new(move |value| {
            Box::pin(async move {
                let n = *value.downcast_ref::<i32>().unwrap();
                events.lock().unwrap().push(format!("closing {n}"));
                closing.notify_one();
                finish_close.notified().await;
                events.lock().unwrap().push(format!("closed {n}"));
            })
        })
    };
    registry.acquire(thing(), open(), close()).await.unwrap();
    let releasing = {
        let registry = Arc::clone(&registry);
        tokio::spawn(async move { registry.release(&thing()).await })
    };
    closing.notified().await;
    let reacquire = {
        let (registry, events, open, close) =
            (Arc::clone(&registry), Arc::clone(&events), open(), close());
        tokio::spawn(async move {
            let again = registry.acquire(thing(), open, close).await.unwrap();
            events
                .lock()
                .unwrap()
                .push(format!("got {}", again.downcast_ref::<i32>().unwrap()));
        })
    };
    tokio::task::yield_now().await;
    finish_close.notify_one();
    releasing.await.unwrap();
    reacquire.await.unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        vec!["open 1", "closing 1", "closed 1", "open 2", "got 2"]
    );
}

#[tokio::test]
async fn test_a_close_that_raises_is_logged_and_the_resource_forgotten() {
    let registry = ResourceRegistry::new();
    let open = || -> OpenFn {
        Box::new(|| Box::pin(async { Ok(Arc::new("x".to_string()) as SharedResource) }))
    };
    let close = || -> CloseFn { Box::new(|_| Box::pin(async { panic!("boom") })) };
    registry.acquire(thing(), open(), close()).await.unwrap();
    registry.release(&thing()).await;
    let again = registry.acquire(thing(), open(), close()).await.unwrap();
    assert_eq!(name(&again), "x");
}

#[tokio::test]
async fn test_nested_deferral_closes_only_when_the_outermost_ends() {
    for nesting in [1, 2] {
        let (registry, t) = (ResourceRegistry::new(), Tracker::default());
        registry
            .acquire(thing(), t.opener("thing"), t.close())
            .await
            .unwrap();
        registry.begin_deferring();
        if nesting == 2 {
            registry.begin_deferring();
            registry.release(&thing()).await;
            registry.end_deferring().await;
            assert!(!t.events().contains(&"close thing".to_string()));
        } else {
            registry.release(&thing()).await;
        }
        registry.end_deferring().await;
        assert_eq!(
            t.events().last().unwrap(),
            "close thing",
            "nesting {nesting}"
        );
    }
}

mod test_end_of_tick {
    use super::*;

    struct Ticking {
        name: &'static str,
        log: Events,
        fail: bool,
    }

    impl EndOfTick for Ticking {
        fn end_tick(&self, _tick: &TickContext) {
            self.log.lock().unwrap().push(self.name.into());
            assert!(!self.fail, "unreachable");
        }
    }

    async fn open(
        registry: &ResourceRegistry,
        name: &'static str,
        hook: Option<Ticking>,
    ) -> ResourceKey {
        let k = key(&format!("test.{name}"), &[]);
        registry
            .acquire(
                k.clone(),
                Box::new(|| Box::pin(async { Ok(Arc::new(()) as SharedResource) })),
                Box::new(|_| Box::pin(async {})),
            )
            .await
            .unwrap();
        if let Some(hook) = hook {
            registry.on_end_tick(&k, Arc::new(hook));
        }
        k
    }

    fn tick() -> TickContext {
        TickContext {
            tick: 0,
            t: 0.0,
            dt: 0.0,
            wall_time: 0.0,
        }
    }

    #[tokio::test]
    async fn test_open_resources_with_end_tick_are_called_in_open_order() {
        let (registry, log) = (ResourceRegistry::new(), Events::default());
        open(
            &registry,
            "a",
            Some(Ticking {
                name: "a",
                log: Arc::clone(&log),
                fail: false,
            }),
        )
        .await;
        open(&registry, "plain", None).await;
        open(
            &registry,
            "b",
            Some(Ticking {
                name: "b",
                log: Arc::clone(&log),
                fail: false,
            }),
        )
        .await;
        registry.end_tick(&tick());
        assert_eq!(*log.lock().unwrap(), vec!["a", "b"]);
    }

    /// EndOfTick returns nothing in Rust; a hook that panics stands for Python's raising one.
    #[tokio::test]
    async fn test_one_that_raises_does_not_stop_the_others() {
        let (registry, log) = (ResourceRegistry::new(), Events::default());
        open(
            &registry,
            "a",
            Some(Ticking {
                name: "a",
                log: Arc::clone(&log),
                fail: true,
            }),
        )
        .await;
        open(
            &registry,
            "b",
            Some(Ticking {
                name: "b",
                log: Arc::clone(&log),
                fail: false,
            }),
        )
        .await;
        registry.end_tick(&tick());
        registry.end_tick(&tick());
        assert_eq!(*log.lock().unwrap(), vec!["a", "b", "a", "b"]);
    }

    #[tokio::test]
    async fn test_a_closed_resource_is_not_called() {
        let (registry, log) = (ResourceRegistry::new(), Events::default());
        let k = open(
            &registry,
            "a",
            Some(Ticking {
                name: "a",
                log: Arc::clone(&log),
                fail: false,
            }),
        )
        .await;
        registry.release(&k).await;
        registry.end_tick(&tick());
        assert!(log.lock().unwrap().is_empty());
    }
}
