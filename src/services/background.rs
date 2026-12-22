//! Pekerjaan latar yang dipakai semua adaptor platform: antrean per user dan pengawas panic.

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;
use tokio::task::JoinHandle;

/// How long one message may hold up the next ones of the same user.
pub const MESSAGE_TURN: Duration = Duration::from_secs(60);

/// Wait before an adapter that panicked starts again.
pub const PANIC_RESTART_WAIT: Duration = Duration::from_secs(60);

/// Handles the messages of each user one after another. A replay delivers them all at once, and
/// each builds on the one before: an answer goes to the next open field, a document takes the
/// photos saved so far.
#[derive(Default)]
pub struct UserQueue {
    /// The newest turn of each user; it ends after all turns before it.
    last_turns: HashMap<String, JoinHandle<()>>,
}

impl UserQueue {
    /// Runs `work` in the background after the earlier messages of `user`. Work that takes
    /// longer than `turn` goes on, but no longer holds up the next message.
    pub fn push(
        &mut self,
        user: String,
        turn: Duration,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        self.last_turns.retain(|_, turn| !turn.is_finished());
        let previous = self.last_turns.remove(&user);
        let this_turn = laravel::task::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            // In a task of its own, so a panic ends neither this turn's order nor the next turn.
            let work = laravel::task::spawn(work);
            let _ = tokio::time::timeout(turn, work).await;
        });
        self.last_turns.insert(user, this_turn);
    }
}

/// Runs `start` until it returns, again after `wait` each time it panics.
pub async fn restart_after_panic<F: Future>(
    name: &str,
    start: impl Fn() -> F,
    wait: Duration,
) -> F::Output {
    loop {
        // Every run starts from scratch, so nothing half-changed is seen again.
        if let Ok(output) = AssertUnwindSafe(start()).catch_unwind().await {
            return output;
        }
        tracing::error!(
            wait_seconds = wait.as_secs(),
            "{name} berhenti karena kesalahan internal (panic), dijalankan lagi sebentar lagi"
        );
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    #[laravel::test(app = crate::testing::create)]
    async fn messages_of_one_user_take_turns() {
        let mut queue = UserQueue::default();
        let (done, mut finished) = mpsc::unbounded_channel();
        push(
            &mut queue,
            &done,
            "a",
            "a slow",
            tokio::time::sleep(Duration::from_millis(100)),
        );
        push(&mut queue, &done, "a", "a panics", async {
            panic!("part of the test")
        });
        push(&mut queue, &done, "a", "a after the panic", async {});
        push(&mut queue, &done, "b", "b", async {});
        // Another user doesn't wait; the panicking message never finishes.
        for expected in ["b", "a slow", "a after the panic"] {
            assert_eq!(finished.recv().await, Some(expected));
        }

        // Work that never ends holds up the others only for its turn, and they keep their order.
        push(&mut queue, &done, "a", "a stuck", std::future::pending());
        push(
            &mut queue,
            &done,
            "a",
            "a slow",
            tokio::time::sleep(Duration::from_millis(50)),
        );
        push(&mut queue, &done, "a", "a last", async {});
        for expected in ["a slow", "a last"] {
            assert_eq!(finished.recv().await, Some(expected));
        }

        // Finished turns are forgotten.
        for turn in queue.last_turns.values_mut() {
            let _ = turn.await;
        }
        push(&mut queue, &done, "c", "c", async {});
        assert_eq!(queue.last_turns.keys().collect::<Vec<_>>(), ["c"]);
    }

    /// Queues work for `user` that reports `name` when it is done.
    fn push(
        queue: &mut UserQueue,
        done: &mpsc::UnboundedSender<&'static str>,
        user: &str,
        name: &'static str,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let done = done.clone();
        queue.push(user.into(), Duration::from_millis(300), async move {
            work.await;
            let _ = done.send(name);
        });
    }
}
