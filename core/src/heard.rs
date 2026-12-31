//! Who has listened to what. Every second of a class is one bit, no matter whether somebody was there, came later and
//! listened faster, or took the class again a week after.

use std::ops::Range;

/// Learners who listen to the recording can go up to this speed, and the one who comes late is no faster.
pub const FASTEST: f64 = 2.5;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard(pub Vec<u8>);

impl Heard {
    pub fn add(&mut self, seconds: Range<u32>) {
        let need = (seconds.end as usize).div_ceil(8);
        if self.0.len() < need {
            self.0.resize(need, 0);
        }
        for second in seconds {
            self.0[second as usize / 8] |= 1 << (second % 8);
        }
    }
    pub fn has(&self, second: u32) -> bool {
        self.0.get(second as usize / 8).is_some_and(|byte| byte >> (second % 8) & 1 == 1)
    }
    pub fn count(&self) -> u32 {
        self.0.iter().map(|byte| byte.count_ones()).sum()
    }
    /// How much of a class of so many seconds, from 0 to 1.
    pub fn share(&self, long: u32) -> f64 {
        if long == 0 {
            return 0.0;
        }
        let heard = (0..long).filter(|second| self.has(*second)).count();
        heard as f64 / f64::from(long)
    }
}

/// Nobody hears an hour in a minute. An app says what it has played, and gets it written down as long as there was time
/// enough to play it.
#[derive(Clone, Debug)]
pub struct Purse {
    seconds: f64,
    last: f64,
}

/// An app tells every ten seconds or so, and the line may have been away for a while.
const FIRST: f64 = 25.0;
const MOST: f64 = 240.0;

impl Purse {
    pub fn new(now: f64) -> Self {
        Self { seconds: FIRST, last: now }
    }
    pub fn pay(&mut self, now: f64, seconds: u32) -> bool {
        self.seconds = (self.seconds + (now - self.last).max(0.0) * FASTEST).min(MOST);
        self.last = now;
        let price = f64::from(seconds);
        let enough = price <= self.seconds;
        if enough {
            self.seconds -= price;
        }
        enough
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_counts_once() {
        let mut heard = Heard::default();
        heard.add(0..60);
        heard.add(30..90);
        heard.add(300..310);
        assert_eq!(heard.count(), 100);
        assert!(heard.has(89) && !heard.has(90) && heard.has(309) && !heard.has(100_000));
        assert!((heard.share(400) - 0.25).abs() < 1e-9);
        // What is after the end of the class is no part of it.
        assert!((heard.share(90) - 1.0).abs() < 1e-9);
        assert!(Heard::default().share(0).abs() < 1e-9);
    }

    #[test]
    fn nobody_hears_an_hour_in_a_minute() {
        let mut purse = Purse::new(0.0);
        let mut heard = 0;
        // An honest app, first catching up and then live.
        for step in 1..=60 {
            let seconds = if step < 20 { 17 } else { 10 };
            assert!(purse.pay(f64::from(step) * 10.0, seconds), "step {step}");
            heard += seconds;
        }
        assert!(heard > 600);
        // One that claims everything at once, and again, and again.
        let mut purse = Purse::new(0.0);
        assert!(!purse.pay(1.0, 3600));
        let got: u32 = (1..=60).map(|second| if purse.pay(f64::from(second), 20) { 20 } else { 0 }).sum();
        assert!(f64::from(got) <= FIRST + 60.0 * FASTEST, "{got}");
    }
}
