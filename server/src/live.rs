//! The lines into a class. A line begins with what the app has already, and goes on from there, so an app that was cut off
//! misses nothing and gets nothing twice.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket},
    },
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use rusqlite::params;
use sabbura_core::room::{Event, Learner};
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::mpsc, time::timeout};

use crate::{
    app::{Answer, No, Shared, bad, missing, no, seconds},
    doors::Asked,
    hub::{Class, GUEST, HEAD, LANES, Live, State as At, heard},
    people::{Mark, Person, Site, visitor},
};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{site}/classes/{id}/live", get(live))
        .route("/api/{site}/classes/{id}/lane/{lane}", get(lane))
}

/// The class, if this person may be in it: its teacher, a learner of the course, or the office.
pub fn class_for(app: &Shared, person: &Person, id: i64) -> Result<Class, No> {
    let db = app.db();
    let class = Class::find(&db, person.school, id)?.ok_or_else(missing)?;
    let may = match person.site {
        Site::Learn => {
            let sql = "SELECT EXISTS (SELECT 1 FROM enrolled WHERE person = ?1 AND course = ?2)";
            db.prepare_cached(sql)?.query_row(params![person.id, class.course], |row| row.get(0))?
        }
        Site::Teach => class.teacher == Some(person.id),
        Site::Office => true,
    };
    if may { Ok(class) } else { Err(no(StatusCode::FORBIDDEN, "This class belongs to a course that you are not in.")) }
}

/// The whole lane of a class that is over.
async fn lane(State(app): State<Shared>, Path((_, id, lane)): Path<(String, i64, String)>, asked: Asked) -> Answer {
    let person = asked.person()?;
    let class = class_for(&app, &person, id)?;
    let lane = LANES.iter().position(|name| *name == lane).ok_or_else(missing)?;
    if class.state() != At::Over {
        return Err(bad("This class is not over yet."));
    }
    let mut answer = app.hub.lane(&app, &class, lane)?.into_response();
    answer.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400"));
    Ok(answer)
}

/// A picture for the board is the largest thing that a teacher sends at once.
const MOST: usize = 1024 * 1024;

async fn live(
    State(app): State<Shared>,
    Path((_, id)): Path<(String, i64)>,
    asked: Asked,
    upgrade: WebSocketUpgrade,
) -> Answer {
    let mark = asked.visit.as_ref().map(|visit| visit.mark).unwrap_or_default();
    let person = asked.person()?;
    let class = class_for(&app, &person, id)?;
    if class.state() != At::On {
        return Err(bad("This class is not on."));
    }
    let live = app.hub.enter(&app, &class)?;
    let who = match person.site {
        Site::Learn => Some(Learner { id: person.id, name: person.name, sign: person.sign }),
        Site::Teach | Site::Office => None,
    };
    let writes = person.site == Site::Teach && class.script.is_none();
    let number = NUMBER.fetch_add(1, Relaxed);
    let line = Line { app, class, live, mark, who, writes, number, name: String::new(), written: Default::default() };
    // Every line keeps such a buffer for as long as it is open, and a learner sends a few words an hour.
    let upgrade = upgrade.max_message_size(MOST).read_buffer_size(4 * 1024);
    Ok(upgrade.on_upgrade(|socket| line.talk(socket)))
}

/// Whether somebody who came in with this visit may still be here. The office may have closed the account since then, or
/// taken them out of the course.
fn may_stay(app: &Shared, mark: &Mark, class: i64) -> bool {
    let visitor = visitor(&app.db(), mark);
    match visitor {
        Ok(Some(person)) => !matches!(class_for(app, &person, class), Err(No(status, _)) if status.is_client_error()),
        Ok(None) => false,
        Err(_) => true,
    }
}

/// How far an app has read, and a name that it keeps when it loses the line and comes back.
#[derive(Deserialize)]
struct From {
    from: [usize; 4],
    #[serde(default)]
    app: String,
}

/// What people do in a class. Who does it, the line knows.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Act {
    Hand(bool),
    Lost,
    Ask(String),
    Pick(usize),
    Say(String),
    /// Seconds of the class that the app has played.
    Heard(u32, u32),
    /// Asks for the pen of a lane.
    Pen(usize),
    Word(Option<u32>),
    Done(usize),
    Vote {
        text: String,
        options: Vec<String>,
        right: Option<usize>,
    },
    Talk,
    Again,
    Shut,
    End,
}

static NUMBER: AtomicU64 = AtomicU64::new(1);

struct Line {
    app: Shared,
    class: Class,
    live: Arc<Live>,
    mark: Mark,
    who: Option<Learner>,
    writes: bool,
    number: u64,
    name: String,
    /// So far this line has written the lanes itself, and does not need to hear them again.
    written: Arc<[AtomicUsize; 4]>,
}

