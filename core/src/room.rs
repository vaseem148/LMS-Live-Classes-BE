//! Everything in a class that is not the teacher's voice or chalk: who is there, whose hand is up, where people got lost, what
//! they ask and how they vote. It is a row of events in a lane of its own. Playing them again gives the same room, which is
//! how a server that was killed finds its way back into a running class.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::lane::{Reader, Writer};

/// The only kind of record in this lane.
pub const EVENT: u8 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Came {
        id: u32,
        name: String,
        sign: String,
    },
    Left {
        id: u32,
    },
    Hand {
        id: u32,
        up: bool,
    },
    /// The teacher gives somebody the word, or takes it back.
    Word {
        to: Option<u32>,
    },
    /// Somebody could not follow just now.
    Lost {
        id: u32,
    },
    Ask {
        id: u32,
        text: String,
    },
    /// The question with this number has got its answer.
    Done {
        n: usize,
    },
    Vote {
        text: String,
        options: Vec<String>,
        right: Option<usize>,
    },
    Pick {
        id: u32,
        pick: usize,
    },
    /// Everybody turns to somebody who has voted for something else.
    Talk,
    Say {
        id: u32,
        text: String,
    },
    /// The same question once more.
    Again,
    Shut,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Learner {
    pub id: u32,
    pub name: String,
    pub sign: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Asked {
    pub at: u32,
    pub id: u32,
    pub name: String,
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    First,
    Talk,
    Second,
    Shut,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Vote {
    pub at: u32,
    pub text: String,
    pub options: Vec<String>,
    pub right: Option<usize>,
    pub stage: Stage,
    /// When this stage began.
    pub since: u32,
    pub picks: [BTreeMap<u32, usize>; 2],
    /// Those who talk it over with each other, in twos and threes.
    pub groups: Vec<Vec<u32>>,
    pub said: Vec<(u32, String)>,
}

/// So many people have chosen each option.
pub type Tally = Vec<usize>;

impl Vote {
    fn round(&self) -> usize {
        usize::from(self.stage == Stage::Second || (self.stage == Stage::Shut && !self.picks[1].is_empty()))
    }
    pub fn tally(&self, round: usize) -> Tally {
        let mut tally = vec![0; self.options.len()];
        for pick in self.picks[round].values() {
            tally[*pick] += 1;
        }
        tally
    }
    /// What somebody thinks at the moment.
    pub fn pick(&self, id: u32) -> Option<usize> {
        self.picks[1].get(&id).or_else(|| self.picks[0].get(&id)).copied()
    }
    pub fn open(&self) -> bool {
        matches!(self.stage, Stage::First | Stage::Second)
    }
    pub fn group(&self, id: u32) -> Option<&Vec<u32>> {
        self.groups.iter().find(|group| group.contains(&id))
    }
    /// Those who have voted in the first round and are still there, and for what.
    fn voters(&self, here: &BTreeMap<u32, Learner>) -> impl DoubleEndedIterator<Item = (u32, usize)> {
        self.picks[0].iter().filter(|(id, _)| here.contains_key(id)).map(|(id, pick)| (*id, *pick))
    }
}

/// Puts people together who have voted for different things: always one of the largest camp with one of the next. If that
/// camp is larger than all the others together, two of it share one who thinks otherwise. Nobody sits alone.
fn groups(picks: impl DoubleEndedIterator<Item = (u32, usize)>, options: usize) -> Vec<Vec<u32>> {
    let mut camps: Vec<Vec<u32>> = vec![Vec::new(); options];
    for (id, pick) in picks.rev() {
        camps[pick].push(id);
    }
    let mut groups = Vec::new();
    let mut rest = loop {
        camps.sort_by_key(|camp| std::cmp::Reverse(camp.len()));
        let Some(other) = camps[1].pop() else { break camps.swap_remove(0) };
        groups.extend(camps[0].pop().map(|one| vec![one, other]));
    };
    // Where too many are left for that, two who agree can still tell each other why, and for that they have to be even.
    let over = rest.len().saturating_sub(groups.len());
    let shared = groups.len().saturating_sub(over % 2);
    for group in groups.iter_mut().take(shared) {
        group.extend(rest.pop());
    }
    while let Some(one) = rest.pop() {
        match (rest.pop(), groups.last_mut()) {
            (Some(other), _) => groups.push(vec![one, other]),
            (None, Some(last)) => last.push(one),
            (None, None) => {}
        }
    }
    groups
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Room {
    pub here: BTreeMap<u32, Learner>,
    /// The largest number that was here at the same time.
    pub most: usize,
    /// Whose hand is up, and since when. The first one is the longest up.
    pub hands: Vec<(u32, u32)>,
    pub word: Option<u32>,
    pub lost: Vec<(u32, u32)>,
    pub asked: Vec<Asked>,
    pub votes: Vec<Vote>,
    pub ended: Option<u32>,
}

type Check = Result<(), &'static str>;

/// Whoever is lost says so once, and not with every breath.
const LOST_REST: u32 = 12_000;

fn text(text: &str, most: usize) -> Check {
    match text.trim().chars().count() {
        0 => Err("There is nothing in it."),
        n if n > most => Err("That is too long."),
        _ => Ok(()),
    }
}

impl Room {
    /// The vote that is going on.
    pub fn vote(&self) -> Option<&Vote> {
        self.votes.last().filter(|vote| vote.stage != Stage::Shut)
    }

    /// Whether this can happen now.
    pub fn check(&self, at: u32, event: &Event) -> Check {
        if self.ended.is_some() {
            return Err("This class is over.");
        }
        let here = |id: &u32| if self.here.contains_key(id) { Ok(()) } else { Err("This learner is not here.") };
        let stage = self.vote().map(|vote| vote.stage);
        let when = |good: bool, why| if good { Ok(()) } else { Err(why) };
        match event {
            Event::Came { .. } | Event::End => Ok(()),
            Event::Left { id } => here(id),
            Event::Hand { id, up } => {
                here(id)?;
                when(self.hands.iter().any(|(who, _)| who == id) != *up, "The hand is there already.")
            }
            Event::Word { to } => to.as_ref().map_or(Ok(()), here),
            Event::Lost { id } => {
                here(id)?;
                let last = self.lost.iter().rfind(|(_, who)| who == id).map(|(at, _)| *at);
                when(last.is_none_or(|last| at >= last + LOST_REST), "The teacher knows it already.")
            }
            Event::Ask { id, text: words } => {
                here(id)?;
                let many = self.asked.iter().filter(|asked| asked.id == *id && !asked.done).count();
                when(many < 5, "Please wait for an answer to the questions that you have asked.")?;
                text(words, 280)
            }
            Event::Done { n } => {
                when(self.asked.get(*n).is_some_and(|asked| !asked.done), "There is no such question.")
            }
            Event::Vote { text: words, options, right } => {
                when(stage.is_none(), "There is a vote already.")?;
                text(words, 300)?;
                when((2..=6).contains(&options.len()), "A vote has between two and six options.")?;
                options.iter().try_for_each(|option| text(option, 120))?;
                when(right.is_none_or(|right| right < options.len()), "The right answer is none of the options.")
            }
            Event::Pick { id, pick } => {
                here(id)?;
                let vote = self.vote().filter(|vote| vote.open()).ok_or("Nobody is voting now.")?;
                when(*pick < vote.options.len(), "There is no such option.")
            }
            Event::Talk => {
                when(stage == Some(Stage::First), "There is nothing to talk over.")?;
                let votes = self.vote().map_or(0, |vote| vote.voters(&self.here).count());
                when(votes >= 2, "At least two have to vote before they can talk.")
            }
            Event::Say { id, text: words } => {
                let vote = self.vote().filter(|vote| vote.stage == Stage::Talk).ok_or("The talk is over.")?;
                when(vote.group(*id).is_some(), "There is nobody to talk to.")?;
                when(vote.said.iter().filter(|(who, _)| who == id).count() < 20, "Let the other one say something.")?;
                text(words, 240)
            }
            Event::Again => when(matches!(stage, Some(Stage::First | Stage::Talk)), "There is no vote to repeat."),
            Event::Shut => when(stage.is_some(), "There is no vote."),
        }
    }

    /// Lets it happen. What cannot happen is refused, and nothing changes.
    pub fn play(&mut self, at: u32, event: &Event) -> Check {
        self.check(at, event)?;
        let vote = self.votes.last_mut();
        match event {
            Event::Came { id, name, sign } => {
                self.here.insert(*id, Learner { id: *id, name: name.clone(), sign: sign.clone() });
                self.most = self.most.max(self.here.len());
            }
            Event::Left { id } => {
                self.here.remove(id);
                self.hands.retain(|(who, _)| who != id);
                self.word = self.word.filter(|word| word != id);
            }
            Event::Hand { id, up: true } => self.hands.push((*id, at)),
            Event::Hand { id, up: false } => {
                self.hands.retain(|(who, _)| who != id);
                self.word = self.word.filter(|word| word != id);
            }
            Event::Word { to } => {
                self.word = *to;
                if let Some(to) = to {
                    self.hands.retain(|(who, _)| who != to);
                }
            }
            Event::Lost { id } => self.lost.push((at, *id)),
            Event::Ask { id, text } => {
                let name = self.here.get(id).map_or_else(String::new, |learner| learner.name.clone());
                self.asked.push(Asked { at, id: *id, name, text: text.trim().to_string(), done: false });
            }
            Event::Done { n } => self.asked[*n].done = true,
            Event::Vote { text, options, right } => self.votes.push(Vote {
                at,
                text: text.trim().to_string(),
                options: options.iter().map(|option| option.trim().to_string()).collect(),
                right: *right,
                stage: Stage::First,
                since: at,
                picks: Default::default(),
                groups: Vec::new(),
                said: Vec::new(),
            }),
            Event::Pick { id, pick } => {
                if let Some(vote) = vote {
                    let round = vote.round();
                    vote.picks[round].insert(*id, *pick);
                }
            }
            Event::Talk => {
                if let Some(vote) = vote {
                    vote.groups = groups(vote.voters(&self.here), vote.options.len());
                    (vote.stage, vote.since) = (Stage::Talk, at);
                }
            }
            Event::Say { id, text } => {
                if let Some(vote) = vote {
                    vote.said.push((*id, text.trim().to_string()));
                }
            }
            Event::Again => {
                if let Some(vote) = vote {
                    (vote.stage, vote.since) = (Stage::Second, at);
                }
            }
            Event::Shut => {
                if let Some(vote) = vote {
                    (vote.stage, vote.since) = (Stage::Shut, at);
                }
            }
            Event::End => {
                self.ended = Some(at);
                self.word = None;
                self.hands.clear();
                if let Some(vote) = vote.filter(|vote| vote.stage != Stage::Shut) {
                    (vote.stage, vote.since) = (Stage::Shut, at);
                }
            }
        }
        Ok(())
    }

    /// The room as the lane says it is. An event of a version that we do not know is no reason to forget the others.
    pub fn read(lane: &[u8]) -> Self {
        let mut room = Self::default();
        for record in Reader::new(lane) {
            if let Ok(event) = serde_json::from_slice(record.body) {
                let _ = room.play(record.at, &event);
            }
        }
        room
    }

    pub fn write(lane: &mut Writer, at: u32, event: &Event) {
        if let Ok(body) = serde_json::to_vec(event) {
            lane.put(at, EVENT, &body);
        }
    }

    // ---- what each of them sees ---------------------------------------------------------------------------------------

    fn vote_for(&self, vote: &Vote, id: Option<u32>) -> VoteView {
        let shut = vote.stage == Stage::Shut;
        let teacher = id.is_none();
        let picked = id.and_then(|id| vote.pick(id));
        // Whoever knows what the others think does not think any more, so learners hear it at the end.
        let tallies = if shut || teacher {
            let rounds = if vote.picks[1].is_empty() { 1 } else { 2 };
            (0..rounds).map(|round| vote.tally(round)).collect()
        } else {
            Vec::new()
        };
        let group = id.and_then(|id| vote.group(id)).map_or(&[][..], Vec::as_slice);
        let others = group.iter().filter(|one| Some(**one) != id).filter_map(|one| self.here.get(one));
        let partner =
            |one: &Learner| Partner { name: one.name.clone(), sign: one.sign.clone(), pick: vote.pick(one.id) };
        let said = vote.said.iter().filter(|(who, _)| group.contains(who)).map(|(who, text)| Said {
            mine: Some(*who) == id,
            name: self.here.get(who).map_or_else(String::new, |one| one.name.clone()),
            text: text.clone(),
        });
        VoteView {
            at: vote.at,
            since: vote.since,
            text: vote.text.clone(),
            options: vote.options.clone(),
            stage: vote.stage,
            count: vote.picks[vote.round()].len(),
            picked,
            again: id.is_some_and(|id| vote.picks[1].contains_key(&id)),
            right: vote.right.filter(|_| shut || teacher),
            tallies,
            partners: others.map(partner).collect(),
            said: said.collect(),
        }
    }

    /// What a learner sees, or the teacher, who is nobody with a number.
    pub fn view(&self, id: Option<u32>) -> View {
        let teacher = id.is_none();
        let asked = self.asked.iter().enumerate().filter(|(_, asked)| !asked.done || Some(asked.id) == id);
        // A vote that is over stays on the screen until the next one.
        let last = self.votes.last().map(|vote| self.vote_for(vote, id));
        let learner = |id: &u32| self.here.get(id).cloned();
        View {
            here: self.here.len(),
            people: teacher.then(|| self.here.values().cloned().collect()),
            hands: self.hands.iter().filter_map(|(who, _)| learner(who)).collect(),
            word: self.word.as_ref().and_then(learner),
            asked: asked.map(|(n, asked)| (n, asked.clone())).collect(),
            vote: last,
            lost: if teacher { self.lost.iter().map(|(at, _)| *at).collect() } else { Vec::new() },
            ended: self.ended,
        }
    }

    /// What there is to see on the timeline of the recording.
    pub fn marks(&self, teacher: bool) -> Marks {
        let votes = self.votes.iter().map(|vote| {
            let id = if teacher { None } else { Some(0) };
            self.vote_for(&Vote { stage: Stage::Shut, ..vote.clone() }, id)
        });
        Marks {
            most: self.most,
            votes: votes.collect(),
            asked: self.asked.clone(),
            lost: if teacher { self.lost.iter().map(|(at, _)| *at).collect() } else { Vec::new() },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Said {
    pub mine: bool,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Partner {
    pub name: String,
    pub sign: String,
    pub pick: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VoteView {
    pub at: u32,
    pub since: u32,
    pub text: String,
    pub options: Vec<String>,
    pub stage: Stage,
    /// So many have voted in this round.
    pub count: usize,
    pub picked: Option<usize>,
    /// Whether that was in the second round.
    pub again: bool,
    pub right: Option<usize>,
    pub tallies: Vec<Tally>,
    pub partners: Vec<Partner>,
    /// What these have said to each other.
    pub said: Vec<Said>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct View {
    pub here: usize,
    /// Learners hear how many are there, and the teacher who.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub people: Option<Vec<Learner>>,
    pub hands: Vec<Learner>,
    pub word: Option<Learner>,
    pub asked: Vec<(usize, Asked)>,
    pub vote: Option<VoteView>,
    pub lost: Vec<u32>,
    pub ended: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Marks {
    pub most: usize,
    pub votes: Vec<VoteView>,
    pub asked: Vec<Asked>,
    pub lost: Vec<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn came(id: u32) -> Event {
        Event::Came { id, name: format!("Learner {id}"), sign: "key".into() }
    }
    fn vote() -> Event {
        let options = ["Yes", "No", "Sometimes"].map(String::from).to_vec();
        Event::Vote { text: "Is it lit?".into(), options, right: Some(2) }
    }
    fn full(people: u32) -> Room {
        let mut room = Room::default();
        for id in 1..=people {
            room.play(id, &came(id)).unwrap();
        }
        room
    }

    #[test]
    fn a_hand_goes_up_and_gets_the_word() {
        let mut room = full(3);
        room.play(10, &Event::Hand { id: 2, up: true }).unwrap();
        room.play(20, &Event::Hand { id: 1, up: true }).unwrap();
        assert!(room.play(30, &Event::Hand { id: 1, up: true }).is_err());
        let hands = |room: &Room| room.view(None).hands.iter().map(|learner| learner.id).collect::<Vec<_>>();
        assert_eq!(hands(&room), [2, 1]);
        room.play(40, &Event::Word { to: Some(2) }).unwrap();
        assert_eq!((room.word, hands(&room)), (Some(2), vec![1]));
        assert!(room.view(Some(3)).people.is_none() && room.view(None).people.unwrap().len() == 3);
        // Whoever leaves takes the word along.
        room.play(50, &Event::Left { id: 2 }).unwrap();
        assert_eq!((room.word, room.here.len(), room.most), (None, 2, 3));
        assert!(room.play(60, &Event::Word { to: Some(2) }).is_err());
    }

    #[test]
    fn nobody_sees_the_others_before_the_end() {
        let mut room = full(4);
        room.play(100, &vote()).unwrap();
        assert!(room.play(101, &vote()).is_err());
        room.play(110, &Event::Pick { id: 1, pick: 0 }).unwrap();
        room.play(120, &Event::Pick { id: 2, pick: 2 }).unwrap();
        // One may think again as long as it is open.
        room.play(130, &Event::Pick { id: 1, pick: 1 }).unwrap();
        assert!(room.play(131, &Event::Pick { id: 1, pick: 3 }).is_err());
        let seen = room.view(Some(1)).vote.unwrap();
        assert_eq!((seen.count, seen.picked, seen.right), (2, Some(1), None));
        assert!(seen.tallies.is_empty());
        assert_eq!(room.view(None).vote.unwrap().tallies, [[0, 1, 1]]);
        room.play(200, &Event::Shut).unwrap();
        let seen = room.view(Some(3)).vote.unwrap();
        assert_eq!((seen.tallies, seen.right, seen.picked), (vec![vec![0, 1, 1]], Some(2), None));
        assert!(room.play(210, &Event::Pick { id: 3, pick: 1 }).is_err());
    }

    #[test]
    fn they_talk_to_somebody_who_thinks_otherwise() {
        let mut room = full(9);
        room.play(100, &vote()).unwrap();
        assert!(room.play(101, &Event::Talk).is_err());
        for id in 1..=9 {
            room.play(110, &Event::Pick { id, pick: if id <= 5 { 0 } else { 2 } }).unwrap();
        }
        room.play(200, &Event::Talk).unwrap();
        assert_eq!(room.vote().unwrap().groups, [vec![1, 6, 5], vec![2, 7], vec![3, 8], vec![4, 9]]);
        room.play(210, &Event::Say { id: 6, text: " Look at the sun. ".into() }).unwrap();
        let seen = |id| room.view(Some(id)).vote.unwrap();
        let line = |mine| Said { mine, name: "Learner 6".into(), text: "Look at the sun.".into() };
        assert_eq!(
            (seen(6).said, seen(1).said, seen(5).said),
            (vec![line(true)], vec![line(false)], vec![line(false)])
        );
        assert!(seen(2).said.is_empty());
        let partners: Vec<_> = seen(5).partners.into_iter().map(|one| (one.name, one.pick)).collect();
        assert_eq!(partners, [("Learner 1".into(), Some(0)), ("Learner 6".into(), Some(2))]);

        room.play(300, &Event::Again).unwrap();
        room.play(310, &Event::Pick { id: 1, pick: 2 }).unwrap();
        let seen = room.view(Some(1)).vote.unwrap();
        assert!(seen.again && seen.picked == Some(2) && seen.count == 1);
        room.play(400, &Event::Shut).unwrap();
        assert_eq!(room.view(Some(1)).vote.unwrap().tallies, [[5, 0, 4], [0, 0, 1]]);
    }

    #[test]
    fn nobody_sits_alone() {
        for votes in (0..512).map(|n| [n % 8, n / 8 % 8, n / 64]) {
            let picks: Vec<usize> = (0..3).flat_map(|option| vec![option; votes[option]]).collect();
            if picks.len() < 2 {
                continue;
            }
            let groups = groups((1..).zip(picks.clone()).collect::<Vec<_>>().into_iter(), 3);
            let mut all = groups.concat();
            all.sort_unstable();
            assert!(all.into_iter().eq(1..=picks.len() as u32), "{votes:?} {groups:?}");
            assert!(groups.iter().all(|group| matches!(group.len(), 2 | 3)), "{votes:?} {groups:?}");
            // Only a camp of more than twice as many as all the others has some who agree with each other.
            let agree = groups
                .iter()
                .filter(|group| group.iter().all(|id| picks[*id as usize - 1] == picks[group[0] as usize - 1]));
            let largest = votes.into_iter().max().unwrap();
            assert_eq!(agree.count() > 0, largest > 2 * (picks.len() - largest), "{votes:?} {groups:?}");
        }
    }

    #[test]
    fn whoever_has_left_talks_to_nobody() {
        let mut room = full(5);
        room.play(100, &vote()).unwrap();
        for id in 1..=3 {
            room.play(110, &Event::Pick { id, pick: id as usize % 2 }).unwrap();
        }
        room.play(120, &Event::Left { id: 2 }).unwrap();
        room.play(130, &Event::Left { id: 3 }).unwrap();
        assert!(room.play(140, &Event::Talk).is_err());
        room.play(150, &Event::Pick { id: 4, pick: 2 }).unwrap();
        room.play(160, &Event::Talk).unwrap();
        assert_eq!(room.vote().unwrap().groups, [[1, 4]]);
        assert!(room.play(170, &Event::Say { id: 5, text: "Hello?".into() }).is_err());
    }

    #[test]
    fn a_room_that_is_read_is_the_same_room() {
        let mut lane = Writer::default();
        let mut room = Room::default();
        let mut dice = crate::Dice::new(11);
        for step in 0..3_000_u32 {
            let id = dice.below(12) as u32;
            let event = match dice.below(13) {
                0..=2 => came(id),
                3 => Event::Left { id },
                4 => Event::Hand { id, up: dice.yes(0.6) },
                5 => Event::Word { to: dice.yes(0.7).then_some(id) },
                6 => Event::Lost { id },
                7 => Event::Ask { id, text: format!("Why {step}?") },
                8 => vote(),
                9 => Event::Pick { id, pick: dice.below(3) },
                10 => [Event::Talk, Event::Again, Event::Shut][dice.below(3)].clone(),
                11 => Event::Say { id, text: "Because.".into() },
                _ => Event::Done { n: dice.below(40) },
            };
            if room.play(step * 100, &event).is_ok() {
                Room::write(&mut lane, step * 100, &event);
            }
        }
        assert!(room.votes.len() > 5 && room.asked.len() > 20 && !room.lost.is_empty());
        assert_eq!(Room::read(&lane.bytes), room);
        room.play(400_000, &Event::End).unwrap();
        assert!(room.vote().is_none() && room.play(400_001, &came(1)).is_err());
    }

    #[test]
    fn being_lost_counts_once() {
        let mut room = full(2);
        room.play(1_000, &Event::Lost { id: 1 }).unwrap();
        assert!(room.play(5_000, &Event::Lost { id: 1 }).is_err());
        room.play(5_000, &Event::Lost { id: 2 }).unwrap();
        room.play(14_000, &Event::Lost { id: 1 }).unwrap();
        assert_eq!(room.view(None).lost, [1_000, 5_000, 14_000]);
        assert!(room.view(Some(1)).lost.is_empty() && room.marks(false).lost.is_empty());
    }
}
