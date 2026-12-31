//! The website of the learners: their courses, the questions that come back, tests and certificates.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use rand::RngExt;
use rusqlite::{Connection, OptionalExtension, params};
use sabbura_core::{
    Dice,
    certificate::{Certificate, new_number},
    heard::Heard,
    mark::{Answer as Given, Question},
    memory::{Grade, Trace},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    app::{Answer, App, DAY, No, Shared, bad, missing, seconds},
    doors::{Learner, private},
    hub::{CLASS, Class, State as At, class_row},
    live::class_for,
    people::Person,
    seed,
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/learn/home", get(home))
        .route("/api/learn/courses/{id}", get(course))
        .route("/api/learn/courses/{id}/join", post(join))
        .route("/api/learn/courses/{id}/test", post(begin_test))
        .route("/api/learn/courses/{id}/certificate", post(certify))
        .route("/api/learn/lessons/{id}", get(lesson))
        .route("/api/learn/lessons/{id}/done", post(done))
        .route("/api/learn/questions/{id}", post(answer))
        .route("/api/learn/review", get(review))
        .route("/api/learn/tests/{id}", get(test).post(fill_in))
        .route("/api/learn/tests/{id}/end", post(end_test))
        .route("/api/learn/classes/{id}", get(class))
        .route("/api/learn/classes/{id}/heard", post(listened))
        .route("/api/learn/certificates", get(certificates))
}

// ---- classes, as a list shows them ---------------------------------------------------------------------------------------------------

/// The prepared classes that are on now have a row like every other one, from the moment on at which somebody looks.
pub fn repeat(app: &App, school: i64, now: i64) -> anyhow::Result<()> {
    let db = app.db();
    for (script, starts) in app.content.on(now) {
        db.prepare_cached(
            "INSERT INTO classes (course, lesson, title, starts, minutes, began, ended, script, again)
             SELECT course, lesson, classes.title, ?3, minutes, ?3 * 1000, ?3 * 1000 + ?4, script, classes.id FROM classes
             JOIN courses ON courses.id = course WHERE school = ?1 AND script = ?2 AND again IS NULL LIMIT 1
             ON CONFLICT DO NOTHING",
        )?
        .execute(params![school, script.slug, starts, script.long])?;
    }
    Ok(())
}

pub fn classes(db: &Connection, how: &str, values: impl rusqlite::Params) -> anyhow::Result<Vec<Class>> {
    let sql = format!("{CLASS} {how}");
    Ok(db.prepare_cached(&sql)?.query_map(values, class_row)?.collect::<Result<_, _>>()?)
}

pub fn card(app: &App, class: &Class, heard: Option<f64>) -> Value {
    let state = match class.state() {
        At::Planned => "planned",
        At::On => "on",
        At::Over => "over",
    };
    let here = app.hub.get(class.id).map(|live| live.count());
    json!({
        "id": class.id, "course": class.course, "slug": class.slug, "in": class.course_title, "title": class.title,
        "teacher": class.teacher_name, "starts": class.starts, "minutes": class.minutes, "began": class.began,
        "ended": class.ended, "state": state, "prepared": class.script.is_some(), "again": class.again.is_some(),
        "most": class.most, "here": here, "heard": heard, "lesson": class.lesson, "long": class.long(),
    })
}

/// How much of a class somebody has heard, from 0 to 1.
fn share(db: &Connection, person: u32, class: &Class) -> anyhow::Result<f64> {
    let sql = "SELECT seconds FROM heard WHERE person = ?1 AND class = ?2";
    let seconds: Option<Vec<u8>> =
        db.prepare_cached(sql)?.query_row(params![person, class.original()], |row| row.get(0)).optional()?;
    Ok(seconds.map_or(0.0, |seconds| Heard(seconds).share(class.long())))
}

fn cards(app: &App, person: u32, classes: &[Class]) -> anyhow::Result<Vec<Value>> {
    let shares: Vec<f64> = {
        let db = app.db();
        classes.iter().map(|class| share(&db, person, class)).collect::<Result<_, _>>()?
    };
    Ok(classes.iter().zip(shares).map(|(class, share)| card(app, class, Some(share))).collect())
}

// ---- how far somebody has come -------------------------------------------------------------------------------------------------------

pub struct Rules {
    pub pass: i64,
    pub heard: i64,
}

