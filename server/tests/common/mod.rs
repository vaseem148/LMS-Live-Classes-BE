//! The server as a browser meets it: a real port, real lines, and a cookie for each of the three websites.
#![allow(dead_code)]

use std::{
    collections::HashMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, params};
use sabbura_core::lane::{Reader, Record, Writer, whole};
use sabbura_server::{
    Config, PASSWORD,
    app::{App, OURS, Shared, seconds},
    people::{self, New, Site},
    serve,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};

pub const BOARD: usize = 0;
pub const VOICE: usize = 1;
pub const GUEST: usize = 2;
pub const PICTURES: usize = 3;

/// A folder that is gone after the test, and in "target" if it is not.
pub fn folder() -> TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// ---- the school ----------------------------------------------------------------------------------------------------------

pub struct House {
    pub app: Shared,
    pub at: SocketAddr,
    pub state: Option<TempDir>,
}

impl House {
    pub async fn with(change: impl FnOnce(&mut Config)) -> Self {
        Self::again(folder(), change).await
    }

    /// A house on ground where another one has stood.
    pub async fn again(state: TempDir, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config { state: state.path().to_owned(), ..Config::default() };
        change(&mut config);
        let app = App::new(config).unwrap();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = door.local_addr().unwrap();
        tokio::spawn(serve(door, app.clone(), std::future::pending()));
        Self { app, at, state: Some(state) }
    }

    /// Nobody opens the door any more, and what is left is the ground.
    pub fn leave(mut self) -> TempDir {
        self.state.take().unwrap()
    }

    /// The school as everybody gets it, with learners who have been there for a while.
    pub async fn open() -> Self {
        Self::with(|_| {}).await
    }

    /// Only the office and the courses.
    pub async fn empty() -> Self {
        Self::with(|config| config.empty = true).await
    }

    pub fn browser(&self) -> Browser {
        Browser { at: self.at, cookies: HashMap::new() }
    }

    /// A browser that has come in with the password that everybody knows.
    pub async fn signed_in(&self, site: &str, login: &str) -> Browser {
        let mut browser = self.browser();
        browser.enter(site, login, PASSWORD).await;
        browser
    }

    /// The number of a course of this school.
    pub fn course(&self, slug: &str) -> i64 {
        self.one("SELECT id FROM courses WHERE school = ?1 AND slug = ?2", params![OURS, slug])
    }

    /// Somebody who has been signed in since yesterday. Teachers get the courses, and learners are put into them.
    pub fn somebody(&self, site: &str, name: &str, courses: &[i64]) -> Browser {
        let db = self.app.db();
        let site = Site::read(site).unwrap();
        let login = people::id_from(name, |id| people::at(&db, OURS, site, id).unwrap().is_some());
        let new =
            New { school: OURS, site, login: &login, name, sign: "kite", hash: None, fresh: false, played: false };
        let id = people::add(&db, &new, seconds(), seconds()).unwrap().unwrap();
        for course in courses {
            let sql = match site {
                Site::Teach => "UPDATE courses SET teacher = ?1 WHERE id = ?2",
                _ => "INSERT INTO enrolled VALUES (?1, ?2, 0)",
            };
            assert_eq!(db.execute(sql, params![id, course]).unwrap(), 1);
        }
        let token = people::secret(43);
        people::come_in(&db, id, &people::mark(&token), seconds()).unwrap();
        let cookies = HashMap::from([(site.name().to_string(), token)]);
        Browser { at: self.at, cookies }
    }

    /// Changes something behind the back of the server, for example what time it was.
    pub fn sql(&self, sql: &str, values: impl rusqlite::Params) -> usize {
        self.app.db().execute(sql, values).unwrap()
    }
    /// Looks up one thing.
    pub fn one<T: rusqlite::types::FromSql>(&self, sql: &str, values: impl rusqlite::Params) -> T {
        self.app.db().query_row(sql, values, |row| row.get(0)).unwrap()
    }
}

impl Drop for House {
    fn drop(&mut self) {
        // Windows does not delete a file that is still open.
        if let Ok(nowhere) = Connection::open_in_memory() {
            *self.app.db() = nowhere;
        }
    }
}

// ---- letters -------------------------------------------------------------------------------------------------------------

pub struct Reply {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn header(&self, name: &str) -> &str {
        self.head.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": ")).unwrap_or("")
    }
}

