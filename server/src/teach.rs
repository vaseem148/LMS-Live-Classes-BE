//! The website of the teachers: their courses, the classes they give, and what the class has made of them.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use sabbura_core::{
    heard::Heard,
    mark::{Answer as Given, Kept, Kind, Question},
    timetable::{Slot, clashes},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    app::{Answer, No, Shared, bad, millis, missing, seconds},
    doors::{Teacher, private},
    hub::{Class, State as At},
    learn::{Progress, Rules, card, classes, repeat, seed_of},
    live::class_for,
    office::{names, slots, together},
    people::Person,
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/teach/home", get(home))
        .route("/api/teach/courses/{id}", get(course).post(about))
        .route("/api/teach/courses/{id}/lessons", post(new_lesson))
        .route("/api/teach/courses/{id}/questions", post(new_question))
        .route("/api/teach/lessons/{id}", put(change_lesson).delete(drop_lesson))
        .route("/api/teach/lessons/{id}/move", post(move_lesson))
        .route("/api/teach/questions/{id}", put(change_question).delete(drop_question))
        .route("/api/teach/classes", post(new_class))
        .route("/api/teach/classes/{id}", get(class).put(change_class).delete(drop_class))
        .route("/api/teach/classes/{id}/begin", post(begin))
}

/// One of the courses of this teacher.
fn mine(db: &Connection, person: &Person, course: i64) -> Result<(), No> {
    let sql = "SELECT EXISTS (SELECT 1 FROM courses WHERE id = ?1 AND teacher = ?2)";
    let mine: bool = db.prepare_cached(sql)?.query_row(params![course, person.id], |row| row.get(0))?;
    if mine { Ok(()) } else { Err(missing()) }
}

async fn home(State(app): State<Shared>, Teacher(person): Teacher) -> Answer {
    let now = seconds();
    repeat(&app, person.school, now)?;
    let db = app.db();
    let mine = "WHERE courses.teacher = ?1";
    let on =
        format!("{mine} AND began <= ?2 AND (ended IS NULL OR ended > ?2) ORDER BY script IS NOT NULL, began DESC");
    let on = classes(&db, &on, params![person.id, now * 1000])?;
    let next = classes(
        &db,
        &format!("{mine} AND began IS NULL AND starts > ?2 ORDER BY starts LIMIT 8"),
        params![person.id, now - 3600],
    )?;
    let past = classes(
        &db,
        &format!("{mine} AND again IS NULL AND ended <= ?2 ORDER BY ended DESC LIMIT 8"),
        params![person.id, now * 1000],
    )?;
    let sql = "SELECT id, slug, title, line, pass, heard, open,
               (SELECT count(*) FROM lessons WHERE course = courses.id),
               (SELECT count(*) FROM questions WHERE course = courses.id) FROM courses WHERE teacher = ?1 ORDER BY n";
    let rows: Vec<(i64, Rules, Value)> = db
        .prepare_cached(sql)?
        .query_map([person.id], |row| {
            let told = json!({
                "id": row.get::<_, i64>(0)?, "slug": row.get::<_, String>(1)?, "title": row.get::<_, String>(2)?,
                "line": row.get::<_, String>(3)?, "open": row.get::<_, bool>(6)?, "lessons": row.get::<_, i64>(7)?,
                "questions": row.get::<_, i64>(8)?,
            });
            Ok((row.get(0)?, Rules { pass: row.get(4)?, heard: row.get(5)? }, told))
        })?
        .collect::<Result<_, _>>()?;
    let mut courses = Vec::new();
    for (id, rules, mut told) in rows {
        let all = learners(&db, id, &rules)?;
        let way = all.iter().map(|one| one.way).sum::<f64>() / all.len().max(1) as f64;
        told["learners"] = all.len().into();
        told["way"] = way.into();
        told["finished"] = all.iter().filter(|one| one.told["certificate"].is_string()).count().into();
        courses.push(told);
    }
    drop(db);
    let list = |classes: &[Class]| classes.iter().map(|class| card(&app, class, None)).collect::<Vec<_>>();
    Ok(private(&json!({
        "now": now, "on": list(&on), "next": list(&next), "past": list(&past), "courses": courses,
    })))
}

struct One {
    way: f64,
    told: Value,
}

