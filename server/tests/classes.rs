//! Classes that are on, with a teacher at the board and learners behind real lines.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::{BOARD, Browser, GUEST, House, Line, PICTURES, VOICE};
use futures_util::SinkExt;
use sabbura_core::lane::Writer;
use sabbura_server::app::{seconds, tidy};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

/// So many bytes that are not the same twice.
fn sound(n: u32, long: usize) -> Vec<u8> {
    (0..long as u32).map(|i| (n.wrapping_mul(31).wrapping_add(i * 7) >> 2) as u8).collect()
}

/// A few moments of a class: chalk and voice, side by side.
async fn teach(desk: &mut Line, moments: u32) {
    for n in 0..moments {
        desk.write(BOARD, 2, &sound(n, 14)).await;
        desk.write(VOICE, 1, &sound(n, 1_900)).await;
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    desk.settled().await;
}

fn page(class: i64, rest: &str) -> String {
    format!("learn/classes/{class}{rest}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn everybody_has_the_same_class_in_the_end() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let [mut omar, mut lina] = ["Omar Aziz", "Lina Saab"].map(|name| house.somebody("learn", name, &[moon]));
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut early = omar.line("learn", class, "phone").await;
    desk.until("the first learner", |line| line.view["here"] == 1).await;
    assert_eq!(desk.view["people"][0]["name"], "Omar Aziz");
    teach(&mut desk, 70).await;
    // Whoever is late gets everything from the beginning, in large pieces.
    let mut late = lina.line("learn", class, "tablet").await;
    late.same_as(&desk).await;
    assert!(late.pieces < 10 && early.lanes[VOICE].len() <= desk.lanes[VOICE].len(), "{} pieces", late.pieces);
    teach(&mut desk, 10).await;
    for line in [&mut early, &mut late] {
        line.same_as(&desk).await;
        assert_eq!((line.records(BOARD).len(), line.records(VOICE).len()), (80, 80));
        assert_eq!((line.teacher, line.view["here"].as_u64()), (true, Some(2)));
        assert!(line.view["people"].is_null(), "learners hear how many are there, and not who");
    }

    // Nobody gets the files before the class is over, and nothing is over because a learner says so.
    assert_eq!(omar.no(&format!("GET {}", page(class, "/lane/board")), Value::Null).await.0, 409);
    early.say(json!("end")).await;
    early.wait(100).await;
    assert_eq!(early.closed, None);

    desk.say(json!("end")).await;
    for line in [desk, early, late] {
        let (code, line) = line.end().await;
        assert_eq!(code, 4000);
        assert!(line.view["ended"].is_u64());
        for (name, lane) in [("board", BOARD), ("voice", VOICE), ("guest", GUEST), ("pictures", PICTURES)] {
            assert!(lina.file(&page(class, &format!("/lane/{name}"))).await == line.lanes[lane], "the file of {name}");
        }
    }
    assert_eq!(lina.no(&format!("GET {}", page(class, "/lane/room")), Value::Null).await.0, 404);
    let over = omar.get(&page(class, "")).await;
    assert_eq!((&over["state"], &over["most"]), (&json!("over"), &json!(2)));
    assert_eq!(omar.try_line("learn", class, "phone").await.err(), Some(409));
    let again = mona.no(&format!("POST teach/classes/{class}/begin"), Value::Null).await;
    assert_eq!(again, (409, "This class is over.".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_line_goes_on_where_it_stopped() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut phone = omar.line("learn", class, "phone").await;
    for round in 0..4 {
        teach(&mut desk, 12).await;
        // It breaks before everything has arrived. The line checks that nothing comes twice.
        phone.until("a beginning", |line| line.lanes[VOICE].len() > round * 10_000).await;
        phone = phone.again().await;
        // The teacher goes on without a line, and nobody has answered for the last words.
        desk.write(VOICE, 1, &sound(round as u32, 700)).await;
        desk.note(BOARD, 3, b"");
        desk.note(VOICE, 1, &sound(7, 900));
        desk = desk.again().await;
        assert_eq!(desk.pens, [1, 1, 0, 1], "the same app has its pens back");
        desk.settled().await;
    }
    // An app that is not sure sends everything again, and that changes nothing.
    let long = desk.lanes[VOICE].len();
    desk.send(VOICE, 0).await;
    desk.until("the answer", |line| line.acks.last().unwrap()["may"] == true).await;
    teach(&mut desk, 2).await;
    assert!(desk.lanes[VOICE].len() > long);
    phone.same_as(&desk).await;
    assert_eq!(phone.records(VOICE).len(), 4 * 14 + 2);
    // He was never gone for long, so for the room he was there all the time.
    assert_eq!((&desk.view["here"], &desk.view["people"][0]["name"]), (&json!(1), &json!("Omar Aziz")));
    desk.say(json!("end")).await;
    assert_eq!(phone.end().await.0, 4000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_device_takes_the_chalk() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let (class, mut laptop) = mona.begin(moon, "Half of it is always lit").await;
    let mut phone = omar.line("learn", class, "phone").await;
    teach(&mut laptop, 5).await;
    let mut tablet = mona.line("teach", class, "tablet").await;
    assert_eq!(tablet.pens, [2, 2, 0, 2]);
    tablet.same_as(&laptop).await;
    tablet.try_to_write(BOARD).await;
    tablet.same_as(&laptop).await;

    tablet.say(json!({ "pen": BOARD })).await;
    tablet.until("the chalk", |line| line.pens[BOARD] == 1).await;
    laptop.until("the loss of the chalk", |line| line.pens == [2, 1, 0, 1]).await;
    // What the laptop still has in its hand does not get in between.
    laptop.try_to_write(BOARD).await;
    tablet.write(BOARD, 2, b"from the tablet").await;
    tablet.settled().await;
    laptop.write(VOICE, 1, b"and I go on speaking").await;
    laptop.settled().await;
    let ends = [tablet.lanes[BOARD].len(), laptop.lanes[VOICE].len(), 0, 0];
    for line in [&mut laptop, &mut phone, &mut tablet] {
        line.has(ends).await;
        assert_eq!(line.records(BOARD).last().unwrap().body, b"from the tablet");
    }
    assert!(laptop.lanes == tablet.lanes && laptop.lanes == phone.lanes);

    // The laptop takes it back. A line that is gone holds nothing any more, and the next one finds the pens on the desk.
    laptop.say(json!({ "pen": BOARD })).await;
    laptop.until("the chalk", |line| line.pens == [1, 1, 0, 1]).await;
    laptop.write(BOARD, 2, b"from the laptop").await;
    laptop.settled().await;
    drop(laptop);
    tablet.until("the end of the laptop", |line| line.pens == [0, 0, 0, 0]).await;
    let phone_too = mona.line("teach", class, "phone").await;
    assert_eq!(phone_too.pens, [1, 1, 0, 1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_has_the_word_is_heard_by_everybody() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let [omar, lina] = ["Omar Aziz", "Lina Saab"].map(|name| house.somebody("learn", name, &[moon]));
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut omar = omar.line("learn", class, "phone").await;
    let mut lina = lina.line("learn", class, "tablet").await;
    // Learners have no chalk, and no voice before they get the word.
    for lane in [BOARD, VOICE, GUEST] {
        omar.say(json!({ "pen": lane })).await;
        omar.try_to_write(lane).await;
    }
    assert_eq!(omar.pens, [2, 2, 0, 2]);
    omar.say(json!({ "hand": true })).await;
    lina.say(json!({ "hand": true })).await;
    desk.until("two hands", |line| line.view["hands"].as_array().is_some_and(|hands| hands.len() == 2)).await;
    omar.say(json!({ "hand": true })).await;
    omar.until("a no", |line| line.refused == ["The hand is there already."]).await;

    desk.say(json!({ "word": omar.me })).await;
    omar.until("the word", |line| line.view["word"]["id"] == line.me).await;
    assert_eq!(omar.view["hands"].as_array().unwrap().len(), 1);
    lina.say(json!({ "pen": GUEST })).await;
    lina.try_to_write(GUEST).await;
    omar.say(json!({ "pen": GUEST })).await;
    omar.until("the microphone", |line| line.pens[GUEST] == 1).await;
    for n in 0..20 {
        omar.write(GUEST, 1, &sound(n, 90)).await;
    }
    omar.settled().await;
    for line in [&mut desk, &mut lina] {
        line.until("the voice", |line| line.lanes[GUEST].len() == omar.lanes[GUEST].len()).await;
        assert!(line.lanes[GUEST] == omar.lanes[GUEST]);
    }
    // The teacher speaks into another lane.
    desk.try_to_write(GUEST).await;
    desk.say(json!({ "word": null })).await;
    omar.until("the end of the word", |line| line.view["word"].is_null()).await;
    omar.try_to_write(GUEST).await;

    // Nobody gives the word to somebody who is not there, and learners do not give it at all.
    desk.say(json!({ "word": 99_999 })).await;
    desk.until("a no", |line| line.refused == ["This learner is not here."]).await;
    let me = lina.me.clone();
    lina.say(json!({ "word": me })).await;
    lina.say(json!({ "ask": "  Why does it lie on its back?  " })).await;
    desk.until("the question", |line| line.view["asked"][0][1]["text"] == "Why does it lie on its back?").await;
    assert!(desk.view["word"].is_null());
    desk.say(json!({ "done": 0 })).await;
    lina.until("the answer", |line| line.view["asked"][0][1]["done"] == true).await;
    // It stays on the list of the one who has asked.
    omar.until("the end of the question", |line| line.view["asked"].as_array().unwrap().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_teacher_hears_who_is_lost() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let [mut noor, omar] = ["Noor Rahman", "Omar Aziz"].map(|name| house.somebody("learn", name, &[moon]));
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut lost = noor.line("learn", class, "phone").await;
    let mut other = omar.line("learn", class, "phone").await;
    lost.say(json!("lost")).await;
    desk.until("a lost learner", |line| line.view["lost"].as_array().is_some_and(|lost| lost.len() == 1)).await;
    assert!(!desk.view["lost"].to_string().contains("Noor"));
    // Once is enough. The teacher is not hurried.
    lost.say(json!("lost")).await;
    lost.until("a no", |line| line.refused == ["The teacher knows it already."]).await;
    other.wait(300).await;
    for line in [&lost, &other] {
        assert_eq!(line.view["lost"], json!([]));
    }
    desk.say(json!("end")).await;
    assert_eq!(desk.end().await.0, 4000);
    let told = noor.get(&page(class, "")).await;
    assert_eq!(told["marks"]["lost"], json!([]), "what the teacher was told is told to everybody afterwards");
    let report = mona.get(&format!("teach/classes/{class}")).await;
    assert_eq!(report["marks"]["lost"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_sees_the_votes_before_the_end() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut four = Vec::new();
    for name in ["Omar Aziz", "Lina Saab", "Noor Rahman", "Karim Said"] {
        four.push(house.somebody("learn", name, &[moon]).line("learn", class, "phone").await);
    }
    let vote =
        json!({ "vote": { "text": "What do we see of it?", "options": ["Half", "All", "Nothing"], "right": 2 } });
    four[0].say(vote.clone()).await;
    desk.until("four learners", |line| line.view["here"] == 4).await;
    assert!(desk.view["vote"].is_null(), "a learner has asked the class");
    desk.say(vote).await;
    for (line, pick) in four.iter_mut().zip([0, 0, 0, 2]) {
        line.until("the vote", |line| line.view["vote"]["stage"] == "first").await;
        line.say(json!({ "pick": pick })).await;
    }
    desk.until("all votes", |line| line.view["vote"]["tallies"] == json!([[3, 0, 1]])).await;
    let hidden = |line: &Line, count: usize| {
        let vote = &line.view["vote"];
        vote["count"] == count && vote["tallies"] == json!([]) && vote["right"].is_null()
    };
    for line in &mut four {
        line.until("a number and nothing else", |line| hidden(line, 4)).await;
    }

    // They talk to somebody who thinks otherwise, and nobody else hears it.
    desk.say(json!("talk")).await;
    for line in &mut four {
        line.until("a partner", |line| line.view["vote"]["partners"][0]["name"].is_string()).await;
        assert!(hidden(line, 4));
    }
    let alone = four.iter().position(|line| line.view["vote"]["partners"][0]["name"] == "Karim Said").unwrap();
    assert_eq!(four[3].view["vote"]["partners"][0]["pick"], 0);
    four[3].say(json!({ "say": "The lit half looks at the sun." })).await;
    four[alone].until("a reason", |line| line.view["vote"]["said"][0]["mine"] == false).await;
    let others = (0..3).find(|i| *i != alone).unwrap();
    four[others].wait(250).await;
    assert_eq!(four[others].view["vote"]["said"], json!([]));
    four[0].say(json!({ "pick": 1 })).await;
    four[0].until("a no", |line| line.refused == ["Nobody is voting now."]).await;

    // The second round shows what the talk was good for.
    desk.say(json!("again")).await;
    for (line, pick) in four.iter_mut().zip([2, 2, 0, 2]) {
        line.until("the second round", |line| line.view["vote"]["stage"] == "second").await;
        line.say(json!({ "pick": pick })).await;
    }
    desk.until("all votes", |line| line.view["vote"]["tallies"] == json!([[3, 0, 1], [1, 0, 3]])).await;
    four[1].until("a number and nothing else", |line| hidden(line, 4)).await;
    desk.say(json!("shut")).await;
    for line in &mut four {
        line.until("the end of the vote", |line| line.view["vote"]["stage"] == "shut").await;
        assert_eq!(line.view["vote"]["tallies"], json!([[3, 0, 1], [1, 0, 3]]));
        assert_eq!(line.view["vote"]["right"], 2);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_hears_an_hour_in_a_minute() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let mut omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let (class, first) = mona.begin(moon, "Half of it is always lit").await;
    drop(first);
    // The class has been going on for an hour when Omar comes. Nobody has looked into it since the last start.
    house.sql("UPDATE classes SET began = began - 3600000 WHERE id = ?1", [class]);
    house.app.hub.forget(class);
    let mut desk = mona.line("teach", class, "laptop").await;
    let mut phone = omar.line("learn", class, "phone").await;
    for (from, to) in [(0, 3_600), (0, 15), (3_595, 9_999), (100, 90), (40, 80)] {
        phone.say(json!({ "heard": [from, to] })).await;
    }
    desk.until("somebody", |line| line.view["here"] == 1).await;
    desk.say(json!("end")).await;
    assert_eq!(phone.end().await.0, 4000);
    let told = omar.get(&page(class, "")).await;
    let long = told["long"].as_u64().unwrap();
    assert!((3_600..3_620).contains(&long), "{long} seconds");
    let live = told["seconds"][1][1].as_u64().unwrap();
    assert!((3_600..=3_602).contains(&live), "the future was heard: {}", told["seconds"]);
    assert_eq!(told["seconds"], json!([[0, 15], [3_595, live]]));

    // The recording counts in the same way, for whoever has the time to hear it.
    for (from, to, heard) in [(15, 39, 39), (15, 3_000, 39), (39, 41, 39), (90, 20, 39)] {
        omar.yes(&format!("POST {}", page(class, "/heard")), json!({ "from": from, "to": to })).await;
        let told = omar.get(&page(class, "")).await;
        assert_eq!(told["seconds"][0], json!([0, heard]), "from {from} to {to}");
    }
    let report = mona.get(&format!("teach/classes/{class}")).await;
    let row = &report["register"][0];
    let near = |value: &Value, wanted: f64| (value.as_f64().unwrap() - wanted / long as f64).abs() < 0.002;
    assert!(near(&row["heard"], 44.0) && near(&row["live"], 5.0), "{row}");
    assert_eq!(report["curve"][0], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nonsense_does_not_get_into_a_class() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    teach(&mut desk, 3).await;
    let kept = desk.lanes.clone();
    let mut phone = omar.line("learn", class, "phone").await;
    phone.same_as(&desk).await;
    // Words that nobody knows are not heard, and the line stays.
    for words in ["{\"dance\":true}", "[]", "\"sing\"", "{", "{\"pick\":-1}", "{\"heard\":[5]}"] {
        phone.socket.send(Message::text(words)).await.unwrap();
        desk.socket.send(Message::text(words)).await.unwrap();
    }
    desk.wait(150).await;
    assert_eq!((desk.closed, desk.refused.len()), (None, 0));

    let mut late = Writer::after(0);
    late.put(desk.now() + 60_000, 1, b"I come from the future");
    let place = (kept[BOARD].len() as u32).to_be_bytes();
    let to = |lane: u8, bytes: &[u8]| [&[lane][..], &place, bytes].concat();
    let gone = [to(0, &[0xff; 40]), to(0, &[9, 1]), to(0, &late.bytes), to(4, b"\x02\x01\x00"), to(0, b""), vec![0]];
    for message in gone {
        let mut line = mona.line("teach", class, "laptop").await;
        line.socket.send(Message::binary(message.clone())).await.unwrap();
        assert_eq!(line.end().await.0, 4008, "{message:?}");
    }
    // A place that nobody has reached yet is only a misunderstanding.
    let mut line = mona.line("teach", class, "laptop").await;
    line.same_as(&desk).await;
    line.socket.send(Message::binary([&[0, 0, 1, 0, 0][..], b"\x02\x01\x00"].concat())).await.unwrap();
    line.until("the answer", |line| line.acks.len() == 1).await;
    assert_eq!((&line.acks[0]["long"], line.closed), (&json!(kept[BOARD].len()), None));

    // Whoever talks without a pause is let go, and the others do not notice.
    for _ in 0..600 {
        if line.socket.feed(Message::text("\"sing\"")).await.is_err() {
            break;
        }
    }
    let _ = line.socket.flush().await;
    line.end().await;
    phone.wait(50).await;
    assert!(phone.closed.is_none() && phone.lanes == kept);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_class_belongs_to_its_teacher_and_its_course() {
    let house = House::empty().await;
    let (moon, bread) = (house.course("moon"), house.course("bread"));
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let mut tom = house.somebody("teach", "Tom Berg", &[bread]);
    let mut lina = house.somebody("learn", "Lina Saab", &[bread]);
    let mut office = house.signed_in("office", "office").await;
    let new = json!({ "course": moon, "title": "The next one", "minutes": 45, "starts": seconds() + 7_200 });
    let next = mona.yes("POST teach/classes", new).await["id"].as_i64().unwrap();
    assert_eq!(mona.try_line("teach", next, "laptop").await.err(), Some(409), "it has not begun");
    let (class, desk) = mona.begin(moon, "Half of it is always lit").await;

    let not_yours = (403, "This class belongs to a course that you are not in.".to_string());
    assert_eq!(lina.no(&format!("GET {}", page(class, "")), Value::Null).await, not_yours);
    assert_eq!(tom.no(&format!("POST teach/classes/{next}/begin"), Value::Null).await, not_yours);
    assert_eq!(tom.no(&format!("DELETE teach/classes/{next}"), Value::Null).await, not_yours);
    for (browser, site) in [(&lina, "learn"), (&tom, "teach")] {
        assert_eq!(browser.try_line(site, class, "x").await.err(), Some(403));
    }
    assert_eq!(house.browser().try_line("learn", class, "x").await.err(), Some(401));
    // Nobody stands at two boards. The same class can be opened twice.
    let (status, text) = mona.no(&format!("POST teach/classes/{next}/begin"), Value::Null).await;
    assert_eq!((status, text.contains("Half of it is always lit")), (409, true), "{text}");
    let path = format!("POST teach/classes/{class}/begin");
    mona.yes(&path, Value::Null).await;

    // The office looks in through the window, and nobody sees it.
    let mut window = office.line("office", class, "x").await;
    window.until("the room", |line| line.view.is_object()).await;
    assert_eq!(
        (window.pens.as_slice(), &window.me, &window.view["here"]),
        (&[2, 2, 0, 2][..], &Value::Null, &json!(0))
    );
    window.say(json!("end")).await;
    window.try_to_write(BOARD).await;
    drop(desk);
    window.until("an empty desk", |line| !line.teacher).await;

    // Joining a course opens its classes at once, and the office can shut a course for newcomers.
    lina.yes(&format!("POST learn/courses/{moon}/join"), Value::Null).await;
    lina.line("learn", class, "phone").await;
    let [palm, sound] = ["palm", "sound"].map(|slug| house.course(slug));
    office.yes(&format!("PUT office/courses/{palm}"), json!({ "open": false })).await;
    assert_eq!(lina.no(&format!("POST learn/courses/{palm}/join"), Value::Null).await.0, 409);
    let seen = lina.get("learn/home").await["courses"].clone();
    let slugs: Vec<&str> = seen.as_array().unwrap().iter().map(|course| course["slug"].as_str().unwrap()).collect();
    assert!(!slugs.contains(&"palm") && slugs.contains(&"sound"), "{slugs:?}");
    lina.yes(&format!("POST learn/courses/{sound}/join"), Value::Null).await;
}

/// Closes an account, or takes somebody out of a course, and sees how long the open lines stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whoever_is_shown_out_does_not_stay_in_the_class() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let names = ["Omar Aziz", "Lina Saab", "Noor Rahman", "Karim Said"];
    let [mut omar, mut lina, mut noor, karim] = names.map(|name| house.somebody("learn", name, &[moon]));
    let mut office = house.signed_in("office", "office").await;
    let (class, mut desk) = mona.begin(moon, "Half of it is always lit").await;
    let mut lines = Vec::new();
    for browser in [&omar, &lina, &noor, &karim] {
        lines.push(browser.line("learn", class, "phone").await);
    }
    desk.until("four learners", |line| line.view["here"] == 4).await;
    let id = async |browser: &mut Browser| browser.get("learn/me").await["me"]["id"].clone();
    let (first, second) = (id(&mut omar).await, id(&mut lina).await);
    office.yes(&format!("PUT office/people/{first}"), json!({ "open": false })).await;
    office.yes(&format!("PUT office/people/{second}"), json!({ "courses": [] })).await;
    noor.yes("POST learn/leave", Value::Null).await;
    assert_eq!(omar.no(&format!("GET {}", page(class, "")), Value::Null).await.0, 401);
    assert_eq!(lina.no(&format!("GET {}", page(class, "")), Value::Null).await.0, 403);
    assert_eq!(lina.no(&format!("POST {}", page(class, "/heard")), json!({ "from": 0, "to": 9 })).await.0, 403);
    let mut stays = lines.pop().unwrap();
    for line in lines {
        assert_eq!(line.end().await.0, 4003);
    }
    stays.wait(300).await;
    desk.wait(50).await;
    assert_eq!((stays.closed, desk.closed), (None, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepared_class_plays_by_the_clock() {
    let house = House::open().await;
    let mut office = house.signed_in("office", "office").await;
    // It begins as soon as the house has looked at the clock for the first time.
    let begin = Instant::now();
    let (class, slug) = loop {
        let on = office.get("office/home").await["on"].clone();
        let (script, _) = house.app.content.on(seconds())[0];
        if let Some(class) = on.as_array().unwrap().iter().find(|class| class["title"] == script.title.as_str()) {
            break (class["id"].as_i64().unwrap(), script.slug);
        }
        assert!(begin.elapsed() < Duration::from_secs(20), "{} does not begin", script.title);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mut window = office.line("office", class, "x").await;
    window.until("the voice", |line| (0..2).all(|lane| line.lanes[lane].len() >= line.ends[lane])).await;
    let before = window.lanes[VOICE].len();
    window.until("more of it", |line| line.lanes[VOICE].len() > before).await;
    // The start page has the same class, for everybody, and as files.
    for (lane, name) in [(BOARD, "board"), (VOICE, "voice"), (GUEST, "guest")] {
        let whole = house.browser().file(&format!("front/{slug}/{name}")).await;
        assert!(whole.starts_with(&window.lanes[lane]), "{slug} {name}");
    }
    window.until("some learners", |line| line.view["here"].as_u64() > Some(3)).await;
    // Nobody writes into it, not even the teacher whose course it is.
    let teacher: String = house
        .app
        .db()
        .query_row(
            "SELECT login FROM classes JOIN courses ON courses.id = course JOIN people ON people.id = teacher
             WHERE classes.id = ?1",
            [class],
            |row| row.get(0),
        )
        .unwrap();
    let mut desk = house.signed_in("teach", &teacher).await.line("teach", class, "laptop").await;
    assert_eq!(desk.pens, [0, 0, 0, 0]);
    desk.say(json!({ "pen": BOARD })).await;
    desk.say(json!("end")).await;
    desk.until("the board", |line| line.lanes[BOARD].len() >= line.ends[BOARD]).await;
    desk.wait(300).await;
    assert_eq!((desk.closed, desk.pens[BOARD]), (None, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_class_that_was_left_open_is_closed() {
    let house = House::empty().await;
    let (moon, bread) = (house.course("moon"), house.course("bread"));
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let mut tom = house.somebody("teach", "Tom Berg", &[bread]);
    let omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let (left, mut desk) = mona.begin(moon, "Left open").await;
    let _phone = omar.line("learn", left, "phone").await;
    desk.until("a learner", |line| line.view["here"] == 1).await;
    let (busy, mut other) = tom.begin(bread, "Still busy").await;
    teach(&mut desk, 3).await;
    teach(&mut other, 3).await;
    // Three hours later.
    house.sql("UPDATE classes SET began = began - 10800000 WHERE id = ?1", [left]);
    tidy(&house.app).unwrap();
    let told = mona.get(&format!("teach/classes/{left}")).await;
    assert_eq!((&told["state"], &told["most"]), (&json!("over"), &json!(1)));
    assert!((1..=3).contains(&told["long"].as_i64().unwrap()), "it is as long as what is in it: {}", told["long"]);
    // A window that was forgotten as well hears that it is over.
    assert_eq!(desk.end().await.0, 4000);
    assert_eq!(tom.get(&format!("teach/classes/{busy}")).await["state"], "on");
    teach(&mut other, 1).await;
    // The teacher is free again.
    mona.begin(moon, "The next one").await;
}
