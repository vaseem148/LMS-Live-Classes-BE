//! Questions, and what an answer is worth. The right answer never leaves the server before somebody has answered.

use serde::{Deserialize, Serialize};

use crate::Dice;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    /// A wall chart that belongs to the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
    /// Why it is so. Everybody gets to read this after the answer, also those who were right.
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Kind {
    One {
        options: Vec<String>,
        right: usize,
    },
    Many {
        options: Vec<String>,
        right: Vec<usize>,
    },
    Number {
        right: f64,
        within: f64,
        unit: String,
    },
    Word {
        right: Vec<String>,
    },
    /// The items in the right order.
    Order {
        items: Vec<String>,
    },
    /// What belongs together stands at the same place.
    Pairs {
        left: Vec<String>,
        right: Vec<String>,
    },
    /// A place on the chart, in hundredths of its width and height.
    Place {
        x: f64,
        y: f64,
        within: f64,
    },
}

/// What somebody is asked: everything but the answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Shown {
    pub kind: &'static str,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// For pairs, the side that stays where it is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// An answer, given or right. Numbers of options count in the order in which they were shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<(f64, f64)>,
}

/// What is left of the old answers when a teacher changes a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    All,
    /// The points. The options are not the ones any more that were picked.
    Points,
    /// It is another question now, and they say nothing about it.
    Nothing,
}

/// Whether everything stands where it stood, some of it in better words.
fn reworded(old: &[String], new: &[String]) -> bool {
    let same = |(a, b): (&String, &String)| a == b || !(old.contains(b) || new.contains(a));
    old.len() == new.len() && old.iter().any(|one| new.contains(one)) && old.iter().zip(new).all(same)
}

/// In which order the options are shown, the same one for the same seed.
fn mixed(count: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..count).collect();
    let mut dice = Dice::new(seed);
    dice.shuffle(&mut order);
    // In the right order it would be no question.
    if count > 1 && order.is_sorted() {
        order.rotate_left(1);
    }
    order
}

fn place(order: &[usize], item: usize) -> usize {
    order.iter().position(|one| *one == item).unwrap_or(0)
}

/// What people type for a number: with a comma or a point, with the unit behind it, in Arabic digits.
pub fn read_number(text: &str) -> Option<f64> {
    let plain = text.trim().chars().map(|c| match c {
        '٠'..='٩' => char::from(b'0' + (c as u32 - '٠' as u32) as u8),
        '٫' | ',' => '.',
        '−' | '–' => '-',
        _ => c,
    });
    let digits: String = plain.take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
    digits.parse().ok().filter(|value: &f64| value.is_finite())
}

fn plain(word: &str) -> Vec<char> {
    let kept = word.chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().to_lowercase();
    kept.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect()
}

/// Whether two words differ by one letter at most: one too many, one missing, another one, or two that changed places.
fn nearly(a: &[char], b: &[char]) -> bool {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let head = long.iter().zip(short).take_while(|(x, y)| x == y).count();
    let (l, s) = (&long[head..], &short[head..]);
    match (l.len() - s.len(), l.len()) {
        (0, 0) => true,
        (0, _) => l[1..] == s[1..] || (l.len() > 1 && l[0] == s[1] && l[1] == s[0] && l[2..] == s[2..]),
        (1, _) => l[1..] == *s,
        _ => false,
    }
}