pub struct Progress {
    pub lessons: i64,
    pub done: i64,
    /// The classes of the course that were held, and how much of each was heard.
    pub classes: Vec<f64>,
    pub minutes: u32,
    pub test: Option<i64>,
    pub certificate: Option<String>,
}

impl Progress {
    pub fn of(db: &Connection, person: u32, course: i64) -> anyhow::Result<Self> {
        let count = |sql: &str| -> anyhow::Result<i64> {
            Ok(db.prepare_cached(sql)?.query_row(params![person, course], |row| row.get(0))?)
        };
        let lessons = count("SELECT count(*) FROM lessons WHERE course = ?2 AND ?1 > 0")?;
        let done =
            count("SELECT count(*) FROM done JOIN lessons ON lessons.id = lesson WHERE person = ?1 AND course = ?2")?;
        // What was held before somebody came into the course counts as well. The recording is there.
        let held = "WHERE classes.course = ?1 AND again IS NULL AND ended IS NOT NULL AND ended <= ?2 ORDER BY starts";
        let mut minutes = 0;
        let mut shares = Vec::new();
        for class in classes(db, held, params![course, crate::app::millis()])? {
            let part = share(db, person, &class)?;
            minutes += (part * f64::from(class.long())) as u32;
            shares.push(part);
        }
        // When the office has taken a certificate back, the tests before that are worth nothing any more.
        let test = "SELECT max(score) FROM tests WHERE person = ?1 AND course = ?2 AND ended > coalesce(
                    (SELECT max(taken_back) FROM certificates WHERE person = ?1 AND course = ?2), 0)";
        let test = db.prepare_cached(test)?.query_row(params![person, course], |row| row.get(0))?;
        let certificate = db
            .prepare_cached(
                "SELECT number FROM certificates WHERE person = ?1 AND course = ?2 AND taken_back IS NULL ORDER BY at DESC",
            )?
            .query_row(params![person, course], |row| row.get(0))
            .optional()?;
        Ok(Self { lessons, done, classes: shares, minutes: minutes / 60, test, certificate })
    }

    pub fn enough_heard(&self, rules: &Rules) -> usize {
        self.classes.iter().filter(|share| (*share * 100.0).round() as i64 >= rules.heard).count()
    }
    /// Everything but the test.
    pub fn ready(&self, rules: &Rules) -> bool {
        self.lessons > 0 && self.done == self.lessons && self.enough_heard(rules) == self.classes.len()
    }
    pub fn earned(&self, rules: &Rules) -> bool {
        self.ready(rules) && self.test.is_some_and(|score| score >= rules.pass)
    }
    /// Of the whole way to the certificate, from 0 to 1.
    pub fn way(&self, rules: &Rules) -> f64 {
        let steps = self.lessons as f64 + self.classes.len() as f64 + 1.0;
        let heard = self.classes.iter().map(|share| (share * 100.0 / rules.heard.max(1) as f64).min(1.0)).sum::<f64>();
        let test = self.test.is_some_and(|score| score >= rules.pass);
        (self.done as f64 + heard + f64::from(u8::from(test))) / steps
    }

    pub fn told(&self, rules: &Rules) -> Value {
        json!({
            "lessons": self.lessons, "done": self.done, "classes": self.classes.len(), "heard": self.enough_heard(rules),
            "test": self.test, "pass": rules.pass, "need": rules.heard, "way": self.way(rules),
            "ready": self.ready(rules), "earned": self.earned(rules), "certificate": self.certificate,
            "minutes": self.minutes,
        })
    }
}

struct Course {
    id: i64,
    slug: String,
    title: String,
    line: String,
    teacher: Option<String>,
    open: bool,
    rules: Rules,
    joined: Option<i64>,
}

const COURSE: &str = "SELECT courses.id, slug, title, line, people.name, courses.open, pass, heard, enrolled.at FROM courses
    LEFT JOIN people ON people.id = teacher LEFT JOIN enrolled ON enrolled.course = courses.id AND enrolled.person = ?1";

fn course_row(row: &rusqlite::Row) -> rusqlite::Result<Course> {
    Ok(Course {
        id: row.get(0)?,
        slug: row.get(1)?,
        title: row.get(2)?,
        line: row.get(3)?,
        teacher: row.get(4)?,
        open: row.get(5)?,
        rules: Rules { pass: row.get(6)?, heard: row.get(7)? },
        joined: row.get(8)?,
    })
}

