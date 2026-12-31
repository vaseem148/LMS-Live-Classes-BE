//! How a school begins. A practice school has a past: learners who are somewhere in their courses, classes of last week,
//! certificates. All of it goes through the same tables as in a real one.

use std::collections::HashMap;

use ed25519_dalek::SigningKey;
use rusqlite::{Connection, Transaction, params};
use sabbura_core::{
    Dice,
    certificate::{Certificate, new_number},
    crowd::{Crowd, past},
    heard::Heard,
    mark::{Kind, Question},
    memory::{Grade, Trace},
    room::{Event, Learner, Room},
};

use crate::{
    Config,
    app::DAY,
    content::{Content, Script},
    learn::seed_of,
    people::{self, New, Site},
};

pub struct Plan {
    name: String,
    key: Option<String>,
    /// For the first teacher and the first learner. In a practice school one comes in with the key.
    password: Option<String>,
    empty: bool,
}

impl Plan {
    pub fn ours(config: &Config) -> Self {
        let password = config.practice().then(|| config.password.clone());
        Self { name: config.school.clone(), key: None, password, empty: config.empty }
    }
    pub fn practice(key: &str) -> Self {
        Self { name: "Practice school".into(), key: Some(key.into()), password: None, empty: false }
    }
}

/// The clock on the wall of the school is the one of Dubai.
pub const ZONE: i64 = 4 * 3600;
const WEEK: i64 = 7 * DAY;
/// 1 January 1970 was a Thursday.
const MONDAY: i64 = -3 * DAY;

struct CourseRow {
    id: i64,
    lessons: Vec<(i64, Vec<(i64, Question)>)>,
    last: Vec<(i64, Question)>,
    /// The class that was held last week, how many seconds it took, and when it was over.
    class: Option<(i64, u32, i64)>,
}

pub fn school(
    db: &mut Connection,
    content: &Content,
    key: &SigningKey,
    plan: &Plan,
    now_ms: i64,
) -> anyhow::Result<i64> {
    let now = now_ms / 1000;
    let all = db.transaction()?;
    all.execute(
        "INSERT INTO schools (name, key, made, seen) VALUES (?1, ?2, ?3, ?3)",
        params![plan.name, plan.key, now],
    )?;
    let school = all.last_insert_rowid();
    let hash = plan.password.as_deref().map(people::hash_now).transpose()?;
    let person = |site, login: &str, name: &str, sign: &str, played: bool, made, seen| {
        let hash = hash.as_deref().filter(|_| !played);
        let new = New { school, site, login, name, sign, hash, fresh: false, played };
        let id = people::add(&all, &new, made, seen)?;
        id.ok_or_else(|| anyhow::anyhow!("{login} is there twice"))
    };
    let since = now - 60 * DAY;
    person(Site::Office, "office", "Front office", "key", false, since, now - 900)?;
    let mut teachers = Vec::new();
    if !plan.empty {
        for one in &content.teachers {
            teachers.push(person(Site::Teach, &login(&one.name), &one.name, &one.sign, false, since, now - 3600)?);
        }
    }
    let mut courses = Vec::new();
    for (n, course) in content.courses.iter().enumerate() {
        courses.push(add_course(&all, school, n, course, teachers.get(course.teacher).copied())?);
    }
    if !plan.empty {
        let mut dice = Dice::new(1974);
        let mut learners = Vec::new();
        for (i, one) in content.learners.iter().enumerate() {
            let seen = now - if i == 0 { 0 } else { (dice.between(0.0, 1.0).powi(4) * 24.0 * DAY as f64) as i64 };
            let id = person(Site::Learn, &login(&one.name), &one.name, &one.sign, i > 0, since, seen)?;
            learners.push((id, seen));
        }
        live_through(
            &all,
            &School { id: school, name: &plan.name, content, key, now },
            &learners,
            &mut courses,
            &mut dice,
        )?;
    }
    plan_ahead(&all, school, now)?;
    if !plan.empty {
        overlook(&all, school, now)?;
    }
    all.commit()?;
    Ok(school)
}