/// Everybody in a course, and how far they are.
fn learners(db: &Connection, course: i64, rules: &Rules) -> anyhow::Result<Vec<One>> {
    let sql = "SELECT people.id, name, sign, nullif(seen, 0), enrolled.at,
               (SELECT avg(points) FROM answers JOIN questions ON questions.id = question
                WHERE person = people.id AND course = ?1)
               FROM enrolled JOIN people ON people.id = person WHERE course = ?1 AND people.open ORDER BY name";
    let rows: Vec<(u32, Value)> = db
        .prepare_cached(sql)?
        .query_map([course], |row| {
            let told = json!({
                "id": row.get::<_, u32>(0)?, "name": row.get::<_, String>(1)?, "sign": row.get::<_, String>(2)?,
                "seen": row.get::<_, Option<i64>>(3)?, "since": row.get::<_, i64>(4)?, "right": row.get::<_, Option<f64>>(5)?,
            });
            Ok((row.get(0)?, told))
        })?
        .collect::<Result<_, _>>()?;
    let one = |(id, mut told): (u32, Value)| {
        let progress = Progress::of(db, id, course)?;
        let way = progress.way(rules);
        for (name, value) in [
            ("way", json!(way)),
            ("done", json!(progress.done)),
            ("heard", json!(progress.classes)),
            ("test", json!(progress.test)),
            ("certificate", json!(progress.certificate)),
        ] {
            told[name] = value;
        }
        Ok(One { way, told })
    };
    rows.into_iter().map(one).collect()
}

/// How a question was answered: by how many, how well, and which of the options were taken.
#[derive(Default)]
struct Count {
    answers: i64,
    points: f64,
    picks: Vec<i64>,
}

fn counts(db: &Connection, course: i64, questions: &HashMap<i64, Question>) -> anyhow::Result<HashMap<i64, Count>> {
    // Only the first answer of everybody. The second one knows the first.
    let sql = "SELECT question, person, points, given FROM answers WHERE how = 'lesson' AND id IN
               (SELECT min(answers.id) FROM answers JOIN questions ON questions.id = question WHERE course = ?1
                GROUP BY person, question)";
    let mut all: HashMap<i64, Count> = HashMap::new();
    let mut query = db.prepare_cached(sql)?;
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?));
    for answer in query.query_map([course], row)? {
        let (id, person, points, given): (i64, u32, f64, String) = answer?;
        let Some(question) = questions.get(&id) else { continue };
        let count = all.entry(id).or_default();
        count.answers += 1;
        count.points += points;
        if let Kind::One { options, .. } | Kind::Many { options, .. } = &question.kind {
            count.picks.resize(options.len(), 0);
            let given: Given = serde_json::from_str(&given).unwrap_or_default();
            for option in question.meant(seed_of(person, id), &given.pick.unwrap_or_default()) {
                count.picks[option] += 1;
            }
        }
    }
    Ok(all)
}

async fn course(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    mine(&db, &person, id)?;
    let sql = "SELECT slug, title, line, pass, heard, open FROM courses WHERE id = ?1";
    let (rules, mut told) = db.query_row(sql, [id], |row| {
        let rules = Rules { pass: row.get(3)?, heard: row.get(4)? };
        let told = json!({
            "id": id, "slug": row.get::<_, String>(0)?, "title": row.get::<_, String>(1)?,
            "line": row.get::<_, String>(2)?, "pass": rules.pass, "heard": rules.heard, "open": row.get::<_, bool>(5)?,
        });
        Ok((rules, told))
    })?;
    let sql = "SELECT id, lesson, what FROM questions WHERE course = ?1 ORDER BY lesson IS NULL, lesson, n";
    let rows: Vec<(i64, Option<i64>, String)> = db
        .prepare_cached(sql)?
        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut questions = HashMap::new();
    for (question, _, what) in &rows {
        questions.insert(*question, serde_json::from_str::<Question>(what)?);
    }
    let counts = counts(&db, id, &questions)?;
    let of = |wanted: Option<i64>| -> Vec<Value> {
        let one = |(question, _, _): &(i64, Option<i64>, String)| {
            let mut told = json!(questions[question]);
            told["id"] = (*question).into();
            if let Some(count) = counts.get(question) {
                told["answers"] = count.answers.into();
                told["share"] = (count.points / count.answers as f64).into();
                told["picks"] = count.picks.clone().into();
            }
            told
        };
        rows.iter().filter(|(_, lesson, _)| *lesson == wanted).map(one).collect()
    };
    let sql = "SELECT id, title, body, (SELECT count(*) FROM done WHERE lesson = lessons.id) FROM lessons
               WHERE course = ?1 ORDER BY n";
    let lessons: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([id], |row| {
            let lesson: i64 = row.get(0)?;
            Ok(json!({
                "id": lesson, "title": row.get::<_, String>(1)?, "body": row.get::<_, String>(2)?,
                "done": row.get::<_, i64>(3)?, "questions": of(Some(lesson)),
            }))
        })?
        .collect::<Result<_, _>>()?;
    told["lessons"] = lessons.into();
    told["final"] = of(None).into();
    told["learners"] = learners(&db, id, &rules)?.into_iter().map(|one| one.told).collect::<Vec<_>>().into();
    let held = classes(&db, "WHERE classes.course = ?1 AND again IS NULL ORDER BY starts, classes.id", [id])?;
    drop(db);
    told["classes"] = held.iter().map(|class| card(&app, class, None)).collect::<Vec<_>>().into();
    Ok(private(&told))
}