impl Course {
    fn find(db: &Connection, person: &Person, id: i64) -> Result<Self, No> {
        let sql = format!("{COURSE} WHERE courses.id = ?2 AND courses.school = ?3");
        let found = db.prepare_cached(&sql)?.query_row(params![person.id, id, person.school], course_row);
        found.optional()?.ok_or_else(missing)
    }
    /// A course that this learner is in.
    fn mine(db: &Connection, person: &Person, id: i64) -> Result<Self, No> {
        let course = Self::find(db, person, id)?;
        if course.joined.is_some() { Ok(course) } else { Err(bad("You are not in this course yet.")) }
    }
    fn told(&self) -> Value {
        json!({
            "id": self.id, "slug": self.slug, "title": self.title, "line": self.line, "teacher": self.teacher,
            "open": self.open, "joined": self.joined,
        })
    }
}

async fn home(State(app): State<Shared>, Learner(person): Learner) -> Answer {
    let now = seconds();
    repeat(&app, person.school, now)?;
    let (on, next, courses, due, papers) = {
        let db = app.db();
        let mine = "WHERE courses.school = ?1 AND classes.course IN (SELECT course FROM enrolled WHERE person = ?2)";
        let on =
            format!("{mine} AND began <= ?3 AND (ended IS NULL OR ended > ?3) ORDER BY script IS NOT NULL, began DESC");
        let on = classes(&db, &on, params![person.school, person.id, now * 1000])?;
        let next = format!("{mine} AND began IS NULL AND starts > ?3 ORDER BY starts LIMIT 6");
        let next = classes(&db, &next, params![person.school, person.id, now - 600])?;
        let sql = format!("{COURSE} WHERE courses.school = ?2 ORDER BY n");
        let all: Vec<Course> = db
            .prepare_cached(&sql)?
            .query_map(params![person.id, person.school], course_row)?
            .collect::<Result<_, _>>()?;
        let mut courses = Vec::new();
        for course in all.iter().filter(|course| course.joined.is_some() || course.open) {
            let mut told = course.told();
            if course.joined.is_some() {
                told["progress"] = Progress::of(&db, person.id, course.id)?.told(&course.rules);
                let sql = "SELECT id, n, title FROM lessons WHERE course = ?1 AND NOT EXISTS
                           (SELECT 1 FROM done WHERE lesson = lessons.id AND person = ?2) ORDER BY n LIMIT 1";
                let row = |row: &rusqlite::Row| {
                    Ok(
                        json!({ "id": row.get::<_, i64>(0)?, "n": row.get::<_, i64>(1)?, "title": row.get::<_, String>(2)? }),
                    )
                };
                told["next"] = db.prepare_cached(sql)?.query_row(params![course.id, person.id], row).optional()?.into();
            }
            courses.push(told);
        }
        let due: i64 = db
            .prepare_cached("SELECT count(*) FROM cards WHERE person = ?1 AND due <= ?2")?
            .query_row(params![person.id, now], |row| row.get(0))?;
        let papers: i64 = db
            .prepare_cached("SELECT count(*) FROM certificates WHERE person = ?1 AND taken_back IS NULL")?
            .query_row([person.id], |row| row.get(0))?;
        (on, next, courses, due, papers)
    };
    let (on, next) = (cards(&app, person.id, &on)?, cards(&app, person.id, &next)?);
    Ok(private(&json!({ "now": now, "on": on, "next": next, "courses": courses, "due": due, "certificates": papers })))
}

