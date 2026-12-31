//! The doors of the three websites, and the one to a practice school.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    extract::{ConnectInfo, FromRequestParts, Path, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, COOKIE, HOST, ORIGIN, SET_COOKIE},
        request::Parts,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    PASSWORD,
    app::{Answer, App, No, OURS, Shared, address, bad, missing, no, seconds},
    people::{self, Mark, Person, Site, VISIT_DAYS, mark, secret},
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/doors", get(doors))
        .route("/api/practice", post(practice))
        .route("/api/{site}/practice", post(try_out))
        .route("/api/{site}/enter", post(enter))
        .route("/api/{site}/leave", post(leave))
        .route("/api/{site}/me", get(me))
        .route("/api/{site}/password", post(password))
}

/// Somebody at one of the doors, and who they are, if their browser has been here before.
pub struct Asked {
    pub site: Site,
    pub visit: Option<Visit>,
    from: String,
    https: bool,
}

pub struct Visit {
    pub mark: Mark,
    pub person: Person,
}

impl FromRequestParts<Shared> for Asked {
    type Rejection = No;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, No> {
        // The path is "/api/", the name of the site, and what is wanted there.
        let site = parts.uri.path().split('/').nth(2).and_then(Site::read).ok_or_else(missing)?;
        let headers = &parts.headers;
        if !from_our_pages(app, headers) {
            return Err(no(StatusCode::FORBIDDEN, "Another website has sent this."));
        }
        let told = |name| headers.get(name).and_then(|value: &HeaderValue| value.to_str().ok());
        let https = app.config.behind_proxy && told("x-forwarded-proto").is_some_and(|proto| proto == "https");
        let from = from(app, parts);
        let visit = match cookie(site, headers) {
            Some(token) => {
                let (db, mark) = (app.db(), mark(&token));
                let person = people::visitor(&db, &mark)?.filter(|person| person.site == site);
                if let Some(person) = &person {
                    people::touch(&db, person.id, &mark, seconds())?;
                }
                person.map(|person| Visit { mark, person })
            }
            None => None,
        };
        Ok(Self { site, visit, from, https })
    }
}

fn from(app: &App, parts: &Parts) -> String {
    let direct = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|info| info.0);
    let direct = direct.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
    address(app, &parts.headers, direct).to_string()
}

impl Asked {
    /// Somebody who has signed in, and has a password that only they know.
    pub fn person(self) -> Result<Person, No> {
        let person = self.visit.ok_or_else(|| no(StatusCode::UNAUTHORIZED, "Please sign in first."))?.person;
        if person.fresh {
            return Err(no(StatusCode::FORBIDDEN, "Please choose a password of your own first."));
        }
        Ok(person)
    }

    /// After ten wrong passwords for an ID, or sixty for all of them, nobody can try another one from there for ten minutes.
    fn may_try(&self, app: &App, login: &str) -> Result<(), No> {
        if app.wrong.count(&self.tries(login)) < 10 && app.wrong.count(&self.from) < 60 {
            return Ok(());
        }
        Err(no(StatusCode::TOO_MANY_REQUESTS, "Too many wrong passwords. Please wait ten minutes."))
    }
    fn was_wrong(&self, app: &App, login: &str) {
        app.wrong.add(&self.tries(login));
        app.wrong.add(&self.from);
    }
    fn tries(&self, login: &str) -> String {
        format!("{} {} {login}", self.from, self.site.name())
    }

    /// Each door has a cookie of its own, so that one browser can be a teacher in one window and a learner in the next.
    fn cookie(&self, token: &str, seconds: i64) -> String {
        let (site, safe) = (self.site.name(), if self.https { "; Secure" } else { "" });
        format!("sabbura-{site}={token}; Path=/api/{site}; HttpOnly; SameSite=Strict; Max-Age={seconds}{safe}")
    }

    /// Lets somebody in: a new cookie, and the end of the old one.
    fn come_in(&self, app: &App, person: &Person) -> Answer {
        let token = secret(43);
        {
            let db = app.db();
            if let Some(old) = &self.visit {
                people::go_out(&db, &old.mark)?;
            }
            people::come_in(&db, person.id, &mark(&token), seconds())?;
        }
        with_cookie(&self.cookie(&token, VISIT_DAYS * 86_400), &told(app, person)?)
    }
}

/// People at one of the three websites. Everybody else is sent to its door.
pub struct Learner(pub Person);
pub struct Teacher(pub Person);
pub struct Office(pub Person);