pub fn login(name: &str) -> String {
    people::id_from(name, |_| false)
}

fn add_course(
    all: &Transaction,
    school: i64,
    n: usize,
    course: &crate::content::Course,
    teacher: Option<u32>,
) -> anyhow::Result<CourseRow> {
    let sql = "INSERT INTO courses (school, n, slug, title, line, chart, teacher, open, pass, heard, slots)
               VALUES (?1, ?2, ?3, ?4, ?5, ?3, ?6, 1, ?7, ?8, ?9)";
    let slots = serde_json::to_string(&course.slots)?;
    all.prepare_cached(sql)?.execute(params![
        school,
        n as i64,
        course.slug,
        course.title,
        course.line,
        teacher,
        course.pass,
        course.heard,
        slots
    ])?;
    let id = all.last_insert_rowid();
    let ask = |lesson: Option<i64>, questions: &[Question]| -> anyhow::Result<Vec<(i64, Question)>> {
        let mut add = all.prepare_cached("INSERT INTO questions (course, lesson, n, what) VALUES (?1, ?2, ?3, ?4)")?;
        let mut rows = Vec::new();
        for (n, question) in questions.iter().enumerate() {
            add.execute(params![id, lesson, n as i64, serde_json::to_string(question)?])?;
            rows.push((all.last_insert_rowid(), question.clone()));
        }
        Ok(rows)
    };
    let mut lessons = Vec::new();
    for (n, lesson) in course.lessons.iter().enumerate() {
        all.prepare_cached("INSERT INTO lessons (course, n, title, body) VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![id, n as i64, lesson.title, lesson.body])?;
        let lesson_id = all.last_insert_rowid();
        lessons.push((lesson_id, ask(Some(lesson_id), &lesson.questions)?));
    }
    Ok(CourseRow { id, lessons, last: ask(None, &course.last)?, class: None })
}

struct School<'a> {
    id: i64,
    name: &'a str,
    content: &'a Content,
    key: &'a SigningKey,
    now: i64,
}

/// Which learners of a practice school come to a class, and which of the prepared voices they have.
pub fn crowd_of(db: &Connection, content: &Content, course: i64) -> anyhow::Result<Vec<(Learner, usize)>> {
    let sql = "SELECT people.id, name, sign FROM enrolled JOIN people ON people.id = person
               WHERE course = ?1 AND played AND open ORDER BY people.id LIMIT 30";
    played(db, content, sql, course)
}

/// Those who came to the class of last week.
pub fn crowd_then(db: &Connection, content: &Content, class: i64) -> anyhow::Result<Vec<(Learner, usize)>> {
    let sql = "SELECT people.id, name, sign FROM heard JOIN people ON people.id = person
               WHERE class = ?1 AND live > 0 AND played ORDER BY people.id";
    played(db, content, sql, class)
}

fn played(db: &Connection, content: &Content, sql: &str, id: i64) -> anyhow::Result<Vec<(Learner, usize)>> {
    let voice = |name: &str| content.learners.iter().find(|one| one.name == name).map_or(0, |one| one.voice);
    let row = |row: &rusqlite::Row| {
        let learner = Learner { id: row.get(0)?, name: row.get(1)?, sign: row.get(2)? };
        let voice = voice(&learner.name);
        Ok((learner, voice))
    };
    Ok(db.prepare_cached(sql)?.query_map([id], row)?.collect::<Result<_, _>>()?)
}

/// The register of a class in which only played learners were, the same one whenever it is asked for.
pub fn play_back(script: &Script, class: i64, learners: Vec<(Learner, usize)>) -> (Room, Vec<(u32, Event)>) {
    let mut room = Room::default();
    let events = past(&script.cues, &mut Crowd::new(class as u64, learners), &mut room, script.long);
    (room, events)
}

