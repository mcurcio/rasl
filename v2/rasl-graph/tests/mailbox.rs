//! The show-to-I/O handoff: latest wins in a mailbox, every value arrives in a queue.

use rasl_graph::mailbox::{mailbox, queue};

#[tokio::test]
async fn a_mailbox_reader_gets_the_newest_value_and_waits_for_the_next() {
    let (mut tx, mut rx) = mailbox([0u8; 4]);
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
    let (mut tx, mut rx) = queue::<[u8; 2]>(2);
    tx.put([1, 1]).unwrap();
    tx.put([2, 2]).unwrap();
    assert_eq!(tx.put([3, 3]), Err([3, 3]));
    assert_eq!(rx.next().await, Some([1, 1]));
    assert_eq!(rx.next().await, Some([2, 2]));
    drop(tx);
    assert_eq!(rx.next().await, None);
}
