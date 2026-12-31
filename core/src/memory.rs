//! When to ask a question again. A question that was answered comes back shortly before it would be forgotten: after a few
//! days at first, then after weeks, and at once when the answer was wrong. The model is FSRS 4.5, which describes a memory
//! by how long it lasts (stability, in days) and how hard the question is for this learner (from 1 to 10).

use serde::{Deserialize, Serialize};

/// Learned by its authors from some hundred million answers of others.
const W: [f64; 17] = [
    0.4872, 1.4003, 3.7145, 13.8206, 5.1618, 1.2298, 0.8975, 0.031, 1.6474, 0.1367, 1.0461, 2.1072, 0.0793, 0.3246,
    1.587, 0.2272, 2.8755,
];
const DECAY: f64 = -0.5;
const FACTOR: f64 = 19.0 / 81.0;
/// A question comes back when nine of ten learners would still know it.
const WANTED: f64 = 0.9;
const LONGEST: f64 = 365.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grade {
    /// Not known.
    Again,
    /// Known, but with half of the points or after long thinking.
    Hard,
    Good,
}

impl Grade {
    /// From the points for an answer, and how many seconds it took.
    pub fn of(points: f64, seconds: f64) -> Self {
        match points {
            p if p < 0.5 => Self::Again,
            p if p < 1.0 || seconds > 60.0 => Self::Hard,
            _ => Self::Good,
        }
    }
    fn number(self) -> f64 {
        match self {
            Self::Again => 1.0,
            Self::Hard => 2.0,
            Self::Good => 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    pub stability: f64,
    pub difficulty: f64,
}

fn first_difficulty(grade: Grade) -> f64 {
    W[4] - (grade.number() - 3.0) * W[5]
}

impl Trace {
    pub fn first(grade: Grade) -> Self {
        Self { stability: W[grade.number() as usize - 1], difficulty: first_difficulty(grade).clamp(1.0, 10.0) }
    }

    /// How likely the answer is still known after so many days.
    pub fn left(&self, days: f64) -> f64 {
        (1.0 + FACTOR * days.max(0.0) / self.stability).powf(DECAY)
    }

    /// The same question, answered again after so many days.
    pub fn next(&self, days: f64, grade: Grade) -> Self {
        let (s, d, r) = (self.stability, self.difficulty, self.left(days));
        let stability = if grade == Grade::Again {
            let short = W[11] * d.powf(-W[12]) * ((s + 1.0).powf(W[13]) - 1.0) * (W[14] * (1.0 - r)).exp();
            short.min(s)
        } else {
            let slow = if grade == Grade::Hard { W[15] } else { 1.0 };
            s * (1.0 + W[8].exp() * (11.0 - d) * s.powf(-W[9]) * ((W[10] * (1.0 - r)).exp() - 1.0) * slow)
        };
        let moved = d - W[6] * (grade.number() - 3.0);
        let difficulty = W[7] * first_difficulty(Grade::Good) + (1.0 - W[7]) * moved;
        Self { stability: stability.max(0.1), difficulty: difficulty.clamp(1.0, 10.0) }
    }

    /// The days until the question comes back.
    pub fn rest(&self) -> f64 {
        let days = self.stability / FACTOR * (WANTED.powf(1.0 / DECAY) - 1.0);
        days.clamp(1.0, LONGEST).round()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_comes_back_when_nine_of_ten_still_know_it() {
        let trace = Trace { stability: 20.0, difficulty: 5.0 };
        assert!((trace.left(0.0) - 1.0).abs() < 1e-9);
        assert!((trace.left(20.0) - 0.9).abs() < 1e-9);
        assert!((trace.rest() - 20.0).abs() < 1e-9);
        assert!(trace.left(200.0) < 0.6);
    }

    #[test]
    fn the_pauses_get_longer_as_long_as_it_is_known() {
        let mut trace = Trace::first(Grade::Good);
        let mut rests = vec![trace.rest()];
        for _ in 0..5 {
            trace = trace.next(trace.rest(), Grade::Good);
            rests.push(trace.rest());
        }
        assert_eq!(rests, [4.0, 15.0, 49.0, 146.0, LONGEST, LONGEST]);
        let forgotten = trace.next(trace.rest(), Grade::Again);
        assert!(forgotten.rest() < 20.0 && forgotten.difficulty > trace.difficulty, "{forgotten:?}");
    }

    #[test]
    fn hard_is_between_wrong_and_right() {
        let trace = Trace::first(Grade::Good).next(4.0, Grade::Good);
        let [again, hard, good] =
            [Grade::Again, Grade::Hard, Grade::Good].map(|grade| trace.next(9.0, grade).stability);
        assert!(again < hard && hard < good, "{again} {hard} {good}");
        assert_eq!(
            [Grade::of(0.3, 5.0), Grade::of(0.6, 5.0), Grade::of(1.0, 90.0)],
            [Grade::Again, Grade::Hard, Grade::Hard]
        );
        assert_eq!(Grade::of(1.0, 12.0), Grade::Good);
    }

    #[test]
    fn numbers_stay_numbers() {
        let mut dice = crate::Dice::new(3);
        for _ in 0..200 {
            let mut trace = Trace::first(Grade::Hard);
            for _ in 0..60 {
                let grade = [Grade::Again, Grade::Hard, Grade::Good][dice.below(3)];
                trace = trace.next(dice.between(0.0, 400.0), grade);
                assert!(trace.stability.is_finite() && trace.stability > 0.0);
                assert!((1.0..=10.0).contains(&trace.difficulty));
                assert!((1.0..=LONGEST).contains(&trace.rest()));
            }
        }
    }
}