/// Codes with which the server hangs up. The apps know what they mean.
const OVER: u16 = 4000;
const OUT: u16 = 4003;
const BROKEN: u16 = 4008;

/// So many answers can wait for a slow phone.
const WAITING: usize = 64;
/// How often a room full of people is told that somebody else has voted.
const NEWS: Duration = Duration::from_millis(180);
const QUIET: Duration = Duration::from_secs(45);
/// Voice and chalk come about twenty-five times a second.
const MOST_A_SECOND: f64 = 120.0;

impl Line {
    async fn talk(mut self, mut socket: WebSocket) {
        let first = timeout(Duration::from_secs(10), socket.recv()).await;
        let Ok(Some(Ok(Message::Text(text)))) = first else { return };
        let Ok(From { from, app }) = serde_json::from_str(&text) else { return };
        self.name = app.chars().take(40).collect();
        let id = self.who.as_ref().map(|learner| learner.id);
        let teacher = self.who.is_none();
        // The office may look into every class, and nobody notices.
        let guest = teacher && !self.writes;
        if !guest {
            self.live.arrive(self.who.clone());
        }
        if self.writes {
            self.live.take_free_pens(self.number, &self.name);
        }
        let (mut out, mut into) = socket.split();
        let (answer, answers) = mpsc::channel(WAITING);
        let ends = [0, 1, 2, 3].map(|lane| self.live.end(lane).long);
        let pens = self.live.pens(self.number);
        let hello = json!({ "k": "hello", "me": id, "now": self.live.now(), "ends": ends, "pens": pens });
        let mut teller = Teller {
            app: Arc::clone(&self.app),
            mark: self.mark,
            live: Arc::clone(&self.live),
            places: from,
            written: Arc::clone(&self.written),
            id,
            number: self.number,
        };
        let teller = tokio::spawn(async move {
            let _ = teller.tell(&mut out, hello.to_string(), answers).await;
            let _ = out.close().await;
        });
        let (mut left, mut last) = (MOST_A_SECOND, Instant::now());
        while let Ok(Some(Ok(message))) = timeout(QUIET, into.next()).await {
            left = (left + last.elapsed().as_secs_f64() * MOST_A_SECOND).min(MOST_A_SECOND * 3.0) - 1.0;
            last = Instant::now();
            if answer.is_closed() {
                // We have hung up already, and the app has not noticed yet.
                break;
            }
            if left < 0.0 {
                tracing::warn!("an app that talks too much was let go");
                break;
            }
            let said = match message {
                Message::Binary(bytes) => self.take(&bytes),
                Message::Text(text) => self.hear(&text).await,
                Message::Close(_) => break,
                _ => Ok(None),
            };
            match said {
                Ok(Some(text)) => {
                    let _ = answer.send(text).await;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!("a line into class {} is closed: {error:#}", self.class.id);
                    let _ = answer.send(String::new()).await;
                    break;
                }
            }
        }
        self.live.drop_pens(self.number);
        if !guest {
            self.live.depart(id);
        }
        drop(answer);
        let _ = timeout(Duration::from_secs(2), teller).await;
        // The app has to hang up as well. If we were gone before that, it might never hear why we did.
        let bye = async { while !matches!(into.next().await, None | Some(Err(_) | Ok(Message::Close(_)))) {} };
        let _ = timeout(Duration::from_secs(2), bye).await;
    }

    /// A piece of a lane, from whoever writes it.
    fn take(&self, bytes: &[u8]) -> anyhow::Result<Option<String>> {
        anyhow::ensure!(bytes.len() > HEAD, "a message without anything in it");
        let lane = usize::from(bytes[0]);
        anyhow::ensure!(lane < LANES.len(), "there is no such lane");
        let place = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
        // The word, or the chalk, may have been taken a moment ago. That is no reason to be rude.
        let taken = match self.may_write(lane) {
            true => self.live.write_as(self.number, lane, place, &bytes[HEAD..])?,
            false => None,
        };
        if let Some(long) = taken {
            self.written[lane].store(long, Relaxed);
        }
        let long = taken.unwrap_or_else(|| self.written[lane].load(Relaxed));
        Ok(Some(json!({ "k": "ack", "lane": lane, "long": long, "may": taken.is_some() }).to_string()))
    }

    fn may_write(&self, lane: usize) -> bool {
        match &self.who {
            Some(learner) => lane == GUEST && self.live.has_word(learner.id),
            None => lane != GUEST && self.writes,
        }
    }

