//! The classes that are on. Each of them is a few lanes that somebody writes and everybody reads. A reader is only a place in
//! each lane: whoever is live stands at the end, whoever comes late stands further back, and both get the same bytes in the
//! same way. The lanes are written to the disk as they come in, so a server that was killed goes on where it was.

use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context;
use axum::body::Bytes;
use rusqlite::{Connection, OptionalExtension, params};
use sabbura_core::{
    crowd::{Crowd, Cue, STEP, What},
    heard::{Heard, Purse},
    lane::{End, Fault, Reader, Taken, Writer, whole},
    room::{Event, Learner, Room, View},
};
use tokio::sync::watch;

use crate::{
    app::{App, lock, millis},
    content::{Script, VOICES},
    seed,
};

/// What the teacher writes and says, what a learner says who has the word, and the pictures that hang on the board.
pub const LANES: [&str; 4] = ["board", "voice", "guest", "pictures"];
pub const GUEST: usize = 2;
/// So many of them belong to a class that was prepared.
pub const PREPARED: usize = 3;
const ROOM: &str = "room";

/// The largest piece that is sent at once. Whoever is far behind gets many of them.
const PIECE: usize = 48 * 1024;
/// Everybody who is live wants the same few pieces, so they are packed only once.
const RECENT: usize = 64;
/// A lane does not get longer than this. Five hours of voice are as much.
const FULL: usize = 56 * 1024 * 1024;

enum Kept {
    /// Of a class that was prepared.
    Fixed(&'static [u8]),
    Grown(Vec<u8>),
}

struct Lane {
    kept: Kept,
    end: End,
    paper: Option<Paper>,
    recent: VecDeque<(usize, Bytes)>,
}

/// A lane on the disk, where it only grows.
struct Paper {
    file: File,
    path: PathBuf,
    long: usize,
    torn: bool,
}

impl Paper {
    /// On a full disk a part of the piece may stand there all the same. It is cut off before anything else is written, or
    /// nobody could read what comes behind it.
    fn add(&mut self, piece: &[u8]) -> std::io::Result<()> {
        if self.torn {
            cut(&self.path, self.long)?;
        }
        self.torn = true;
        self.file.write_all(piece)?;
        self.torn = false;
        self.long += piece.len();
        Ok(())
    }
}

/// Windows cuts nothing off a file that was opened to be written at its end, so it is opened once more for that.
fn cut(path: &Path, long: usize) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.set_len(long as u64)
}

/// A message with a piece of a lane: which one, where it belongs, and what it is.
fn pack(lane: usize, place: usize, piece: &[u8]) -> Bytes {
    let mut message = Vec::with_capacity(5 + piece.len());
    message.push(lane as u8);
    message.extend((place as u32).to_be_bytes());
    message.extend(piece);
    message.into()
}
pub const HEAD: usize = 5;

impl Lane {
    fn bytes(&self) -> &[u8] {
        match &self.kept {
            Kept::Fixed(bytes) => bytes,
            Kept::Grown(bytes) => bytes,
        }
    }

    fn open(path: &Path) -> anyhow::Result<Self> {
        let mut bytes = fs::read(path).unwrap_or_default();
        let (long, at) = whole(&bytes);
        if long < bytes.len() {
            tracing::warn!("{} had a torn end of {} bytes", path.display(), bytes.len() - long);
            cut(path, long)?;
            bytes.truncate(long);
        }
        let file = OpenOptions::new().create(true).append(true).open(path);
        let file = file.with_context(|| format!("cannot open {}", path.display()))?;
        let paper = Paper { file, path: path.into(), long, torn: false };
        Ok(Self { kept: Kept::Grown(bytes), end: End { long, at }, paper: Some(paper), recent: VecDeque::new() })
    }

    fn remember(&mut self, lane: usize, from: usize) {
        let to = self.end.long;
        if to > from && to - from <= PIECE {
            let message = pack(lane, from, &self.bytes()[from..to]);
            self.recent.push_back((from, message));
            if self.recent.len() > RECENT {
                self.recent.pop_front();
            }
        }
    }
}

