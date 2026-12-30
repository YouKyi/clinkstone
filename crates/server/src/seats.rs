//! Connection seats. For lack of a seat, the oldest connection that has not given the
//! password gives up its own: thousands of silent connections do not close the API to the bot.
use std::{
    collections::VecDeque,
    future::Future,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;

#[derive(Default)]
pub struct Seat {
    trusted: AtomicBool,
    evicted: Notify,
}
impl Seat {
    /// The password has been given: this connection will no longer be closed for another one.
    pub fn trust(&self) {
        self.trusted.store(true, Ordering::Relaxed)
    }
    pub fn trusted(&self) -> bool {
        self.trusted.load(Ordering::Relaxed)
    }
    /// Abandons `connection` if its seat is taken back.
    pub async fn hold(&self, connection: impl Future) {
        tokio::select! {
            _ = connection => (),
            _ = self.evicted.notified() => (),
        }
    }
}

pub struct Seats {
    max: usize,
    taken: VecDeque<Weak<Seat>>,
}
impl Seats {
    pub fn new(max: usize) -> Self {
        Self {
            max,
            taken: VecDeque::new(),
        }
    }
    /// `None` when all the seats belong to known clients.
    pub fn take(&mut self) -> Option<Arc<Seat>> {
        if self.taken.len() >= self.max {
            self.taken.retain(|s| s.strong_count() != 0);
        }
        if self.taken.len() >= self.max {
            let (at, guest) = self
                .taken
                .iter()
                .enumerate()
                .filter_map(|(i, s)| Some((i, s.upgrade()?)))
                .find(|(_, s)| !s.trusted())?;
            guest.evicted.notify_one();
            self.taken.remove(at);
        }
        let seat = Arc::new(Seat::default());
        self.taken.push_back(Arc::downgrade(&seat));
        Some(seat)
    }
}

#[tokio::test]
async fn silent_guests_leave_first() {
    let mut seats = Seats::new(2);
    let silent = seats.take().unwrap();
    let bot = seats.take().unwrap();
    bot.trust();
    let next = seats.take().expect("the silent visitor's seat");
    let wait = std::time::Duration::from_secs(1);
    tokio::time::timeout(wait, silent.hold(std::future::pending::<()>()))
        .await
        .expect("visitor closed");
    next.trust();
    assert!(seats.take().is_none(), "known clients remain");
    drop(bot);
    assert!(seats.take().is_some(), "seat released");
}