macro_rules! only {
    ($who:ident, $site:expr) => {
        impl FromRequestParts<Shared> for $who {
            type Rejection = No;
            async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, No> {
                let person = Asked::from_request_parts(parts, app).await?.person()?;
                if person.site == $site { Ok(Self(person)) } else { Err(missing()) }
            }
        }
    };
}
only!(Learner, Site::Learn);
only!(Teacher, Site::Teach);
only!(Office, Site::Office);

/// A browser says which page has sent something. Only our own pages may use the cookies of our visitors.
fn from_our_pages(app: &App, headers: &HeaderMap) -> bool {
    let told = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let Some(origin) = told(ORIGIN.as_str()) else { return true };
    let page = origin.split_once("://").map_or("", |(_, host)| host);
    let proxy = told("x-forwarded-host").filter(|_| app.config.behind_proxy);
    [proxy, told(HOST.as_str())].into_iter().flatten().any(|host| host.eq_ignore_ascii_case(page))
}

fn cookie(site: Site, headers: &HeaderMap) -> Option<String> {
    let name = format!("sabbura-{}=", site.name());
    let all = headers.get_all(COOKIE).iter().filter_map(|value| value.to_str().ok());
    all.flat_map(|list| list.split(';')).find_map(|one| one.trim().strip_prefix(&name)).map(str::to_string)
}

fn with_cookie(cookie: &str, body: &Value) -> Answer {
    let mut answer = private(body);
    answer.headers_mut().insert(SET_COOKIE, HeaderValue::from_str(cookie)?);
    Ok(answer)
}

/// Nothing in between may keep what belongs to one person.
pub fn private(body: &Value) -> Response {
    let mut answer = Json(body).into_response();
    answer.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    answer
}

fn told(app: &App, person: &Person) -> anyhow::Result<Value> {
    let sql = "SELECT name, key FROM schools WHERE id = ?1";
    let school = app.db().query_row(sql, [person.school], |row| {
        Ok(json!({ "name": row.get::<_, String>(0)?, "practice": row.get::<_, Option<String>>(1)? }))
    })?;
    Ok(json!({
        "me": { "id": person.id, "name": person.name, "login": person.login, "sign": person.sign, "fresh": person.fresh },
        "school": school,
    }))
}

/// What the sign-in pages may say.
async fn doors(State(app): State<Shared>) -> Answer {
    let open = app.config.practice() && !app.config.empty;
    let accounts = open.then(|| json!({ "learn": "noor.rahman", "teach": "mariam.haddad", "office": "office" }));
    let password = open.then_some(PASSWORD);
    Ok(Json(json!({ "school": app.config.school, "accounts": accounts, "password": password })).into_response())
}

#[derive(Deserialize)]
struct Enter {
    login: String,
    password: String,
    /// Of the practice school that this browser knows. Its office makes accounts too.
    key: Option<String>,
}

async fn enter(State(app): State<Shared>, asked: Asked, Json(enter): Json<Enter>) -> Answer {
    let door = Arc::clone(&app);
    let look = move || {
        let person = who_is(&door, &asked, &enter);
        (asked, person)
    };
    let (asked, person) = people::in_turn(look).await?;
    asked.come_in(&app, &person?)
}

/// Whose ID and password these are. A password is looked at once, and once more if there is a key, whether it opens a school
/// or not. So the time that this takes says nothing about who has an account.
fn who_is(app: &App, asked: &Asked, enter: &Enter) -> Result<Person, No> {
    let login = enter.login.trim().to_lowercase();
    asked.may_try(app, &login)?;
    let at = |school: Option<i64>| -> anyhow::Result<Option<Person>> {
        let person = match school {
            Some(school) => people::at(&app.db(), school, asked.site, &login)?.filter(|person| person.open),
            None => None,
        };
        let hash = person.as_ref().and_then(|person| person.hash.as_deref());
        Ok(if people::fits(&enter.password, hash) { person } else { None })
    };
    if let Some(person) = at(Some(OURS))? {
        return Ok(person);
    }
    // This counts, even if the practice school opens now. Otherwise whoever has one could make somebody with the same ID
    // there, give them one password after another, and try all of them on our school.
    asked.was_wrong(app, &login);
    if let Some(key) = &enter.key {
        let sql = "SELECT id FROM schools WHERE key = ?1";
        let school = app.db().query_row(sql, [key], |row| row.get(0)).optional()?;
        if let Some(person) = at(school)? {
            return Ok(person);
        }
    }
    Err(no(StatusCode::UNAUTHORIZED, "The ID or the password is not right."))
}