/// Who writes a lane. A teacher can hold the chalk with one device and speak into another one, but every lane has only one
/// writer at a time, or the records of two would get mixed up.
#[derive(Clone, Default)]
struct Pen {
    app: String,
    line: Option<u64>,
}

struct Scene {
    room: Room,
    log: Option<Paper>,
    /// When the last event was written.
    last: u32,
    crowd: Option<Crowd>,
    cues: VecDeque<Cue>,
    next_step: u32,
    purses: HashMap<u32, Purse>,
    /// How many lines every learner has, and when the last one was lost.
    lines: HashMap<u32, (u32, Option<Instant>)>,
    voices: HashMap<u32, usize>,
    /// A played learner who is speaking: since when, and what is left to say.
    clip: Option<(u32, &'static [u8], usize, u32)>,
}

pub struct Live {
    pub class: i64,
    pub course: i64,
    /// Milliseconds since 1970. The clock of the class begins here.
    pub began: i64,
    pub script: Option<String>,
    /// Where the recording of this class is kept. A repeated class counts as the first one.
    pub original: i64,
    long: Option<u32>,
    lanes: [RwLock<Lane>; 4],
    /// How long they are. A thousand readers ask at every beat, and mostly there is nothing new for them.
    ends: [AtomicUsize; 4],
    pens: Mutex<[Pen; 4]>,
    scene: Mutex<Scene>,
    /// Rings when a lane has grown.
    pub bell: watch::Sender<u64>,
    /// Rings when something has happened in the room.
    pub news: watch::Sender<u64>,
    pub teachers: AtomicU32,
    lines: AtomicU32,
    quiet: Mutex<Instant>,
}

/// Whoever loses the line for less than this has not left the room.
const GRACE: Duration = Duration::from_secs(20);
/// A class that nobody looks at is put away, and read again when somebody comes.
const IDLE: Duration = Duration::from_secs(90);

impl Live {
    /// The time of the class.
    pub fn now(&self) -> u32 {
        (millis() - self.began).clamp(0, i64::from(sabbura_core::lane::LONGEST)) as u32
    }

    fn ring(bell: &watch::Sender<u64>) {
        bell.send_modify(|count| *count += 1);
    }

    fn look(&self, lane: usize) -> RwLockReadGuard<'_, Lane> {
        self.lanes[lane].read().unwrap_or_else(PoisonError::into_inner)
    }
    fn grow(&self, lane: usize) -> RwLockWriteGuard<'_, Lane> {
        self.lanes[lane].write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next message for somebody who has read so far.
    pub fn read(&self, lane: usize, place: usize) -> Option<Bytes> {
        if place >= self.ends[lane].load(Ordering::Acquire) {
            return None;
        }
        let kept = self.look(lane);
        let end = kept.end.long;
        if place >= end {
            return None;
        }
        if let Some((_, message)) = kept.recent.iter().rev().find(|(from, _)| *from == place) {
            return Some(message.clone());
        }
        Some(pack(lane, place, &kept.bytes()[place..end.min(place + PIECE)]))
    }

    pub fn end(&self, lane: usize) -> End {
        self.look(lane).end
    }

    // ---- who writes -----------------------------------------------------------------------------------------------------

    /// A teacher has come. The lanes that nobody writes are for this line, and those that the same app wrote before it lost
    /// the line.
    pub fn take_free_pens(&self, line: u64, app: &str) {
        for (_, pen) in lock(&self.pens).iter_mut().enumerate().filter(|(lane, _)| *lane != GUEST) {
            if pen.line.is_none() || pen.app == app {
                *pen = Pen { app: app.into(), line: Some(line) };
            }
        }
    }
    /// Takes a pen out of somebody's hand. The answer is where the lane goes on.
    pub fn take_pen(&self, lane: usize, line: u64, app: &str) -> usize {
        let mut pens = lock(&self.pens);
        pens[lane] = Pen { app: app.into(), line: Some(line) };
        let end = self.end(lane).long;
        drop(pens);
        Self::ring(&self.news);
        end
    }
    pub fn drop_pens(&self, line: u64) {
        for pen in lock(&self.pens).iter_mut().filter(|pen| pen.line == Some(line)) {
            pen.line = None;
        }
    }
    /// For every lane whether nobody writes it, this line, or another one.
    pub fn pens(&self, line: u64) -> [u8; 4] {
        lock(&self.pens).clone().map(|pen| pen.line.map_or(0, |holder| if holder == line { 1 } else { 2 }))
    }

