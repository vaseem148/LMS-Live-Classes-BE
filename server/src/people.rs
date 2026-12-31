//! Accounts. Learners, teachers and the office sign in at three different doors. Nobody signs up: the office makes the
//! accounts, and gives out an ID with a first password that has to be changed.

use std::sync::LazyLock;

use anyhow::anyhow;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier},
};
use rand::RngExt;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{sync::Semaphore, task::spawn_blocking};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Site {
    Learn,
    Teach,
    Office,
}

impl Site {
    pub const ALL: [Self; 3] = [Self::Learn, Self::Teach, Self::Office];

    pub fn name(self) -> &'static str {
        match self {
            Self::Learn => "learn",
            Self::Teach => "teach",
            Self::Office => "office",
        }
    }
    pub fn read(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|site| site.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct Person {
    pub id: u32,
    pub school: i64,
    pub site: Site,
    pub login: String,
    pub name: String,
    /// The picture on the coat hook, instead of a photo.
    pub sign: String,
    pub hash: Option<String>,
    /// The password is from the office, and has to be changed first.
    pub fresh: bool,
    pub open: bool,
}

const PERSON: &str = "people.id, people.school, site, login, people.name, sign, hash, fresh, open";

fn person(row: &Row) -> rusqlite::Result<Person> {
    let site: String = row.get(2)?;
    Ok(Person {
        id: row.get(0)?,
        school: row.get(1)?,
        site: Site::read(&site).ok_or(rusqlite::Error::InvalidQuery)?,
        login: row.get(3)?,
        name: row.get(4)?,
        sign: row.get(5)?,
        hash: row.get(6)?,
        fresh: row.get(7)?,
        open: row.get(8)?,
    })
}

// ---- visits ------------------------------------------------------------------------------------------------------------------------

/// What is written down of a visit. Whoever reads the file finds nothing that opens a door.
pub type Mark = [u8; 32];

pub fn mark(token: &str) -> Mark {
    Sha256::digest(token.as_bytes()).into()
}

pub fn secret(long: usize) -> String {
    const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut rng = rand::rng();
    (0..long).map(|_| char::from(LETTERS[rng.random_range(0..LETTERS.len())])).collect()
}

/// A visit that nobody uses ends after so many days.
pub const VISIT_DAYS: i64 = 30;

pub fn visitor(db: &Connection, mark: &Mark) -> anyhow::Result<Option<Person>> {
    let sql = format!("SELECT {PERSON} FROM visits JOIN people ON people.id = visits.person WHERE mark = ?1 AND open");
    Ok(db.prepare_cached(&sql)?.query_row([mark.as_slice()], person).optional()?)
}

pub fn come_in(db: &Connection, id: u32, mark: &Mark, now: i64) -> anyhow::Result<()> {
    db.execute("INSERT INTO visits VALUES (?1, ?2, ?3)", params![mark.as_slice(), id, now])?;
    db.execute("UPDATE people SET seen = ?2 WHERE id = ?1", params![id, now])?;
    Ok(())
}

pub fn touch(db: &Connection, id: u32, mark: &Mark, now: i64) -> anyhow::Result<()> {
    db.prepare_cached("UPDATE people SET seen = ?2 WHERE id = ?1 AND seen < ?2 - 60")?.execute(params![id, now])?;
    db.prepare_cached("UPDATE visits SET seen = ?2 WHERE mark = ?1 AND seen < ?2 - 3600")?
        .execute(params![mark.as_slice(), now])?;
    Ok(())
}

pub fn go_out(db: &Connection, mark: &Mark) -> anyhow::Result<()> {
    db.execute("DELETE FROM visits WHERE mark = ?1", [mark.as_slice()])?;
    Ok(())
}

// ---- accounts ----------------------------------------------------------------------------------------------------------------------

pub struct New<'a> {
    pub school: i64,
    pub site: Site,
    pub login: &'a str,
    pub name: &'a str,
    pub sign: &'a str,
    pub hash: Option<&'a str>,
    pub fresh: bool,
    /// One of the learners that a practice school plays itself.
    pub played: bool,
}

