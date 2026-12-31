//! What the whole server shares: the file with the school, the key that signs its certificates, and the classes that are on.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use ed25519_dalek::SigningKey;
use rand::RngExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::{Config, PASSWORD, content::Content, disk, hub::Hub, people, seed};

pub type Shared = Arc<App>;

pub struct App {
    pub config: Config,
    pub content: Content,
    pub key: SigningKey,
    pub db: Mutex<Connection>,
    pub hub: Hub,
    /// New practice schools of an address, and wrong passwords.
    pub comers: Counter,
    pub wrong: Counter,
}

/// The school of this server. The others are for practice.
pub const OURS: i64 = 1;

/// Whoever held it before may have failed. What is inside is checked by its own rules, so it can still be used.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}
pub fn seconds() -> i64 {
    millis() / 1000
}
pub const DAY: i64 = 86_400;

/// Counts how often somebody does something, and forgets it after a while.
pub struct Counter {
    long: Duration,
    all: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Counter {
    fn new(minutes: u64) -> Self {
        Self { long: Duration::from_secs(minutes * 60), all: Mutex::default() }
    }
    pub fn add(&self, who: &str) -> u32 {
        let mut all = lock(&self.all);
        all.retain(|_, (since, _)| since.elapsed() < self.long);
        let (_, count) = all.entry(who.to_string()).or_insert((Instant::now(), 0));
        *count += 1;
        *count
    }
    pub fn count(&self, who: &str) -> u32 {
        lock(&self.all).get(who).filter(|(since, _)| since.elapsed() < self.long).map_or(0, |(_, count)| *count)
    }
}

/// The key with which the school signs. It is made once. Whoever loses it cannot sign as the same school any more, and
/// whoever gets it can, so it belongs into every backup and nowhere else.
fn signing_key(dir: &Path) -> anyhow::Result<SigningKey> {
    let file = dir.join("signing.key");
    if let Ok(bytes) = std::fs::read(&file) {
        let bytes = bytes.try_into().map_err(|_| anyhow::anyhow!("{} is no key", file.display()))?;
        return Ok(SigningKey::from_bytes(&bytes));
    }
    let bytes: [u8; 32] = rand::rng().random();
    std::fs::write(&file, bytes).with_context(|| format!("cannot write {}", file.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(SigningKey::from_bytes(&bytes))
}

impl App {
    pub fn new(config: Config) -> anyhow::Result<Shared> {
        let mut db = disk::open(&config.state)?;
        let key = signing_key(&config.state)?;
        let content = Content::read()?;
        let known: Option<i64> =
            db.query_row("SELECT id FROM schools WHERE id = ?1", [OURS], |row| row.get(0)).optional()?;
        if known.is_none() {
            let start = Instant::now();
            seed::school(&mut db, &content, &key, &seed::Plan::ours(&config), millis())?;
            tracing::info!("a new school was opened in {:.0?}", start.elapsed());
        }
        keep_password(&db, &config)?;
        let hub = Hub::new(config.state.join("classes"));
        let (comers, wrong) = (Counter::new(60), Counter::new(10));
        Ok(Arc::new(Self { config, content, key, db: Mutex::new(db), hub, comers, wrong }))
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        lock(&self.db)
    }

    /// A practice school, and the key that opens it.
    pub fn practice(&self) -> anyhow::Result<Option<String>> {
        let mut db = self.db();
        let count: i64 = db.query_row("SELECT count(*) FROM schools WHERE key IS NOT NULL", [], |row| row.get(0))?;
        if count >= self.config.most {
            return Ok(None);
        }
        let key = people::secret(22);
        seed::school(&mut db, &self.content, &self.key, &seed::Plan::practice(&key), millis())?;
        Ok(Some(key))
    }
}

/// The office gets the password from outside, so that nobody can lock themselves out for ever. The one that stands on the
/// sign-in pages is only for a school that has never had another one. A setting that was forgotten opens no doors.
fn keep_password(db: &Connection, config: &Config) -> anyhow::Result<()> {
    let rows = db
        .prepare("SELECT id, hash FROM people WHERE school = ?1 AND site = 'office' AND login = 'office'")?
        .query_map([OURS], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, Option<String>>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, hash) in rows {
        let known = hash.is_some();
        if !people::fits(&config.password, hash.as_deref()) {
            anyhow::ensure!(!(known && config.practice()), "this school has a password: please set OFFICE_PASSWORD");
            people::set_hash(db, id, &people::hash_now(&config.password)?, false, None)?;
        }
    }
    if config.practice() { Ok(()) } else { forget_known_password(db) }
}

/// Somebody has tried the school out, and it becomes a real one. The first teachers and the first learner still have the
/// password that stood on the sign-in pages, and lose it now. The office prints new ones for those who are real.
fn forget_known_password(db: &Connection) -> anyhow::Result<()> {
    let first = "school = ?1 AND site <> 'office' AND made < (SELECT made FROM schools WHERE id = ?1)";
    let hashes: Vec<String> = db
        .prepare(&format!("SELECT DISTINCT hash FROM people WHERE {first} AND hash IS NOT NULL"))?
        .query_map([OURS], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for hash in hashes.iter().filter(|hash| people::fits(PASSWORD, Some(hash))) {
        db.execute(
            &format!("DELETE FROM visits WHERE person IN (SELECT id FROM people WHERE {first} AND hash = ?2)"),
            params![OURS, hash],
        )?;
        db.execute(&format!("UPDATE people SET hash = NULL WHERE {first} AND hash = ?2"), params![OURS, hash])?;
    }
    Ok(())
}

/// Plans the classes of the coming weeks, ends those that everybody has left, and throws away the practice schools that
/// nobody has opened for days.
pub async fn look_after(app: Shared) {
    let mut minutes = tokio::time::interval(Duration::from_secs(60));
    loop {
        minutes.tick().await;
        if let Err(error) = tidy(&app) {
            tracing::error!("the school could not be tidied up: {error:#}");
        }
    }
}

pub fn tidy(app: &App) -> anyhow::Result<()> {
    let now = seconds();
    app.hub.tidy(app)?;
    let gone: Vec<i64> = {
        let db = app.db();
        db.execute("DELETE FROM visits WHERE seen < ?1", [now - people::VISIT_DAYS * DAY])?;
        db.execute("DELETE FROM tests WHERE ended IS NULL AND began < ?1", [now - DAY])?;
        // A prepared class is repeated around the clock. Nobody needs a list of all the times.
        let old = "SELECT id FROM classes WHERE again IS NOT NULL AND ended < ?1";
        let mut gone = ids(&db, old, now - DAY)?;
        db.execute("DELETE FROM classes WHERE again IS NOT NULL AND ended < ?1", [now - DAY])?;
        let then = now - app.config.keep_days * DAY;
        let old =
            "SELECT classes.id FROM classes JOIN courses ON courses.id = course JOIN schools ON schools.id = school
                   WHERE key IS NOT NULL AND schools.seen < ?1";
        gone.extend(ids(&db, old, then)?);
        let schools = db.execute("DELETE FROM schools WHERE key IS NOT NULL AND seen < ?1", [then])?;
        if schools > 0 {
            tracing::info!("{schools} old practice schools thrown away");
        }
        seed::plan_ahead(&db, OURS, now)?;
        gone
    };
    for class in gone {
        app.hub.forget(class);
    }
    Ok(())
}

fn ids(db: &Connection, sql: &str, then: i64) -> anyhow::Result<Vec<i64>> {
    Ok(db.prepare_cached(sql)?.query_map(params![then], |row| row.get(0))?.collect::<Result<_, _>>()?)
}

// ---- answers that say no -------------------------------------------------------------------------------------------------------------

/// Why something does not work, as an answer to whoever has asked.
#[derive(Debug)]
pub struct No(pub StatusCode, pub String);

pub type Answer = Result<Response, No>;

pub fn no(status: StatusCode, text: &str) -> No {
    No(status, text.to_string())
}
/// What was asked for does not go, for this reason.
pub fn bad(text: &str) -> No {
    no(StatusCode::CONFLICT, text)
}
pub fn missing() -> No {
    no(StatusCode::NOT_FOUND, "There is nothing here.")
}

impl IntoResponse for No {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "text": self.1 }))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for No {
    fn from(error: E) -> Self {
        tracing::error!("{:#}", error.into());
        no(StatusCode::INTERNAL_SERVER_ERROR, "Something is broken here. It is not your fault.")
    }
}

/// The address of whoever asks.
pub fn address(app: &App, headers: &HeaderMap, direct: SocketAddr) -> IpAddr {
    let told =
        headers.get("x-forwarded-for").and_then(|value| value.to_str().ok()).and_then(|list| list.rsplit(',').next());
    told.filter(|_| app.config.behind_proxy).and_then(|one| one.trim().parse().ok()).unwrap_or(direct.ip())
}