/// The seconds at which each of them was there.
fn there(events: &[(u32, Event)], long: u32) -> HashMap<u32, Heard> {
    let mut since: HashMap<u32, u32> = HashMap::new();
    let mut heard: HashMap<u32, Heard> = HashMap::new();
    for (at, event) in events {
        match event {
            Event::Came { id, .. } => {
                since.insert(*id, at / 1000);
            }
            Event::Left { id } => {
                if let Some(came) = since.remove(id) {
                    heard.entry(*id).or_default().add(came..at / 1000);
                }
            }
            _ => {}
        }
    }
    for (id, came) in since {
        heard.entry(id).or_default().add(came..long / 1000);
    }
    heard
}

/// How far a learner has come in a course.
#[derive(Clone, Copy)]
struct Way {
    /// Lessons that are done.
    done: usize,
    /// How likely an answer is right.
    head: f64,
    heard: f64,
    test: bool,
}

fn live_through(
    all: &Transaction,
    school: &School,
    learners: &[(u32, i64)],
    courses: &mut [CourseRow],
    dice: &mut Dice,
) -> anyhow::Result<()> {
    let now = school.now;
    let mut ways: Vec<Vec<(usize, Way)>> = Vec::new();
    let slug = |slug: &str| school.content.courses.iter().position(|course| course.slug == slug).unwrap_or(0);
    for (i, _) in learners.iter().enumerate() {
        if i == 0 {
            // The visitor. One course is finished, one is all but finished, and the others are waiting. All the classes that
            // were prepared are in these courses, so there is always one to go to.
            let way = |done, heard, test| Way { done, head: 0.86, heard, test };
            ways.push(vec![
                (slug("moon"), way(2, 0.0, false)),
                (slug("sound"), way(9, 1.0, false)),
                (slug("electricity"), way(1, 0.35, false)),
                (slug("bread"), way(9, 1.0, true)),
                (slug("patterns"), way(0, 0.0, false)),
            ]);
            continue;
        }
        let mut order: Vec<usize> = (0..courses.len()).collect();
        dice.shuffle(&mut order);
        let count = 2 + dice.below(2);
        let head = dice.between(0.45, 0.97);
        ways.push(
            order[..count]
                .iter()
                .map(|course| {
                    let lessons = courses[*course].lessons.len();
                    let done = if dice.yes(0.3) { lessons } else { dice.below(lessons + 1) };
                    let test = done == lessons && head > 0.6 && dice.yes(0.75);
                    (*course, Way { done, head, heard: dice.between(0.0, 1.0).sqrt(), test })
                })
                .collect(),
        );
    }
    {
        let mut enrol = all.prepare_cached("INSERT INTO enrolled VALUES (?1, ?2, ?3)")?;
        for ((learner, seen), ways) in learners.iter().zip(&ways) {
            for (course, way) in ways {
                // Before their first lesson, and before the class of last week.
                let days = 4 * way.done.min(courses[*course].lessons.len()) as i64 + dice.below(8) as i64;
                enrol.execute(params![learner, courses[*course].id, (seen - days * DAY).min(now - 9 * DAY)])?;
            }
        }
    }

    // The prepared classes were held last week, for those who were still coming.
    for (course, row) in school.content.courses.iter().zip(courses.iter_mut()) {
        for (lesson, (lesson_id, _)) in course.lessons.iter().zip(&row.lessons) {
            let Some(script) = lesson.script.as_deref().and_then(|slug| school.content.script(slug)) else { continue };
            let (day, minute, _) = course.slots.first().copied().unwrap_or((0, 18 * 60, 30));
            let starts = slot_after(now - WEEK - DAY, day, minute);
            all.execute(
                "INSERT INTO classes (course, lesson, title, starts, minutes, began, ended, script)
                 VALUES (?1, ?2, ?3, ?4, 10, ?4 * 1000, ?4 * 1000 + ?5, ?6)",
                params![row.id, lesson_id, script.title, starts, script.long, script.slug],
            )?;
            let class = all.last_insert_rowid();
            let over = starts + i64::from(script.long / 1000);
            row.class = Some((class, script.long / 1000, over));
            let mut crowd = crowd_of(all, school.content, row.id)?;
            crowd.retain(|(who, _)| learners.iter().any(|(id, seen)| *id == who.id && *seen > over));
            let (room, events) = play_back(script, class, crowd);
            all.execute("UPDATE classes SET most = ?2 WHERE id = ?1", params![class, room.most as i64])?;
            let mut add = all.prepare_cached("INSERT INTO heard VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for (id, heard) in there(&events, script.long) {
                add.execute(params![id, class, heard.0, i64::from(heard.count()), starts])?;
            }
        }
    }

    for (i, (learner, ways)) in learners.iter().zip(&ways).enumerate() {
        for (course, way) in ways {
            one_way(all, school, *learner, i == 0, &courses[*course], &school.content.courses[*course], way, dice)?;
        }
    }
    if let Some((visitor, _)) = learners.first() {
        review(all, *visitor, now)?;
    }
    Ok(())
}