/// Nothing, if somebody has this ID already.
pub fn add(db: &Connection, new: &New, made: i64, seen: i64) -> anyhow::Result<Option<u32>> {
    let sql = "INSERT INTO people (school, site, login, name, sign, hash, fresh, open, played, made, seen)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10) ON CONFLICT DO NOTHING RETURNING id";
    let values = params![
        new.school,
        new.site.name(),
        new.login,
        new.name,
        new.sign,
        new.hash,
        new.fresh,
        new.played,
        made,
        seen
    ];
    Ok(db.prepare_cached(sql)?.query_row(values, |row| row.get(0)).optional()?)
}

pub fn at(db: &Connection, school: i64, site: Site, login: &str) -> anyhow::Result<Option<Person>> {
    let sql = format!("SELECT {PERSON} FROM people WHERE school = ?1 AND site = ?2 AND login = ?3");
    Ok(db.query_row(&sql, params![school, site.name(), login], person).optional()?)
}

pub fn by_id(db: &Connection, school: i64, id: u32) -> anyhow::Result<Option<Person>> {
    let sql = format!("SELECT {PERSON} FROM people WHERE school = ?1 AND id = ?2");
    Ok(db.query_row(&sql, params![school, id], person).optional()?)
}

/// Another password. Whoever is signed in anywhere else with the old one is signed out.
pub fn set_hash(db: &Connection, id: u32, hash: &str, fresh: bool, but: Option<&Mark>) -> anyhow::Result<()> {
    db.execute("UPDATE people SET hash = ?2, fresh = ?3 WHERE id = ?1", params![id, hash, fresh])?;
    let but = but.map_or(&[][..], |mark| mark.as_slice());
    db.execute("DELETE FROM visits WHERE person = ?1 AND mark <> ?2", params![id, but])?;
    Ok(())
}

// ---- passwords ---------------------------------------------------------------------------------------------------------------------

/// Each of them takes twenty megabytes for a moment.
static TURNS: Semaphore = Semaphore::const_new(4);

/// Works with passwords, away from everything else. A turn ends with the work, and not when somebody hangs up before the
/// answer, or whoever does that a hundred times would fill the memory.
pub async fn in_turn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    let turn = TURNS.acquire().await?;
    let work = move || {
        let _turn = turn;
        work()
    };
    Ok(spawn_blocking(work).await?)
}
pub fn hash_now(password: &str) -> anyhow::Result<String> {
    let hash = Argon2::default().hash_password(password.as_bytes()).map_err(|error| anyhow!("no hash: {error}"))?;
    Ok(hash.to_string())
}

pub async fn hash(password: String) -> anyhow::Result<String> {
    in_turn(move || hash_now(&password)).await?
}

/// Whether this is the password. An account that does not exist takes just as long to say no.
pub fn fits(password: &str, hash: Option<&str>) -> bool {
    static NOBODY: LazyLock<Option<String>> = LazyLock::new(|| hash_now(&secret(20)).ok());
    let right = |hash| Argon2::default().verify_password(password.as_bytes(), hash).is_ok();
    hash.or(NOBODY.as_deref()).is_some_and(right) && hash.is_some()
}

// ---- what people type --------------------------------------------------------------------------------------------------------------

pub fn tidy_name(name: &str) -> Result<String, &'static str> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    match name.chars().count() {
        0 => Err("Please write a name."),
        1..=48 if !name.chars().any(char::is_control) => Ok(name),
        _ => Err("This name is too long. Forty-eight letters are enough."),
    }
}

pub fn tidy_id(id: &str) -> Result<String, &'static str> {
    let id = id.trim().to_lowercase();
    let letters = id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    let good = letters && (3..=30).contains(&id.len()) && !id.starts_with(['-', '.']) && !id.ends_with(['-', '.']);
    if good { Ok(id) } else { Err("An ID has 3 to 30 letters from a to z, digits, dots and dashes.") }
}

