//! The front office: accounts, the timetable, and what is thrown away.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;

use common::{Browser, House};
use rusqlite::params;
use sabbura_server::app::{DAY, OURS, seconds, tidy};
use serde_json::{Value, json};

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

#[tokio::test]
async fn accounts_are_made_from_a_list_of_names() {
    let house = House::empty().await;
    let mut office = house.signed_in("office", "office").await;
    let [moon, bread] = ["moon", "bread"].map(|slug| house.course(slug));
    let names = ["Noor Al Ali", "  Noor   Ali ", "", "ليلى حداد", "Bo"];
    let add = json!({ "site": "learn", "names": names, "courses": [moon, bread, 9_999] });
    let slips = office.yes("POST office/people", add).await["slips"].clone();
    let told: Vec<(&str, &str)> =
        list(&slips).iter().map(|slip| (slip["name"].as_str().unwrap(), slip["login"].as_str().unwrap())).collect();
    let wanted = [("Noor Al Ali", "noor.ali"), ("Noor Ali", "noor.ali2"), ("ليلى حداد", "learner"), ("Bo", "bo1")];
    assert_eq!(told, wanted);
    // Every slip opens the door, and only this one.
    let passwords: Vec<&str> = list(&slips).iter().map(|slip| slip["password"].as_str().unwrap()).collect();
    for (i, (_, login)) in told.iter().enumerate() {
        let wrong = json!({ "login": login, "password": passwords[(i + 1) % 4] });
        assert_eq!(house.browser().no("POST learn/enter", wrong).await.0, 401);
        house.browser().enter("learn", login, passwords[i]).await;
    }
    // They are shown once, and nobody can look them up afterwards.
    let people = office.get("office/people").await;
    assert_eq!(list(&people["people"]).len(), 4);
    let known = people.to_string() + &office.get(&format!("office/people/{}", slips[0]["id"])).await.to_string();
    assert!(passwords.iter().all(|password| !known.contains(password)) && !known.contains("argon"));
    assert_eq!(people["people"][1]["courses"], json!([moon, bread]));

    // A lost slip is replaced. The old one opens nothing any more, and whoever was in with it is out.
    let noor = list(&slips)[0].clone();
    let mut finder = house.browser();
    finder.enter("learn", "noor.ali", passwords[0]).await;
    let new = office.yes(&format!("POST office/people/{}/password", noor["id"]), Value::Null).await["slips"][0].clone();
    assert_eq!(finder.no("GET learn/me", Value::Null).await.0, 401);
    assert_eq!(finder.no("POST learn/enter", json!({ "login": "noor.ali", "password": passwords[0] })).await.0, 401);
    finder.enter("learn", "noor.ali", new["password"].as_str().unwrap()).await;

    let many = |count: usize| (0..count).map(|n| format!("Learner {n}")).collect::<Vec<_>>();
    for (site, names, status) in [
        ("learn", vec![], 409),
        ("learn", vec!["  ".to_string()], 409),
        ("learn", many(41), 409),
        ("learn", vec!["x".repeat(49)], 409),
        ("office", many(1), 404),
        ("kitchen", many(1), 404),
    ] {
        let told = office.no("POST office/people", json!({ "site": site, "names": names })).await;
        assert_eq!(told.0, status, "{site} {}", names.len());
    }
    assert_eq!(list(&office.get("office/people").await["people"]).len(), 4, "a list is taken whole or not at all");

    // A teacher gets the courses of another one, and gives them back.
    let add = json!({ "site": "teach", "names": ["Tom Berg"] });
    let tom = office.yes("POST office/people", add).await["slips"][0]["id"].clone();
    office.yes(&format!("PUT office/people/{tom}"), json!({ "name": "Tom Berger", "courses": [moon] })).await;
    office.yes(&format!("PUT office/courses/{bread}"), json!({ "teacher": tom })).await;
    let teachers = async |office: &mut Browser| {
        let courses = office.get("office/courses").await["courses"].clone();
        list(&courses).iter().filter(|course| course["teacherName"] == "Tom Berger").count()
    };
    assert_eq!(teachers(&mut office).await, 2);
    let learner = office.no(&format!("PUT office/courses/{bread}"), json!({ "teacher": noor["id"] })).await;
    assert_eq!(learner, (409, "This is not a teacher.".into()));
    office.yes(&format!("PUT office/courses/{bread}"), json!({ "teacher": 0 })).await;
    office.yes(&format!("PUT office/people/{tom}"), json!({ "courses": [] })).await;
    assert_eq!(teachers(&mut office).await, 0);
}

