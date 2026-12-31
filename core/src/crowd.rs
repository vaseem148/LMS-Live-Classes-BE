//! Learners for whoever wants to practise. A teacher who stands at the board for the first time gets a class that comes in,
//! votes, loses the thread, puts a hand up and asks. They only do what real learners can do: they send the same events, and
//! the room treats them like everybody else.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    Dice,
    room::{Event, Learner, Room, Stage},
};

/// Something that is known to happen in a class that was prepared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub at: u32,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    /// The teacher does this.
    Teacher(Event),
    /// How the class thinks about the next vote, before and after they have talked, and what those say who chose an option.
    Mind(Mind),
    /// It gets difficult here: how many of ten get lost.
    Hard(f64),
    /// Somebody types this question.
    Ask(String),
    /// The learner with this voice puts a hand up, gets the word so many milliseconds later, and has it for so long.
    Speaks { voice: usize, hand: u32, long: u32 },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mind {
    pub first: Vec<f64>,
    pub second: Vec<f64>,
    pub reasons: Vec<String>,
}

/// What people type when nobody has written a question for them.
const QUESTIONS: [&str; 6] = [
    "Could you write that a little bigger, please?",
    "Is that always so, or only in this example?",
    "What was the word at the top again?",
    "Do we need to know this one for the test?",
    "Can we see one more example, please?",
    "What happens if you change the first number?",
];

/// Learners look at the clock twice a second.
pub const STEP: u32 = 500;

#[derive(Clone, Debug)]
struct One {
    learner: Learner,
    voice: usize,
    comes: u32,
    leaves: Option<u32>,
    /// How well this one follows, from 0 to 1.
    head: f64,
    /// What this one is about to do, and when.
    plans: Vec<(u32, Event)>,
}

#[derive(Clone, Debug)]
pub struct Crowd {
    dice: Dice,
    all: Vec<One>,
    mind: Mind,
    /// The stage of a vote that they have reacted to already.
    seen: Option<(u32, Stage)>,
    /// How many lines of a talk they have answered already.
    heard: usize,
    /// When somebody puts a hand up the next time without being asked.
    next_hand: u32,
}

impl Crowd {
    /// The learners, and which of the prepared voices each of them has.
    pub fn new(seed: u64, learners: Vec<(Learner, usize)>) -> Self {
        let mut dice = Dice::new(seed);
        let one = |(learner, voice)| {
            // Most are there when it begins, some come in later, and a few have to go before the end.
            let comes = if dice.yes(0.7) { dice.between(200.0, 9_000.0) } else { dice.between(9_000.0, 80_000.0) };
            let leaves = dice.yes(0.06).then(|| (comes + dice.between(90_000.0, 400_000.0)) as u32);
            One { learner, voice, comes: comes as u32, leaves, head: dice.between(0.25, 1.0), plans: Vec::new() }
        };
        let all = learners.into_iter().map(one).collect();
        let next_hand = dice.between(70_000.0, 110_000.0) as u32;
        Self { dice, all, mind: Mind::default(), seen: None, heard: 0, next_hand }
    }

    pub fn knows(&self, id: u32) -> bool {
        self.all.iter().any(|one| one.learner.id == id)
    }

    fn react(&mut self, at: u32, room: &Room) {
        let Some(vote) = room.vote() else {
            self.seen = None;
            return;
        };
        if self.seen != Some((vote.at, vote.stage)) {
            self.seen = Some((vote.at, vote.stage));
            self.heard = 0;
            let options = vote.options.len();
            let known = |weights: &[f64], sure: f64| -> Vec<f64> {
                if weights.len() == options {
                    return weights.to_vec();
                }
                // Nobody has said how this class thinks. The right answer is a little more likely, and much more later.
                (0..options).map(|i| if vote.right == Some(i) { sure } else { 1.0 }).collect()
            };
            let (first, second) = (known(&self.mind.first, 1.6), known(&self.mind.second, 9.0));
            for one in &mut self.all {
                let id = one.learner.id;
                if !room.here.contains_key(&id) {
                    continue;
                }
                let dice = &mut self.dice;
                let slow = 1_500.0 + (1.0 - one.head) * 6_000.0;
                let when = at + dice.between(1_200.0, 3_500.0 + slow) as u32;
                match vote.stage {
                    Stage::First if dice.yes(0.93) => {
                        one.plans.push((when, Event::Pick { id, pick: dice.pick(&first) }));
                    }
                    Stage::Second if dice.yes(0.95) => {
                        // Who was right stays right.
                        let kept = vote.picks[0].get(&id).copied().filter(|pick| vote.right == Some(*pick));
                        let pick = kept.unwrap_or_else(|| dice.pick(&second));
                        one.plans.push((when, Event::Pick { id, pick }));
                    }
                    _ => {}
                }
            }
        }
        if vote.stage == Stage::Talk {
            self.talk(at, room);
        }
    }

