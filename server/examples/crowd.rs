//! A full class on one computer. The teacher writes and speaks without a pause, a thousand learners listen and vote, two
//! hundred more come in twenty minutes late, and another two hundred lose their line again and again. At the end somebody
//! forges certificates. The server is a process of its own, and everybody has a real line to it.
//!
//!   cargo run --release -p sabbura-server --example crowd [learners] [seconds]
//!
//! Every line is an open file, and a shell on Linux or macOS allows too few of them: there `ulimit -n 4096` comes first.
#![allow(clippy::unwrap_used)]

use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use rand::RngExt;
use rusqlite::params;
use sabbura_core::{
    certificate::{Certificate, new_number},
    lane::{Reader, Record, Writer},
};
use sabbura_server::{
    Config,
    app::{App, OURS, millis, seconds},
    content::Content,
    people::{self, New, Site},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, interval, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

/// The teacher has been at the board for so long when the first learner opens the door.
const SO_FAR: u32 = 20 * 60_000;
/// An app sends what the teacher has said and written twenty-five times a second.
const BEAT: u32 = 40;
/// Enough for the longest run.
const REST: u32 = 10 * 60_000;
/// Everybody has so many seconds to vote.
const THINK: u64 = 5;

/// The parts of a run.
const QUIET: usize = 1;
const LATE: usize = 2;
const BREAKS: usize = 3;
const PARTS: usize = 5;

// ---- what is said and written --------------------------------------------------------------------------------------------

/// What the teacher adds to a lane from one beat to the next.
struct Piece {
    beat: u32,
    to: usize,
    /// When it went out, in microseconds.
    sent: AtomicU64,
}

/// Every word of the class is known before it begins. So nobody has to keep what comes in: each learner compares it with
/// what was written, and looks up when that was.
struct Class {
    at: SocketAddr,
    id: i64,
    lanes: [Vec<u8>; 2],
    /// The first one is everything so far.
    pieces: [Vec<Piece>; 2],
    clock: Instant,
    part: AtomicUsize,
}

fn lane<'a>(records: impl Iterator<Item = (u32, Record<'a>)>) -> (Vec<u8>, Vec<Piece>) {
    let mut writer = Writer::default();
    let mut pieces: Vec<Piece> = Vec::new();
    for (at, record) in records.take_while(|(at, _)| *at < SO_FAR + REST) {
        writer.put(at, record.kind, record.body);
        let (beat, to) = (at.saturating_sub(SO_FAR).div_ceil(BEAT), writer.bytes.len());
        match pieces.last_mut().filter(|piece| piece.beat == beat) {
            Some(piece) => piece.to = to,
            None => pieces.push(Piece { beat, to, sent: AtomicU64::new(0) }),
        }
    }
    (writer.bytes, pieces)
}

impl Class {
    /// The class about the moon, over and over. As soon as the learners are there, the chalk does not rest any more.
    fn new(at: SocketAddr, id: i64) -> Self {
        let content = Content::read().unwrap();
        let moon = content.script("moon").unwrap();
        let [board, voice] = [0, 1].map(|lane| Reader::new(moon.lanes[lane]).collect::<Vec<Record>>());
        fn again<'a>(records: &'a [Record<'a>], long: u32) -> impl Iterator<Item = (u32, Record<'a>)> {
            (0..).flat_map(move |n| records.iter().map(move |record| (n * long + record.at, *record)))
        }
        let chalk = (1..).zip(board.iter().cycle()).map(|(n, record)| (SO_FAR + n * BEAT, *record));
        let so_far = again(&board, moon.long).take_while(|(at, _)| *at <= SO_FAR);
        let ((board, chalk), (voice, words)) = (lane(so_far.chain(chalk)), lane(again(&voice, moon.long)));
        Self { at, id, lanes: [board, voice], pieces: [chalk, words], clock: Instant::now(), part: AtomicUsize::new(0) }
    }

    fn micros(&self) -> u64 {
        self.clock.elapsed().as_micros() as u64
    }