async fn leave(State(app): State<Shared>, asked: Asked) -> Answer {
    if let Some(visit) = &asked.visit {
        people::go_out(&app.db(), &visit.mark)?;
    }
    with_cookie(&asked.cookie("", 0), &json!({}))
}

async fn me(State(app): State<Shared>, asked: Asked) -> Answer {
    match &asked.visit {
        Some(visit) => {
            let sql = "UPDATE schools SET seen = ?2 WHERE id = ?1";
            app.db().execute(sql, params![visit.person.school, seconds()])?;
            Ok(private(&told(&app, &visit.person)?))
        }
        None => Err(no(StatusCode::UNAUTHORIZED, "Please sign in first.")),
    }
}

#[derive(Deserialize)]
struct Change {
    old: String,
    new: String,
}

async fn password(State(app): State<Shared>, asked: Asked, Json(change): Json<Change>) -> Answer {
    let visit = asked.visit.as_ref().ok_or_else(|| no(StatusCode::UNAUTHORIZED, "Please sign in first."))?;
    let (mark, person) = (visit.mark, visit.person.clone());
    people::check_password(&change.new).map_err(bad)?;
    if person.hash.is_none() {
        return Err(bad("In a practice school nobody has a password."));
    }
    if person.site == Site::Office && person.login == "office" {
        return Err(bad("The password of the office is set where the server is started, with OFFICE_PASSWORD."));
    }
    if app.config.practice() && !person.fresh && ["noor.rahman", "mariam.haddad"].contains(&person.login.as_str()) {
        return Err(bad("Everybody uses this account, so its password stays as it is."));
    }
    let (door, id, school) = (Arc::clone(&app), person.id, person.school);
    let look = move || {
        asked.may_try(&door, &person.login)?;
        if !people::fits(&change.old, person.hash.as_deref()) {
            asked.was_wrong(&door, &person.login);
            return Err(bad("The old password is not right."));
        }
        Ok(people::hash_now(&change.new)?)
    };
    let hash = people::in_turn(look).await??;
    people::set_hash(&app.db(), id, &hash, false, Some(&mark))?;
    let person = people::by_id(&app.db(), school, id)?.ok_or_else(missing)?;
    Ok(private(&told(&app, &person)?))
}

// ---- practice schools --------------------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Key {
    key: Option<String>,
}

/// Goes back to the practice school of this key, or opens a new one.
async fn practice(
    State(app): State<Shared>,
    ConnectInfo(direct): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(asked): Json<Key>,
) -> Answer {
    if !from_our_pages(&app, &headers) {
        return Err(no(StatusCode::FORBIDDEN, "Another website has sent this."));
    }
    let sql = "SELECT key FROM schools WHERE key = ?1";
    let known: Option<String> = app.db().query_row(sql, [&asked.key], |row| row.get(0)).optional()?;
    if let Some(key) = known {
        return Ok(private(&json!({ "key": key })));
    }
    if app.comers.add(&address(&app, &headers, direct).to_string()) > 40 {
        return Err(no(StatusCode::TOO_MANY_REQUESTS, "That is a lot of schools for one hour. Please wait a little."));
    }
    match app.practice()? {
        Some(key) => Ok(private(&json!({ "key": key }))),
        None => Err(no(StatusCode::SERVICE_UNAVAILABLE, "All practice schools are taken. Please try again tomorrow.")),
    }
}

/// The first learner, the first teacher or the office of a practice school, for whoever has its key.
async fn try_out(State(app): State<Shared>, Path(_): Path<String>, asked: Asked, Json(key): Json<Key>) -> Answer {
    let sql = "SELECT people.id, school FROM people JOIN schools ON schools.id = school
               WHERE key = ?1 AND site = ?2 AND open AND NOT played ORDER BY people.id LIMIT 1";
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?));
    let found: Option<(u32, i64)> = app.db().query_row(sql, params![key.key, asked.site.name()], row).optional()?;
    let (id, school) = found.ok_or_else(|| no(StatusCode::NOT_FOUND, "This practice school is closed."))?;
    let person = people::by_id(&app.db(), school, id)?.ok_or_else(missing)?;
    asked.come_in(&app, &person)
}
