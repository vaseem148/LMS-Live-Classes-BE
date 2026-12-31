//! Who is where and when. Nobody can teach in two rooms at once, and nobody can listen in two either.

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub class: i64,
    pub course: i64,
    /// 0 as long as nobody teaches the course.
    pub teacher: i64,
    /// Seconds since 1970.
    pub starts: i64,
    pub minutes: i64,
}

impl Slot {
    pub fn ends(&self) -> i64 {
        self.starts + self.minutes * 60
    }
    pub fn meets(&self, other: &Self) -> bool {
        self.starts < other.ends() && other.starts < self.ends()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Clash {
    /// The teacher has this class at the same time.
    Teacher { class: i64 },
    /// So many learners of the course would have to be in this one as well.
    Learners { class: i64, course: i64, count: usize },
}

/// Everything that speaks against a new class. `both` says how many learners two courses have in common.
pub fn clashes(new: &Slot, others: &[Slot], both: impl Fn(i64, i64) -> usize) -> Vec<Clash> {
    let mut found = Vec::new();
    for other in others.iter().filter(|other| other.class != new.class && other.meets(new)) {
        if new.teacher != 0 && other.teacher == new.teacher {
            found.push(Clash::Teacher { class: other.class });
        }
        let count = if other.course == new.course { 0 } else { both(new.course, other.course) };
        if count > 0 {
            found.push(Clash::Learners { class: other.class, course: other.course, count });
        }
    }
    found
}

/// The next beginnings, on the half hour, at which nothing speaks against the class.
pub fn free(new: &Slot, others: &[Slot], both: impl Fn(i64, i64) -> usize, count: usize) -> Vec<i64> {
    let half = 30 * 60;
    let first = (new.starts.max(0) as u64).div_ceil(half as u64) as i64 * half;
    let at = (0..48 * 7).map(|n| first + n * half);
    let good = |starts: &i64| clashes(&Slot { starts: *starts, ..new.clone() }, others, &both).is_empty();
    at.filter(good).take(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(class: i64, course: i64, teacher: i64, starts: i64) -> Slot {
        Slot { class, course, teacher, starts: starts * 60, minutes: 45 }
    }
    fn both(a: i64, b: i64) -> usize {
        if a.min(b) == 1 && a.max(b) == 2 { 3 } else { 0 }
    }

    #[test]
    fn one_after_the_other_is_no_clash() {
        let others = [slot(1, 1, 10, 600), slot(2, 2, 11, 700)];
        assert!(clashes(&slot(9, 1, 10, 645), &others, both).is_empty());
        assert_eq!(clashes(&slot(9, 3, 10, 644), &others, both), [Clash::Teacher { class: 1 }]);
        assert_eq!(clashes(&slot(9, 1, 12, 700), &others, both), [Clash::Learners { class: 2, course: 2, count: 3 }]);
        // Moving a class does not collide with itself.
        assert!(clashes(&slot(1, 1, 10, 610), &others, both).is_empty());
        // Two courses that nobody teaches do not have the same teacher.
        assert!(clashes(&slot(9, 3, 0, 600), &[slot(1, 1, 0, 600)], both).is_empty());
    }

    #[test]
    fn it_finds_the_next_free_half_hour() {
        let others = [slot(1, 1, 10, 600), slot(2, 2, 11, 660)];
        assert_eq!(free(&slot(9, 1, 10, 601), &others, both, 2), [720 * 60, 750 * 60]);
        assert_eq!(free(&slot(9, 3, 12, 601), &others, both, 1), [630 * 60]);
    }
}
