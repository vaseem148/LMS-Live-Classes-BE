//! One SQLite file with everything but the classes themselves, which are files of their own next to it.

use std::path::Path;

use anyhow::Context;
use rusqlite::Connection;

/// Grows when the tables change.
const FORM: i64 = 1;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS schools (
        id INTEGER PRIMARY KEY, name TEXT NOT NULL, key TEXT UNIQUE, made INTEGER NOT NULL, seen INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS people (
        id INTEGER PRIMARY KEY AUTOINCREMENT, school INTEGER NOT NULL REFERENCES schools (id) ON DELETE CASCADE,
        site TEXT NOT NULL, login TEXT NOT NULL, name TEXT NOT NULL, sign TEXT NOT NULL, hash TEXT,
        fresh INTEGER NOT NULL, open INTEGER NOT NULL, played INTEGER NOT NULL, made INTEGER NOT NULL,
        seen INTEGER NOT NULL, UNIQUE (school, site, login)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS visits (
        mark BLOB PRIMARY KEY, person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE, seen INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS visits_of_person ON visits (person);

    CREATE TABLE IF NOT EXISTS courses (
        id INTEGER PRIMARY KEY, school INTEGER NOT NULL REFERENCES schools (id) ON DELETE CASCADE, n INTEGER NOT NULL,
        slug TEXT NOT NULL, title TEXT NOT NULL, line TEXT NOT NULL, chart TEXT NOT NULL,
        teacher INTEGER REFERENCES people (id) ON DELETE SET NULL, open INTEGER NOT NULL,
        pass INTEGER NOT NULL, heard INTEGER NOT NULL, slots TEXT NOT NULL, UNIQUE (school, slug)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS lessons (
        id INTEGER PRIMARY KEY, course INTEGER NOT NULL REFERENCES courses (id) ON DELETE CASCADE, n INTEGER NOT NULL,
        title TEXT NOT NULL, body TEXT NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS lessons_of_course ON lessons (course, n);
    CREATE TABLE IF NOT EXISTS questions (
        id INTEGER PRIMARY KEY, course INTEGER NOT NULL REFERENCES courses (id) ON DELETE CASCADE,
        lesson INTEGER REFERENCES lessons (id) ON DELETE CASCADE, n INTEGER NOT NULL, what TEXT NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS questions_of_course ON questions (course, lesson, n);
    CREATE TABLE IF NOT EXISTS enrolled (
        person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        course INTEGER NOT NULL REFERENCES courses (id) ON DELETE CASCADE, at INTEGER NOT NULL, PRIMARY KEY (person, course)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS enrolled_in_course ON enrolled (course);
    CREATE TABLE IF NOT EXISTS done (
        person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        lesson INTEGER NOT NULL REFERENCES lessons (id) ON DELETE CASCADE, at INTEGER NOT NULL, PRIMARY KEY (person, lesson)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS answers (
        id INTEGER PRIMARY KEY, person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        question INTEGER NOT NULL REFERENCES questions (id) ON DELETE CASCADE, at INTEGER NOT NULL, points REAL NOT NULL,
        given TEXT NOT NULL, how TEXT NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS answers_of_person ON answers (person, question);
    CREATE INDEX IF NOT EXISTS answers_to_question ON answers (question);
    CREATE TABLE IF NOT EXISTS cards (
        person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        question INTEGER NOT NULL REFERENCES questions (id) ON DELETE CASCADE, at INTEGER NOT NULL, due INTEGER NOT NULL,
        stability REAL NOT NULL, difficulty REAL NOT NULL, times INTEGER NOT NULL, PRIMARY KEY (person, question)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS tests (
        id INTEGER PRIMARY KEY, person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        course INTEGER NOT NULL REFERENCES courses (id) ON DELETE CASCADE, began INTEGER NOT NULL, ended INTEGER,
        score INTEGER, questions TEXT NOT NULL, given TEXT NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS tests_of_person ON tests (person, course);

    CREATE TABLE IF NOT EXISTS classes (
        id INTEGER PRIMARY KEY AUTOINCREMENT, course INTEGER NOT NULL REFERENCES courses (id) ON DELETE CASCADE,
        lesson INTEGER REFERENCES lessons (id) ON DELETE SET NULL, title TEXT NOT NULL, starts INTEGER NOT NULL,
        minutes INTEGER NOT NULL, began INTEGER, ended INTEGER, script TEXT, again INTEGER, most INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE INDEX IF NOT EXISTS classes_of_course ON classes (course, starts);
    CREATE UNIQUE INDEX IF NOT EXISTS one_script_at_a_time ON classes (course, script, starts) WHERE script IS NOT NULL;
    CREATE TABLE IF NOT EXISTS heard (
        person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
        class INTEGER NOT NULL REFERENCES classes (id) ON DELETE CASCADE, seconds BLOB NOT NULL, live INTEGER NOT NULL,
        at INTEGER NOT NULL, PRIMARY KEY (person, class)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS heard_in_class ON heard (class);

    CREATE TABLE IF NOT EXISTS certificates (
        number TEXT PRIMARY KEY, school INTEGER NOT NULL REFERENCES schools (id) ON DELETE CASCADE,
        person INTEGER REFERENCES people (id) ON DELETE SET NULL, course INTEGER REFERENCES courses (id) ON DELETE SET NULL,
        name TEXT NOT NULL, title TEXT NOT NULL, at INTEGER NOT NULL, score INTEGER NOT NULL, minutes INTEGER NOT NULL,
        code TEXT NOT NULL, taken_back INTEGER, why TEXT
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS certificates_of_school ON certificates (school, at);
";

pub fn open(dir: &Path) -> anyhow::Result<Connection> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot make {}", dir.display()))?;
    let file = dir.join("sabbura.db");
    let mut db = Connection::open(&file).with_context(|| format!("cannot open {}", file.display()))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.set_prepared_statement_cache_capacity(128);
    let form: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    anyhow::ensure!(form <= FORM, "{} was written by a newer version of this program", file.display());
    let all = db.transaction()?;
    all.execute_batch(TABLES)?;
    all.pragma_update(None, "user_version", FORM)?;
    all.commit()?;
    Ok(db)
}
