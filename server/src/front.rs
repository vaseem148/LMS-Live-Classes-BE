//! What everybody may see: the class that is on, the courses, and whether a certificate is still good.

use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rusqlite::OptionalExtension;
use sabbura_core::certificate::Certificate;
use serde_json::json;

use crate::{
    app::{Answer, DAY, Shared, millis, missing},
    hub::{LANES, PREPARED},
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/front", get(front))
        .route("/api/front/{script}/{lane}", get(lane))
        .route("/api/check/{number}", get(check))
        .route("/api/address", get(address_here))
}

/// The key that checks certificates, as the page needs it.
fn public_key(app: &Shared) -> Vec<u8> {
    app.key.verifying_key().to_bytes().to_vec()
}

/// A certificate of nobody. The start page shows with it what happens to the signature when one letter is changed.
pub const SPECIMEN: &str = "SPECIMEN";

fn specimen(app: &Shared, now: i64) -> serde_json::Value {
    let course = app.content.courses.first().map_or_else(String::new, |course| course.title.clone());
    let school = app.config.school.clone();
    let name = "Amal Sample".to_string();
    let day = (now / 1000 / DAY) as u32;
    let what = Certificate { number: SPECIMEN.into(), school, name, course, day, score: 91, minutes: 312 };
    json!({ "code": what.sign(&app.key), "what": what })
}

async fn front(State(app): State<Shared>) -> Answer {
    let now = millis();
    let content = &app.content;
    let course_of = |script: &str| {
        let course = content
            .courses
            .iter()
            .find(|course| course.lessons.iter().any(|lesson| lesson.script.as_deref() == Some(script)));
        course.map(|course| (course, &content.teachers[course.teacher].name))
    };
    let on = content.on(now / 1000).into_iter().map(|(script, starts)| {
        let (course, teacher) = course_of(script.slug).unzip();
        json!({
            "script": script.slug, "title": script.title, "long": script.long, "began": starts * 1000,
            "slug": course.map(|course| &course.slug), "in": course.map(|course| &course.title), "teacher": teacher,
        })
    });
    let courses = content.courses.iter().map(|course| {
        let questions: usize = course.lessons.iter().map(|lesson| lesson.questions.len()).sum();
        json!({
            "slug": course.slug, "title": course.title, "line": course.line, "lessons": course.lessons.len(),
            "questions": questions + course.last.len(), "teacher": content.teachers[course.teacher].name,
        })
    });
    Ok(Json(json!({
        "now": now, "school": app.config.school, "on": on.collect::<Vec<_>>(), "courses": courses.collect::<Vec<_>>(),
        "key": public_key(&app), "sample": specimen(&app, now),
    }))
    .into_response())
}

/// The recording of a prepared class. The start page plays it by the clock, so that everybody sees the same.
async fn lane(State(app): State<Shared>, Path((script, lane)): Path<(String, String)>) -> Answer {
    let script = app.content.script(&script).ok_or_else(missing)?;
    let lane = LANES[..PREPARED].iter().position(|name| *name == lane).ok_or_else(missing)?;
    let mut answer = script.lanes[lane].into_response();
    answer.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    Ok(answer)
}

/// The signature can be checked without us. Only we know whether a certificate was taken back later.
async fn check(State(app): State<Shared>, Path(number): Path<String>) -> Answer {
    let sql = "SELECT code, taken_back, why FROM certificates WHERE number = ?1";
    type Row = (String, Option<i64>, Option<String>);
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let found: Option<Row> = app.db().query_row(sql, [number.trim().to_uppercase()], row).optional()?;
    let (code, back, why) = found.ok_or_else(missing)?;
    let what = Certificate::check(&code, &app.key.verifying_key());
    Ok(Json(json!({ "code": code, "back": back, "why": why, "what": what })).into_response())
}

/// The address that a phone in the same network can use. Asked for only by a browser on this computer, which knows it as
/// "localhost" and could not tell a phone where to go. Nothing is sent to find it out.
async fn address_here(State(app): State<Shared>, ConnectInfo(from): ConnectInfo<SocketAddr>) -> Response {
    let here = || {
        let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
        socket.connect(("10.255.255.255", 9)).ok()?;
        socket.local_addr().ok().map(|here| here.ip())
    };
    let found = here().filter(|ip| from.ip().is_loopback() && !ip.is_loopback() && !ip.is_unspecified());
    Json(json!({ "at": found.map(|ip| format!("http://{ip}:{}", app.config.port)) })).into_response()
}