    /// Takes a piece from this line if it has the pen, and says how much of the lane there is now.
    pub fn write_as(&self, line: u64, lane: usize, place: usize, bytes: &[u8]) -> anyhow::Result<Option<usize>> {
        // Held until it is written, so nobody can take the pen in the middle of a word.
        let pens = lock(&self.pens);
        if pens[lane].line != Some(line) { Ok(None) } else { self.write(lane, place, bytes).map(Some) }
    }

    fn write(&self, lane: usize, place: usize, bytes: &[u8]) -> anyhow::Result<usize> {
        let mut kept = self.grow(lane);
        anyhow::ensure!(kept.end.long + bytes.len() <= FULL, "this lane is full");
        let mut end = kept.end;
        let from = end.long;
        match end.take(place, bytes) {
            Ok(Taken::New(new)) => {
                anyhow::ensure!(end.at <= self.now().saturating_add(5_000), "a record from the future");
                let piece = &bytes[bytes.len() - new..];
                if let Some(paper) = &mut kept.paper {
                    paper.add(piece)?;
                }
                match &mut kept.kept {
                    Kept::Grown(bytes) => bytes.extend(piece),
                    Kept::Fixed(_) => anyhow::bail!("nobody writes into a class that was prepared"),
                }
                kept.end = end;
                kept.remember(lane, from);
                self.ends[lane].store(end.long, Ordering::Release);
                drop(kept);
                Self::ring(&self.bell);
                Ok(end.long)
            }
            Ok(Taken::Known | Taken::Gap) => Ok(end.long),
            Err(Fault::Torn | Fault::Broken) => anyhow::bail!("this is no lane"),
        }
    }

    // ---- the room -------------------------------------------------------------------------------------------------------