    /// Whoever talks to one of them gets an answer. Among themselves they whisper, and nobody hears it.
    fn talk(&mut self, at: u32, room: &Room) {
        let Some(vote) = room.vote() else { return };
        let lines = |ids: &[u32]| vote.said.iter().filter(|(who, _)| ids.contains(who)).count();
        let mut plans = Vec::new();
        for group in &vote.groups {
            let (mine, others): (Vec<u32>, Vec<u32>) = group.iter().copied().partition(|id| self.knows(*id));
            if others.is_empty() {
                continue;
            }
            // First each of them says why, and then one of them after the other has a word to what they hear.
            let answers: usize = mine.iter().map(|id| lines(&[*id]).saturating_sub(1)).sum();
            for (seat, id) in mine.iter().enumerate() {
                let waiting = self.all.iter().any(|me| me.learner.id == *id && !me.plans.is_empty());
                let first = lines(&[*id]) == 0;
                let pick = vote.pick(*id).unwrap_or(0);
                let same = mine[..seat].iter().find(|before| vote.pick(**before) == Some(pick));
                let due = if first {
                    same.is_none_or(|before| lines(&[*before]) > 0)
                } else {
                    lines(&others) > answers && seat == answers % mine.len()
                };
                if waiting || !due {
                    continue;
                }
                let letter = char::from(b'A' + pick as u8);
                let reason = self.mind.reasons.get(pick).filter(|reason| !reason.is_empty());
                let text = match (first, answers) {
                    (true, _) => match (reason, same) {
                        (Some(reason), None) => format!("I took {letter}. {reason}"),
                        (Some(_), _) => format!("I took {letter} as well, for the same reason."),
                        (None, None) => format!("I took {letter}, but I am not sure. Why did you take yours?"),
                        (None, _) => format!("I took {letter} as well, but it was a guess."),
                    },
                    (_, 0) => "Hm, I had not thought of that. How do you know?".to_string(),
                    (_, 1) => "Yes, that makes sense. I may change my answer.".to_string(),
                    (_, 2) => "Good. Let us see what the teacher says.".to_string(),
                    _ => continue,
                };
                plans.push((*id, at + self.dice.between(1_800.0, 4_500.0) as u32, Event::Say { id: *id, text }));
            }
        }
        for (id, when, event) in plans {
            if let Some(one) = self.all.iter_mut().find(|one| one.learner.id == id) {
                one.plans.push((when, event));
            }
        }
    }

    /// Somebody can do something for the others: get lost, or ask.
    pub fn hear(&mut self, at: u32, what: &What) {
        let dice = &mut self.dice;
        match what {
            What::Mind(mind) => self.mind = mind.clone(),
            What::Hard(tenths) => {
                for one in self.all.iter_mut().filter(|one| one.comes < at) {
                    if dice.yes(tenths / 10.0 * (1.5 - one.head)) {
                        let when = at + dice.between(300.0, 7_000.0) as u32;
                        one.plans.push((when, Event::Lost { id: one.learner.id }));
                    }
                }
            }
            What::Ask(text) => {
                let some = dice.below(self.all.len());
                let from = self.all.iter().cycle().skip(some).take(self.all.len()).position(|one| one.comes < at);
                if let Some(found) = from {
                    let i = (some + found) % self.all.len();
                    let id = self.all[i].learner.id;
                    self.all[i].plans.push((at, Event::Ask { id, text: text.clone() }));
                }
            }
            What::Speaks { voice, hand, long } => {
                let (word, end) = (at + hand, at + hand + long);
                let stays = |one: &One| one.comes < at && one.leaves.is_none_or(|leaves| leaves > end);
                let found = self.all.iter().position(|one| one.voice == *voice && stays(one));
                if let Some(i) = found.or_else(|| self.all.iter().position(stays)) {
                    let id = self.all[i].learner.id;
                    self.all[i].plans.extend([
                        (at, Event::Hand { id, up: true }),
                        (word, Event::Word { to: Some(id) }),
                        (end, Event::Word { to: None }),
                    ]);
                }
            }
            What::Teacher(_) => {}
        }
    }