    /// Opens a line for somebody who has the lanes up to these places.
    async fn line(&self, site: &str, number: usize, from: [usize; 2]) -> Result<Socket, Error> {
        let mut ask = format!("ws://{}/api/{site}/classes/{}/live", self.at, self.id).into_client_request()?;
        ask.headers_mut().insert("cookie", format!("sabbura-{site}={}", token(number)).parse().unwrap());
        let config = WebSocketConfig::default().read_buffer_size(16 * 1024);
        let (mut socket, _) = connect_async_with_config(ask, Some(config), true).await?;
        let first = json!({ "from": [from[0], from[1], 0, 0], "app": "crowd" });
        socket.send(Message::text(first.to_string())).await?;
        Ok(socket)
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Both processes know the cookie of everybody. The teacher is number 0.
fn token(number: usize) -> String {
    format!("crowd-{number}")
}

#[derive(Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
enum Said {
    Hello {
        ends: [usize; 4],
    },
    Room {
        view: View,
    },
    Ack {
        lane: usize,
        long: usize,
    },
    #[serde(other)]
    Else,
}
#[derive(Clone, Default, Deserialize)]
struct View {
    here: usize,
    vote: Option<Vote>,
}
#[derive(Clone, Deserialize)]
struct Vote {
    stage: String,
    count: usize,
    tallies: Vec<Vec<usize>>,
}

// ---- the server ----------------------------------------------------------------------------------------------------------

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Server {
    /// Starts this program once more, as a school with one class that is full.
    fn start(state: &Path, learners: usize) -> (Self, SocketAddr, i64) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg("serve").arg(state).arg(learners.to_string()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let out = child.stdout.take().unwrap();
        let server = Self(child);
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).unwrap();
        let (at, class) = line.trim().split_once(' ').unwrap();
        (server, at.parse().unwrap(), class.parse().unwrap())
    }

    /// Kilobytes of memory, and milliseconds of a processor.
    fn uses(&self) -> Option<(u64, u64)> {
        let id = self.0.id();
        let out = if cfg!(windows) {
            let sum = "[int64]($p.WorkingSet64 / 1KB), [int64]$p.TotalProcessorTime.TotalMilliseconds";
            let ask = format!("$p = Get-Process -Id {id}; {sum}");
            Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output()
        } else {
            Command::new("ps").args(["-o", "rss=,cputimes=", "-p", &id.to_string()]).output()
        };
        let text = String::from_utf8(out.ok()?.stdout).ok()?;
        let mut numbers = text.split_whitespace().map_while(|number| number.parse::<u64>().ok());
        let (memory, time) = (numbers.next()?, numbers.next()?);
        Some((memory, if cfg!(windows) { time } else { time * 1000 }))
    }
}

async fn serve(state: &Path, learners: usize) {
    let app = App::new(Config { state: state.to_owned(), empty: true, ..Config::default() }).unwrap();
    let class: i64 = {
        let db = app.db();
        let all = db.unchecked_transaction().unwrap();
        let course: i64 = all.query_row("SELECT min(id) FROM courses", [], |row| row.get(0)).unwrap();
        for number in 0..=learners {
            let (site, sql) = match number {
                0 => (Site::Teach, "UPDATE courses SET teacher = ?1 WHERE id = ?2"),
                _ => (Site::Learn, "INSERT INTO enrolled VALUES (?1, ?2, 0)"),
            };
            let (login, name, sign) = (format!("no{number}"), format!("Number {number}"), "kite");
            let new =
                New { school: OURS, site, login: &login, name: &name, sign, hash: None, fresh: false, played: false };
            let id = people::add(&all, &new, seconds(), seconds()).unwrap().unwrap();
            people::come_in(&all, id, &people::mark(&token(number)), seconds()).unwrap();
            all.execute(sql, params![id, course]).unwrap();
        }
        let sql = "INSERT INTO classes (course, title, starts, minutes, began)
                   VALUES (?1, 'A full class', ?2, 45, ?3) RETURNING id";
        let began = millis() - i64::from(SO_FAR);
        let class = all.query_row(sql, params![course, began / 1000, began], |row| row.get(0)).unwrap();
        all.commit().unwrap();
        class
    };
    let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
    println!("{} {class}", door.local_addr().unwrap());
    sabbura_server::serve(door, app, std::future::pending()).await.unwrap();
}

// ---- the teacher ---------------------------------------------------------------------------------------------------------

struct Teacher {
    class: Arc<Class>,
    line: Socket,
    /// What has gone out of both lanes, and what the server has for certain.
    places: [usize; 2],
    sure: [usize; 2],
    room: watch::Sender<Option<View>>,
}

impl Teacher {
    async fn send(&mut self, lane: usize, to: usize) {
        let from = self.places[lane];
        let message = [&[lane as u8], &(from as u32).to_be_bytes()[..], &self.class.lanes[lane][from..to]].concat();
        self.line.send(Message::binary(message)).await.unwrap();
        self.places[lane] = to;
    }

