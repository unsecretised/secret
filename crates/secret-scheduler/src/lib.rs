//! Decides which waiting chats may start. No database and no clock here: the
//! caller passes in what is waiting, what is running, and the load.

mod load;

use std::collections::HashMap;

use uuid::Uuid;

pub use load::{Load, LoadSource, Metric, Smoother, SystemLoad};

/// What a chat needs before it can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Runs on this machine, limited by its load.
    Local,
    /// Runs elsewhere, limited by how many the endpoint accepts at once.
    Remote(Uuid),
}

#[derive(Debug, Clone, Copy)]
pub struct Waiting {
    pub lane: Lane,
    /// For [`Lane::Remote`].
    pub max_concurrent: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Running {
    pub lane: Lane,
    pub seconds: f64,
}

/// Whether one more local chat fits, assuming each takes an equal share of
/// the load. Without a reading, only one runs at a time.
pub fn fits(running: usize, load: Option<f64>) -> bool {
    if running == 0 {
        return true;
    }
    let Some(load) = load else { return false };
    load / running as f64 * (running + 1) as f64 <= 100.0
}

/// Picks what to start now, as indexes into `waiting`, which is in order of
/// service. Within a lane nobody is overtaken. A busy lane does not hold up
/// the others.
pub fn plan(
    waiting: &[Waiting],
    running: &[Running],
    load: Option<f64>,
    warm_up_seconds: f64,
) -> Vec<usize> {
    let mut count: HashMap<Lane, usize> = HashMap::new();
    for r in running {
        *count.entry(r.lane).or_default() += 1;
    }
    // A chat that just started does not show in the load yet, so a second one
    // would be judged on a number that is too low.
    let mut warming = running
        .iter()
        .any(|r| r.lane == Lane::Local && r.seconds < warm_up_seconds);
    let mut start = Vec::new();
    for (i, w) in waiting.iter().enumerate() {
        let count = count.entry(w.lane).or_default();
        let ok = match w.lane {
            Lane::Local => !warming && fits(*count, load),
            Lane::Remote(_) => *count < w.max_concurrent,
        };
        if ok {
            *count += 1;
            start.push(i);
            warming |= w.lane == Lane::Local;
        }
    }
    start
}

/// Each waiting chat's place in its own lane, from 1.
pub fn positions(waiting: &[Waiting]) -> Vec<usize> {
    let mut count: HashMap<Lane, usize> = HashMap::new();
    waiting
        .iter()
        .map(|w| {
            let n = count.entry(w.lane).or_default();
            *n += 1;
            *n
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: Waiting = Waiting {
        lane: Lane::Local,
        max_concurrent: 1,
    };

    fn remote(id: u128, max_concurrent: usize) -> Waiting {
        Waiting {
            lane: Lane::Remote(Uuid::from_u128(id)),
            max_concurrent,
        }
    }

    fn running(lane: Lane, seconds: f64) -> Running {
        Running { lane, seconds }
    }

    #[test]
    fn the_projection_decides() {
        assert!(fits(0, Some(100.0)), "an idle queue always starts");
        assert!(fits(1, Some(40.0)), "40% becomes 80%");
        assert!(!fits(1, Some(55.0)), "55% becomes 110%");
        assert!(fits(1, Some(50.0)), "exactly full is allowed");
        assert!(fits(3, Some(75.0)));
        assert!(!fits(3, Some(76.0)));
        assert!(!fits(1, None), "unknown load");
    }

    #[test]
    fn only_one_local_chat_starts_at_a_time() {
        assert_eq!(plan(&[LOCAL, LOCAL], &[], Some(0.0), 10.0), [0]);
        let warm = [running(Lane::Local, 9.0)];
        assert!(plan(&[LOCAL], &warm, Some(1.0), 10.0).is_empty());
        let settled = [running(Lane::Local, 11.0)];
        assert_eq!(plan(&[LOCAL, LOCAL], &settled, Some(1.0), 10.0), [0]);
        assert!(plan(&[LOCAL], &settled, Some(60.0), 10.0).is_empty());
    }

    #[test]
    fn remote_limits_are_per_endpoint_and_lanes_are_independent() {
        let waiting = [
            LOCAL,
            remote(1, 2),
            remote(1, 2),
            remote(2, 1),
            remote(1, 2),
        ];
        let busy = [
            running(Lane::Local, 99.0),
            running(Lane::Remote(Uuid::from_u128(1)), 0.0),
        ];
        assert_eq!(plan(&waiting, &busy, Some(90.0), 10.0), [1, 3]);
        assert_eq!(positions(&waiting), [1, 1, 2, 1, 3]);
    }
}