#[tokio::test]
async fn nobody_is_in_two_rooms_at_once() {
    let house = House::empty().await;
    house.sql("DELETE FROM classes", []);
    let mut office = house.signed_in("office", "office").await;
    let [moon, sound, bread] = ["moon", "sound", "bread"].map(|slug| house.course(slug));
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon, sound]);
    house.somebody("teach", "Tom Berg", &[bread]);
    for name in ["Omar Aziz", "Lina Saab"] {
        house.somebody("learn", name, &[moon, bread]);
    }
    // Noon in Dubai, in three days.
    let noon = (seconds() / DAY + 3) * DAY + 8 * 3600;
    let new = |course: i64, minutes: i64| json!({ "course": course, "title": "A class", "starts": noon + minutes * 60, "minutes": 45 });
    let first = office.yes("POST office/classes", new(moon, 0)).await;
    assert_eq!(first["against"], json!([]));

    // Mona has it already. The learners of the moon are only told about it, because the office knows best.
    let taken = (409, "The teacher has another class at this time.".to_string());
    assert_eq!(office.no("POST office/classes", new(sound, 44)).await, taken);
    assert_eq!(
        mona.no("POST teach/classes", new(sound, -44)).await,
        (409, "You have another class at this time.".into())
    );
    let second = office.yes("POST office/classes", new(bread, 30)).await;
    let against = &second["against"][0];
    assert_eq!((&against["what"], &against["count"], &against["class"]), (&json!("learners"), &json!(2), &first["id"]));
    let third = mona.yes("POST teach/classes", new(sound, 45)).await;
    assert_eq!(third["against"], json!([]), "one after the other is no clash, and nobody hears about sound and bread");

    let clashes = office.get("office/home").await["clashes"].clone();
    assert_eq!(
        (list(&clashes).len(), &clashes[0]["one"]["class"], &clashes[0]["other"]["class"]),
        (1, &first["id"], &second["id"])
    );
    let (from, to) = (noon - DAY, noon + DAY);
    let week = office.get(&format!("office/timetable?from={from}&to={to}")).await;
    assert_eq!((list(&week["classes"]).len(), &week["clashes"]), (3, &clashes));
    assert_eq!(
        office.no(&format!("GET office/timetable?from={from}&to={}", from + 41 * DAY), Value::Null).await.0,
        409
    );

    // The office asks for the next good times, and takes the first one.
    let ask = |class: &Value| format!("office/free?class={class}&course={bread}&starts={}&minutes=45", noon + 1800);
    let told = office.get(&ask(&second["id"])).await;
    assert_eq!(list(&told["against"]).len(), 1);
    let free: Vec<i64> = list(&told["free"]).iter().map(|at| at.as_i64().unwrap()).collect();
    assert_eq!(free, [3600, 5400, 7200, 9000].map(|later| noon + later));
    let put = json!({ "course": bread, "title": "Moved", "starts": free[0], "minutes": 45 });
    let moved = office.yes(&format!("PUT office/classes/{}", second["id"]), put).await;
    assert_eq!(moved["against"], json!([]));
    assert_eq!(office.get("office/home").await["clashes"], json!([]));
    // Nobody wants a class in the middle of the night.
    let late = noon + 10 * 3600;
    let told = office.get(&format!("office/free?course={moon}&starts={late}&minutes=45")).await;
    let hour = |at: &Value| (at.as_i64().unwrap() + 4 * 3600) % DAY / 3600;
    assert!(list(&told["free"]).iter().all(|at| (9..=21).contains(&hour(at))), "{}", told["free"]);
    for (starts, minutes) in [(i64::MAX, 45), (i64::MIN, 45), (noon, i64::MAX), (noon, -5)] {
        office.get(&format!("office/free?course={moon}&starts={starts}&minutes={minutes}")).await;
    }

    // A class that has begun stays where it is.
    let id = first["id"].clone();
    mona.yes(&format!("POST teach/classes/{id}/begin"), Value::Null).await;
    assert_eq!(office.no(&format!("DELETE office/classes/{id}"), Value::Null).await.0, 409);
    assert_eq!(office.no(&format!("PUT office/classes/{id}"), new(moon, 600)).await.0, 409);
    office.yes(&format!("DELETE office/classes/{}", second["id"]), Value::Null).await;
    for (minutes, starts) in [(4, noon), (181, noon), (45, seconds() - 3600), (45, seconds() + 400 * DAY)] {
        let wrong = json!({ "course": moon, "title": "A class", "starts": starts, "minutes": minutes });
        assert_eq!(office.no("POST office/classes", wrong).await.0, 409, "{minutes} minutes at {starts}");
    }
}

