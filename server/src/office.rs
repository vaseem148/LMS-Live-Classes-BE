//! The website of the office: who is at the school, which courses there are, who is where and when, and every certificate
//! that was given out.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use sabbura_core::timetable::{Clash, Slot, free};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    app::{Answer, DAY, No, OURS, Shared, bad, missing, seconds},
    doors::{Office, private},
    hub::{CLASS, Class, State as At, class_row},
    learn::{Progress, Rules, card, classes, repeat},
    live::class_for,
    people::{self, New, Person, Site},
    seed::ZONE,
    teach::{NEW_CLASS, against, check_class},
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/office/home", get(home))
        .route("/api/office/people", get(everybody).post(add_people))
        .route("/api/office/people/{id}", get(person).put(change_person))
        .route("/api/office/people/{id}/password", post(new_password))
        .route("/api/office/courses", get(courses))
        .route("/api/office/courses/{id}", put(change_course))
        .route("/api/office/timetable", get(timetable))
        .route("/api/office/free", get(free_times))
        .route("/api/office/classes", post(new_class))
        .route("/api/office/classes/{id}", put(change_class).delete(drop_class))
        .route("/api/office/certificates", get(certificates))
        .route("/api/office/certificates/{number}/back", post(take_back))
}

// ---- who meets whom ------------------------------------------------------------------------------------------------------------------

/// Every class between two times. The prepared ones are held by nobody, so they are in nobody's way.
pub fn slots(db: &Connection, school: i64, from: i64, to: i64) -> anyhow::Result<Vec<Slot>> {
    let sql = "SELECT classes.id, course, coalesce(teacher, 0), starts, minutes FROM classes
               JOIN courses ON courses.id = course
               WHERE school = ?1 AND starts BETWEEN ?2 AND ?3 AND script IS NULL AND ended IS NULL
               ORDER BY starts, classes.id";
    let row = |row: &rusqlite::Row| {
        let [class, course, teacher, starts, minutes] = [0, 1, 2, 3, 4].map(|i| row.get::<_, i64>(i));
        Ok(Slot { class: class?, course: course?, teacher: teacher?, starts: starts?, minutes: minutes? })
    };
    Ok(db.prepare_cached(sql)?.query_map(params![school, from, to], row)?.collect::<Result<_, _>>()?)
}

/// How many learners two courses have in common, the smaller number of the two courses first.
pub fn together(db: &Connection, school: i64) -> anyhow::Result<HashMap<(i64, i64), usize>> {
    let sql = "SELECT a.course, b.course, count(*) FROM enrolled a JOIN enrolled b ON a.person = b.person AND a.course < b.course
               JOIN courses ON courses.id = a.course WHERE school = ?1 GROUP BY 1, 2";
    let row = |row: &rusqlite::Row| Ok(((row.get(0)?, row.get(1)?), row.get::<_, i64>(2)? as usize));
    Ok(db.prepare_cached(sql)?.query_map([school], row)?.collect::<Result<_, _>>()?)
}

/// Clashes with the names of what clashes.
pub fn names(db: &Connection, found: &[Clash]) -> anyhow::Result<Vec<Value>> {
    let sql = format!("{CLASS} WHERE classes.id = ?1");
    let mut query = db.prepare_cached(&sql)?;
    let one = |clash: &Clash| {
        let (what, class, count) = match clash {
            Clash::Teacher { class } => ("teacher", class, 0),
            Clash::Learners { class, count, .. } => ("learners", class, *count),
        };
        let class = query.query_row([class], class_row)?;
        Ok(json!({
            "what": what, "count": count, "class": class.id, "title": class.title, "in": class.course_title,
            "slug": class.slug, "teacher": class.teacher_name, "starts": class.starts, "minutes": class.minutes,
        }))
    };
    found.iter().map(one).collect()
}

/// Every pair of classes in these days that cannot both be right.
fn all_clashes(db: &Connection, school: i64, from: i64, to: i64) -> anyhow::Result<Vec<Value>> {
    let (all, both) = (slots(db, school, from, to)?, together(db, school)?);
    let mut told = Vec::new();
    for (i, slot) in all.iter().enumerate() {
        let common = |a: i64, b: i64| both.get(&(a.min(b), a.max(b))).copied().unwrap_or(0);
        let found = sabbura_core::timetable::clashes(slot, &all[i + 1..], common);
        for clash in names(db, &found)? {
            let class = Class::find(db, school, slot.class)?.map(|class| {
                json!({ "class": class.id, "title": class.title, "in": class.course_title, "slug": class.slug, "starts": class.starts })
            });
            told.push(json!({ "one": class, "other": clash }));
        }
    }
    Ok(told)
}