#[derive(Deserialize)]
struct About {
    line: String,
}

async fn about(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<About>,
) -> Answer {
    let db = app.db();
    mine(&db, &person, id)?;
    let line = text(&new.line, 160, "This line is too long. One sentence is enough.")?;
    db.execute("UPDATE courses SET line = ?2 WHERE id = ?1", params![id, line])?;
    Ok(private(&json!({})))
}

fn text(text: &str, most: usize, why: &str) -> Result<String, No> {
    let text = text.trim();
    if text.is_empty() {
        return Err(bad("There is nothing in it."));
    }
    if text.chars().count() > most { Err(bad(why)) } else { Ok(text.to_string()) }
}

// ---- lessons and questions -----------------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Lesson {
    title: String,
    #[serde(default)]
    body: String,
}

const LONG_TITLE: &str = "This title is too long. Eighty letters are enough.";

impl Lesson {
    /// The title, if both of them are fit to be written down.
    fn check(&self) -> Result<String, No> {
        if self.body.chars().count() > 20_000 {
            return Err(bad("This lesson is too long. Make two of it."));
        }
        text(&self.title, 80, LONG_TITLE)
    }
}

fn lesson_course(db: &Connection, person: &Person, lesson: i64) -> Result<i64, No> {
    let sql = "SELECT course FROM lessons WHERE id = ?1";
    let course: i64 = db.query_row(sql, [lesson], |row| row.get(0)).optional()?.ok_or_else(missing)?;
    mine(db, person, course)?;
    Ok(course)
}

async fn new_lesson(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<Lesson>,
) -> Answer {
    let db = app.db();
    mine(&db, &person, id)?;
    let title = new.check()?;
    db.execute(
        "INSERT INTO lessons (course, n, title, body)
         VALUES (?1, (SELECT coalesce(max(n) + 1, 0) FROM lessons WHERE course = ?1), ?2, ?3)",
        params![id, title, new.body],
    )?;
    Ok(private(&json!({ "id": db.last_insert_rowid() })))
}

async fn change_lesson(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<Lesson>,
) -> Answer {
    let db = app.db();
    lesson_course(&db, &person, id)?;
    let title = new.check()?;
    db.execute("UPDATE lessons SET title = ?2, body = ?3 WHERE id = ?1", params![id, title, new.body])?;
    Ok(private(&json!({})))
}

async fn drop_lesson(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    let course = lesson_course(&db, &person, id)?;
    let sql = "SELECT count(*) FROM lessons WHERE course = ?1";
    if db.query_row(sql, [course], |row| row.get::<_, i64>(0))? < 2 {
        return Err(bad("A course needs at least one lesson."));
    }
    db.execute("DELETE FROM lessons WHERE id = ?1", [id])?;
    Ok(private(&json!({})))
}

#[derive(Deserialize)]
struct Move {
    to: usize,
}

async fn move_lesson(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<Move>,
) -> Answer {
    let mut db = app.db();
    let course = lesson_course(&db, &person, id)?;
    let mut order: Vec<i64> = db
        .prepare("SELECT id FROM lessons WHERE course = ?1 ORDER BY n")?
        .query_map([course], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    order.retain(|one| *one != id);
    order.insert(new.to.min(order.len()), id);
    let all = db.transaction()?;
    for (n, lesson) in order.iter().enumerate() {
        all.execute("UPDATE lessons SET n = ?2 WHERE id = ?1", params![lesson, n as i64])?;
    }
    all.commit()?;
    Ok(private(&json!({})))
}

#[derive(Deserialize)]
struct NewQuestion {
    /// None for the questions that are only in the final test.
    lesson: Option<i64>,
    what: Question,
}

async fn new_question(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<NewQuestion>,
) -> Answer {
    let db = app.db();
    mine(&db, &person, id)?;
    if let Some(lesson) = new.lesson
        && lesson_course(&db, &person, lesson)? != id
    {
        return Err(missing());
    }
    new.what.check().map_err(bad)?;
    db.execute(
        "INSERT INTO questions (course, lesson, n, what) VALUES (?1, ?2,
         (SELECT coalesce(max(n) + 1, 0) FROM questions WHERE course = ?1 AND lesson IS ?2), ?3)",
        params![id, new.lesson, serde_json::to_string(&new.what)?],
    )?;
    Ok(private(&json!({ "id": db.last_insert_rowid() })))
}