#[tokio::test]
async fn a_course_without_a_teacher_is_in_nobodys_way() {
    let house = House::empty().await;
    let mut office = house.signed_in("office", "office").await;
    let home = office.get("office/home").await;
    assert_eq!((list(&home["alone"]).len(), &home["clashes"]), (6, &json!([])));
    house.sql("DELETE FROM classes", []);
    let starts = seconds() + DAY;
    let mut classes = Vec::new();
    for slug in ["moon", "bread"] {
        let new = json!({ "course": house.course(slug), "title": slug, "starts": starts, "minutes": 45 });
        let told = office.yes("POST office/classes", new).await;
        assert_eq!(told["against"], json!([]));
        classes.push(told["id"].as_i64().unwrap());
    }
    assert_eq!(office.get("office/home").await["clashes"], json!([]));
    // As soon as somebody teaches both of them, they cannot both be right.
    house.somebody("teach", "Mona Saleh", &[house.course("moon"), house.course("bread")]);
    let clashes = office.get("office/home").await["clashes"].clone();
    assert_eq!((list(&clashes).len(), &clashes[0]["other"]["what"]), (1, &json!("teacher")));
    // A lesson of another course has nothing to do with this one.
    let lesson: i64 = house.one("SELECT min(id) FROM lessons WHERE course = ?1", [house.course("sound")]);
    let new = json!({ "course": house.course("moon"), "lesson": lesson, "title": "Moon", "starts": starts + DAY, "minutes": 45 });
    let id = office.yes("POST office/classes", new).await["id"].clone();
    let week = office.get(&format!("office/timetable?from={}&to={}", starts, starts + 2 * DAY)).await;
    let class = list(&week["classes"]).iter().find(|class| class["id"] == id).unwrap();
    assert!(class["lesson"].is_null());
}

#[tokio::test]
async fn old_practice_schools_are_thrown_away() {
    let house = House::with(|config| config.keep_days = 3).await;
    let (mut old, mut new) = (house.browser(), house.browser());
    let mut keys = Vec::new();
    for browser in [&mut old, &mut new] {
        let key = browser.yes("POST practice", json!({})).await["key"].clone();
        browser.yes("POST teach/practice", json!({ "key": key })).await;
        keys.push(key);
    }
    let count = |sql: &str| house.one::<i64>(sql, []);
    let course = old.get("teach/home").await["courses"][0]["id"].as_i64().unwrap();
    let (class, line) = old.begin(course, "For nobody").await;
    let folder = house.app.config.state.join("classes").join(class.to_string());
    assert!(folder.join("board").exists());
    drop(line);
    house.sql("UPDATE schools SET seen = seen - 4 * 86400 WHERE key IS NULL OR key = ?1", [keys[0].as_str().unwrap()]);
    house.sql("UPDATE schools SET seen = seen - 2 * 86400 WHERE key = ?1", [keys[1].as_str().unwrap()]);
    let certificates = count("SELECT count(*) FROM certificates WHERE school = 1");
    tidy(&house.app).unwrap();
    assert_eq!((count("SELECT count(*) FROM schools"), folder.exists()), (2, false));
    assert_eq!(count("SELECT count(*) FROM classes WHERE course NOT IN (SELECT id FROM courses)"), 0);
    assert_eq!(count("SELECT count(*) FROM people WHERE school NOT IN (SELECT id FROM schools)"), 0);
    assert_eq!(old.no("GET teach/home", Value::Null).await.0, 401);
    assert_eq!(old.no("POST teach/practice", json!({ "key": keys[0] })).await.0, 404);
    new.get("teach/home").await;
    assert_eq!(count("SELECT count(*) FROM certificates WHERE school = 1"), certificates, "our own school stays");
}