    /// Looks at the room and does what comes to mind. `alone` is set when nobody has prepared this class, so they have to
    /// think of everything themselves.
    pub fn step(&mut self, at: u32, room: &Room, alone: bool) -> Vec<Event> {
        if room.ended.is_some() {
            return Vec::new();
        }
        self.react(at, room);
        if alone && at >= self.next_hand && room.vote().is_none() {
            self.next_hand = at + self.dice.between(80_000.0, 170_000.0) as u32;
            let i = self.dice.below(self.all.len());
            if let Some(one) = self.all.get_mut(i).filter(|one| room.here.contains_key(&one.learner.id)) {
                let id = one.learner.id;
                if self.dice.yes(0.55) {
                    one.plans.push((at, Event::Hand { id, up: true }));
                    // Nobody holds a hand up for ever.
                    one.plans.push((at + self.dice.between(35_000.0, 60_000.0) as u32, Event::Hand { id, up: false }));
                } else {
                    let text = QUESTIONS[self.dice.below(QUESTIONS.len())].to_string();
                    one.plans.push((at, Event::Ask { id, text }));
                }
            }
        }
        let mut events = Vec::new();
        for one in &mut self.all {
            let Learner { id, name, sign } = one.learner.clone();
            let here = room.here.contains_key(&id);
            if !here && at >= one.comes && one.leaves.is_none_or(|leaves| at < leaves) {
                events.push(Event::Came { id, name, sign });
                continue;
            }
            if here && one.leaves.is_some_and(|leaves| at >= leaves) {
                events.push(Event::Left { id });
                one.plans.clear();
                continue;
            }
            // Now and then somebody drifts off without any reason.
            if alone && here && self.dice.yes(0.000_35 * (1.4 - one.head)) {
                one.plans.push((at, Event::Lost { id }));
            }
            let mut later = Vec::new();
            for (when, event) in one.plans.drain(..) {
                if when <= at { events.push(event) } else { later.push((when, event)) }
            }
            one.plans = later;
        }
        events
    }
}

/// What the room did in a class that was prepared, from the beginning to this moment.
pub fn past(cues: &[Cue], crowd: &mut Crowd, room: &mut Room, until: u32) -> Vec<(u32, Event)> {
    let mut all = Vec::new();
    let mut cues = cues.iter().peekable();
    let mut say = |at: u32, event: Event, room: &mut Room| {
        if room.play(at, &event).is_ok() {
            all.push((at, event));
        }
    };
    for at in (0..=until).step_by(STEP as usize) {
        while let Some(cue) = cues.next_if(|cue| cue.at <= at) {
            match &cue.what {
                What::Teacher(event) => say(at, event.clone(), room),
                other => crowd.hear(at, other),
            }
        }
        for event in crowd.step(at, room, false) {
            say(at, event, room);
        }
    }
    all
}

/// How long everybody was there, so that a class of last week has its register.
pub fn present(events: &[(u32, Event)], end: u32) -> BTreeMap<u32, u32> {
    let (mut since, mut long) = (BTreeMap::new(), BTreeMap::new());
    for (at, event) in events {
        match event {
            Event::Came { id, .. } => {
                since.entry(*id).or_insert(*at);
            }
            Event::Left { id } => {
                if let Some(came) = since.remove(id) {
                    *long.entry(*id).or_default() += at - came;
                }
            }
            _ => {}
        }
    }
    for (id, came) in since {
        *long.entry(id).or_default() += end.saturating_sub(came);
    }
    long
}

#[cfg(test)]
mod tests {
    use super::*;

    fn learners(count: u32) -> Vec<(Learner, usize)> {
        let one = |id| Learner { id, name: format!("Learner {id}"), sign: "boat".into() };
        (1..=count).map(|id| (one(id), id as usize % 4)).collect()
    }
    fn cue(at: u32, what: What) -> Cue {
        Cue { at, what }
    }
    fn lesson() -> Vec<Cue> {
        let options = ["Its shadow", "The sun", "Clouds"].map(String::from).to_vec();
        let mind = Mind {
            first: vec![6.0, 3.0, 1.0],
            second: vec![1.0, 9.0, 0.0],
            reasons: vec!["The dark part is round.".into()],
        };
        vec![
            cue(20_000, What::Hard(5.0)),
            cue(60_000, What::Mind(mind)),
            cue(60_000, What::Teacher(Event::Vote { text: "Why?".into(), options, right: Some(1) })),
            cue(80_000, What::Teacher(Event::Talk)),
            cue(110_000, What::Teacher(Event::Again)),
            cue(130_000, What::Teacher(Event::Shut)),
            cue(140_000, What::Ask("What about the other side?".into())),
            cue(150_000, What::Speaks { voice: 2, hand: 3_500, long: 6_000 }),
            cue(240_000, What::Teacher(Event::End)),
        ]
    }