/// What has become of a question since the lesson: the answers that followed, and when it comes back.
struct Since {
    answers: Vec<(i64, bool)>,
    at: i64,
    due: i64,
    trace: Trace,
}

/// Somebody has answered the question whenever it came back, within a day.
fn since_then(at: i64, trace: Trace, until: i64, dice: &mut Dice) -> Since {
    let mut since = Since { answers: Vec::new(), at, due: at + trace.rest() as i64 * DAY, trace };
    loop {
        let then = since.due + dice.below(DAY as usize) as i64;
        if then > until {
            return since;
        }
        let right = dice.yes(0.86);
        let grade = Grade::of(f64::from(u8::from(right)), if dice.yes(0.5) { 90.0 } else { 10.0 });
        since.trace = since.trace.next((then - since.at) as f64 / DAY as f64, grade);
        let rest = if right { since.trace.rest() } else { 1.0 };
        since.answers.push((then, right));
        (since.at, since.due) = (then, then + rest as i64 * DAY);
    }
}

/// The visitor has reviewed until the day before yesterday. A dozen questions are waiting, and each of the others comes back
/// within two weeks, or there would be nothing to see of it.
fn review(all: &Transaction, visitor: u32, now: i64) -> anyhow::Result<()> {
    let sql = "SELECT question, at, stability, difficulty, what FROM cards JOIN questions ON questions.id = question
               WHERE person = ?1 ORDER BY question";
    let row = |row: &rusqlite::Row| {
        let trace = Trace { stability: row.get(2)?, difficulty: row.get(3)? };
        Ok((row.get(0)?, row.get(1)?, trace, row.get(4)?))
    };
    let cards: Vec<(i64, i64, Trace, String)> =
        all.prepare(sql)?.query_map([visitor], row)?.collect::<Result<_, _>>()?;
    let mut dice = Dice::new(2627);
    for (id, at, trace, what) in cards {
        let question: Question = serde_json::from_str(&what)?;
        let since = loop {
            let since = since_then(at, trace, now - 2 * DAY, &mut dice);
            if since.due < now + 14 * DAY {
                break since;
            }
        };
        for (at, right) in &since.answers {
            let given = given(&question, seed_of(visitor, id), *right, &mut Dice::new(*at as u64));
            let sql =
                "INSERT INTO answers (person, question, at, points, given, how) VALUES (?1, ?2, ?3, ?4, ?5, 'review')";
            all.prepare_cached(sql)?.execute(params![visitor, id, at, f64::from(u8::from(*right)), given])?;
        }
        let Since { answers, at, due, trace } = since;
        let sql = "UPDATE cards SET at = ?3, due = ?4, stability = ?5, difficulty = ?6, times = ?7
                   WHERE person = ?1 AND question = ?2";
        let times = 1 + answers.len() as i64;
        all.prepare_cached(sql)?.execute(params![visitor, id, at, due, trace.stability, trace.difficulty, times])?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn one_way(
    all: &Transaction,
    school: &School,
    (learner, seen): (u32, i64),
    visitor: bool,
    course: &CourseRow,
    about: &crate::content::Course,
    way: &Way,
    dice: &mut Dice,
) -> anyhow::Result<()> {
    let mut answer = all.prepare_cached(
        "INSERT INTO answers (person, question, at, points, given, how) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut card = all.prepare_cached("INSERT OR REPLACE INTO cards VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)")?;
    // A lesson every four days, more or less, and the last one shortly before they were here last.
    let done = way.done.min(course.lessons.len());
    let mut last = seen;
    for (n, (lesson, questions)) in course.lessons[..done].iter().enumerate() {
        let at = seen - (done - n - 1) as i64 * 4 * DAY - dice.below(4 * DAY as usize) as i64;
        last = at;
        all.prepare_cached("INSERT INTO done VALUES (?1, ?2, ?3)")?.execute(params![learner, lesson, at])?;
        for (id, question) in questions {
            let points = f64::from(u8::from(dice.yes(way.head)));
            let given = given(question, seed_of(learner, *id), points > 0.5, dice);
            answer.execute(params![learner, id, at, points, given, "lesson"])?;
            let trace = Trace::first(Grade::of(points, 10.0));
            card.execute(params![learner, id, at, at + trace.rest() as i64 * DAY, trace.stability, trace.difficulty])?;
        }
    }
    let mut minutes = 0;
    // Nobody passes a course whose class was held after they were here.
    let test = way.test && done == course.lessons.len() && course.class.is_none_or(|(_, _, over)| over < seen);
    if let Some((class, long, over)) = course.class.filter(|(_, _, over)| *over < seen) {
        // Some have listened to the recording afterwards, and some have not come at all.
        let mut heard = Heard::default();
        let known: Option<Vec<u8>> = all
            .prepare_cached("SELECT seconds FROM heard WHERE person = ?1 AND class = ?2")?
            .query_map(params![learner, class], |row| row.get(0))?
            .next()
            .transpose()?;
        heard.0 = known.unwrap_or_default();
        let finished = test || (visitor && way.heard > 0.9);
        if visitor || finished || dice.yes(0.4) {
            heard.add(0..(f64::from(long) * if finished { 1.0 } else { way.heard }) as u32);
        }
        minutes = heard.count() / 60;
        if heard.count() > 0 {
            all.prepare_cached(
                "INSERT INTO heard VALUES (?1, ?2, ?3, 0, ?4) ON CONFLICT DO UPDATE SET seconds = excluded.seconds",
            )?
            .execute(params![learner, class, heard.0, (over + DAY).min(seen)])?;
        }
        last = last.max(over);
    }
    if test {
        let at = last + dice.below(1 + (seen - last) as usize) as i64;
        let score = (way.head * 100.0 + dice.between(-9.0, 9.0)).clamp(40.0, 100.0) as i64 / 10 * 10;
        let mut asked: Vec<i64> = course.last.iter().map(|(id, _)| *id).collect();
        asked.truncate(10);
        all.prepare_cached(
            "INSERT INTO tests (person, course, began, ended, score, questions, given) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]')",
        )?
        .execute(params![learner, course.id, at - 700, at, score, serde_json::to_string(&asked)?])?;
        if score >= about.pass {
            let name: String = all.query_row("SELECT name FROM people WHERE id = ?1", [learner], |row| row.get(0))?;
            let certificate = Certificate {
                number: new_number(Dice::seed(&[school.id as u64, learner.into(), course.id as u64])),
                school: school.name.to_string(),
                name,
                course: about.title.clone(),
                day: ((at + ZONE) / DAY) as u32,
                score: score as u8,
                minutes,
            };
            write_certificate(all, school.id, learner, course.id, at, &certificate, school.key)?;
        }
    }
    Ok(())
}

/// An answer that somebody could have given.
fn given(question: &Question, seed: u64, right: bool, dice: &mut Dice) -> String {
    if right {
        return serde_json::to_string(&question.right(seed)).unwrap_or_default();
    }
    let wrong = match &question.kind {
        Kind::One { options, .. } => {
            let good = question.right(seed).pick.and_then(|pick| pick.first().copied()).unwrap_or(0);
            // Wrong answers are not spread evenly. Most people make the same mistake.
            let others: Vec<usize> = (0..options.len()).filter(|i| *i != good).collect();
            serde_json::json!({ "pick": [others[dice.pick(&[6.0, 3.0, 1.0, 1.0, 1.0, 1.0, 1.0][..others.len()])]] })
        }
        _ => serde_json::json!({ "text": "?" }),
    };
    wrong.to_string()
}

pub fn write_certificate(
    db: &Connection,
    school: i64,
    person: u32,
    course: i64,
    at: i64,
    what: &Certificate,
    key: &SigningKey,
) -> anyhow::Result<()> {
    db.prepare_cached(
        "INSERT INTO certificates (number, school, person, course, name, title, at, score, minutes, code)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        what.number,
        school,
        person,
        course,
        what.name,
        what.course,
        at,
        what.score,
        what.minutes,
        what.sign(key)
    ])?;
    Ok(())
}

/// The first time after this one at which it is this day of the week and this minute at the school.
fn slot_after(then: i64, day: i64, minute: i64) -> i64 {
    let local = then + ZONE;
    let week = (local - MONDAY).div_euclid(WEEK) * WEEK + MONDAY;
    let at = week + day * DAY + minute * 60;
    (if at <= local { at + WEEK } else { at }) - ZONE
}

/// Writes the classes of the next two weeks into the timetable. Those that are there already stay as they are, and one that
/// was taken out by hand does not come back, because it is only planned once.
pub fn plan_ahead(db: &Connection, school: i64, now: i64) -> anyhow::Result<()> {
    let sql =
        "SELECT id, slots, coalesce((SELECT max(starts) FROM classes WHERE course = courses.id AND script IS NULL), 0)
               FROM courses WHERE school = ?1 AND slots <> '[]'";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let courses: Vec<(i64, String, i64)> =
        db.prepare_cached(sql)?.query_map([school], row)?.collect::<Result<_, _>>()?;
    for (course, slots, last) in courses {
        let lessons: Vec<(i64, String)> = db
            .prepare_cached("SELECT id, title FROM lessons WHERE course = ?1 ORDER BY n")?
            .query_map([course], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if lessons.is_empty() {
            continue;
        }
        let slots: Vec<(i64, i64, i64)> = serde_json::from_str(&slots)?;
        for (n, (day, minute, minutes)) in slots.iter().enumerate() {
            let mut starts = slot_after(now, *day, *minute);
            while starts < now + 2 * WEEK {
                if starts > last {
                    // Every class is about the lesson after the one before it.
                    let turn = (starts + ZONE - MONDAY).div_euclid(WEEK) as usize * slots.len() + n;
                    let (lesson, title) = &lessons[turn % lessons.len()];
                    db.prepare_cached(
                        "INSERT INTO classes (course, lesson, title, starts, minutes) VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?
                    .execute(params![course, lesson, title, starts, minutes])?;
                }
                starts += WEEK;
            }
        }
    }
    Ok(())
}

/// Somebody has planned a class by hand and has not looked who is where. The office finds it on its first page.
fn overlook(db: &Connection, school: i64, now: i64) -> anyhow::Result<()> {
    let sql = "SELECT min(starts) FROM classes JOIN courses ON courses.id = course
               WHERE school = ?1 AND slug = 'palm' AND starts > ?2";
    let starts: Option<i64> = db.query_row(sql, params![school, now + DAY], |row| row.get(0))?;
    db.execute(
        "INSERT INTO classes (course, title, starts, minutes)
         SELECT id, 'Bring your own dough', ?2 + 900, 45 FROM courses WHERE school = ?1 AND slug = 'bread' AND ?2 IS NOT NULL",
        params![school, starts],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monday_at_six_is_monday_at_six() {
        // Wednesday, 30 December 2026, 12:00 in Dubai.
        let now = 1_798_617_600;
        assert_eq!(slot_after(now, 0, 18 * 60) - now, 5 * DAY + 6 * 3600);
        assert_eq!(slot_after(now, 2, 18 * 60) - now, 6 * 3600);
        assert_eq!(slot_after(now, 2, 12 * 60) - now, WEEK);
        assert_eq!(slot_after(now, 2, 12 * 60 + 1) - now, 60);
    }
}