async fn join(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    let course = Course::find(&db, &person, id)?;
    if !course.open && course.joined.is_none() {
        return Err(bad("The office puts learners into this course. Please ask there."));
    }
    db.execute("INSERT INTO enrolled VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![person.id, id, seconds()])?;
    Ok(private(&json!({})))
}

/// A test can be taken again, but not all day long.
const TESTS_A_DAY: i64 = 5;
const TEST_QUESTIONS: usize = 10;
const TEST_MINUTES: i64 = 20;

async fn course(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    repeat(&app, person.school, seconds())?;
    let (mut told, held) = {
        let db = app.db();
        let course = Course::find(&db, &person, id)?;
        let mut told = course.told();
        let sql = "SELECT lessons.id, title, (SELECT at FROM done WHERE lesson = lessons.id AND person = ?2),
                   (SELECT count(*) FROM questions WHERE lesson = lessons.id),
                   (SELECT count(DISTINCT question) FROM answers JOIN questions ON questions.id = question
                    WHERE person = ?2 AND lesson = lessons.id AND points >= 0.99)
                   FROM lessons WHERE course = ?1 ORDER BY n";
        let row = |row: &rusqlite::Row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "title": row.get::<_, String>(1)?, "done": row.get::<_, Option<i64>>(2)?,
                "questions": row.get::<_, i64>(3)?, "right": row.get::<_, i64>(4)?,
            }))
        };
        let lessons: Vec<Value> =
            db.prepare_cached(sql)?.query_map(params![id, person.id], row)?.collect::<Result<_, _>>()?;
        told["lessons"] = lessons.into();
        told["progress"] = Progress::of(&db, person.id, id)?.told(&course.rules);
        // The one that is going on can still be handed in, so it is not counted yet.
        let sql = "SELECT count(*) FROM tests WHERE person = ?1 AND course = ?2 AND began > ?3
                   AND (ended IS NOT NULL OR began <= ?4)";
        let times = params![person.id, id, seconds() - DAY, seconds() - TEST_MINUTES * 60];
        let tries: i64 = db.query_row(sql, times, |row| row.get(0))?;
        let questions: i64 =
            db.query_row("SELECT count(*) FROM questions WHERE course = ?1", [id], |row| row.get(0))?;
        told["test"] = json!({
            "left": (TESTS_A_DAY - tries).max(0), "questions": (questions as usize).min(TEST_QUESTIONS),
            "minutes": TEST_MINUTES,
        });
        told["learners"] =
            db.query_row("SELECT count(*) FROM enrolled WHERE course = ?1", [id], |row| row.get::<_, i64>(0))?.into();
        // All that were held, because a certificate asks for all of them.
        let how = "WHERE classes.course = ?1 AND (again IS NULL OR ended > ?2) AND (began IS NOT NULL OR starts > ?3)
                   ORDER BY starts LIMIT 500";
        let now = seconds();
        (told, classes(&db, how, params![id, now * 1000, now - 600])?)
    };
    told["classes"] = cards(&app, person.id, &held)?.into();
    Ok(private(&told))
}

// ---- lessons and questions -----------------------------------------------------------------------------------------------------------

/// Everybody sees the options in an order of their own.
pub fn seed_of(person: u32, question: i64) -> u64 {
    Dice::seed(&[person.into(), question as u64])
}

fn asked(id: i64, question: &Question, seed: u64) -> Value {
    let mut told = json!(question.show(seed));
    told["id"] = id.into();
    told
}

async fn lesson(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    let sql = "SELECT course, n, title, body, (SELECT at FROM done WHERE lesson = lessons.id AND person = ?2)
               FROM lessons WHERE id = ?1";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?));
    let found: Option<(i64, i64, String, String, Option<i64>)> =
        db.prepare_cached(sql)?.query_row(params![id, person.id], row).optional()?;
    let (course, n, title, body, done) = found.ok_or_else(missing)?;
    let course = Course::mine(&db, &person, course)?;
    let near = |sql: &str| -> anyhow::Result<Value> {
        let row = |row: &rusqlite::Row| Ok(json!({ "id": row.get::<_, i64>(0)?, "title": row.get::<_, String>(1)? }));
        Ok(db.prepare_cached(sql)?.query_row(params![course.id, n], row).optional()?.into())
    };
    let before = near("SELECT id, title FROM lessons WHERE course = ?1 AND n < ?2 ORDER BY n DESC LIMIT 1")?;
    let after = near("SELECT id, title FROM lessons WHERE course = ?1 AND n > ?2 ORDER BY n LIMIT 1")?;
    let count: i64 = db.query_row("SELECT count(*) FROM lessons WHERE course = ?1", [course.id], |row| row.get(0))?;
    let sql = "SELECT questions.id, what, points, given FROM questions LEFT JOIN answers ON answers.id =
               (SELECT max(id) FROM answers WHERE question = questions.id AND person = ?2) WHERE lesson = ?1 ORDER BY n";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
    let rows: Vec<(i64, String, Option<f64>, Option<String>)> =
        db.prepare_cached(sql)?.query_map(params![id, person.id], row)?.collect::<Result<_, _>>()?;
    let mut questions = Vec::new();
    for (id, what, points, given) in rows {
        let question: Question = serde_json::from_str(&what)?;
        let seed = seed_of(person.id, id);
        let mut told = asked(id, &question, seed);
        if let Some(points) = points {
            let given: Value = serde_json::from_str(&given.unwrap_or_default()).unwrap_or_default();
            told["answer"] = verdict(&question, seed, points);
            told["answer"]["given"] = given;
        }
        questions.push(told);
    }
    Ok(private(&json!({
        "id": id, "n": n, "of": count, "title": title, "body": body, "done": done, "course": course.told(),
        "before": before, "after": after, "questions": questions,
    })))
}

