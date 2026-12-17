//! The lease contract: a hold is given back once, hooks are one per key and go with the key.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rasl_graph::testing::{test_context_with, UnsharedResources};
use rasl_graph::{EndOfTick, ResourceError, ResourceKey, TickContext, Wiring};

struct Count(AtomicUsize);

impl EndOfTick for Count {
    fn end_tick(&self, _tick: &TickContext) -> Result<(), ResourceError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn key() -> ResourceKey {
    ResourceKey {
        kind: "test.socket".into(),
        params: vec!["5568".into()],
    }
}

#[tokio::test]
async fn two_holders_share_one_hook_and_release_each_hold_once() {
    let resources = Arc::new(UnsharedResources::default());
    let ctx = test_context_with("a", Wiring::default(), Arc::clone(&resources));
    let open = || -> rasl_graph::node::context::OpenFn {
        Box::new(|| {
            Box::pin(async { Ok(Arc::new(7u16) as rasl_graph::node::context::SharedResource) })
        })
    };
    let close = || -> rasl_graph::node::context::CloseFn { Box::new(|_| Box::pin(async {})) };
    let a = ctx.acquire(key(), open(), close()).await.unwrap();
    let b = ctx.acquire(key(), open(), close()).await.unwrap();
    assert_eq!(*a.get::<u16>().unwrap(), 7);
    assert!(a.get::<u32>().is_none());
    assert_eq!(resources.held(&key()), 2);

    let first = Arc::new(Count(AtomicUsize::new(0)));
    let second = Arc::new(Count(AtomicUsize::new(0)));
    a.on_end_tick(first.clone());
    b.on_end_tick(second.clone());
    let tick = TickContext {
        tick: 0,
        t: 0.0,
        dt: 0.0,
        wall_time: 0.0,
    };
    resources.end_tick(&tick).unwrap();
    assert_eq!(
        (
            first.0.load(Ordering::SeqCst),
            second.0.load(Ordering::SeqCst)
        ),
        (1, 0)
    );

    a.release().await;
    assert_eq!(resources.held(&key()), 1);
    resources.end_tick(&tick).unwrap();
    assert_eq!(first.0.load(Ordering::SeqCst), 2);
    b.release().await;
    assert_eq!(resources.held(&key()), 0);
    resources.end_tick(&tick).unwrap();
    assert_eq!(first.0.load(Ordering::SeqCst), 2);
}
