//! The show-to-I/O handoff: latest wins in a mailbox, every value arrives in a queue, and a
//! show-side writer wakes nobody until the bell rings.

use std::time::Duration;

use rasl_graph::mailbox::{mailbox, queue, Bell};
use rasl_graph::testing::alloc::{allocations, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[tokio::test]
async fn a_mailbox_reader_gets_the_newest_value_and_waits_for_the_next() {
    let (mut tx, mut rx) = mailbox([0u8; 4], &Bell::immediate());
    tx.put(|slot| slot.fill(1));
    tx.put(|slot| slot.fill(2));
    assert_eq!(*rx.next().await, [2; 4]);
    let (_, new) = rx.latest();
    assert!(!new);
    let reader = tokio::spawn(async move { *rx.next().await });
    tokio::task::yield_now().await;
    tx.put(|slot| slot.fill(3));
    assert_eq!(reader.await.unwrap(), [3; 4]);
}

#[tokio::test]
async fn a_queue_delivers_every_value_in_order_and_refuses_when_full() {
    let (mut tx, mut rx) = queue::<[u8; 2]>(2, &Bell::immediate());
    tx.put([1, 1]).unwrap();
    tx.put([2, 2]).unwrap();
    assert_eq!(tx.put([3, 3]), Err([3, 3]));
    assert_eq!(rx.next().await, Some([1, 1]));
    assert_eq!(rx.try_next(), Some([2, 2]));
    let reader = tokio::spawn(async move { rx.next().await });
    tokio::task::yield_now().await;
    drop(tx);
    assert_eq!(reader.await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relayed_writer_wakes_its_reader_only_when_the_bell_rings() {
    let (bell, relay) = Bell::relayed();
    let relay = std::thread::spawn(move || relay.run());
    let (mut tx, mut rx) = mailbox(0u32, &bell);
    let (mut qtx, mut qrx) = queue::<u32>(4, &bell);
    let reader = tokio::spawn(async move { (*rx.next().await, qrx.next().await) });
    tokio::time::sleep(Duration::from_millis(20)).await;
    tx.put(|v| *v = 7);
    qtx.put(8).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!reader.is_finished(), "woken before the ring");
    bell.ring();
    let got = tokio::time::timeout(Duration::from_secs(5), reader).await;
    assert_eq!(got.unwrap().unwrap(), (7, Some(8)));
    bell.close();
    relay.join().unwrap();
}

#[test]
fn the_show_side_of_a_relayed_bell_allocates_nothing() {
    let (bell, relay) = Bell::relayed();
    let (mut tx, _rx) = mailbox([0f32; 512], &bell);
    let (mut qtx, mut qrx) = queue::<[u8; 64]>(8, &bell);
    let calls = allocations(|| {
        for i in 0..100u8 {
            tx.put(|slot| slot.fill(f32::from(i)));
            qtx.put([i; 64]).unwrap();
            bell.ring();
            qrx.try_next();
        }
    });
    assert_eq!(calls, 0);
    relay.wake_marked();
}