fn question_course(db: &Connection, person: &Person, question: i64) -> Result<(), No> {
    let sql = "SELECT course FROM questions WHERE id = ?1";
    let course: i64 = db.query_row(sql, [question], |row| row.get(0)).optional()?.ok_or_else(missing)?;
    mine(db, person, course)
}

async fn change_question(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<Question>,
) -> Answer {
    let mut db = app.db();
    question_course(&db, &person, id)?;
    new.check().map_err(bad)?;
    let old: String = db.query_row("SELECT what FROM questions WHERE id = ?1", [id], |row| row.get(0))?;
    let old: Question = serde_json::from_str(&old)?;
    let all = db.transaction()?;
    all.execute("UPDATE questions SET what = ?2 WHERE id = ?1", params![id, serde_json::to_string(&new)?])?;
    let kept = old.keeps(&new);
    if kept != Kept::All {
        // Which option somebody has picked is a number, and the numbers have changed.
        let answers = match kept {
            Kept::Points => "UPDATE answers SET given = '{}' WHERE question = ?1",
            _ => "DELETE FROM answers WHERE question = ?1",
        };
        all.execute(answers, [id])?;
        let here = "WHERE course = (SELECT course FROM questions WHERE id = ?1)";
        all.execute(&format!("UPDATE tests SET given = json_remove(given, '$.\"' || ?1 || '\"') {here}"), [id])?;
        // A test that is going on does without the question, because it was asked in another way.
        let others = "SELECT json_group_array(value) FROM json_each(tests.questions) WHERE value <> ?1";
        let sql = format!("UPDATE tests SET questions = ({others}) {here} AND (ended IS NULL OR ?2)");
        all.execute(&sql, params![id, kept == Kept::Nothing])?;
    }
    all.commit()?;
    Ok(private(&json!({})))
}

async fn drop_question(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    let db = app.db();
    question_course(&db, &person, id)?;
    db.execute("DELETE FROM questions WHERE id = ?1", [id])?;
    Ok(private(&json!({})))
}

// ---- classes -------------------------------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct NewClass {
    course: i64,
    #[serde(default)]
    lesson: Option<i64>,
    title: String,
    /// Seconds since 1970. Without it, the class begins now.
    #[serde(default)]
    starts: Option<i64>,
    minutes: i64,
}

/// What speaks against a class at this time, in words.
pub fn against(db: &Connection, school: i64, new: &Slot) -> anyhow::Result<Vec<Value>> {
    let others = slots(db, school, new.starts - 12 * 3600, new.ends())?;
    let both = together(db, school)?;
    let found = clashes(new, &others, |a, b| both.get(&(a.min(b), a.max(b))).copied().unwrap_or(0));
    names(db, &found)
}

/// With a lesson, if it is one of this course.
pub const NEW_CLASS: &str = "INSERT INTO classes (course, lesson, title, starts, minutes)
    VALUES (?1, (SELECT id FROM lessons WHERE id = ?2 AND course = ?1), ?3, ?4, ?5)";

pub fn check_class(title: &str, starts: i64, minutes: i64) -> Result<String, No> {
    let title = text(title, 80, LONG_TITLE)?;
    if !(5..=180).contains(&minutes) {
        return Err(bad("A class takes between five minutes and three hours."));
    }
    if starts < seconds() - 300 || starts > seconds() + 366 * 86_400 {
        return Err(bad("A class cannot begin then."));
    }
    Ok(title)
}

async fn new_class(State(app): State<Shared>, Teacher(person): Teacher, Json(new): Json<NewClass>) -> Answer {
    let db = app.db();
    mine(&db, &person, new.course)?;
    let starts = new.starts.unwrap_or_else(seconds);
    let title = check_class(&new.title, starts, new.minutes)?;
    let slot = Slot { class: 0, course: new.course, teacher: person.id.into(), starts, minutes: new.minutes };
    let against = if new.starts.is_some() { against(&db, person.school, &slot)? } else { Vec::new() };
    if against.iter().any(|one| one["what"] == "teacher") {
        return Err(bad("You have another class at this time."));
    }
    db.execute(NEW_CLASS, params![new.course, new.lesson, title, starts, new.minutes])?;
    Ok(private(&json!({ "id": db.last_insert_rowid(), "against": against })))
}