    fn play(&self, scene: &mut Scene, event: Event) -> Result<(), &'static str> {
        let at = self.now().max(scene.last);
        scene.room.play(at, &event)?;
        let mut writer = Writer::after(scene.last);
        Room::write(&mut writer, at, &event);
        match scene.log.as_mut().map_or(Ok(()), |log| log.add(&writer.bytes)) {
            Ok(()) => scene.last = at,
            Err(error) => tracing::error!("an event was not written down: {error}"),
        }
        // In a class that was prepared, the learner who has the word speaks from the recording.
        if let Event::Word { to } = event
            && self.script.is_none()
        {
            scene.clip = to.and_then(|id| scene.voices.get(&id)).map(|voice| {
                let clip = VOICES[*voice % VOICES.len()];
                (at + 700, clip, 0, 0)
            });
        }
        Self::ring(&self.news);
        Ok(())
    }

    pub fn act(&self, event: Event) -> Result<(), &'static str> {
        self.play(&mut lock(&self.scene), event)
    }

    pub fn view(&self, id: Option<u32>) -> View {
        lock(&self.scene).room.view(id)
    }
    pub fn count(&self) -> usize {
        lock(&self.scene).room.here.len()
    }
    pub fn has_word(&self, id: u32) -> bool {
        lock(&self.scene).room.word == Some(id)
    }
    pub fn over(&self) -> bool {
        lock(&self.scene).room.ended.is_some() || self.long.is_some_and(|long| self.now() >= long)
    }

    pub fn arrive(&self, who: Option<Learner>) {
        self.lines.fetch_add(1, Ordering::Relaxed);
        let Some(learner) = who else {
            self.teachers.fetch_add(1, Ordering::Relaxed);
            return Self::ring(&self.news);
        };
        let mut scene = lock(&self.scene);
        let line = scene.lines.entry(learner.id).or_default();
        *line = (line.0 + 1, None);
        if !scene.room.here.contains_key(&learner.id) {
            let Learner { id, name, sign } = learner;
            let _ = self.play(&mut scene, Event::Came { id, name, sign });
        }
    }

    pub fn depart(&self, who: Option<u32>) {
        self.lines.fetch_sub(1, Ordering::Relaxed);
        *lock(&self.quiet) = Instant::now();
        match who {
            Some(id) => {
                if let Some(line) = lock(&self.scene).lines.get_mut(&id) {
                    line.0 = line.0.saturating_sub(1);
                    if line.0 == 0 {
                        line.1 = Some(Instant::now());
                    }
                }
            }
            None => {
                self.teachers.fetch_sub(1, Ordering::Relaxed);
                Self::ring(&self.news);
            }
        }
    }

    /// An app has played these seconds of the class. Returns those that count, if there was time to play them.
    pub fn listened(&self, id: u32, from: u32, to: u32) -> Option<(u32, u32, bool)> {
        let now = self.now() / 1000;
        let to = to.min(now + 1);
        if from >= to {
            return None;
        }
        let mut scene = lock(&self.scene);
        let clock = millis() as f64 / 1000.0;
        let paid = scene.purses.entry(id).or_insert_with(|| Purse::new(clock)).pay(clock, to - from);
        paid.then_some((from, to, now.saturating_sub(to) < 12))
    }

    /// Nobody has been here for a while.
    fn idle(&self) -> bool {
        self.lines.load(Ordering::Relaxed) == 0 && lock(&self.quiet).elapsed() > IDLE
    }

    /// Everything that happens by itself.
    fn tick(&self, script: Option<&Script>) {
        let now = self.now();
        if let Some(script) = script {
            let mut grown = false;
            for lane in 0..PREPARED {
                let until = script.until(lane, now);
                if until > self.end(lane).long {
                    let mut kept = self.grow(lane);
                    let from = kept.end.long;
                    kept.end = End { long: until, at: now };
                    kept.remember(lane, from);
                    self.ends[lane].store(until, Ordering::Release);
                    grown = true;
                }
            }
            if grown {
                Self::ring(&self.bell);
            }
        }
        let mut scene = lock(&self.scene);
        self.speak(&mut scene, now);
        if now >= scene.next_step {
            scene.next_step = now + STEP;
            self.live(&mut scene, now, script.is_some());
        }
    }

    /// The played learner who has the word says a sentence.
    fn speak(&self, scene: &mut Scene, now: u32) {
        let Some((since, clip, mut place, mut at)) = scene.clip else { return };
        let mut reader = Reader::after(&clip[place..], at);
        let mut writer = Writer::after(self.end(GUEST).at);
        while let Some(record) = reader.clone().next().filter(|record| since + record.at <= now + 200) {
            reader.next();
            writer.put(since + record.at, record.kind, record.body);
        }
        (place, at) = (place + reader.place, reader.at);
        if !writer.bytes.is_empty()
            && let Err(error) = self.write(GUEST, self.end(GUEST).long, &writer.bytes)
        {
            tracing::error!("a played learner lost the voice: {error:#}");
        }
        scene.clip = Some((since, clip, place, at));
        if place == clip.len() && now > since + at + 900 {
            scene.clip = None;
            let _ = self.play(scene, Event::Word { to: None });
        }
    }

    fn live(&self, scene: &mut Scene, now: u32, prepared: bool) {
        while let Some(cue) = scene.cues.pop_front() {
            if cue.at > now {
                scene.cues.push_front(cue);
                break;
            }
            match cue.what {
                What::Teacher(event) => drop(self.play(scene, event)),
                other => {
                    if let Some(crowd) = &mut scene.crowd {
                        crowd.hear(now, &other);
                    }
                }
            }
        }
        if let Some(mut crowd) = scene.crowd.take() {
            for event in crowd.step(now, &scene.room, !prepared) {
                let _ = self.play(scene, event);
            }
            scene.crowd = Some(crowd);
        }
        let away =
            |(count, since): &(u32, Option<Instant>)| *count == 0 && since.is_some_and(|at| at.elapsed() > GRACE);
        let gone: Vec<u32> = scene.lines.iter().filter(|(_, line)| away(line)).map(|(id, _)| *id).collect();
        for id in gone {
            scene.lines.remove(&id);
            let _ = self.play(scene, Event::Left { id });
        }
    }
}