/// An ID made of a name: "Noor Al Ali" becomes "noor.ali", and "noor.ali2" if there is one.
pub fn id_from(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let latin = |word: &str| word.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect::<String>();
    let words: Vec<String> = name.split_whitespace().map(latin).filter(|word| !word.is_empty()).collect();
    let mut id = match (words.first(), words.last()) {
        (Some(first), Some(last)) if words.len() > 1 => format!("{first}.{last}"),
        (Some(first), _) => first.clone(),
        _ => "learner".to_string(),
    };
    id.truncate(24);
    while id.len() < 3 {
        id.push('1');
    }
    let mut n = 2;
    let mut free = id.clone();
    while taken(&free) {
        free = format!("{id}{n}");
        n += 1;
    }
    free
}

/// Something that one can read out on the phone.
pub fn first_password() -> String {
    let all = secret(8);
    format!("{}-{}", &all[..4], &all[4..])
}

pub fn check_password(password: &str) -> Result<(), &'static str> {
    match password.chars().count() {
        0..8 => Err("A password has at least eight characters."),
        8..=128 => Ok(()),
        _ => Err("This password is too long."),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };

    use tokio::time::timeout;

    use super::*;

    #[test]
    fn a_name_is_what_can_be_called_out() {
        assert_eq!(tidy_name("  Noor   Al Ali ").unwrap(), "Noor Al Ali");
        assert_eq!(tidy_name("ليلى").unwrap(), "ليلى");
        assert!(tidy_name(" \n ").is_err() && tidy_name(&"x".repeat(49)).is_err() && tidy_name("a\u{7}b").is_err());
    }

    #[test]
    fn an_id_is_something_that_one_can_spell() {
        for (typed, kept) in [(" Noor.Ali ", "noor.ali"), ("no7", "no7")] {
            assert_eq!(tidy_id(typed).unwrap(), kept);
        }
        for no in ["", "ab", "-noor", "noor.", "noor ali", "nöör", "a@b.c", &"x".repeat(31)] {
            assert!(tidy_id(no).is_err(), "{no}");
        }
    }

    #[test]
    fn an_id_can_be_made_of_every_name() {
        let taken = ["noor.ali", "noor.ali2"];
        let id = |name| id_from(name, |id| taken.contains(&id));
        assert_eq!(id("Noor Al Ali"), "noor.ali3");
        assert_eq!((id("Bo"), id("ليلى"), id("Tom")), ("bo1".into(), "learner".into(), "tom".into()));
        for name in ["Noor Al Ali", "Bo", "ليلى", "X Æ A-12", &"Long ".repeat(20)] {
            assert!(tidy_id(&id(name)).is_ok(), "{name}: {}", id(name));
        }
    }

    #[test]
    fn eight_characters_and_not_eight_bytes() {
        assert!(check_password("ليلى").is_err() && check_password("ليلىليلى").is_ok());
        assert!(check_password("1234567").is_err() && check_password(&"x".repeat(129)).is_err());
        assert!(check_password(&first_password()).is_ok() && first_password() != first_password());
    }

    #[test]
    fn only_the_password_fits() {
        let hash = hash_now("chalk-dust").unwrap();
        assert!(hash.starts_with("$argon2id$") && !hash.contains("chalk"));
        assert!(fits("chalk-dust", Some(&hash)));
        assert!(!fits("chalk-dusk", Some(&hash)));
        assert!(!fits("chalk-dust", None));
    }

    #[tokio::test]
    async fn whoever_hangs_up_does_not_make_room_for_the_next_one() {
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        for _ in 0..12 {
            let work = || {
                MOST.fetch_max(NOW.fetch_add(1, SeqCst) + 1, SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                NOW.fetch_sub(1, SeqCst);
            };
            let _ = timeout(Duration::from_millis(5), in_turn(work)).await;
        }
        assert!((1..=4).contains(&MOST.load(SeqCst)), "{MOST:?}");
    }
}
