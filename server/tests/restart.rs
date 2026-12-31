//! The real program, killed in the middle of a class and started again.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    net::{SocketAddr, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use common::{BOARD, Browser, GUEST, PICTURES, VOICE, folder};
use sabbura_core::lane::whole;
use sabbura_server::PASSWORD;
use serde_json::{Value, json};
use tokio::{net::TcpStream, time::sleep};

struct Program {
    child: Child,
    at: SocketAddr,
}

impl Program {
    fn command(state: &Path, port: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sabbura"));
        for name in ["WEB_DIR", "SCHOOL", "OFFICE_PASSWORD", "EMPTY", "BEHIND_PROXY", "MAX_SCHOOLS", "KEEP_DAYS"] {
            command.env_remove(name);
        }
        command.env("STATE", state).env("PORT", port).env("RUST_LOG", "warn");
        command
    }

    async fn start(state: &Path, port: u16) -> Self {
        let child = Self::command(state, &port.to_string()).stdout(Stdio::null()).spawn().unwrap();
        let program = Self { child, at: SocketAddr::from(([127, 0, 0, 1], port)) };
        let begin = Instant::now();
        while TcpStream::connect(program.at).await.is_err() {
            assert!(begin.elapsed() < Duration::from_secs(30), "it does not start");
            sleep(Duration::from_millis(20)).await;
        }
        program
    }

    /// Without a word, as when somebody pulls the plug.
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_class_goes_on_after_the_server_was_killed() {
    let (state, port) = (folder(), free_port());
    let mut program = Program::start(state.path(), port).await;
    let mut browser = Browser { at: program.at, cookies: HashMap::new() };
    browser.enter("teach", "mariam.haddad", PASSWORD).await;
    browser.enter("learn", "noor.rahman", PASSWORD).await;
    let moon = browser.get("teach/home").await["courses"][0]["id"].as_i64().unwrap();
    let (class, mut desk) = browser.begin(moon, "Half of it is always lit").await;
    let mut phone = browser.line("learn", class, "phone").await;
    let vote = json!({ "vote": { "text": "What do we see?", "options": ["All of it", "Nothing"], "right": 1 } });
    desk.say(vote).await;
    phone.until("the vote", |line| line.view["vote"]["stage"] == "first").await;
    phone.say(json!({ "pick": 1 })).await;
    phone.say(json!({ "heard": [0, 1] })).await;
    phone.until("the own vote", |line| line.view["vote"]["picked"] == 1).await;

    let files = state.path().join("classes").join(class.to_string());
    for round in 0_u32..3 {
        for n in 0..50 {
            desk.write(BOARD, 2, &[n; 14]).await;
            desk.write(VOICE, 1, &[n ^ 0x55; 320]).await;
        }
        // Not every piece has arrived when it happens, and nobody knows which ones have.
        desk.wait(u64::from(round) * 12).await;
        program.kill();
        while desk.closed.is_none() {
            desk.wait(50).await;
        }
        let kept = [BOARD, VOICE].map(|lane| fs::read(files.join(["board", "voice"][lane])).unwrap());
        for (lane, kept) in kept.iter().enumerate() {
            assert!(
                kept.len() >= desk.sure[lane],
                "the server has said yes to {} and kept {}",
                desk.sure[lane],
                kept.len()
            );
            assert!(desk.lanes[lane].starts_with(kept) && whole(kept).0 == kept.len());
        }
        // The disk was in the middle of a record.
        let mut voice = OpenOptions::new().append(true).open(files.join("voice")).unwrap();
        voice.write_all(&[200, 2, 1, 40, 7, 7, 7]).unwrap();
        drop(voice);
        // The teacher has not noticed anything, and goes on.
        desk.note(BOARD, 3, b"");
        desk.note(VOICE, 1, b"written while nobody was there");

        program = Program::start(state.path(), port).await;
        (desk, phone) = (desk.again().await, phone.again().await);
        assert_eq!(desk.pens, [1, 1, 0, 1]);
        desk.settled().await;
        phone.same_as(&desk).await;
        phone.until("the vote", |line| line.view["vote"]["picked"] == 1).await;
    }
    assert_eq!((desk.records(BOARD).len(), desk.records(VOICE).len()), (3 * 51, 3 * 51));
    desk.say(json!("shut")).await;
    phone.until("the votes", |line| line.view["vote"]["stage"] == "shut").await;
    assert!(phone.view["vote"]["tallies"][0][1].as_u64().unwrap() >= 1);
    desk.say(json!("end")).await;
    assert_eq!((desk.end().await.0, phone.wait(500).await), (4000, ()));
    assert_eq!(phone.closed, Some(4000));
    for (name, lane) in [("board", BOARD), ("voice", VOICE), ("guest", GUEST), ("pictures", PICTURES)] {
        assert!(browser.file(&format!("learn/classes/{class}/lane/{name}")).await == phone.lanes[lane], "{name}");
    }
    let told = browser.get(&format!("learn/classes/{class}")).await;
    assert_eq!((&told["seconds"][0][0], &told["marks"]["votes"][0]["right"]), (&json!(0), &json!(1)));
}

#[test]
fn a_setting_that_makes_no_sense_is_told_at_the_start() {
    let state = folder();
    for (name, value, why) in [
        ("PORT", "many", "PORT is not a number: many"),
        ("PORT", "70000", "PORT"),
        ("OFFICE_PASSWORD", "short", "A password has at least eight characters."),
        ("KEEP_DAYS", "a week", "KEEP_DAYS is not a number: a week"),
    ] {
        let mut command = Program::command(state.path(), "0");
        let answer = command.env(name, value).stdin(Stdio::null()).output().unwrap();
        let told = String::from_utf8_lossy(&answer.stderr).to_string();
        assert!(!answer.status.success() && told.contains(why), "{name}={value}: {told}");
    }
    assert_eq!(fs::read_dir(state.path()).unwrap().count(), 0, "nothing was written before that");
}

#[tokio::test]
async fn the_school_has_the_name_that_it_was_given() {
    let (state, port) = (folder(), free_port());
    let mut command = Program::command(state.path(), &port.to_string());
    let named =
        command.env("SCHOOL", "  Harbour   School ").env("OFFICE_PASSWORD", "a good password").env("EMPTY", "1");
    let child = named.stdout(Stdio::null()).spawn().unwrap();
    let program = Program { child, at: SocketAddr::from(([127, 0, 0, 1], port)) };
    let begin = Instant::now();
    while TcpStream::connect(program.at).await.is_err() {
        assert!(begin.elapsed() < Duration::from_secs(30), "it does not start");
        sleep(Duration::from_millis(20)).await;
    }
    let mut browser = Browser { at: program.at, cookies: HashMap::new() };
    assert_eq!(browser.get("doors").await, json!({ "school": "Harbour School", "accounts": null, "password": null }));
    let told = browser.enter("office", "office", "a good password").await;
    assert_eq!(told["school"], json!({ "name": "Harbour School", "practice": null }));
    assert_eq!(browser.get("office/people").await["people"], json!([]));
    assert_eq!(browser.get("office/courses").await["courses"][0]["teacher"], Value::Null);
}