// ---- all of them -------------------------------------------------------------------------------------------------------------------

/// A row of the timetable.
#[derive(Clone, Debug)]
pub struct Class {
    pub id: i64,
    pub course: i64,
    pub lesson: Option<i64>,
    pub title: String,
    pub starts: i64,
    pub minutes: i64,
    /// Milliseconds since 1970, like the end.
    pub began: Option<i64>,
    pub ended: Option<i64>,
    pub script: Option<String>,
    pub again: Option<i64>,
    pub most: i64,
    pub school: i64,
    pub slug: String,
    pub course_title: String,
    pub teacher: Option<u32>,
    pub teacher_name: Option<String>,
}

pub const CLASS: &str =
    "SELECT classes.id, classes.course, lesson, classes.title, starts, minutes, began, ended, script, again,
    most, courses.school, slug, courses.title, courses.teacher, people.name
    FROM classes JOIN courses ON courses.id = classes.course LEFT JOIN people ON people.id = courses.teacher";

pub fn class_row(row: &rusqlite::Row) -> rusqlite::Result<Class> {
    Ok(Class {
        id: row.get(0)?,
        course: row.get(1)?,
        lesson: row.get(2)?,
        title: row.get(3)?,
        starts: row.get(4)?,
        minutes: row.get(5)?,
        began: row.get(6)?,
        ended: row.get(7)?,
        script: row.get(8)?,
        again: row.get(9)?,
        most: row.get(10)?,
        school: row.get(11)?,
        slug: row.get(12)?,
        course_title: row.get(13)?,
        teacher: row.get(14)?,
        teacher_name: row.get(15)?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Planned,
    On,
    Over,
}

impl Class {
    pub fn find(db: &Connection, school: i64, id: i64) -> anyhow::Result<Option<Self>> {
        let sql = format!("{CLASS} WHERE classes.id = ?1 AND courses.school = ?2");
        Ok(db.prepare_cached(&sql)?.query_row(params![id, school], class_row).optional()?)
    }
    pub fn state(&self) -> State {
        match (self.began, self.ended) {
            (None, _) => State::Planned,
            (Some(_), Some(ended)) if ended <= millis() => State::Over,
            _ => State::On,
        }
    }
    /// How long it was, in seconds.
    pub fn long(&self) -> u32 {
        self.began.zip(self.ended).map_or(0, |(began, ended)| ((ended - began).max(0) / 1000) as u32)
    }
    /// The class whose recording this one repeats, or itself.
    pub fn original(&self) -> i64 {
        self.again.unwrap_or(self.id)
    }
}

pub struct Hub {
    dir: PathBuf,
    all: Mutex<HashMap<i64, Arc<Live>>>,
    /// For those who listen to recordings.
    purses: Mutex<HashMap<String, Purse>>,
}

impl Hub {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, all: Mutex::default(), purses: Mutex::default() }
    }

    /// Whether somebody can have played so many seconds of a recording since the last time.
    pub fn time_enough(&self, who: &str, seconds: u32) -> bool {
        let clock = millis() as f64 / 1000.0;
        let mut purses = lock(&self.purses);
        if purses.len() > 10_000 {
            purses.clear();
        }
        purses.entry(who.to_string()).or_insert_with(|| Purse::new(clock)).pay(clock, seconds)
    }

    fn dir(&self, class: i64) -> PathBuf {
        self.dir.join(class.to_string())
    }

    /// The class if it is on and somebody is in it.
    pub fn get(&self, class: i64) -> Option<Arc<Live>> {
        lock(&self.all).get(&class).cloned()
    }

    /// Opens the door of a class that is on.
    pub fn enter(&self, app: &Arc<App>, class: &Class) -> anyhow::Result<Arc<Live>> {
        let mut all = lock(&self.all);
        if let Some(live) = all.get(&class.id) {
            // Whoever asks for it is about to come in, so it is not put away now.
            *lock(&live.quiet) = Instant::now();
            return Ok(Arc::clone(live));
        }
        let live = Arc::new(self.open(app, class)?);
        all.insert(class.id, Arc::clone(&live));
        drop(all);
        let (app, live_too) = (Arc::clone(app), Arc::clone(&live));
        tokio::spawn(async move {
            let mut beat = tokio::time::interval(Duration::from_millis(100));
            let script = live_too.script.as_deref().and_then(|slug| app.content.script(slug));
            loop {
                beat.tick().await;
                live_too.tick(script);
                if live_too.idle() {
                    let mut all = lock(&app.hub.all);
                    // Somebody may have opened the door in this moment.
                    if live_too.idle() {
                        if all.get(&live_too.class).is_some_and(|live| Arc::ptr_eq(live, &live_too)) {
                            all.remove(&live_too.class);
                        }
                        return;
                    }
                }
            }
        });
        Ok(live)
    }

    fn open(&self, app: &App, class: &Class) -> anyhow::Result<Live> {
        let began = class.began.context("this class has not begun")?;
        let dir = self.dir(class.id);
        fs::create_dir_all(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
        let script = class.script.as_deref().and_then(|slug| app.content.script(slug));
        let now = (millis() - began).max(0) as u32;
        let lane = |n: usize| match script {
            Some(script) if n < PREPARED => {
                let end = End { long: script.until(n, now), at: now };
                anyhow::Ok(Lane { kept: Kept::Fixed(script.lanes[n]), end, paper: None, recent: VecDeque::new() })
            }
            _ => Lane::open(&dir.join(LANES[n])),
        };
        let lanes = [lane(0)?, lane(1)?, lane(2)?, lane(3)?];
        let ends = lanes.each_ref().map(|lane| AtomicUsize::new(lane.end.long));
        let log = Lane::open(&dir.join(ROOM))?;
        let learners = seed::crowd_of(&app.db(), &app.content, class.course)?;
        let voices = learners.iter().map(|(learner, voice)| (learner.id, *voice)).collect();
        let mut crowd = Crowd::new(class.id as u64, learners);
        let mut room = Room::read(log.bytes());
        let mut last = log.end.at;
        let mut paper = log.paper;
        let mut cues: VecDeque<Cue> = script.map(|script| script.cues.iter().cloned().collect()).unwrap_or_default();
        if last == 0 && script.is_some() {
            // Somebody opens the door of a class that has been going on for a while.
            let cues: Vec<Cue> = cues.iter().cloned().collect();
            let mut writer = Writer::default();
            for (at, event) in sabbura_core::crowd::past(&cues, &mut crowd, &mut room, now) {
                Room::write(&mut writer, at, &event);
                last = at;
            }
            if let Some(paper) = &mut paper {
                paper.add(&writer.bytes)?;
            }
        }
        cues.retain(|cue| cue.at > now.max(last));
        let scene = Scene {
            // Whoever was here before the server went down has the usual time to come back.
            lines: room
                .here
                .keys()
                .filter(|id| !crowd.knows(**id))
                .map(|id| (*id, (0, Some(Instant::now()))))
                .collect(),
            room,
            log: paper,
            last,
            crowd: Some(crowd),
            cues,
            next_step: 0,
            purses: HashMap::new(),
            voices,
            clip: None,
        };
        Ok(Live {
            class: class.id,
            course: class.course,
            began,
            script: class.script.clone(),
            original: class.original(),
            long: script.map(|script| script.long),
            lanes: lanes.map(RwLock::new),
            ends,
            pens: Mutex::default(),
            scene: Mutex::new(scene),
            bell: watch::Sender::new(0),
            news: watch::Sender::new(0),
            teachers: AtomicU32::new(0),
            lines: AtomicU32::new(0),
            quiet: Mutex::new(Instant::now()),
        })
    }

    /// The recording of a class, or what there is of it until now.
    pub fn lane(&self, app: &App, class: &Class, lane: usize) -> anyhow::Result<Bytes> {
        if let Some(script) = class.script.as_deref().and_then(|slug| app.content.script(slug))
            && lane < PREPARED
        {
            let until = class.began.map_or(0, |began| (millis() - began).max(0) as u32);
            return Ok(Bytes::from_static(&script.lanes[lane][..script.until(lane, until)]));
        }
        Ok(fs::read(self.dir(class.id).join(LANES[lane])).unwrap_or_default().into())
    }

    /// What the room did in a class that is over.
    pub fn room(&self, app: &App, class: &Class) -> anyhow::Result<Room> {
        if let Some(live) = self.get(class.id) {
            return Ok(lock(&live.scene).room.clone());
        }
        let file = fs::read(self.dir(class.id).join(ROOM)).unwrap_or_default();
        match class.script.as_deref().and_then(|slug| app.content.script(slug)) {
            // Nobody was there but the played learners, and they always do the same.
            Some(script) if file.is_empty() => {
                Ok(seed::play_back(script, class.id, seed::crowd_then(&app.db(), &app.content, class.id)?).0)
            }
            _ => Ok(Room::read(&file)),
        }
    }

    /// The bell rings, and the class is over.
    pub fn finish(&self, app: &Arc<App>, class: &Class) -> anyhow::Result<()> {
        let live = self.enter(app, class)?;
        let _ = live.act(Event::End);
        let most = lock(&live.scene).room.most as i64;
        let ended = live.began + i64::from(live.now());
        app.db().execute(
            "UPDATE classes SET ended = ?2, most = ?3 WHERE id = ?1 AND ended IS NULL",
            params![class.id, ended, most],
        )?;
        Ok(())
    }

    /// Ends what everybody has forgotten: a class whose teacher has been away for two hours.
    pub fn tidy(&self, app: &App) -> anyhow::Result<()> {
        let sql = format!("{CLASS} WHERE began IS NOT NULL AND ended IS NULL");
        let classes: Vec<Class> = app.db().prepare(&sql)?.query_map([], class_row)?.collect::<Result<_, _>>()?;
        for class in classes {
            let ends = [0, 1].map(|lane| match self.get(class.id) {
                Some(live) => live.end(lane).at,
                None => whole(&fs::read(self.dir(class.id).join(LANES[lane])).unwrap_or_default()).1,
            });
            let last = i64::from(ends[0].max(ends[1]));
            let began = class.began.unwrap_or(0);
            if millis() - (began + last) > 2 * 3_600_000 {
                tracing::info!("the class {} was left open and is closed now", class.id);
                if let Some(live) = self.get(class.id) {
                    let _ = live.act(Event::End);
                }
                let most = self.room(app, &class)?.most as i64;
                app.db().execute(
                    "UPDATE classes SET ended = ?2, most = ?3 WHERE id = ?1",
                    params![class.id, began + last + 1_000, most],
                )?;
            }
        }
        Ok(())
    }

    pub fn forget(&self, class: i64) {
        lock(&self.all).remove(&class);
        let dir = self.dir(class);
        if dir.exists()
            && let Err(error) = fs::remove_dir_all(&dir)
        {
            tracing::warn!("{} is still there: {error}", dir.display());
        }
    }
}

/// Writes down which seconds of a class somebody has heard.
pub fn heard(db: &Connection, person: u32, class: i64, from: u32, to: u32, live: bool, now: i64) -> anyhow::Result<()> {
    let sql = "SELECT seconds FROM heard WHERE person = ?1 AND class = ?2";
    let old: Option<Vec<u8>> =
        db.prepare_cached(sql)?.query_row(params![person, class], |row| row.get(0)).optional()?;
    let mut heard = Heard(old.unwrap_or_default());
    let before = heard.count();
    heard.add(from..to);
    let live = if live { i64::from(heard.count() - before) } else { 0 };
    db.prepare_cached(
        "INSERT INTO heard VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO UPDATE SET seconds = ?3, live = live + ?4, at = ?5",
    )?
    .execute(params![person, class, heard.0, live, now])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn half_a_piece_on_a_full_disk_does_not_spoil_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board");
        let mut paper = Lane::open(&path).unwrap().paper.unwrap();
        paper.add(b"first").unwrap();
        // Into a file that is only open for reading nothing can be written, and two bytes got there before the disk was full.
        let good = std::mem::replace(&mut paper.file, File::open(&path).unwrap());
        assert!(paper.add(b"second").is_err());
        fs::write(&path, b"firstse").unwrap();
        paper.file = good;
        paper.add(b"second").unwrap();
        paper.add(b"third").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"firstsecondthird");
    }
}