/// Written by hand, so that nothing between the test and the server is polite.
pub async fn letter(at: SocketAddr, line: &str, head: &[(&str, &str)], body: &[u8]) -> Reply {
    let mut text = format!("{line} HTTP/1.1\r\nhost: {at}\r\nconnection: close\r\ncontent-length: {}\r\n", body.len());
    for (name, value) in head {
        text += &format!("{name}: {value}\r\n");
    }
    let mut out = TcpStream::connect(at).await.unwrap();
    out.write_all((text + "\r\n").as_bytes()).await.unwrap();
    out.write_all(body).await.unwrap();
    let mut all = Vec::new();
    out.read_to_end(&mut all).await.unwrap();
    let end = all.windows(4).position(|four| four == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(all[..end].to_vec()).unwrap();
    Reply { status: head[9..12].parse().unwrap(), body: all.split_off(end + 4), head }
}

/// One browser. It has a cookie for each of the three websites, and shows it nowhere else.
#[derive(Clone)]
pub struct Browser {
    pub at: SocketAddr,
    pub cookies: HashMap<String, String>,
}

impl Browser {
    /// What is sent along to this website.
    pub fn cookie(&self, site: &str) -> String {
        self.cookies.get(site).map_or_else(String::new, |token| format!("sabbura-{site}={token}"))
    }

    pub async fn ask(&mut self, line: &str, body: &Value) -> Reply {
        let (method, path) = line.split_once(' ').unwrap();
        let site = path.split('/').next().unwrap();
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let head = [("content-type", "application/json"), ("cookie", &self.cookie(site))];
        let reply = letter(self.at, &format!("{method} /api/{path}"), &head, body.as_bytes()).await;
        if let Some(token) = reply.header("set-cookie").strip_prefix(&format!("sabbura-{site}=")) {
            let mut parts = token.split("; ");
            match parts.next().unwrap() {
                "" => self.cookies.remove(site),
                token => self.cookies.insert(site.to_string(), token.to_string()),
            };
            let parts: Vec<&str> = parts.collect();
            for part in [&format!("Path=/api/{site}"), "HttpOnly", "SameSite=Strict"] {
                assert!(parts.contains(&part), "{}", reply.header("set-cookie"));
            }
        }
        reply
    }

    pub async fn yes(&mut self, line: &str, body: Value) -> Value {
        let reply = self.ask(line, &body).await;
        assert_eq!(reply.status, 200, "{line} {body}: {}", reply.json());
        reply.json()
    }

    /// The number and the sentence with which something is refused.
    pub async fn no(&mut self, line: &str, body: Value) -> (u16, String) {
        let reply = self.ask(line, &body).await;
        assert!(reply.status >= 400, "{line} {body}: {}", reply.json());
        (reply.status, reply.json()["text"].as_str().unwrap_or_default().to_string())
    }

    pub async fn get(&mut self, path: &str) -> Value {
        self.yes(&format!("GET {path}"), Value::Null).await
    }

    /// A whole file, for example a lane of a class that is over.
    pub async fn file(&mut self, path: &str) -> Vec<u8> {
        let reply = self.ask(&format!("GET {path}"), &Value::Null).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.json());
        reply.body
    }

    pub async fn enter(&mut self, site: &str, login: &str, password: &str) -> Value {
        self.yes(&format!("POST {site}/enter"), json!({ "login": login, "password": password })).await
    }

    /// Goes into a class, with an app that has not seen anything of it yet.
    pub async fn line(&self, site: &str, class: i64, app: &str) -> Line {
        self.try_line(site, class, app).await.unwrap()
    }
    pub async fn try_line(&self, site: &str, class: i64, app: &str) -> Result<Line, u16> {
        let path = format!("{site}/classes/{class}");
        Line::open(self.at, &path, &self.cookie(site), app, Default::default()).await
    }

    /// A teacher begins a class, and stands at the board.
    pub async fn begin(&mut self, course: i64, title: &str) -> (i64, Line) {
        let new = json!({ "course": course, "title": title, "minutes": 45 });
        let class = self.yes("POST teach/classes", new).await["id"].as_i64().unwrap();
        self.yes(&format!("POST teach/classes/{class}/begin"), Value::Null).await;
        (class, self.line("teach", class, "laptop").await)
    }
}

// ---- lines ---------------------------------------------------------------------------------------------------------------