    /// False when the server has hung up.
    async fn hear(&mut self) -> bool {
        match self.line.next().await.unwrap().unwrap() {
            Message::Text(text) => match serde_json::from_str(&text).unwrap() {
                Said::Ack { lane, long } => self.sure[lane] = long,
                Said::Room { view } => drop(self.room.send(Some(view))),
                _ => {}
            },
            Message::Close(_) => return false,
            _ => {}
        }
        true
    }

    async fn settled(&mut self) {
        while self.sure != self.places {
            assert!(self.hear().await, "the server has hung up");
        }
    }

    /// Writes and speaks until the class has to end. The answer is how long the lanes are then.
    async fn teach(mut self, mut orders: mpsc::UnboundedReceiver<Value>) -> [usize; 2] {
        let class = Arc::clone(&self.class);
        // Everything so far, in pieces that the server takes at once.
        for lane in [0, 1] {
            let end = class.pieces[lane][0].to;
            let mut reader = Reader::new(&class.lanes[lane][..end]);
            while reader.next().is_some() {
                if reader.place - self.places[lane] > 500_000 || reader.place == end {
                    self.send(lane, reader.place).await;
                }
            }
        }
        self.settled().await;
        let (mut beat, mut n, mut next) = (interval(Duration::from_millis(BEAT.into())), 0, [1; 2]);
        loop {
            tokio::select! {
                _ = beat.tick() => {
                    n += 1;
                    for lane in [0, 1] {
                        let piece = &class.pieces[lane][next[lane]];
                        if piece.beat <= n {
                            piece.sent.store(class.micros(), Relaxed);
                            self.send(lane, piece.to).await;
                            next[lane] += 1;
                        }
                    }
                }
                order = orders.recv() => {
                    let order = order.unwrap();
                    if order == "end" {
                        self.settled().await;
                    }
                    self.line.send(Message::text(order.to_string())).await.unwrap();
                    if order == "end" {
                        while self.hear().await {}
                        return self.places;
                    }
                }
                there = self.hear() => assert!(there, "the server has hung up"),
            }
        }
    }
}

// ---- the learners --------------------------------------------------------------------------------------------------------

struct Learner {
    class: Arc<Class>,
    number: usize,
    places: [usize; 2],
    /// The next piece of each lane that the teacher will send, or has sent.
    next: [usize; 2],
    /// Since when this line has been open.
    open: u64,
    vote: Option<Instant>,
    voted: bool,
    /// When the line breaks the next time.
    breaks: Option<Instant>,
    /// How often it broke, and how often the server has hung up for no reason.
    broken: usize,
    dropped: usize,
    /// How long it took until everything was there that had been said before.
    ready: Option<Duration>,
    /// Microseconds from the teacher's device to this one, in every part of the run.
    delays: [Vec<u32>; PARTS],
    bytes: [usize; PARTS],
}

impl Learner {
    /// Somebody who has been there from the beginning.
    fn new(class: &Arc<Class>, number: usize) -> Self {
        let places = [0, 1].map(|lane| class.pieces[lane][0].to);
        Self { places, next: [1; 2], ..Self::late(class, number) }
    }

    /// Somebody who has not heard a word yet.
    fn late(class: &Arc<Class>, number: usize) -> Self {
        Self {
            class: Arc::clone(class),
            number,
            places: [0; 2],
            next: [0; 2],
            open: 0,
            vote: None,
            voted: false,
            breaks: None,
            broken: 0,
            dropped: 0,
            ready: None,
            delays: Default::default(),
            bytes: Default::default(),
        }
    }

    /// Somebody in a train, with a line that does not last.
    fn moving(class: &Arc<Class>, number: usize) -> Self {
        Self { breaks: Some(Instant::now()), ..Self::late(class, number) }
    }

