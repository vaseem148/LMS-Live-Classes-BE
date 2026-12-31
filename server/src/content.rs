//! What a new school begins with: its courses with their questions, the people of a practice school, and a few classes that
//! were prepared, with voice and chalk, in the same files that a teacher at the board leaves behind.

use anyhow::Context;
use sabbura_core::{crowd::Cue, lane::Reader, mark::Question};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Content {
    pub teachers: Vec<Somebody>,
    pub learners: Vec<Somebody>,
    pub courses: Vec<Course>,
    #[serde(skip)]
    pub scripts: Vec<Script>,
}

#[derive(Clone, Deserialize)]
pub struct Somebody {
    pub name: String,
    pub sign: String,
    /// Which of the prepared voices speaks when this learner gets the word.
    #[serde(default)]
    pub voice: usize,
}

#[derive(Deserialize)]
pub struct Course {
    pub slug: String,
    pub title: String,
    pub line: String,
    /// Which of the teachers.
    pub teacher: usize,
    pub pass: i64,
    pub heard: i64,
    /// The weekly classes: the day from Monday, the minute of the day, and how many minutes it takes.
    pub slots: Vec<(i64, i64, i64)>,
    pub lessons: Vec<Lesson>,
    #[serde(rename = "final")]
    pub last: Vec<Question>,
}

#[derive(Deserialize)]
pub struct Lesson {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub script: Option<String>,
    pub questions: Vec<Question>,
}

/// A prepared class.
pub struct Script {
    pub slug: &'static str,
    pub title: String,
    /// Milliseconds.
    pub long: u32,
    pub cues: Vec<Cue>,
    /// Board, voice, and what the learners say who get the word.
    pub lanes: [&'static [u8]; 3],
    /// Where every record of them ends, and when it happens.
    ends: [Vec<(u32, usize)>; 3],
}

#[derive(Deserialize)]
struct About {
    title: String,
    long: u32,
    cues: Vec<Cue>,
}

macro_rules! script {
    ($slug:literal) => {
        (
            $slug,
            include_str!(concat!("../../data/classes/", $slug, "/about.json")),
            include_bytes!(concat!("../../data/classes/", $slug, "/board")) as &'static [u8],
            include_bytes!(concat!("../../data/classes/", $slug, "/voice")) as &'static [u8],
            include_bytes!(concat!("../../data/classes/", $slug, "/guest")) as &'static [u8],
        )
    };
}

const COURSES: &str = include_str!("../../data/courses.json");
type Files = (&'static str, &'static str, &'static [u8], &'static [u8], &'static [u8]);
const SCRIPTS: [Files; 4] = [script!("moon"), script!("fuse"), script!("star"), script!("string")];

/// What learners say when they get the word: two questions with a high voice and two with a low one.
pub const VOICES: [&[u8]; 4] = [
    include_bytes!("../../data/voices/0"),
    include_bytes!("../../data/voices/1"),
    include_bytes!("../../data/voices/2"),
    include_bytes!("../../data/voices/3"),
];

impl Script {
    /// How much of a lane there is at this time.
    pub fn until(&self, lane: usize, at: u32) -> usize {
        let ends = &self.ends[lane];
        match ends.partition_point(|(when, _)| *when <= at) {
            0 => 0,
            n => ends[n - 1].1,
        }
    }
}

/// Two rooms in which the prepared classes are held again and again. The second one begins when the first one is halfway.
const ROUND: i64 = 360;

impl Content {
    pub fn read() -> anyhow::Result<Self> {
        let mut content: Self = serde_json::from_str(COURSES).context("courses.json")?;
        for question in content
            .courses
            .iter()
            .flat_map(|course| course.lessons.iter().flat_map(|lesson| &lesson.questions).chain(&course.last))
        {
            question.check().map_err(|why| anyhow::anyhow!("{}: {why}", question.text))?;
        }
        for (slug, about, board, voice, guest) in SCRIPTS {
            let About { title, long, cues } =
                serde_json::from_str(about).with_context(|| format!("the class {slug}"))?;
            let ends = [board, voice, guest].map(|lane| {
                let mut reader = Reader::new(lane);
                let mut ends = Vec::new();
                while let Some(record) = reader.next() {
                    ends.push((record.at, reader.place));
                }
                (ends, reader.fault)
            });
            anyhow::ensure!(ends.iter().all(|(_, fault)| fault.is_none()), "the class {slug} is broken");
            let ends = ends.map(|(ends, _)| ends);
            content.scripts.push(Script { slug, title, long, cues, lanes: [board, voice, guest], ends });
        }
        Ok(content)
    }

    pub fn script(&self, slug: &str) -> Option<&Script> {
        self.scripts.iter().find(|script| script.slug == slug)
    }

    /// The prepared classes that are held at this moment, and when they have begun, in seconds.
    pub fn on(&self, now: i64) -> Vec<(&Script, i64)> {
        let room = |room: i64| {
            let offset = room * ROUND / 2;
            let n = (now - offset).div_euclid(ROUND);
            let script = &self.scripts[((n.rem_euclid(2)) * 2 + room) as usize % self.scripts.len()];
            (script, n * ROUND + offset)
        };
        let mut on: Vec<_> = [0, 1].map(room).into_iter().collect();
        on.retain(|(script, starts)| now * 1000 < starts * 1000 + i64::from(script.long));
        on.sort_by_key(|(_, starts)| -starts);
        on
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_class_is_on_at_every_time_of_the_day() {
        let content = Content::read().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for now in 1_798_600_000..1_798_600_000 + 2 * ROUND {
            let on = content.on(now);
            assert!(!on.is_empty(), "nothing is on at {now}");
            for (script, starts) in on {
                assert!(starts <= now);
                seen.insert(script.slug);
            }
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn the_lanes_of_a_prepared_class_are_whole() {
        for script in &Content::read().unwrap().scripts {
            // Shorter, and there would be a time without any class. Longer, and it would not end before it begins again.
            assert!((ROUND / 2..=ROUND).contains(&i64::from(script.long / 1000)), "{}", script.slug);
            for lane in 0..3 {
                assert_eq!(script.until(lane, script.long), script.lanes[lane].len(), "{}", script.slug);
                // Learners say a sentence or two.
                if lane == 2 {
                    continue;
                }
                let half = script.until(lane, script.long / 2);
                assert!(half > 0 && half < script.lanes[lane].len());
                let (long, at) = sabbura_core::lane::whole(&script.lanes[lane][..half]);
                assert!(long == half && at <= script.long / 2);
            }
        }
    }

    #[test]
    fn every_course_can_be_finished() {
        let content = Content::read().unwrap();
        assert!(content.learners.len() >= 50);
        for course in &content.courses {
            assert!(course.lessons.len() >= 4, "{}", course.slug);
            let questions =
                course.lessons.iter().map(|lesson| lesson.questions.len()).sum::<usize>() + course.last.len();
            assert!(questions >= 15, "{} has {questions} questions", course.slug);
            for script in course.lessons.iter().filter_map(|lesson| lesson.script.as_deref()) {
                assert!(content.script(script).is_some(), "{script}");
            }
        }
    }
}