/// One window with a class in it. It keeps what it has heard, as the website does.
pub struct Line {
    pub socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// What is here of every lane, with what was written here.
    pub lanes: [Vec<u8>; 4],
    /// So much of it the server has for certain.
    pub sure: [usize; 4],
    pub ends: Vec<usize>,
    pub pens: Vec<u64>,
    pub me: Value,
    pub view: Value,
    pub teacher: bool,
    pub acks: Vec<Value>,
    pub refused: Vec<String>,
    /// How many pieces have come in, and the number with which the server has hung up.
    pub pieces: usize,
    pub closed: Option<u16>,
    clock: (u32, Instant),
    way: (SocketAddr, String, String, String),
}

impl Line {
    pub async fn open(at: SocketAddr, path: &str, cookie: &str, app: &str, lanes: [Vec<u8>; 4]) -> Result<Self, u16> {
        let mut ask = format!("ws://{at}/api/{path}/live").into_client_request().unwrap();
        if !cookie.is_empty() {
            ask.headers_mut().insert("cookie", cookie.parse().unwrap());
        }
        let socket = match connect_async(ask).await {
            Ok((socket, _)) => socket,
            Err(Error::Http(answer)) => return Err(answer.status().as_u16()),
            Err(error) => panic!("{error}"),
        };
        let sure = lanes.each_ref().map(Vec::len);
        let mut line = Self {
            socket,
            lanes,
            sure,
            ends: Vec::new(),
            pens: Vec::new(),
            me: Value::Null,
            view: Value::Null,
            teacher: false,
            acks: Vec::new(),
            refused: Vec::new(),
            pieces: 0,
            closed: None,
            clock: (0, Instant::now()),
            way: (at, path.into(), cookie.into(), app.into()),
        };
        line.say(json!({ "from": sure, "app": app })).await;
        line.until("a greeting", |line| !line.ends.is_empty()).await;
        Ok(line)
    }

    /// The line breaks in the middle of a word, and the app opens another one. What was written here and has not reached
    /// the server is sent again.
    pub async fn again(self) -> Self {
        let Self { socket, mut lanes, sure, way: (at, path, cookie, app), .. } = self;
        drop(socket);
        let rest: Vec<Vec<u8>> = (0..4).map(|lane| lanes[lane].split_off(sure[lane])).collect();
        let mut line = Self::open(at, &path, &cookie, &app, lanes).await.unwrap();
        for (lane, rest) in rest.into_iter().enumerate().filter(|(_, rest)| !rest.is_empty()) {
            line.lanes[lane].truncate(line.sure[lane]);
            line.lanes[lane].extend(rest);
            line.send(lane, line.sure[lane]).await;
        }
        line
    }

    pub async fn say(&mut self, what: Value) {
        let _ = self.socket.send(Message::text(what.to_string())).await;
    }