    #[test]
    fn a_prepared_class_goes_as_prepared() {
        let mut room = Room::default();
        let events = past(&lesson(), &mut Crowd::new(3, learners(24)), &mut room, 240_000);
        assert!(room.ended.is_some() && room.most > 18, "{} were there", room.most);
        let [before, after] = [0, 1].map(|round| room.votes[0].tally(round));
        assert!(before[0] > before[1], "{before:?}");
        assert!(after[1] > after[0] * 2, "{after:?}");
        assert!(room.lost.len() > 3 && room.asked.len() == 1);
        // One hand goes up, and only that one, because the teacher of a recording cannot see any other.
        let word = |(at, event): &(u32, Event)| match event {
            Event::Hand { id, up } => Some((*at, Some(*id), *up)),
            Event::Word { to } => Some((*at, *to, false)),
            _ => None,
        };
        let words: Vec<_> = events.iter().filter_map(word).collect();
        let [(150_000, Some(who), true), (153_500, Some(same), _), (159_500, None, _)] = words[..] else {
            panic!("{words:?}")
        };
        assert!(who == same && who % 4 == 2);
        let present = present(&events, 240_000);
        assert!(present.len() > 18 && present.values().all(|long| *long <= 240_000));
    }

    #[test]
    fn the_same_seed_gives_the_same_class() {
        let class = |seed| past(&lesson(), &mut Crowd::new(seed, learners(20)), &mut Room::default(), 240_000);
        assert_eq!(class(5), class(5));
        assert_ne!(class(5), class(6));
    }

    /// What is said where somebody sits together with one or two of them. The last pick is that of this somebody.
    fn told(picks: &[usize], words: &[&str]) -> Vec<String> {
        let mut room = Room::default();
        room.play(0, &Event::Came { id: 99, name: "You".into(), sign: "key".into() }).unwrap();
        let mut crowd = Crowd::new(8, learners(picks.len() as u32 - 1));
        crowd.mind.reasons = vec!["It always is.".into(), String::new(), "It never is.".into()];
        for id in crowd.all.iter().map(|one| one.learner.id) {
            room.play(0, &Event::Came { id, name: format!("Learner {id}"), sign: "key".into() }).unwrap();
        }
        let options = ["Yes", "No", "Never"].map(String::from).to_vec();
        room.play(1, &Event::Vote { text: "Why?".into(), options, right: Some(1) }).unwrap();
        let ids: Vec<u32> = room.here.keys().copied().collect();
        for (id, pick) in ids.into_iter().zip(picks) {
            room.play(2, &Event::Pick { id, pick: *pick }).unwrap();
        }
        room.play(3, &Event::Talk).unwrap();
        let mut at = 0;
        let mut wait = |room: &mut Room| {
            for _ in 0..40 {
                at += STEP;
                for event in crowd.step(at, room, false) {
                    let _ = room.play(at, &event);
                }
            }
            at
        };
        wait(&mut room);
        for word in words {
            let at = wait(&mut room);
            room.play(at, &Event::Say { id: 99, text: word.to_string() }).unwrap();
            wait(&mut room);
        }
        room.view(Some(99)).vote.unwrap().said.into_iter().map(|said| said.text).collect()
    }

    #[test]
    fn whoever_talks_to_one_of_them_gets_an_answer() {
        // It waits for a word before it goes on.
        assert_eq!(told(&[1, 0], &[]), ["I took B, but I am not sure. Why did you take yours?"]);
        assert_eq!(told(&[0, 2, 1], &[]), ["I took A. It always is.", "I took C. It never is."]);
        assert_eq!(told(&[1, 1, 0], &[])[1..], ["I took B as well, but it was a guess."]);
        assert_eq!(told(&[2, 1], &["Is it?"])[1..], ["Is it?", "Hm, I had not thought of that. How do you know?"]);
        let said = told(&[0, 0, 1], &["The sun is on that side.", "Look at it."]);
        let expected = [
            "I took A. It always is.",
            "I took A as well, for the same reason.",
            "The sun is on that side.",
            "Hm, I had not thought of that. How do you know?",
            "Look at it.",
            "Yes, that makes sense. I may change my answer.",
        ];
        assert_eq!(said, expected);
    }

    #[test]
    fn a_class_that_nobody_has_prepared_lives_as_well() {
        let mut room = Room::default();
        let mut crowd = Crowd::new(21, learners(25));
        let mut hands = 0;
        for at in (0..600_000).step_by(STEP as usize) {
            for event in crowd.step(at, &room, true) {
                hands += u32::from(matches!(event, Event::Hand { up: true, .. }));
                let _ = room.play(at, &event);
            }
        }
        assert!(room.most > 20 && (1..12).contains(&hands), "{hands}");
        assert!((3..60).contains(&room.lost.len()), "{}", room.lost.len());
    }
}