    fn take(&mut self, message: &[u8]) {
        let now = self.class.micros();
        let (lane, bytes) = (usize::from(message[0]), &message[5..]);
        let place = u32::from_be_bytes([message[1], message[2], message[3], message[4]]) as usize;
        let to = place + bytes.len();
        assert_eq!(place, self.places[lane], "number {} has a gap, or something twice", self.number);
        assert!(self.class.lanes[lane][place..to] == *bytes, "number {} hears another class", self.number);
        self.places[lane] = to;
        let part = self.class.part.load(Relaxed);
        while let Some(piece) = self.class.pieces[lane].get(self.next[lane]).filter(|piece| piece.to <= to) {
            let sent = piece.sent.load(Relaxed);
            // What was said before the line was open could not come any sooner.
            if sent > self.open {
                self.delays[part].push((now - sent) as u32);
            }
            self.next[lane] += 1;
        }
    }

    /// What this learner thinks. The first answer is the right one.
    fn pick(number: usize) -> usize {
        [0, 1, 0, 2, 0][number % 5]
    }

    /// Stays until the class is over, and opens the line again whenever it breaks.
    async fn stay(mut self) -> Self {
        let came = Instant::now();
        let mut goal = None;
        'line: loop {
            let Ok(mut line) = self.class.line("learn", self.number, self.places).await else {
                self.dropped += 1;
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            self.open = self.class.micros();
            if let Some(breaks) = &mut self.breaks {
                *breaks = Instant::now() + Duration::from_millis(rand::rng().random_range(50..1_500));
            }
            loop {
                let message = tokio::select! {
                    message = line.next() => message,
                    () = sleep_until(self.breaks.unwrap_or(came)), if self.breaks.is_some() => {
                        if self.class.part.load(Relaxed) == BREAKS {
                            self.broken += 1;
                            continue 'line;
                        }
                        self.breaks = None;
                        continue;
                    }
                    () = sleep_until(self.vote.unwrap_or(came)), if self.vote.is_some() => {
                        self.vote = None;
                        let pick = json!({ "pick": Self::pick(self.number) });
                        let _ = line.send(Message::text(pick.to_string())).await;
                        continue;
                    }
                };
                let part = self.class.part.load(Relaxed);
                match message {
                    Some(Ok(message)) => {
                        // With the head that every message has on the line.
                        self.bytes[part] += message.len() + if message.len() < 126 { 2 } else { 4 };
                        match message {
                            Message::Binary(bytes) => self.take(&bytes),
                            Message::Text(text) => match serde_json::from_str(&text).unwrap() {
                                Said::Hello { ends } => goal = goal.or(Some(ends)),
                                Said::Room { view: View { vote: Some(vote), .. } }
                                    if vote.stage == "first" && !self.voted =>
                                {
                                    let wait = rand::rng().random_range(0..THINK * 1000);
                                    self.vote = Some(Instant::now() + Duration::from_millis(wait));
                                    self.voted = true;
                                }
                                _ => {}
                            },
                            Message::Close(Some(frame)) if u16::from(frame.code) == 4000 => return self,
                            _ => {}
                        }
                    }
                    _ => {
                        self.dropped += 1;
                        continue 'line;
                    }
                }
                if self.ready.is_none()
                    && goal.is_some_and(|ends| self.places[0] >= ends[0] && self.places[1] >= ends[1])
                {
                    self.ready = Some(came.elapsed());
                }
            }
        }
    }
}

// ---- the certificates ----------------------------------------------------------------------------------------------------

/// Tries to get a certificate that the school has not given. Says how often that worked, and how long it takes to look at
/// a real one.
fn forge(tries: usize) -> (usize, Duration) {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (ours, theirs) = (SigningKey::from_bytes(&[7; 32]), SigningKey::from_bytes(&[8; 32]));
    let paper = |name: &str, score, key: &SigningKey| {
        let (school, course) = ("Sabbura Evening School".into(), "The moon and the sky".into());
        let paper =
            Certificate { number: new_number(5), school, name: name.into(), course, day: 20_817, score, minutes: 214 };
        paper.sign(key).into_bytes()
    };
    let check = |code: &[u8]| Certificate::check(std::str::from_utf8(code).unwrap(), &ours.verifying_key()).is_some();
    let real = [paper("Noor Rahman", 71, &ours), paper("Omar Haddad", 98, &ours)];
    let mut rng = rand::rng();
    let (mut tried, mut passed) = (0, 0);
    while tried < tries {
        let mut code = real[0].clone();
        let at = rng.random_range(0..code.len());
        match tried % 4 {
            0 => code[at] = LETTERS[rng.random_range(0..LETTERS.len())],
            // The beginning of one and the end of another.
            1 => code[at..].copy_from_slice(&real[1][at..]),
            // A better score, and a signature from another hand.
            2 => code = paper("Noor Rahman", 72 + (tried % 28) as u8, &theirs),
            _ => code.truncate(at),
        }
        if !real.contains(&code) {
            tried += 1;
            passed += usize::from(check(&code));
        }
    }
    let begin = Instant::now();
    assert!((0..2_000).all(|n| check(&real[n % 2])));
    (passed, begin.elapsed() / 2_000)
}

// ---- the evening ---------------------------------------------------------------------------------------------------------

/// 1234567 as 1,234,567.
fn count(number: usize) -> String {
    let digits = number.to_string();
    let groups: Vec<&str> =
        digits.as_bytes().rchunks(3).rev().map(|three| std::str::from_utf8(three).unwrap()).collect();
    groups.join(",")
}

fn sort<T: Ord + Copy>(all: impl Iterator<Item = T>) -> Vec<T> {
    let mut all: Vec<T> = all.collect();
    all.sort_unstable();
    all
}
/// The value that so large a part of them does not exceed.
fn within<T: Copy>(sorted: &[T], part: f64) -> T {
    sorted[((sorted.len() - 1) as f64 * part).round() as usize]
}

#[tokio::main]
async fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if let [serve_it, state, learners] = &words[..]
        && serve_it == "serve"
    {
        return serve(Path::new(state), learners.parse().unwrap()).await;
    }
    let number = |n: usize, usual: usize| words.get(n).map_or(usual, |word| word.parse().unwrap());
    let run = evening(number(0, 1_000), number(1, 25));
    timeout(Duration::from_secs(300), run).await.unwrap();
}