fn verdict(question: &Question, seed: u64, points: f64) -> Value {
    json!({ "points": points, "right": question.right(seed), "why": question.why })
}

async fn done(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    let course: Option<i64> =
        db.query_row("SELECT course FROM lessons WHERE id = ?1", [id], |row| row.get(0)).optional()?;
    let course = Course::mine(&db, &person, course.ok_or_else(missing)?)?;
    db.execute("INSERT INTO done VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![person.id, id, seconds()])?;
    Ok(private(&json!({ "progress": Progress::of(&db, person.id, course.id)?.told(&course.rules) })))
}

fn question(db: &Connection, person: &Person, id: i64) -> Result<(Question, i64), No> {
    let sql = "SELECT what, course FROM questions WHERE id = ?1";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?));
    let found: Option<(String, i64)> = db.prepare_cached(sql)?.query_row([id], row).optional()?;
    let (what, course) = found.ok_or_else(missing)?;
    Course::mine(db, person, course)?;
    Ok((serde_json::from_str(&what)?, course))
}

/// Remembers when to ask again, and returns the days until then.
fn remember(db: &Connection, person: u32, id: i64, grade: Grade, now: i64) -> anyhow::Result<f64> {
    let sql = "SELECT at, stability, difficulty FROM cards WHERE person = ?1 AND question = ?2";
    let row =
        |row: &rusqlite::Row| Ok((row.get::<_, i64>(0)?, Trace { stability: row.get(1)?, difficulty: row.get(2)? }));
    let old = db.prepare_cached(sql)?.query_row(params![person, id], row).optional()?;
    let trace = match old {
        // Somebody who tries again a minute later has not shown anything but a good eye.
        Some((at, trace)) if now - at < 3600 && grade != Grade::Again => trace,
        Some((at, trace)) => trace.next((now - at) as f64 / DAY as f64, grade),
        None => Trace::first(grade),
    };
    let rest = if grade == Grade::Again { 1.0 } else { trace.rest() };
    db.prepare_cached(
        "INSERT INTO cards VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1) ON CONFLICT DO UPDATE
         SET at = ?3, due = ?4, stability = ?5, difficulty = ?6, times = times + 1",
    )?
    .execute(params![person, id, now, now + (rest * DAY as f64) as i64, trace.stability, trace.difficulty])?;
    Ok(rest)
}

#[derive(Deserialize)]
struct Told {
    given: Given,
    #[serde(default)]
    seconds: f64,
    #[serde(default)]
    review: bool,
}

