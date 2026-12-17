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

mod pushers {
    use std::sync::{Arc, Mutex};

    use ndarray::Array2;
    use rasl_graph::{PushRefusal, PushSink, Pusher};
    use rasl_signal::{Frame, MatrixPayload};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Vec<usize>>>, bool);

    impl PushSink for Recorder {
        fn push(&self, slot: usize, _frame: Frame) {
            self.0.lock().unwrap().push(vec![slot]);
        }
        fn push_all(&self, frames: Vec<(usize, Frame)>) -> Result<(), Vec<(usize, Frame)>> {
            if self.1 {
                return Err(frames);
            }
            self.0
                .lock()
                .unwrap()
                .push(frames.into_iter().map(|(s, _)| s).collect());
            Ok(())
        }
    }

    fn frame() -> Frame {
        Frame::new("t", 0.0, MatrixPayload::new(Array2::zeros((1, 1))))
    }

    #[test]
    fn a_batch_goes_to_its_runtime_in_one_call_and_mixed_runtimes_are_refused() {
        let one = Arc::new(Recorder::default());
        let other = Arc::new(Recorder::default());
        let (a, b) = (Pusher::new(one.clone(), 0), Pusher::new(one.clone(), 1));
        a.push(frame());
        Pusher::push_all(vec![(a.clone(), frame()), (b, frame())]).unwrap();
        assert_eq!(*one.0.lock().unwrap(), vec![vec![0], vec![0, 1]]);
        let stranger = Pusher::new(other.clone(), 0);
        let refused = Pusher::push_all(vec![(a, frame()), (stranger, frame())]).unwrap_err();
        assert_eq!(refused.reason, PushRefusal::MixedRuntimes);
        assert_eq!(refused.frames.len(), 2); // handed back, nothing lost
        assert!(other.0.lock().unwrap().is_empty());
        assert!(Pusher::push_all(Vec::new()).is_ok());
    }

    #[test]
    fn a_full_runtime_hands_the_batch_back_with_its_pushers() {
        let full = Arc::new(Recorder(Mutex::default(), true));
        let (a, b) = (Pusher::new(full.clone(), 3), Pusher::new(full.clone(), 4));
        let refused = Pusher::push_all(vec![(a, frame()), (b, frame())]).unwrap_err();
        assert_eq!(refused.reason, PushRefusal::Full);
        assert_eq!(
            refused.to_string(),
            "the runtime has no room for another batch"
        );
        assert_eq!(refused.frames.len(), 2);
    }
}