#[tokio::test]
async fn the_next_two_weeks_are_always_planned() {
    let house = House::open().await;
    let planned = |days: i64| {
        let sql = "SELECT count(*) FROM classes JOIN courses ON courses.id = course
                   WHERE school = ?1 AND lesson IS NOT NULL AND script IS NULL AND starts > ?2 AND starts <= ?3";
        let from = seconds() + (days - 1) * DAY;
        house.one::<i64>(sql, params![OURS, from, from + DAY])
    };
    let weeks = |from: i64| (from..from + 7).map(planned).sum::<i64>();
    assert_eq!((weeks(1), weeks(8)), (7, 7));
    // The office takes one out, and it does not come back by itself.
    house.sql(
        "DELETE FROM classes WHERE id = (SELECT id FROM classes WHERE starts > ?1 AND lesson IS NOT NULL ORDER BY starts LIMIT 1)",
        [seconds()],
    );
    tidy(&house.app).unwrap();
    assert_eq!((weeks(1), weeks(8)), (6, 7));
    // A week goes by.
    house.sql("UPDATE classes SET starts = starts - 604800 WHERE script IS NULL", []);
    tidy(&house.app).unwrap();
    assert_eq!((weeks(1), weeks(8)), (7, 7));
    let again: Vec<i64> = {
        let db = house.app.db();
        let mut ask = db.prepare("SELECT count(*) FROM classes WHERE script IS NULL GROUP BY course, starts").unwrap();
        ask.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert!(again.iter().all(|count| *count == 1), "something was planned twice");
}

#[tokio::test]
async fn a_new_school_has_a_past_and_something_to_do() {
    let house = House::open().await;
    let mut office = house.signed_in("office", "office").await;
    let home = office.get("office/home").await;
    let clash = &home["clashes"][0];
    assert_eq!((list(&home["clashes"]).len(), &clash["other"]["title"]), (1, &json!("Bring your own dough")));
    assert!(clash["other"]["count"].as_i64().unwrap() > 0);
    let days: Vec<(i64, i64)> = serde_json::from_value(home["days"].clone()).unwrap();
    assert!(days.len() > 14 && days.iter().all(|(day, _)| (0..21).contains(day)), "{days:?}");
    assert!((1..=12).contains(&list(&home["away"]).len()));
    // Nobody has learned anything after they were here last, and nobody was there before the course.
    for odd in [
        "answers JOIN people ON people.id = person WHERE at > seen",
        "done JOIN people ON people.id = person WHERE at > seen",
        "heard JOIN people ON people.id = person WHERE at > seen",
        "certificates JOIN people ON people.id = person WHERE at > seen",
        "enrolled JOIN people ON people.id = person WHERE at < made",
        "answers JOIN questions ON questions.id = question JOIN enrolled USING (person, course) WHERE answers.at < enrolled.at",
        "heard JOIN classes ON classes.id = class LEFT JOIN enrolled USING (person, course)
         WHERE enrolled.at IS NULL OR enrolled.at > starts OR heard.at < starts",
        "certificates JOIN done USING (person) JOIN lessons ON lessons.id = lesson AND lessons.course = certificates.course
         WHERE done.at > certificates.at",
        "certificates JOIN heard USING (person) JOIN classes ON classes.id = class AND classes.course = certificates.course
         WHERE ended / 1000 > certificates.at",
        "certificates WHERE minutes = 0 AND course IN (SELECT course FROM classes WHERE script IS NOT NULL)",
    ] {
        assert_eq!(house.one::<i64>(&format!("SELECT count(*) FROM {odd}"), []), 0, "{odd}");
    }
    let titles = office.get("office/courses").await["courses"][0]["titles"].clone();
    assert!(titles[0]["id"].is_i64() && titles[0]["title"].is_string());
}

#[tokio::test]
async fn the_key_of_the_school_is_made_once() {
    let house = House::empty().await;
    let key = house.browser().get("front").await["key"].clone();
    let ground = house.leave();
    assert_eq!(fs::read(ground.path().join("signing.key")).unwrap().len(), 32);
    let house = House::again(ground, |config| config.empty = true).await;
    assert_eq!(house.browser().get("front").await["key"], key);
}