impl Question {
    pub fn check(&self) -> Result<(), &'static str> {
        let filled = |all: &[String]| all.iter().all(|one| !one.trim().is_empty() && one.chars().count() <= 200);
        if self.text.trim().is_empty() || self.text.chars().count() > 600 || self.why.chars().count() > 900 {
            return Err("A question needs a text, and not a novel.");
        }
        let good = match &self.kind {
            Kind::One { options, right } => {
                (2..=8).contains(&options.len()) && filled(options) && *right < options.len()
            }
            Kind::Many { options, right } => {
                let known = right.iter().all(|one| *one < options.len());
                (2..=8).contains(&options.len()) && filled(options) && known && !right.is_empty()
            }
            Kind::Number { right, within, .. } => right.is_finite() && within.is_finite() && *within >= 0.0,
            Kind::Word { right } => (1..=12).contains(&right.len()) && filled(right),
            Kind::Order { items } => (2..=8).contains(&items.len()) && filled(items),
            Kind::Pairs { left, right } => {
                (2..=8).contains(&left.len()) && left.len() == right.len() && filled(left) && filled(right)
            }
            Kind::Place { x, y, within } => {
                self.chart.is_some() && [x, y, within].iter().all(|n| (0.0..=100.0).contains(*n)) && *within >= 1.0
            }
        };
        if good { Ok(()) } else { Err("Something is missing in this question.") }
    }

    pub fn show(&self, seed: u64) -> Shown {
        let some = |list: &[String]| mixed(list.len(), seed).into_iter().map(|i| list[i].clone()).collect();
        let (kind, options, left, unit) = match &self.kind {
            Kind::One { options, .. } => ("one", some(options), vec![], None),
            Kind::Many { options, .. } => ("many", some(options), vec![], None),
            Kind::Number { unit, .. } => ("number", vec![], vec![], Some(unit.clone())),
            Kind::Word { .. } => ("word", vec![], vec![], None),
            Kind::Order { items } => ("order", some(items), vec![], None),
            Kind::Pairs { left, right } => ("pairs", some(right), left.clone(), None),
            Kind::Place { .. } => ("place", vec![], vec![], None),
        };
        Shown { kind, text: self.text.clone(), chart: self.chart.clone(), options, left, unit }
    }

    /// The right answer, in the order in which this seed shows the options.
    pub fn right(&self, seed: u64) -> Answer {
        let picks = |pick| Answer { pick: Some(pick), ..Answer::default() };
        match &self.kind {
            Kind::One { options, right } => picks(vec![place(&mixed(options.len(), seed), *right)]),
            Kind::Many { options, right } => {
                let order = mixed(options.len(), seed);
                let mut pick: Vec<usize> = right.iter().map(|one| place(&order, *one)).collect();
                pick.sort_unstable();
                picks(pick)
            }
            Kind::Number { right, .. } => Answer { text: Some(format!("{right}")), ..Answer::default() },
            Kind::Word { right } => Answer { text: right.first().cloned(), ..Answer::default() },
            Kind::Order { items } | Kind::Pairs { right: items, .. } => {
                let order = mixed(items.len(), seed);
                picks((0..items.len()).map(|item| place(&order, item)).collect())
            }
            Kind::Place { x, y, .. } => Answer { at: Some((*x, *y)), ..Answer::default() },
        }
    }

    /// Which options of the question somebody has meant who has picked these of the shown ones.
    pub fn meant(&self, seed: u64, pick: &[usize]) -> Vec<usize> {
        let count = match &self.kind {
            Kind::One { options, .. } | Kind::Many { options, .. } => options.len(),
            _ => 0,
        };
        let order = mixed(count, seed);
        pick.iter().filter_map(|shown| order.get(*shown).copied()).collect()
    }

    /// What the answers to this question are still good for when it is changed into the new one.
    pub fn keeps(&self, new: &Self) -> Kept {
        let (old, was, new, is) = match (&self.kind, &new.kind) {
            (old, new) if old == new => return Kept::All,
            (Kind::Order { items: old }, Kind::Order { items: new }) if reworded(old, new) => return Kept::All,
            (Kind::Pairs { left: a, right: b }, Kind::Pairs { left: c, right: d })
                if reworded(a, c) && reworded(b, d) =>
            {
                return Kept::All;
            }
            (Kind::One { options: old, right: was }, Kind::One { options: new, right: is }) => {
                (old, &vec![*was], new, &vec![*is])
            }
            (Kind::Many { options: old, right: was }, Kind::Many { options: new, right: is }) => (old, was, new, is),
            _ => return Kept::Nothing,
        };
        let good = |options: &[String], right: &[usize], text: &String| {
            options.iter().position(|one| one == text).map(|place| right.contains(&place))
        };
        // Something that was wrong is right now, or the other way round.
        let turned = |text: &String| good(new, is, text).is_some_and(|now| Some(now) != good(old, was, text));
        let same = was.len() == is.len() && was.iter().all(|one| is.contains(one));
        let there = |place: &usize| old.get(*place).is_some_and(|text| new.contains(text));
        let found = was.len() == is.len() && was.iter().all(there);
        if old.iter().any(turned) || !old.iter().any(|one| new.contains(one)) {
            Kept::Nothing
        } else if same && reworded(old, new) {
            Kept::All
        } else if found || old.len() != new.len() {
            Kept::Points
        } else {
            Kept::Nothing
        }
    }

    /// The points for an answer, from 0 to 1.
    pub fn points(&self, seed: u64, given: &Answer) -> f64 {
        let right = self.right(seed);
        let none = Vec::new();
        let (pick, wanted) = (given.pick.as_ref().unwrap_or(&none), right.pick.as_ref().unwrap_or(&none));
        let text = given.text.as_deref().unwrap_or_default();
        let whole = |good: bool| f64::from(u8::from(good));
        match &self.kind {
            Kind::One { .. } => whole(pick == wanted),
            Kind::Many { .. } => {
                // A wrong one takes away what a right one has given, so that taking them all brings nothing.
                let hits = wanted.iter().filter(|one| pick.contains(one)).count() as f64;
                let wrong = pick.iter().filter(|one| !wanted.contains(one)).count() as f64;
                ((hits - wrong) / wanted.len() as f64).max(0.0)
            }
            Kind::Number { right, within, .. } => {
                whole(read_number(text).is_some_and(|value| (value - right).abs() <= within + 1e-9))
            }
            Kind::Word { right } => {
                let word = plain(text);
                let same = |wanted: &String| {
                    let wanted = plain(wanted);
                    word == wanted || (wanted.len() >= 5 && nearly(&word, &wanted))
                };
                whole(!word.is_empty() && right.iter().any(same))
            }
            Kind::Order { items } => {
                // How many neighbours are right. One item at the wrong place does not spoil everything.
                let mut seen = pick.clone();
                seen.sort_unstable();
                if !seen.iter().copied().eq(0..items.len()) {
                    return 0.0;
                }
                let order = mixed(items.len(), seed);
                let real: Vec<usize> = pick.iter().map(|shown| order[*shown]).collect();
                let good = real.windows(2).filter(|two| two[0] + 1 == two[1]).count();
                good as f64 / (items.len() - 1) as f64
            }
            Kind::Pairs { left, .. } => {
                let good = pick.iter().zip(wanted).filter(|(one, right)| one == right).count();
                if pick.len() == left.len() { good as f64 / left.len() as f64 } else { 0.0 }
            }
            Kind::Place { x, y, within } => whole(given.at.is_some_and(|(gx, gy)| (gx - x).hypot(gy - y) <= *within)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(kind: Kind) -> Question {
        let chart = matches!(kind, Kind::Place { .. }).then(|| "moon".to_string());
        Question { text: "What is it?".into(), chart, kind, why: "It is so.".into() }
    }
    fn words(all: &[&str]) -> Vec<String> {
        all.iter().map(ToString::to_string).collect()
    }
    fn pick(pick: &[usize]) -> Answer {
        Answer { pick: Some(pick.to_vec()), ..Answer::default() }
    }
    fn typed(text: &str) -> Answer {
        Answer { text: Some(text.into()), ..Answer::default() }
    }

    fn all() -> Vec<Question> {
        vec![
            ask(Kind::One { options: words(&["a", "b", "c", "d"]), right: 2 }),
            ask(Kind::Many { options: words(&["a", "b", "c", "d", "e"]), right: vec![0, 3] }),
            ask(Kind::Number { right: 29.5, within: 0.3, unit: "days".into() }),
            ask(Kind::Word { right: words(&["waxing gibbous", "gibbous"]) }),
            ask(Kind::Order { items: words(&["one", "two", "three", "four"]) }),
            ask(Kind::Pairs { left: words(&["1", "2", "3"]), right: words(&["I", "II", "III"]) }),
            ask(Kind::Place { x: 30.0, y: 60.0, within: 5.0 }),
        ]
    }

    #[test]
    fn the_right_answer_is_always_right() {
        for question in all() {
            assert_eq!(question.check(), Ok(()));
            for seed in 0..50 {
                assert_eq!(question.points(seed, &question.right(seed)), 1.0, "{question:?} with {seed}");
                assert_eq!(question.points(seed, &Answer::default()), 0.0, "{question:?} with {seed}");
            }
        }
    }

    #[test]
    fn the_answer_is_not_in_what_is_shown() {
        for question in all() {
            let shown = serde_json::to_value(question.show(4)).unwrap();
            for secret in ["right", "why", "within", "items", "x"] {
                assert!(shown.get(secret).is_none(), "{secret} in {shown}");
            }
        }
        // Nobody finds out from the order either.
        let order = ask(Kind::Order { items: words(&["one", "two", "three"]) });
        for seed in 0..200 {
            assert_ne!(order.show(seed).options, ["one", "two", "three"], "{seed}");
        }
    }

    #[test]
    fn it_is_known_what_somebody_has_meant() {
        let one = ask(Kind::One { options: words(&["a", "b", "c", "d"]), right: 2 });
        for seed in 0..40 {
            let shown = one.show(seed).options;
            for (i, letter) in shown.iter().enumerate() {
                assert_eq!(words(&["a", "b", "c", "d"])[one.meant(seed, &[i])[0]], *letter);
            }
            assert_eq!(one.meant(seed, &one.right(seed).pick.unwrap()), [2]);
        }
        assert!(one.meant(1, &[9]).is_empty());
    }

    #[test]
    fn a_typo_changes_nothing_and_another_right_answer_everything() {
        let one = |options: &[&str], right| ask(Kind::One { options: words(options), right });
        let old = one(&["air", "ligth", "water"], 0);
        for (new, kept) in [
            (one(&["air", "ligth", "water"], 0), Kept::All),
            (one(&["air", "light", "water"], 0), Kept::All),
            (one(&["the air", "ligth", "water"], 0), Kept::All),
            (one(&["air", "ligth", "water", "a hall"], 0), Kept::Points),
            (one(&["the air", "ligth", "water", "a hall"], 0), Kept::Points),
            (one(&["air", "water"], 0), Kept::Points),
            (one(&["air", "water", "ligth"], 0), Kept::Points),
            (one(&["water", "air", "ligth"], 1), Kept::Points),
            (one(&["air", "ligth", "water"], 2), Kept::Nothing),
            (one(&["ligth", "water"], 1), Kept::Nothing),
            (one(&["air", "ligth", "water", "a hall"], 3), Kept::Nothing),
            (one(&["red", "blue", "green"], 0), Kept::Nothing),
            (one(&["red", "blue", "green"], 1), Kept::Nothing),
            (ask(Kind::Many { options: words(&["air", "ligth", "water"]), right: vec![0] }), Kept::Nothing),
            (ask(Kind::Word { right: words(&["air"]) }), Kept::Nothing),
        ] {
            assert_eq!(old.keeps(&new), kept, "{new:?}");
        }
        let many = |options: &[&str], right| ask(Kind::Many { options: words(options), right });
        let old = many(&["air", "light", "water"], vec![0, 2]);
        assert_eq!(old.keeps(&many(&["air", "light", "watter"], vec![2, 0])), Kept::All);
        assert_eq!(old.keeps(&many(&["air", "light", "water", "a wall"], vec![0, 2])), Kept::Points);
        assert_eq!(old.keeps(&many(&["air", "light", "water"], vec![0])), Kept::Nothing);
        let order = |items: &[&str]| ask(Kind::Order { items: words(items) });
        assert_eq!(order(&["one", "tow", "three"]).keeps(&order(&["one", "two", "three"])), Kept::All);
        assert_eq!(order(&["one", "two", "three"]).keeps(&order(&["two", "one", "three"])), Kept::Nothing);
        assert_eq!(order(&["one", "two"]).keeps(&order(&["one", "two", "three"])), Kept::Nothing);
        // Another text above the same answers is a better text.
        let better = Question { text: "What carries it?".into(), ..old.clone() };
        assert_eq!(old.keeps(&better), Kept::All);
    }

    #[test]
    fn half_right_is_worth_something() {
        let many = ask(Kind::Many { options: words(&["a", "b", "c", "d", "e"]), right: vec![0, 3] });
        let right = many.right(9).pick.unwrap();
        assert_eq!(many.points(9, &pick(&right[..1])), 0.5);
        assert_eq!(many.points(9, &pick(&[0, 1, 2, 3, 4])), 0.0);
        let order = ask(Kind::Order { items: words(&["one", "two", "three", "four"]) });
        let mut near = order.right(1).pick.unwrap();
        near.rotate_left(1);
        assert!((order.points(1, &pick(&near)) - 2.0 / 3.0).abs() < 1e-9);
        for nonsense in [&[0, 0, 0, 0][..], &[7, 8, 9, 10], &[0, 1, 2]] {
            assert_eq!(order.points(1, &pick(nonsense)), 0.0);
        }
    }

    #[test]
    fn numbers_as_people_type_them() {
        let number = ask(Kind::Number { right: 29.5, within: 0.3, unit: "days".into() });
        for good in ["29.5", " 29,5 ", "29.5 days", "٢٩٫٥", "29.8", "+29.2"] {
            assert_eq!(number.points(0, &typed(good)), 1.0, "{good}");
        }
        for bad in ["", "days", "30", "-29.5", "29.5.1", "inf", "NaN"] {
            assert_eq!(number.points(0, &typed(bad)), 0.0, "{bad}");
        }
    }

    #[test]
    fn a_slip_of_the_finger_is_no_mistake() {
        let word = ask(Kind::Word { right: words(&["gibbous", "sun"]) });
        for good in ["Gibbous", "gibous", "gibbuos", "gibbouss", " gibbous. ", "Sun"] {
            assert_eq!(word.points(0, &typed(good)), 1.0, "{good}");
        }
        for bad in ["gibus", "crescent", "son", "g", "?"] {
            assert_eq!(word.points(0, &typed(bad)), 0.0, "{bad}");
        }
    }

    #[test]
    fn a_question_without_an_answer_is_none() {
        for bad in [
            ask(Kind::One { options: words(&["a", "b"]), right: 2 }),
            ask(Kind::One { options: words(&["a", " "]), right: 0 }),
            ask(Kind::Many { options: words(&["a", "b"]), right: vec![] }),
            ask(Kind::Pairs { left: words(&["a", "b"]), right: words(&["c"]) }),
            Question { chart: None, ..ask(Kind::Place { x: 1.0, y: 1.0, within: 5.0 }) },
            Question { text: " ".into(), ..ask(Kind::Word { right: words(&["a"]) }) },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_question_reads_like_one() {
        let json = r#"{"kind":"one","text":"Who?","options":["me","you"],"right":1,"why":"You know."}"#;
        let question: Question = serde_json::from_str(json).unwrap();
        assert_eq!(question.kind, Kind::One { options: words(&["me", "you"]), right: 1 });
        assert_eq!(serde_json::from_str::<Question>(&serde_json::to_string(&question).unwrap()).unwrap(), question);
    }
}