#[derive(Deserialize)]
struct Times {
    title: String,
    starts: i64,
    minutes: i64,
}

fn planned(app: &Shared, person: &Person, id: i64) -> Result<Class, No> {
    let class = class_for(app, person, id)?;
    if class.state() == At::Planned { Ok(class) } else { Err(bad("This class has begun already.")) }
}

async fn change_class(
    State(app): State<Shared>,
    Teacher(person): Teacher,
    Path(id): Path<i64>,
    Json(new): Json<Times>,
) -> Answer {
    let class = planned(&app, &person, id)?;
    let title = check_class(&new.title, new.starts, new.minutes)?;
    let db = app.db();
    let slot =
        Slot { class: id, course: class.course, teacher: person.id.into(), starts: new.starts, minutes: new.minutes };
    let against = against(&db, person.school, &slot)?;
    if against.iter().any(|one| one["what"] == "teacher") {
        return Err(bad("You have another class at this time."));
    }
    db.execute(
        "UPDATE classes SET title = ?2, starts = ?3, minutes = ?4 WHERE id = ?1",
        params![id, title, new.starts, new.minutes],
    )?;
    Ok(private(&json!({ "against": against })))
}

async fn drop_class(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    planned(&app, &person, id)?;
    app.db().execute("DELETE FROM classes WHERE id = ?1", [id])?;
    Ok(private(&json!({})))
}

/// The teacher opens the door, and the clock of the class starts.
async fn begin(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    let class = class_for(&app, &person, id)?;
    match class.state() {
        At::Over => Err(bad("This class is over.")),
        At::On => Ok(private(&json!({}))),
        At::Planned => {
            let db = app.db();
            let sql = "SELECT classes.title FROM classes JOIN courses ON courses.id = course
                       WHERE teacher = ?1 AND began IS NOT NULL AND ended IS NULL AND classes.id <> ?2";
            let other: Option<String> = db.query_row(sql, params![person.id, id], |row| row.get(0)).optional()?;
            if let Some(title) = other {
                return Err(bad(&format!("You are still in another class: {title}. Please end it first.")));
            }
            db.execute("UPDATE classes SET began = ?2 WHERE id = ?1 AND began IS NULL", params![id, millis()])?;
            Ok(private(&json!({})))
        }
    }
}

/// Everything about one class. When it is over, that is a report: who was there, where people got lost, how they voted.
async fn class(State(app): State<Shared>, Teacher(person): Teacher, Path(id): Path<i64>) -> Answer {
    let class = class_for(&app, &person, id)?;
    let mut told = card(&app, &class, None);
    let db = app.db();
    let sql = "SELECT count(*) FROM enrolled WHERE course = ?1";
    told["learners"] = db.query_row(sql, [class.course], |row| row.get::<_, i64>(0))?.into();
    if class.state() == At::Over {
        let sql = "SELECT people.id, name, sign, seconds, live FROM enrolled JOIN people ON people.id = enrolled.person
                   LEFT JOIN heard ON heard.person = people.id AND heard.class = ?2 WHERE course = ?1 ORDER BY name";
        type Row = (u32, String, String, Option<Vec<u8>>, Option<i64>);
        let rows: Vec<Row> = db
            .prepare_cached(sql)?
            .query_map(params![class.course, class.original()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        drop(db);
        let long = class.long();
        // How many have heard every ten seconds of it.
        let mut curve = vec![0_u32; long.div_ceil(10) as usize];
        let mut register = Vec::new();
        for (id, name, sign, seconds, live) in rows {
            let heard = Heard(seconds.unwrap_or_default());
            for (i, count) in curve.iter_mut().enumerate() {
                *count += u32::from(heard.has(i as u32 * 10 + 5));
            }
            let live = live.unwrap_or(0) as f64 / f64::from(long.max(1));
            register.push(json!({
                "id": id, "name": name, "sign": sign, "heard": heard.share(long), "live": live.min(1.0),
            }));
        }
        told["register"] = register.into();
        told["curve"] = curve.into();
        told["marks"] = json!(app.hub.room(&app, &class)?.marks(true));
    }
    Ok(private(&told))
}