// ---- the first page ------------------------------------------------------------------------------------------------------------------

async fn home(State(app): State<Shared>, Office(person): Office) -> Answer {
    let (now, school) = (seconds(), person.school);
    repeat(&app, school, now)?;
    let db = app.db();
    let count = |sql: &str, then: i64| -> anyhow::Result<i64> {
        Ok(db.prepare_cached(sql)?.query_row(params![school, then], |row| row.get(0))?)
    };
    let active = "SELECT count(*) FROM people WHERE school = ?1 AND site = 'learn' AND open AND seen > ?2";
    let numbers = json!({
        "learners": count("SELECT count(*) FROM people WHERE school = ?1 AND site = 'learn' AND open AND ?2 = 0", 0)?,
        "active": count(active, now - 7 * DAY)?,
        "teachers": count("SELECT count(*) FROM people WHERE school = ?1 AND site = 'teach' AND open AND ?2 = 0", 0)?,
        "certificates": count("SELECT count(*) FROM certificates WHERE school = ?1 AND at > ?2 AND taken_back IS NULL", now - 30 * DAY)?,
        "classes": count("SELECT count(*) FROM classes JOIN courses ON courses.id = course WHERE school = ?1 AND again IS NULL
                          AND began IS NULL AND starts BETWEEN ?2 AND ?2 + 604800", now)?,
    });
    // Learners who have begun something and have not been here for two weeks.
    let sql = "SELECT id, name, sign, seen FROM people WHERE school = ?1 AND site = 'learn' AND open AND seen BETWEEN 1 AND ?2
               AND EXISTS (SELECT 1 FROM enrolled WHERE person = people.id) ORDER BY seen DESC LIMIT 12";
    let away: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map(params![school, now - 14 * DAY], |row| {
            Ok(json!({
                "id": row.get::<_, u32>(0)?, "name": row.get::<_, String>(1)?, "sign": row.get::<_, String>(2)?,
                "seen": row.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let clashes = all_clashes(&db, school, now, now + 14 * DAY)?;
    let sql = "SELECT id, title FROM courses WHERE school = ?1 AND teacher IS NULL ORDER BY n";
    let alone: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([school], |row| Ok(json!({ "id": row.get::<_, i64>(0)?, "title": row.get::<_, String>(1)? })))?
        .collect::<Result<_, _>>()?;
    let on = "WHERE courses.school = ?1 AND began <= ?2 AND (ended IS NULL OR ended > ?2) ORDER BY began DESC";
    let on = classes(&db, on, params![school, now * 1000])?;
    let next = "WHERE courses.school = ?1 AND began IS NULL AND starts > ?2 ORDER BY starts LIMIT 7";
    let next = classes(&db, next, params![school, now - 600])?;
    // Answers per day, as a sign of life. Today ends at midnight at the school.
    let midnight = ((now + ZONE).div_euclid(DAY) + 1) * DAY - ZONE;
    let sql = "SELECT (?2 - 1 - at) / 86400, count(*) FROM answers JOIN people ON people.id = person
               WHERE school = ?1 AND at >= ?2 - 21 * 86400 GROUP BY 1";
    let days: Vec<(i64, i64)> = db
        .prepare_cached(sql)?
        .query_map(params![school, midnight], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    drop(db);
    let list = |classes: &[Class]| classes.iter().map(|class| card(&app, class, None)).collect::<Vec<_>>();
    Ok(private(&json!({
        "now": now, "numbers": numbers, "away": away, "clashes": clashes, "alone": alone, "on": list(&on),
        "next": list(&next), "days": days,
    })))
}

// ---- people --------------------------------------------------------------------------------------------------------------------------

async fn everybody(State(app): State<Shared>, Office(person): Office) -> Answer {
    let db = app.db();
    let sql = "SELECT id, site, login, name, sign, open, fresh, nullif(seen, 0), made,
               (SELECT group_concat(course) FROM enrolled WHERE person = people.id),
               (SELECT group_concat(id) FROM courses WHERE teacher = people.id),
               (SELECT count(*) FROM certificates WHERE person = people.id AND taken_back IS NULL)
               FROM people WHERE school = ?1 AND site <> 'office' ORDER BY name COLLATE NOCASE";
    let numbers = |list: Option<String>| -> Vec<i64> {
        list.unwrap_or_default().split(',').filter_map(|one| one.parse().ok()).collect()
    };
    let all: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([person.school], |row| {
            let courses = [numbers(row.get(9)?), numbers(row.get(10)?)].concat();
            Ok(json!({
                "id": row.get::<_, u32>(0)?, "site": row.get::<_, String>(1)?, "login": row.get::<_, String>(2)?,
                "name": row.get::<_, String>(3)?, "sign": row.get::<_, String>(4)?, "open": row.get::<_, bool>(5)?,
                "fresh": row.get::<_, bool>(6)?, "seen": row.get::<_, Option<i64>>(7)?, "made": row.get::<_, i64>(8)?,
                "courses": courses, "certificates": row.get::<_, i64>(11)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(private(&json!({ "people": all })))
}

fn found(db: &Connection, office: &Person, id: u32) -> Result<Person, No> {
    people::by_id(db, office.school, id)?.filter(|person| person.site != Site::Office).ok_or_else(missing)
}

async fn person(State(app): State<Shared>, Office(office): Office, Path(id): Path<u32>) -> Answer {
    let db = app.db();
    let person = found(&db, &office, id)?;
    let sql =
        "SELECT courses.id, slug, title, pass, heard, enrolled.at FROM courses JOIN enrolled ON course = courses.id
               WHERE person = ?1 ORDER BY enrolled.at";
    let rows: Vec<(i64, String, String, Rules, i64)> = db
        .prepare_cached(sql)?
        .query_map([id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, Rules { pass: row.get(3)?, heard: row.get(4)? }, row.get(5)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut courses = Vec::new();
    for (course, slug, title, rules, at) in rows {
        let progress = Progress::of(&db, id, course)?.told(&rules);
        courses.push(json!({ "id": course, "slug": slug, "title": title, "since": at, "progress": progress }));
    }
    let sql = "SELECT at, 'answers', count(*), '' FROM answers WHERE person = ?1 GROUP BY at / 86400
               UNION ALL SELECT ended, 'test', score, (SELECT title FROM courses WHERE id = course) FROM tests WHERE person = ?1 AND ended IS NOT NULL
               UNION ALL SELECT at, 'certificate', score, title FROM certificates WHERE person = ?1
               UNION ALL SELECT heard.at, 'class', 0, title FROM heard JOIN classes ON classes.id = class WHERE person = ?1
               ORDER BY 1 DESC LIMIT 20";
    let past: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([id], |row| {
            Ok(json!({
                "at": row.get::<_, i64>(0)?, "what": row.get::<_, String>(1)?, "count": row.get::<_, i64>(2)?,
                "title": row.get::<_, String>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(private(&json!({
        "id": person.id, "site": person.site, "name": person.name, "login": person.login, "sign": person.sign,
        "open": person.open, "fresh": person.fresh, "courses": courses, "past": past,
    })))
}

/// The pictures on the coat hooks.
pub const SIGNS: [&str; 24] = [
    "apple", "boat", "umbrella", "key", "bell", "leaf", "kite", "cup", "star", "lamp", "drum", "tent", "anchor",
    "clock", "book", "cloud", "pear", "ball", "hat", "sun", "moon", "house", "flag", "spoon",
];

#[derive(Deserialize)]
struct Add {
    site: String,
    /// One name in every line.
    names: Vec<String>,
    #[serde(default)]
    courses: Vec<i64>,
}

/// Makes accounts for a whole list. The first passwords are shown once, to be cut out and given to their owners.
async fn add_people(State(app): State<Shared>, Office(office): Office, Json(add): Json<Add>) -> Answer {
    let site = Site::read(&add.site).filter(|site| *site != Site::Office).ok_or_else(missing)?;
    let names: Vec<&String> = add.names.iter().filter(|name| !name.trim().is_empty()).collect();
    let names: Vec<String> =
        names.into_iter().map(|name| people::tidy_name(name)).collect::<Result<_, _>>().map_err(bad)?;
    if names.is_empty() || names.len() > 40 {
        return Err(bad("Between one and forty names at a time, please."));
    }
    let mut with = Vec::new();
    for name in names {
        let password = people::first_password();
        with.push((name, people::hash(password.clone()).await?, password));
    }
    let mut db = app.db();
    let all = db.transaction()?;
    let now = seconds();
    let mut slips = Vec::new();
    for (name, hash, password) in with {
        let login =
            people::id_from(&name, |id| people::at(&all, office.school, site, id).is_ok_and(|person| person.is_some()));
        let sign = SIGNS[(now as usize + slips.len() * 7) % SIGNS.len()];
        let new = New {
            school: office.school,
            site,
            login: &login,
            name: &name,
            sign,
            hash: Some(&hash),
            fresh: true,
            played: false,
        };
        let id = people::add(&all, &new, now, 0)?.ok_or_else(|| bad("Somebody has this ID already."))?;
        if site == Site::Learn {
            enrol(&all, office.school, id, &add.courses, now)?;
        }
        slips.push(json!({ "id": id, "name": name, "login": login, "password": password, "sign": sign }));
    }
    all.commit()?;
    Ok(private(&json!({ "slips": slips })))
}

fn enrol(db: &Connection, school: i64, person: u32, courses: &[i64], now: i64) -> anyhow::Result<()> {
    for course in courses {
        db.prepare_cached(
            "INSERT INTO enrolled SELECT ?1, id, ?3 FROM courses WHERE id = ?2 AND school = ?4 ON CONFLICT DO NOTHING",
        )?
        .execute(params![person, course, now, school])?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Change {
    name: Option<String>,
    open: Option<bool>,
    courses: Option<Vec<i64>>,
}

async fn change_person(
    State(app): State<Shared>,
    Office(office): Office,
    Path(id): Path<u32>,
    Json(change): Json<Change>,
) -> Answer {
    let mut db = app.db();
    let person = found(&db, &office, id)?;
    let all = db.transaction()?;
    if let Some(name) = change.name {
        let name = people::tidy_name(&name).map_err(bad)?;
        all.execute("UPDATE people SET name = ?2 WHERE id = ?1", params![id, name])?;
    }
    if let Some(open) = change.open {
        all.execute("UPDATE people SET open = ?2 WHERE id = ?1", params![id, open])?;
        if !open {
            all.execute("DELETE FROM visits WHERE person = ?1", [id])?;
        }
    }
    if let Some(courses) = change.courses {
        if person.site == Site::Learn {
            let keep = serde_json::to_string(&courses)?;
            let sql = "DELETE FROM enrolled WHERE person = ?1 AND course NOT IN (SELECT value FROM json_each(?2))";
            all.execute(sql, params![id, keep])?;
            enrol(&all, office.school, id, &courses, seconds())?;
        } else {
            let keep = serde_json::to_string(&courses)?;
            let sql = "UPDATE courses SET teacher = CASE WHEN id IN (SELECT value FROM json_each(?2)) THEN ?1
                       WHEN teacher = ?1 THEN NULL ELSE teacher END WHERE school = ?3";
            all.execute(sql, params![id, keep, office.school])?;
        }
    }
    all.commit()?;
    Ok(private(&json!({})))
}

async fn new_password(State(app): State<Shared>, Office(office): Office, Path(id): Path<u32>) -> Answer {
    let person = found(&app.db(), &office, id)?;
    if person.hash.is_none() && office.school != OURS {
        return Err(bad("In a practice school nobody has a password."));
    }
    let password = people::first_password();
    let hash = people::hash(password.clone()).await?;
    people::set_hash(&app.db(), id, &hash, true, None)?;
    Ok(private(&json!({
        "slips": [{ "id": id, "name": person.name, "login": person.login, "password": password, "sign": person.sign }],
    })))
}

// ---- courses -------------------------------------------------------------------------------------------------------------------------

async fn courses(State(app): State<Shared>, Office(person): Office) -> Answer {
    let db = app.db();
    let sql = "SELECT courses.id, slug, title, line, teacher, people.name, courses.open, pass, heard, slots,
               (SELECT count(*) FROM enrolled WHERE course = courses.id),
               (SELECT count(*) FROM lessons WHERE course = courses.id),
               (SELECT count(*) FROM questions WHERE course = courses.id),
               (SELECT count(*) FROM certificates WHERE course = courses.id AND taken_back IS NULL),
               (SELECT json_group_array(json_object('id', id, 'title', title))
                FROM (SELECT id, title FROM lessons WHERE course = courses.id ORDER BY n))
               FROM courses LEFT JOIN people ON people.id = teacher WHERE courses.school = ?1 ORDER BY n";
    let all: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([person.school], |row| {
            let list = |i| row.get(i).map(|text: String| serde_json::from_str::<Value>(&text).unwrap_or_default());
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "slug": row.get::<_, String>(1)?, "title": row.get::<_, String>(2)?,
                "line": row.get::<_, String>(3)?, "teacher": row.get::<_, Option<u32>>(4)?,
                "teacherName": row.get::<_, Option<String>>(5)?, "open": row.get::<_, bool>(6)?,
                "pass": row.get::<_, i64>(7)?, "heard": row.get::<_, i64>(8)?,
                "slots": list(9)?, "learners": row.get::<_, i64>(10)?,
                "lessons": row.get::<_, i64>(11)?, "questions": row.get::<_, i64>(12)?,
                "certificates": row.get::<_, i64>(13)?, "titles": list(14)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(private(&json!({ "courses": all })))
}

#[derive(Deserialize)]
struct CourseChange {
    open: Option<bool>,
    pass: Option<i64>,
    heard: Option<i64>,
    /// 0 takes the teacher away.
    teacher: Option<u32>,
}

async fn change_course(
    State(app): State<Shared>,
    Office(office): Office,
    Path(id): Path<i64>,
    Json(change): Json<CourseChange>,
) -> Answer {
    let db = app.db();
    let sql = "SELECT EXISTS (SELECT 1 FROM courses WHERE id = ?1 AND school = ?2)";
    if !db.query_row(sql, params![id, office.school], |row| row.get::<_, bool>(0))? {
        return Err(missing());
    }
    if [change.pass, change.heard].into_iter().flatten().any(|share| !(10..=100).contains(&share)) {
        return Err(bad("Between 10 and 100 of a hundred, please."));
    }
    let teacher = match change.teacher {
        Some(0) => Some(None),
        Some(teacher) => {
            let person = found(&db, &office, teacher)?;
            if person.site != Site::Teach {
                return Err(bad("This is not a teacher."));
            }
            Some(Some(teacher))
        }
        None => None,
    };
    db.execute(
        "UPDATE courses SET open = coalesce(?2, open), pass = coalesce(?3, pass), heard = coalesce(?4, heard) WHERE id = ?1",
        params![id, change.open, change.pass, change.heard],
    )?;
    if let Some(teacher) = teacher {
        db.execute("UPDATE courses SET teacher = ?2 WHERE id = ?1", params![id, teacher])?;
    }
    Ok(private(&json!({})))
}

// ---- the timetable -------------------------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Between {
    from: i64,
    to: i64,
}

async fn timetable(State(app): State<Shared>, Office(person): Office, Query(times): Query<Between>) -> Answer {
    if times.to.saturating_sub(times.from) > 40 * DAY {
        return Err(bad("At most forty days at a time."));
    }
    let db = app.db();
    let how = "WHERE courses.school = ?1 AND starts BETWEEN ?2 AND ?3 AND again IS NULL ORDER BY starts";
    let all = classes(&db, how, params![person.school, times.from, times.to])?;
    let clashes = all_clashes(&db, person.school, times.from, times.to)?;
    drop(db);
    let all: Vec<Value> = all.iter().map(|class| card(&app, class, None)).collect();
    Ok(private(&json!({ "classes": all, "clashes": clashes })))
}

#[derive(Deserialize)]
struct Wanted {
    #[serde(default)]
    class: i64,
    course: i64,
    starts: i64,
    minutes: i64,
}

fn slot(db: &Connection, office: &Person, wanted: &Wanted) -> Result<Slot, No> {
    let sql = "SELECT coalesce(teacher, 0) FROM courses WHERE id = ?1 AND school = ?2";
    let teacher: Option<i64> = db.query_row(sql, params![wanted.course, office.school], |row| row.get(0)).optional()?;
    let teacher = teacher.ok_or_else(missing)?;
    let Wanted { class, course, starts, minutes } = *wanted;
    // Somebody may still be typing the time.
    Ok(Slot { class, course, teacher, starts: starts.clamp(0, 1 << 40), minutes: minutes.clamp(1, 24 * 60) })
}

/// What speaks against this time, and the next times at which nothing does.
async fn free_times(State(app): State<Shared>, Office(office): Office, Query(wanted): Query<Wanted>) -> Answer {
    let db = app.db();
    let new = slot(&db, &office, &wanted)?;
    let others = slots(&db, office.school, new.starts - DAY, new.starts + 8 * DAY)?;
    let both = together(&db, office.school)?;
    let common = |a: i64, b: i64| both.get(&(a.min(b), a.max(b))).copied().unwrap_or(0);
    // Nobody wants a class at four in the morning, so only times at which the school is open.
    let open = |starts: &i64| {
        let minute = (starts + 4 * 3600).rem_euclid(DAY) / 60;
        (9 * 60..=21 * 60).contains(&minute)
    };
    let times: Vec<i64> =
        free(&new, &others, common, 200).into_iter().filter(open).filter(|at| *at > seconds()).take(4).collect();
    Ok(private(&json!({ "against": against(&db, office.school, &new)?, "free": times })))
}

#[derive(Deserialize)]
struct NewClass {
    course: i64,
    #[serde(default)]
    lesson: Option<i64>,
    title: String,
    starts: i64,
    minutes: i64,
}

async fn new_class(State(app): State<Shared>, Office(office): Office, Json(new): Json<NewClass>) -> Answer {
    let db = app.db();
    let title = check_class(&new.title, new.starts, new.minutes)?;
    let wanted = Wanted { class: 0, course: new.course, starts: new.starts, minutes: new.minutes };
    let against = against(&db, office.school, &slot(&db, &office, &wanted)?)?;
    if against.iter().any(|one| one["what"] == "teacher") {
        return Err(bad("The teacher has another class at this time."));
    }
    db.execute(NEW_CLASS, params![new.course, new.lesson, title, new.starts, new.minutes])?;
    Ok(private(&json!({ "id": db.last_insert_rowid(), "against": against })))
}

async fn change_class(
    State(app): State<Shared>,
    Office(office): Office,
    Path(id): Path<i64>,
    Json(new): Json<NewClass>,
) -> Answer {
    let class = class_for(&app, &office, id)?;
    if class.state() != At::Planned {
        return Err(bad("This class has begun already."));
    }
    let title = check_class(&new.title, new.starts, new.minutes)?;
    let db = app.db();
    let wanted = Wanted { class: id, course: new.course, starts: new.starts, minutes: new.minutes };
    let against = against(&db, office.school, &slot(&db, &office, &wanted)?)?;
    if against.iter().any(|one| one["what"] == "teacher") {
        return Err(bad("The teacher has another class at this time."));
    }
    db.execute(
        "UPDATE classes SET course = ?2, title = ?3, starts = ?4, minutes = ?5 WHERE id = ?1",
        params![id, new.course, title, new.starts, new.minutes],
    )?;
    Ok(private(&json!({ "against": against })))
}

async fn drop_class(State(app): State<Shared>, Office(office): Office, Path(id): Path<i64>) -> Answer {
    if class_for(&app, &office, id)?.state() != At::Planned {
        return Err(bad("This class has begun already."));
    }
    app.db().execute("DELETE FROM classes WHERE id = ?1", [id])?;
    Ok(private(&json!({})))
}

// ---- certificates --------------------------------------------------------------------------------------------------------------------

async fn certificates(State(app): State<Shared>, Office(person): Office) -> Answer {
    let db = app.db();
    let sql = "SELECT number, slug, certificates.name, certificates.title, at, score, minutes, code, taken_back, why, person
               FROM certificates LEFT JOIN courses ON courses.id = course WHERE certificates.school = ?1 ORDER BY at DESC";
    let all: Vec<Value> = db
        .prepare_cached(sql)?
        .query_map([person.school], |row| {
            Ok(json!({
                "number": row.get::<_, String>(0)?, "slug": row.get::<_, Option<String>>(1)?,
                "name": row.get::<_, String>(2)?, "title": row.get::<_, String>(3)?, "at": row.get::<_, i64>(4)?,
                "score": row.get::<_, i64>(5)?, "minutes": row.get::<_, i64>(6)?, "code": row.get::<_, String>(7)?,
                "back": row.get::<_, Option<i64>>(8)?, "why": row.get::<_, Option<String>>(9)?,
                "person": row.get::<_, Option<u32>>(10)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(private(&json!({ "certificates": all })))
}

#[derive(Deserialize)]
struct Why {
    why: String,
}

async fn take_back(
    State(app): State<Shared>,
    Office(office): Office,
    Path(number): Path<String>,
    Json(Why { why }): Json<Why>,
) -> Answer {
    let why = why.trim();
    if why.is_empty() || why.chars().count() > 200 {
        return Err(bad("Please write why, in one sentence. Whoever checks the certificate will read it."));
    }
    let sql =
        "UPDATE certificates SET taken_back = ?3, why = ?4 WHERE number = ?1 AND school = ?2 AND taken_back IS NULL";
    if app.db().execute(sql, params![number, office.school, seconds(), why])? == 0 {
        return Err(missing());
    }
    Ok(private(&json!({})))
}