    async fn hear(&self, text: &str) -> anyhow::Result<Option<String>> {
        let Ok(act) = serde_json::from_str::<Act>(text) else { return Ok(None) };
        if let Act::Pen(lane) = act {
            return Ok((lane < LANES.len() && self.may_write(lane)).then(|| {
                let long = self.live.take_pen(lane, self.number, &self.name);
                json!({ "k": "pen", "lane": lane, "long": long }).to_string()
            }));
        }
        let event = match (&self.who, act) {
            (Some(learner), act) => {
                let id = learner.id;
                match act {
                    Act::Hand(up) => Event::Hand { id, up },
                    Act::Lost => Event::Lost { id },
                    Act::Ask(text) => Event::Ask { id, text },
                    Act::Pick(pick) => Event::Pick { id, pick },
                    Act::Say(text) => Event::Say { id, text },
                    Act::Heard(from, to) => {
                        if let Some((from, to, live)) = self.live.listened(id, from, to) {
                            heard(&self.app.db(), id, self.live.original, from, to, live, seconds())?;
                        }
                        return Ok(None);
                    }
                    _ => return Ok(None),
                }
            }
            (None, act) if self.writes => match act {
                Act::Word(to) => Event::Word { to },
                Act::Done(n) => Event::Done { n },
                Act::Vote { text, options, right } => Event::Vote { text, options, right },
                Act::Talk => Event::Talk,
                Act::Again => Event::Again,
                Act::Shut => Event::Shut,
                Act::End => {
                    self.app.hub.finish(&self.app, &self.class)?;
                    return Ok(None);
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(self.live.act(event).err().map(|why| json!({ "k": "no", "text": why }).to_string()))
    }
}

type Out = futures_util::stream::SplitSink<WebSocket, Message>;

/// Reads the lanes to an app, and tells it what happens in the room.
struct Teller {
    app: Shared,
    mark: Mark,
    live: Arc<Live>,
    places: [usize; 4],
    written: Arc<[AtomicUsize; 4]>,
    id: Option<u32>,
    number: u64,
}

impl Teller {
    async fn tell(
        &mut self,
        out: &mut Out,
        hello: String,
        mut answers: mpsc::Receiver<String>,
    ) -> Result<(), axum::Error> {
        let live = &self.live;
        let (mut bell, mut news) = (live.bell.subscribe(), live.news.subscribe());
        let mut beat = tokio::time::interval(Duration::from_secs(10));
        let (mut dirty, mut told) = (true, None::<tokio::time::Instant>);
        out.send(Message::Text(hello.into())).await?;
        loop {
            bell.borrow_and_update();
            // One piece of every lane, and again, until there is nothing left. Board and voice arrive side by side.
            let mut more = false;
            for (lane, place) in self.places.iter_mut().enumerate() {
                // Nobody needs to read what they have just written themselves.
                *place = (*place).max(self.written[lane].load(Relaxed));
                if let Some(message) = live.read(lane, *place) {
                    *place += message.len() - HEAD;
                    out.feed(Message::Binary(message)).await?;
                    more = true;
                }
            }
            if more {
                out.flush().await?;
                continue;
            }
            let wait = told.map_or_else(tokio::time::Instant::now, |told| told + NEWS);
            tokio::select! {
                biased;
                text = answers.recv() => match text {
                    Some(text) if text.is_empty() => {
                        let reason = Utf8Bytes::from_static("this is no lane");
                        out.send(Message::Close(Some(CloseFrame { code: BROKEN, reason }))).await?;
                        return Ok(());
                    }
                    Some(text) => out.send(Message::Text(text.into())).await?,
                    None => return Ok(()),
                },
                _ = bell.changed() => {}
                _ = news.changed(), if !dirty => dirty = true,
                () = tokio::time::sleep_until(wait), if dirty => {
                    (dirty, told) = (false, Some(tokio::time::Instant::now()));
                    news.borrow_and_update();
                    let view = live.view(self.id);
                    let over = view.ended.is_some();
                    let teacher = live.script.is_some() || live.teachers.load(Relaxed) > 0;
                    let pens = self.id.is_none().then(|| live.pens(self.number));
                    let text = json!({ "k": "room", "teacher": teacher, "view": view, "pens": pens }).to_string();
                    out.send(Message::Text(text.into())).await?;
                    if over {
                        let reason = Utf8Bytes::from_static("the class is over");
                        out.send(Message::Close(Some(CloseFrame { code: OVER, reason }))).await?;
                        return Ok(());
                    }
                }
                _ = beat.tick() => {
                    if !may_stay(&self.app, &self.mark, live.class) {
                        let reason = Utf8Bytes::from_static("not in this class any more");
                        out.send(Message::Close(Some(CloseFrame { code: OUT, reason }))).await?;
                        return Ok(());
                    }
                    out.send(Message::Text(json!({ "k": "clock", "now": live.now() }).to_string().into())).await?;
                    out.send(Message::Ping(Vec::new().into())).await?;
                    if live.over() && !dirty {
                        let reason = Utf8Bytes::from_static("the class is over");
                        out.send(Message::Close(Some(CloseFrame { code: OVER, reason }))).await?;
                        return Ok(());
                    }
                }
            }
        }
    }
}