    /// Listens for so long, or until something comes. False when there is nothing to hear.
    pub async fn hear(&mut self, time: Duration) -> bool {
        match timeout(time, self.socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                self.told(&serde_json::from_str(&text).unwrap());
                true
            }
            Ok(Some(Ok(Message::Binary(bytes)))) => {
                let (lane, piece) = (usize::from(bytes[0]), &bytes[5..]);
                let place = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
                // Only somebody who writes can have a part of it already, when the answer to it was lost with the line.
                let known = (self.lanes[lane].len() - place).min(piece.len());
                assert!(known == 0 || self.pens[lane] == 1, "lane {lane} came twice");
                assert!(self.lanes[lane][place..place + known] == piece[..known], "lane {lane} was changed");
                self.lanes[lane].extend(&piece[known..]);
                self.sure[lane] = self.sure[lane].max(place + piece.len());
                self.pieces += 1;
                true
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                self.closed = Some(frame.map_or(0, |frame| frame.code.into()));
                false
            }
            Ok(Some(Ok(_))) => true,
            Ok(_) => {
                self.closed.get_or_insert(0);
                false
            }
            Err(_) => false,
        }
    }

    fn told(&mut self, said: &Value) {
        let pens = |pens: &Value| pens.as_array().unwrap().iter().map(|pen| pen.as_u64().unwrap()).collect();
        match said["k"].as_str().unwrap() {
            "hello" => {
                self.clock = (said["now"].as_u64().unwrap() as u32, Instant::now());
                self.ends = said["ends"].as_array().unwrap().iter().map(|end| end.as_u64().unwrap() as usize).collect();
                (self.me, self.pens) = (said["me"].clone(), pens(&said["pens"]));
            }
            "room" => {
                (self.view, self.teacher) = (said["view"].clone(), said["teacher"].as_bool().unwrap());
                if said["pens"].is_array() {
                    self.pens = pens(&said["pens"]);
                }
            }
            "ack" => {
                let (lane, long) = (said["lane"].as_u64().unwrap() as usize, said["long"].as_u64().unwrap() as usize);
                self.sure[lane] = self.sure[lane].max(long);
                if said["may"] == false {
                    // Somebody else has the pen. What the server has not taken does not count.
                    self.lanes[lane].truncate(self.sure[lane]);
                }
                self.acks.push(said.clone());
            }
            "pen" => {
                let lane = said["lane"].as_u64().unwrap() as usize;
                self.pens[lane] = 1;
                self.ends[lane] = said["long"].as_u64().unwrap() as usize;
            }
            "no" => self.refused.push(said["text"].as_str().unwrap().to_string()),
            "clock" => {}
            other => panic!("{other} is a new word"),
        }
    }

    pub async fn until(&mut self, what: &str, test: impl Fn(&Self) -> bool) {
        let begin = Instant::now();
        while !test(self) {
            assert!(begin.elapsed() < Duration::from_secs(20), "nobody hears of {what}: {}", self.view);
            assert!(self.closed.is_none(), "hung up with {:?} while waiting for {what}", self.closed);
            self.hear(Duration::from_millis(50)).await;
        }
    }

    /// Hears whatever comes within this time.
    pub async fn wait(&mut self, millis: u64) {
        let end = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < end && self.closed.is_none() {
            self.hear(end.saturating_duration_since(Instant::now())).await;
        }
    }

    /// Listens until the server hangs up, and says with which number.
    pub async fn end(mut self) -> (u16, Self) {
        let begin = Instant::now();
        while self.closed.is_none() {
            assert!(begin.elapsed() < Duration::from_secs(20), "nobody hangs up");
            self.hear(Duration::from_millis(100)).await;
        }
        (self.closed.unwrap(), self)
    }

    // ---- writing ----------------------------------------------------------------------------------------------------

    /// What time it is in the class.
    pub fn now(&self) -> u32 {
        self.clock.0 + self.clock.1.elapsed().as_millis() as u32
    }

    /// Writes a record at the end of a lane, without sending it.
    pub fn note(&mut self, lane: usize, kind: u8, body: &[u8]) {
        let mut writer = Writer::after(whole(&self.lanes[lane]).1);
        writer.put(self.now(), kind, body);
        self.lanes[lane].extend(writer.bytes);
    }

    /// Sends everything that is here of a lane from this place on.
    pub async fn send(&mut self, lane: usize, from: usize) {
        let message = [&[lane as u8], &(from as u32).to_be_bytes()[..], &self.lanes[lane][from..]].concat();
        let _ = self.socket.send(Message::binary(message)).await;
    }

    pub async fn write(&mut self, lane: usize, kind: u8, body: &[u8]) {
        let from = self.lanes[lane].len();
        self.note(lane, kind, body);
        self.send(lane, from).await;
    }

    /// Everything that was written here has arrived.
    pub async fn settled(&mut self) {
        self.until("the end of what was written", |line| {
            (0..4).all(|lane| line.pens[lane] != 1 || line.sure[lane] >= line.lanes[lane].len())
        })
        .await;
    }

    /// Writes something that this line may not write, and hears that it was not taken.
    pub async fn try_to_write(&mut self, lane: usize) {
        let before = self.acks.len();
        self.write(lane, 1, b"not mine").await;
        self.until("the answer", |line| line.acks.len() > before).await;
        assert_eq!(self.acks[before]["may"], false);
    }

    /// Has the same as another window, as soon as everything is there.
    pub async fn same_as(&mut self, other: &Self) {
        self.has(other.lanes.each_ref().map(Vec::len)).await;
        assert!(self.lanes == other.lanes, "two windows, two classes");
    }
    pub async fn has(&mut self, ends: [usize; 4]) {
        self.until("the rest of the class", |line| line.lanes.each_ref().map(Vec::len) == ends).await;
    }

    pub fn records(&self, lane: usize) -> Vec<Record<'_>> {
        let mut reader = Reader::new(&self.lanes[lane]);
        let all = reader.by_ref().collect();
        assert_eq!(reader.fault, None);
        all
    }
}
