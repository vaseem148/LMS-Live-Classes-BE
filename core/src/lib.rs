//! What happens in a class and what stays of it, without any network.
//!
//! [`lane`] is how a class is written down. [`room`] is everything in a class that is not the teacher's voice or chalk: who
//! is there, hands, votes, questions. [`crowd`] plays learners for whoever wants to practise. [`mark`] knows the answers,
//! [`memory`] when to ask again, [`heard`] who has listened to what, and [`certificate`] what the school signs.

pub mod certificate;
pub mod crowd;
pub mod heard;
pub mod lane;
pub mod mark;
pub mod memory;
pub mod room;
pub mod timetable;

/// A small generator of numbers that look random and are the same every time. Good for shuffling, useless for secrets.
#[derive(Clone, Debug)]
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        let mut dice = Self(seed ^ 0x9e37_79b9_7f4a_7c15);
        dice.roll();
        dice
    }
    /// One number made of several, the same for the same parts and another one for others.
    pub fn seed(parts: &[u64]) -> u64 {
        let mix = |all: u64, part: &u64| (all.rotate_left(23) ^ part).wrapping_mul(0xff51_afd7_ed55_8ccd);
        parts.iter().fold(0x2545_f491_4f6c_dd1d, mix)
    }

    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// From 0 to 1, without the 1.
    pub fn part(&mut self) -> f64 {
        (self.roll() >> 11) as f64 / (1_u64 << 53) as f64
    }
    pub fn below(&mut self, most: usize) -> usize {
        if most == 0 { 0 } else { (self.roll() % most as u64) as usize }
    }
    pub fn between(&mut self, low: f64, high: f64) -> f64 {
        low + self.part() * (high - low)
    }
    pub fn yes(&mut self, share: f64) -> bool {
        self.part() < share
    }
    pub fn shuffle<T>(&mut self, all: &mut [T]) {
        for i in (1..all.len()).rev() {
            all.swap(i, self.below(i + 1));
        }
    }
    /// One of them, the heavy ones more often.
    pub fn pick(&mut self, weights: &[f64]) -> usize {
        let mut left = self.part() * weights.iter().sum::<f64>();
        for (i, weight) in weights.iter().enumerate() {
            left -= weight;
            if left < 0.0 {
                return i;
            }
        }
        weights.len().saturating_sub(1)
    }
}