async fn evening(learners: usize, long: usize) {
    let more = (learners / 5).max(1);
    println!("{} learners, and one computer. This takes about a minute.\n", count(learners));
    let state = tempfile::tempdir().unwrap();
    let (server, at, id) = Server::start(state.path(), learners + 2 * more);
    let class = Arc::new(Class::new(at, id));
    let part = |part: usize| class.part.store(part, Relaxed);
    let ((order, orders), (view, mut room)) = (mpsc::unbounded_channel(), watch::channel(None));
    let line = class.line("teach", 0, [0; 2]).await.unwrap();
    let teacher = Teacher { class: Arc::clone(&class), line, places: [0; 2], sure: [0; 2], room: view };
    let teacher = tokio::spawn(teacher.teach(orders));

    // They come in one after another, but quickly.
    let mut all = JoinSet::new();
    room.changed().await.unwrap();
    while class.pieces[0][1].sent.load(Relaxed) == 0 {
        sleep(Duration::from_millis(10)).await;
    }
    for number in 1..=learners {
        all.spawn(Learner::new(&class, number).stay());
        if number % 10 == 0 {
            sleep(Duration::from_millis(15)).await;
        }
    }
    let here = |many: usize| move |view: &Option<View>| view.as_ref().is_some_and(|view| view.here == many);
    room.wait_for(here(learners)).await.unwrap();

    let before = server.uses();
    let begin = Instant::now();
    part(QUIET);
    sleep(Duration::from_secs(2)).await;
    let options = ["Behind us", "Next to the moon", "Behind the moon"];
    let question = "The moon is full. Where is the sun?";
    order.send(json!({ "vote": { "text": question, "options": options, "right": 0 } })).unwrap();
    let asked = Instant::now();
    let votes = |view: &Option<View>| view.as_ref().and_then(|view| view.vote.as_ref()).map_or(0, |vote| vote.count);
    room.wait_for(|view| votes(view) == learners).await.unwrap();
    let voted = asked.elapsed();
    let tally = room.borrow().as_ref().unwrap().vote.as_ref().unwrap().tallies[0].clone();
    order.send(json!("shut")).unwrap();
    sleep_until(begin + Duration::from_secs(long as u64)).await;
    part(0);
    let quiet = begin.elapsed();
    let after = server.uses();

    part(LATE);
    for number in 1..=more {
        all.spawn(Learner::late(&class, learners + number).stay());
        sleep(Duration::from_micros(1_000_000 / more as u64)).await;
    }
    room.wait_for(here(learners + more)).await.unwrap();
    sleep(Duration::from_secs(3)).await;

    part(BREAKS);
    for number in 1..=more {
        all.spawn(Learner::moving(&class, learners + more + number).stay());
    }
    sleep(Duration::from_secs(8)).await;
    part(PARTS - 1);
    sleep(Duration::from_secs(1)).await;
    order.send(json!("end")).unwrap();

    let ends = teacher.await.unwrap();
    let all = all.join_all().await;
    for learner in &all {
        assert_eq!(learner.places, ends, "number {} has not heard everything", learner.number);
    }
    for (lane, name) in ["board", "voice"].into_iter().enumerate() {
        let file = file(&class, name).await;
        assert!(file == class.lanes[lane][..ends[lane]], "the {name} of the server is another one");
    }
    let right = |option| (1..=learners).filter(|number| Learner::pick(*number) == option).count();
    assert_eq!(tally, [right(0), right(1), right(2)]);
    let (passed, check) = forge(10_000);

    println!("From the teacher's device to the learners' devices, in milliseconds");
    println!("{:44}{:>8}{:>8}{:>8}{:>8}{:>13}", "", "half", "95 %", "99 %", "all", "pieces");
    let names = [
        format!("in {long} seconds with {} learners", count(learners)),
        format!("while {} more come in late", count(more)),
        format!("while {} lines keep breaking", count(more)),
    ];
    for (name, part) in names.iter().zip([QUIET, LATE, BREAKS]) {
        let delays = sort(all.iter().flat_map(|learner| learner.delays[part].iter().copied()));
        let at = |part| f64::from(within(&delays, part)) / 1000.0;
        let pieces = count(delays.len());
        println!("  {name:42}{:8.1}{:8.1}{:8.1}{:8.1}{pieces:>13}", at(0.5), at(0.95), at(0.99), at(1.0));
    }
    let first = |learner: &&Learner| learner.number <= learners;
    let bytes: usize = all.iter().filter(first).map(|learner| learner.bytes[QUIET]).sum();
    let minutes = quiet.as_secs_f64() / 60.0;
    println!(
        "\nA learner hears and sees all of it with {:.0} KB a minute.",
        bytes as f64 / 1000.0 / learners as f64 / minutes
    );
    println!(
        "{} votes within {:.1} seconds of the question, and not one is missing.",
        count(learners),
        voted.as_secs_f64()
    );
    let late = |learner: &&Learner| (learners + 1..=learners + more).contains(&learner.number);
    let ready = sort(all.iter().filter(late).map(|learner| learner.ready.unwrap()));
    let [half, last] = [0.5, 1.0].map(|part| within(&ready, part).as_secs_f64());
    let size = (class.pieces[0][0].to + class.pieces[1][0].to) as f64 / 1e6;
    println!(
        "{} come 20 minutes late. Each of them has these minutes ({size:.1} MB) after {half:.2} seconds, the last one after {last:.2}.",
        count(more)
    );
    let broken: usize = all.iter().map(|learner| learner.broken).sum();
    let dropped: usize = all.iter().map(|learner| learner.dropped).sum();
    println!("{} lines broke {} times. The server hung up on {dropped} others.", count(more), count(broken));
    println!(
        "In the end {} learners, the teacher and the server have the same {} bytes.",
        count(all.len()),
        count(ends[0] + ends[1])
    );
    if let (Some((_, before)), Some((memory, after))) = (before, after) {
        let cores = (after - before) as f64 / quiet.as_millis() as f64;
        println!("The server took {} MB of memory and {cores:.1} processor cores.", memory / 1024);
    }
    println!(
        "{} forged certificates, and {passed} were taken for real. One check takes {} µs.",
        count(10_000),
        check.as_micros()
    );
}

/// A lane as the server gives it out when the class is over.
async fn file(class: &Class, lane: &str) -> Vec<u8> {
    let mut line = TcpStream::connect(class.at).await.unwrap();
    let path = format!("/api/learn/classes/{}/lane/{lane}", class.id);
    let head = format!(
        "GET {path} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\ncookie: sabbura-learn={}\r\n\r\n",
        class.at,
        token(1)
    );
    line.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    line.read_to_end(&mut answer).await.unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200"), "no file with the {lane}");
    let end = answer.windows(4).position(|four| four == b"\r\n\r\n").unwrap();
    answer.split_off(end + 4)
}