async fn answer(
    State(app): State<Shared>,
    Learner(person): Learner,
    Path(id): Path<i64>,
    Json(told): Json<Told>,
) -> Answer {
    let db = app.db();
    let (question, _) = question(&db, &person, id)?;
    let (seed, now) = (seed_of(person.id, id), seconds());
    let points = question.points(seed, &told.given);
    let how = if told.review { "review" } else { "lesson" };
    db.prepare_cached(
        "INSERT INTO answers (person, question, at, points, given, how) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![person.id, id, now, points, serde_json::to_string(&told.given)?, how])?;
    let rest = remember(&db, person.id, id, Grade::of(points, told.seconds), now)?;
    let mut answer = verdict(&question, seed, points);
    answer["days"] = rest.into();
    Ok(private(&answer))
}

/// The questions that are about to be forgotten, the most urgent first.
async fn review(State(app): State<Shared>, Learner(person): Learner) -> Answer {
    let (db, now) = (app.db(), seconds());
    let sql = "SELECT questions.id, what, slug, title, times FROM cards JOIN questions ON questions.id = question
               JOIN courses ON courses.id = course WHERE person = ?1 AND due <= ?2 ORDER BY due LIMIT 30";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?));
    let rows: Vec<(i64, String, String, String, i64)> =
        db.prepare_cached(sql)?.query_map(params![person.id, now], row)?.collect::<Result<_, _>>()?;
    let mut cards = Vec::new();
    for (id, what, slug, title, times) in rows {
        let mut told = asked(id, &serde_json::from_str(&what)?, seed_of(person.id, id));
        (told["slug"], told["in"], told["times"]) = (slug.into(), title.into(), times.into());
        cards.push(told);
    }
    // How many come back on each of the next days.
    let sql =
        "SELECT max(0, (due - ?2 + 86399) / 86400), count(*) FROM cards WHERE person = ?1 AND due < ?2 + 14 * 86400
               GROUP BY 1 ORDER BY 1";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?));
    let days: Vec<(i64, i64)> =
        db.prepare_cached(sql)?.query_map(params![person.id, now], row)?.collect::<Result<_, _>>()?;
    let all: i64 = db.query_row("SELECT count(*) FROM cards WHERE person = ?1", [person.id], |row| row.get(0))?;
    Ok(private(&json!({ "cards": cards, "days": days, "all": all })))
}

// ---- tests ---------------------------------------------------------------------------------------------------------------------------

struct Test {
    id: i64,
    course: i64,
    began: i64,
    ended: Option<i64>,
    score: Option<i64>,
    questions: Vec<i64>,
    given: HashMap<i64, Given>,
}

fn test_row(row: &rusqlite::Row) -> rusqlite::Result<Test> {
    let (questions, given): (String, String) = (row.get(5)?, row.get(6)?);
    Ok(Test {
        id: row.get(0)?,
        course: row.get(1)?,
        began: row.get(2)?,
        ended: row.get(3)?,
        score: row.get(4)?,
        questions: serde_json::from_str(&questions).unwrap_or_default(),
        given: serde_json::from_str(&given).unwrap_or_default(),
    })
}
const TEST: &str = "SELECT id, course, began, ended, score, questions, given FROM tests";

impl Test {
    fn find(db: &Connection, person: &Person, id: i64) -> Result<Self, No> {
        let sql = format!("{TEST} WHERE id = ?1 AND person = ?2");
        db.query_row(&sql, params![id, person.id], test_row).optional()?.ok_or_else(missing)
    }

    /// Another test shows the same options in another order.
    fn seed(&self, question: i64) -> u64 {
        Dice::seed(&[1, self.id as u64, question as u64])
    }

    fn told(&self, db: &Connection) -> anyhow::Result<Value> {
        let mut questions = Vec::new();
        for id in &self.questions {
            let what: Option<String> = db
                .prepare_cached("SELECT what FROM questions WHERE id = ?1")?
                .query_row([id], |row| row.get(0))
                .optional()?;
            let Some(question) = what.and_then(|what| serde_json::from_str::<Question>(&what).ok()) else { continue };
            let seed = self.seed(*id);
            let mut told = asked(*id, &question, seed);
            told["given"] = json!(self.given.get(id));
            if self.ended.is_some() {
                // As it was counted then. The question may have other options now.
                let sql = "SELECT points FROM answers WHERE question = ?1 AND at = ?2 AND how = 'test'
                           AND person = (SELECT person FROM tests WHERE id = ?3)";
                let row = |row: &rusqlite::Row| row.get(0);
                let points = db.prepare_cached(sql)?.query_row(params![id, self.ended, self.id], row).optional()?;
                let now = || self.given.get(id).map_or(0.0, |given| question.points(seed, given));
                told["answer"] = verdict(&question, seed, points.unwrap_or_else(now));
            }
            questions.push(told);
        }
        let sql = "SELECT slug, title, pass FROM courses WHERE id = ?1";
        let (slug, title, pass): (String, String, i64) =
            db.query_row(sql, [self.course], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(json!({
            "id": self.id, "course": self.course, "slug": slug, "in": title, "pass": pass, "began": self.began,
            "until": self.began + TEST_MINUTES * 60, "ended": self.ended, "score": self.score, "questions": questions,
        }))
    }
}

async fn begin_test(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let (db, now) = (app.db(), seconds());
    let course = Course::mine(&db, &person, id)?;
    if !Progress::of(&db, person.id, id)?.ready(&course.rules) {
        return Err(bad("The test opens when all lessons are done and the classes are heard."));
    }
    // Whoever has closed the window goes on with the same questions, and the same clock.
    let sql = format!("{TEST} WHERE person = ?1 AND course = ?2 AND ended IS NULL AND began > ?3 ORDER BY id DESC");
    let running = params![person.id, id, now - TEST_MINUTES * 60];
    if let Some(test) = db.query_row(&sql, running, test_row).optional()? {
        return Ok(private(&test.told(&db)?));
    }
    let sql = "SELECT count(*) FROM tests WHERE person = ?1 AND course = ?2 AND began > ?3";
    let tries: i64 = db.query_row(sql, params![person.id, id, now - DAY], |row| row.get(0))?;
    if tries >= TESTS_A_DAY {
        return Err(bad("That was enough for one day. Look at the lessons again, and come back tomorrow."));
    }
    // The questions that are only in the test come first, and those of the lessons fill it up.
    let pool = |sql: &str| -> anyhow::Result<Vec<i64>> {
        Ok(db.prepare_cached(sql)?.query_map([id], |row| row.get(0))?.collect::<Result<_, _>>()?)
    };
    let mut dice = Dice::new(rand::rng().random());
    let mut last = pool("SELECT id FROM questions WHERE course = ?1 AND lesson IS NULL")?;
    let mut others = pool("SELECT id FROM questions WHERE course = ?1 AND lesson IS NOT NULL")?;
    dice.shuffle(&mut last);
    dice.shuffle(&mut others);
    last.truncate(TEST_QUESTIONS * 7 / 10);
    last.extend(others.into_iter().take(TEST_QUESTIONS - last.len()));
    dice.shuffle(&mut last);
    db.execute(
        "INSERT INTO tests (person, course, began, questions, given) VALUES (?1, ?2, ?3, ?4, '{}')",
        params![person.id, id, now, serde_json::to_string(&last)?],
    )?;
    Ok(private(&Test::find(&db, &person, db.last_insert_rowid())?.told(&db)?))
}

async fn test(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    Ok(private(&Test::find(&db, &person, id)?.told(&db)?))
}

#[derive(Deserialize)]
struct FillIn {
    question: i64,
    given: Given,
}

/// Every answer is written down at once. A battery that runs out does not take them along.
async fn fill_in(
    State(app): State<Shared>,
    Learner(person): Learner,
    Path(id): Path<i64>,
    Json(told): Json<FillIn>,
) -> Answer {
    let db = app.db();
    let mut test = Test::find(&db, &person, id)?;
    // The line may have been slow. Half a minute is nobody's fault.
    if test.ended.is_some() || seconds() > test.began + TEST_MINUTES * 60 + 30 {
        return Err(bad("The time for this test is over."));
    }
    if !test.questions.contains(&told.question) {
        return Err(missing());
    }
    test.given.insert(told.question, told.given);
    db.execute("UPDATE tests SET given = ?2 WHERE id = ?1", params![id, serde_json::to_string(&test.given)?])?;
    Ok(private(&json!({})))
}

async fn end_test(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let mut db = app.db();
    let mut test = Test::find(&db, &person, id)?;
    if test.ended.is_none() {
        let now = seconds();
        let all = db.transaction()?;
        let (mut sum, mut count) = (0.0, 0);
        for question_id in &test.questions {
            // The teacher may have thrown a question away in the meantime. Then it counts for nobody.
            let what: Option<String> = all
                .query_row("SELECT what FROM questions WHERE id = ?1", [question_id], |row| row.get(0))
                .optional()?;
            let Some(what) = what else { continue };
            let question: Question = serde_json::from_str(&what)?;
            let given = test.given.get(question_id).cloned().unwrap_or_default();
            let points = question.points(test.seed(*question_id), &given);
            sum += points;
            count += 1;
            all.execute(
                "INSERT INTO answers (person, question, at, points, given, how) VALUES (?1, ?2, ?3, ?4, ?5, 'test')",
                params![person.id, question_id, now, points, serde_json::to_string(&given)?],
            )?;
            remember(&all, person.id, *question_id, Grade::of(points, 10.0), now)?;
        }
        let score = (sum / f64::from(count.max(1)) * 100.0).round() as i64;
        all.execute("UPDATE tests SET ended = ?2, score = ?3 WHERE id = ?1", params![id, now, score])?;
        all.commit()?;
        (test.ended, test.score) = (Some(now), Some(score));
    }
    Ok(private(&test.told(&db)?))
}

// ---- certificates --------------------------------------------------------------------------------------------------------------------

async fn certify(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let (db, now) = (app.db(), seconds());
    let course = Course::mine(&db, &person, id)?;
    let progress = Progress::of(&db, person.id, id)?;
    if let Some(number) = progress.certificate {
        return Ok(private(&json!({ "number": number })));
    }
    if !progress.earned(&course.rules) {
        return Err(bad("There is still something to do in this course."));
    }
    let school = db.query_row("SELECT name FROM schools WHERE id = ?1", [person.school], |row| row.get(0))?;
    let certificate = Certificate {
        number: new_number(rand::rng().random()),
        school,
        name: person.name.clone(),
        course: course.title,
        day: ((now + 4 * 3600) / DAY) as u32,
        score: progress.test.unwrap_or(0) as u8,
        minutes: progress.minutes,
    };
    seed::write_certificate(&db, person.school, person.id, id, now, &certificate, &app.key)?;
    Ok(private(&json!({ "number": certificate.number })))
}

async fn certificates(State(app): State<Shared>, Learner(person): Learner) -> Answer {
    let db = app.db();
    let sql = "SELECT number, slug, certificates.name, certificates.title, at, score, minutes, code FROM certificates
               LEFT JOIN courses ON courses.id = course WHERE person = ?1 AND taken_back IS NULL ORDER BY at DESC";
    let row = |row: &rusqlite::Row| {
        Ok(json!({
            "number": row.get::<_, String>(0)?, "slug": row.get::<_, Option<String>>(1)?, "name": row.get::<_, String>(2)?,
            "title": row.get::<_, String>(3)?, "at": row.get::<_, i64>(4)?, "score": row.get::<_, i64>(5)?,
            "minutes": row.get::<_, i64>(6)?, "code": row.get::<_, String>(7)?,
        }))
    };
    let all: Vec<Value> = db.prepare_cached(sql)?.query_map([person.id], row)?.collect::<Result<_, _>>()?;
    Ok(private(&json!({ "certificates": all })))
}

// ---- one class -----------------------------------------------------------------------------------------------------------------------

async fn class(State(app): State<Shared>, Learner(person): Learner, Path(id): Path<i64>) -> Answer {
    let class = class_for(&app, &person, id)?;
    let share = share(&app.db(), person.id, &class)?;
    let mut told = card(&app, &class, Some(share));
    if class.state() == At::Over {
        told["marks"] = json!(app.hub.room(&app, &class)?.marks(false));
        let sql = "SELECT seconds FROM heard WHERE person = ?1 AND class = ?2";
        let seconds: Option<Vec<u8>> =
            app.db().query_row(sql, params![person.id, class.original()], |row| row.get(0)).optional()?;
        told["seconds"] = json!(seconds.map(|seconds| parts(&Heard(seconds))));
    }
    Ok(private(&told))
}

/// The pieces that were heard, from second to second.
pub fn parts(heard: &Heard) -> Vec<(u32, u32)> {
    let mut parts: Vec<(u32, u32)> = Vec::new();
    for second in (0..heard.0.len() as u32 * 8).filter(|second| heard.has(*second)) {
        match parts.last_mut() {
            Some(part) if part.1 == second => part.1 += 1,
            _ => parts.push((second, second + 1)),
        }
    }
    parts
}

#[derive(Deserialize)]
struct Listened {
    from: u32,
    to: u32,
}

/// Somebody listens to the recording. The live class hears it over its own line.
async fn listened(
    State(app): State<Shared>,
    Learner(person): Learner,
    Path(id): Path<i64>,
    Json(part): Json<Listened>,
) -> Answer {
    let class = class_for(&app, &person, id)?;
    let to = part.to.min(class.long());
    let who = format!("{} {}", person.id, class.original());
    if class.state() == At::Over && part.from < to && app.hub.time_enough(&who, to - part.from) {
        crate::hub::heard(&app.db(), person.id, class.original(), part.from, to, false, seconds())?;
    }
    let share = share(&app.db(), person.id, &class)?;
    Ok(private(&json!({ "heard": share })))
}
