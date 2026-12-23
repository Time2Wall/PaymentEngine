//! Slows down whoever sends more than a fair share.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// How far a sender may run ahead of its rate, so that short bursts pass freely.
const BURST: Duration = Duration::from_secs(1);

/// The rate of one sender or client.
#[derive(Default)]
pub struct Pace {
    /// When everything sent so far would be done at the allowed rate.
    done: Option<Instant>,
}

impl Pace {
    /// Counts one row, and returns how long it has to wait.
    pub fn next(&mut self, rows_per_second: u32) -> Duration {
        let now = Instant::now();
        let start = self.done.map_or(now, |done| done.max(now));
        let row = Duration::from_secs(1).checked_div(rows_per_second);
        let done = row.and_then(|row| start.checked_add(row)).unwrap_or(start);
        self.done = Some(done);
        done.duration_since(now).saturating_sub(BURST)
    }

    /// Counts one if it needs no wait. Others cost nothing, so whoever tries too often
    /// is not kept out for longer.
    fn allows(&mut self, per_second: u32) -> bool {
        let before = self.done;
        let allowed = self.next(per_second).is_zero();
        if !allowed {
            self.done = before;
        }
        allowed
    }

    fn is_idle(&self) -> bool {
        self.done.is_none_or(|done| done <= Instant::now())
    }
}

/// All connections from one address. One program can open many, so they share a rate.
#[derive(Clone, Default)]
pub struct Sender(Arc<Mutex<Pace>>);

impl Sender {
    pub fn next(&self, rows_per_second: u32) -> Duration {
        let mut pace = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        pace.next(rows_per_second)
    }
}

/// Why an address may not connect now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refused {
    TooMany,
    TooOften,
}

/// Everyone who is connected, or was a moment ago, and how often each one connects.
#[derive(Default)]
pub struct Senders(HashMap<IpAddr, (Sender, Pace)>);

impl Senders {
    /// Adds a connection, unless the address has too many or connects too often.
    pub fn connect(
        &mut self,
        address: IpAddr,
        connections: usize,
        per_second: u32,
    ) -> Result<Sender, Refused> {
        let (sender, attempts) = self.0.entry(network(address)).or_default();
        if !attempts.allows(per_second) {
            Err(Refused::TooOften)
        // Every open connection holds a copy, and so does the table.
        } else if Arc::strong_count(&sender.0) > connections {
            Err(Refused::TooMany)
        } else {
            Ok(sender.clone())
        }
    }

    /// Drops who has left, but not before the rate has recovered. Otherwise a sender
    /// could start afresh by connecting again.
    pub fn forget_idle(&mut self) {
        self.0.retain(|_, (sender, attempts)| {
            let lines = sender.0.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::strong_count(&sender.0) > 1 || !lines.is_idle() || !attempts.is_idle()
        });
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

/// One household or company usually gets a whole IPv6 network of this size, so it
/// counts as one address.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => {
            let [a, b, c, d, ..] = address.segments();
            IpAddr::from([a, b, c, d, 0, 0, 0, 0])
        }
        address @ IpAddr::V4(_) => address,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_free_and_then_the_rate_holds() {
        let mut pace = Pace::default();
        let free = (0..100).filter(|_| pace.next(100).is_zero()).count();
        assert_eq!(free, 100);
        let waits: Vec<_> = (0..200).map(|_| pace.next(100)).collect();
        let last = waits.last().copied().unwrap_or_default();
        assert!(last > Duration::from_millis(1_800), "{last:?}");
        assert!(last <= Duration::from_secs(2), "{last:?}");
    }

    #[test]
    fn connecting_again_does_not_reset_the_rate() {
        let address = IpAddr::from([192, 0, 2, 1]);
        let mut senders = Senders::default();
        let used = senders.connect(address, 1, 0);
        assert_eq!(senders.connect(address, 1, 0).err(), Some(Refused::TooMany));
        let waits = used.map(|sender| (0..30).map(|_| sender.next(10)).max());
        assert!(waits.is_ok_and(|wait| wait.is_some_and(|wait| !wait.is_zero())));

        senders.forget_idle();
        let again = senders.connect(address, 1, 0);
        assert!(again.is_ok_and(|sender| !sender.next(10).is_zero()));
    }

    #[test]
    fn connecting_too_often_is_refused_and_trying_does_not_make_it_worse() {
        let address = IpAddr::from([192, 0, 2, 1]);
        let mut senders = Senders::default();
        let refused = (0..1_000).filter_map(|_| senders.connect(address, 1, 20).err());
        let refused = refused
            .filter(|reason| *reason == Refused::TooOften)
            .count();
        assert!((970..=980).contains(&refused), "{refused}");
        senders.forget_idle();
        assert_eq!(senders.len(), 1);
        std::thread::sleep(Duration::from_millis(100));
        assert!(senders.connect(address, 1, 20).is_ok());
    }

    #[test]
    fn one_ipv6_network_counts_as_one_address() {
        let of = |text: &str| text.parse().map(network).ok();
        assert_eq!(of("2001:db8::1"), of("2001:db8::ffff:0:0:2"));
        assert_ne!(of("2001:db8::1"), of("2001:db8:0:1::1"));
        assert_eq!(of("::ffff:192.0.2.1"), of("192.0.2.1"));
        assert_ne!(of("192.0.2.1"), of("192.0.2.2"));
    }
}
