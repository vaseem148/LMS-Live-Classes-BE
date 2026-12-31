//! The doors of the three websites, and who gets through them.
#![allow(clippy::unwrap_used)]

mod common;

use common::{House, letter};
use futures_util::future::join_all;
use sabbura_server::{
    Config, PASSWORD,
    app::{App, tidy},
};
use serde_json::{Value, json};

#[tokio::test]
async fn a_wrong_password_opens_nothing() {
    let house = House::open().await;
    let mut browser = house.browser();
    let doors = browser.get("doors").await;
    assert_eq!((&doors["accounts"]["learn"], &doors["password"]), (&json!("noor.rahman"), &json!(PASSWORD)));

    // An ID that does not exist sounds the same as a wrong password.
    let wrong = "The ID or the password is not right.".to_string();
    for login in ["noor.rahman", "nobody", ""] {
        let told = browser.no("POST learn/enter", json!({ "login": login, "password": "sponge-and-chalk" })).await;
        assert_eq!(told, (401, wrong.clone()), "{login}");
    }
    // A teacher is nobody at the door of the learners.
    let teacher = json!({ "login": "mariam.haddad", "password": PASSWORD });
    assert_eq!(browser.no("POST learn/enter", teacher.clone()).await.0, 401);
    browser.yes("POST teach/enter", teacher).await;

    for _ in 0..9 {
        browser.no("POST learn/enter", json!({ "login": "noor.rahman", "password": "guess" })).await;
    }
    let right = json!({ "login": " Noor.Rahman ", "password": PASSWORD });
    let (status, text) = browser.no("POST learn/enter", right).await;
    assert_eq!((status, text.as_str()), (429, "Too many wrong passwords. Please wait ten minutes."));
    // The others in the same building can still come in.
    browser.enter("office", "office", PASSWORD).await;
    assert_eq!(browser.no("GET learn/home", Value::Null).await, (401, "Please sign in first.".into()));
}

#[tokio::test]
async fn forty_guesses_at_once_are_not_all_the_first_one() {
    let house = House::open().await;
    let guess = json!({ "login": "noor.rahman", "password": "guess" }).to_string();
    let head = [("content-type", "application/json")];
    let all = (0..40).map(|_| letter(house.at, "POST /api/learn/enter", &head, guess.as_bytes()));
    let told: Vec<u16> = join_all(all).await.iter().map(|reply| reply.status).collect();
    // Four are looked at side by side, so three more than ten can slip in.
    let looked_at = told.iter().filter(|status| **status == 401).count();
    assert!((10..=13).contains(&looked_at) && told.iter().all(|status| [401, 429].contains(status)), "{told:?}");
}

#[tokio::test]
async fn a_first_password_has_to_be_changed() {
    let house = House::open().await;
    let mut office = house.signed_in("office", "office").await;
    let moon = house.course("moon");
    let made =
        office.yes("POST office/people", json!({ "site": "learn", "names": ["Lina Saab"], "courses": [moon] })).await;
    let (login, first) = ("lina.saab", made["slips"][0]["password"].as_str().unwrap());
    assert_eq!(made["slips"][0]["login"], login);

    let (mut lina, mut thief) = (house.browser(), house.browser());
    assert_eq!(lina.enter("learn", login, first).await["me"]["fresh"], true);
    thief.enter("learn", login, first).await;
    let closed = (403, "Please choose a password of your own first.".to_string());
    assert_eq!(lina.no("GET learn/home", Value::Null).await, closed);
    let class = house.one("SELECT max(id) FROM classes", []);
    assert_eq!(lina.try_line("learn", class, "phone").await.err(), Some(403));

    for (old, new, why) in [
        (first, "short", "A password has at least eight characters."),
        ("something", "umbrella stand", "The old password is not right."),
    ] {
        assert_eq!(lina.no("POST learn/password", json!({ "old": old, "new": new })).await, (409, why.into()));
    }
    let changed = lina.yes("POST learn/password", json!({ "old": first, "new": "umbrella stand" })).await;
    assert_eq!(changed["me"]["fresh"], false);
    assert_eq!(lina.get("learn/home").await["courses"][0]["joined"].as_i64().map(|at| at > 0), Some(true));
    // Whoever has found the slip is out, and stays out.
    assert_eq!(thief.no("GET learn/me", Value::Null).await.0, 401);
    assert_eq!(thief.no("POST learn/enter", json!({ "login": login, "password": first })).await.0, 401);
    // Nor can somebody at her computer try out what the new one is.
    let guess = json!({ "old": "hat stand", "new": "only for me" });
    for _ in 0..8 {
        assert_eq!(lina.no("POST learn/password", guess.clone()).await.0, 409);
    }
    assert_eq!(lina.no("POST learn/password", guess).await.0, 429);

    // The accounts that everybody uses keep the password that everybody knows.
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    for (browser, site) in [(&mut noor, "learn"), (&mut office, "office")] {
        let change = json!({ "old": PASSWORD, "new": "only for me" });
        assert_eq!(browser.no(&format!("POST {site}/password"), change).await.0, 409);
    }
}

#[tokio::test]
async fn every_website_has_a_cookie_of_its_own() {
    let house = House::open().await;
    let mut browser = house.browser();
    for (site, login) in [("learn", "noor.rahman"), ("teach", "mariam.haddad"), ("office", "office")] {
        browser.enter(site, login, PASSWORD).await;
    }
    // All three of them at the same time, in one browser.
    for (site, name) in [("learn", "Noor Rahman"), ("teach", "Mariam Haddad"), ("office", "Front office")] {
        assert_eq!(browser.get(&format!("{site}/me")).await["me"]["name"], name);
        assert!(browser.get(&format!("{site}/home")).await["now"].is_i64());
    }
    // The key to one door does not turn in another one.
    let token = browser.cookies["learn"].clone();
    for site in ["teach", "office"] {
        browser.cookies.insert(site.into(), token.clone());
        for page in ["me", "home"] {
            assert_eq!(browser.no(&format!("GET {site}/{page}"), Value::Null).await.0, 401, "{site}/{page}");
        }
    }
    assert_eq!(browser.no("GET kitchen/home", Value::Null).await.0, 404);
    // The files know only what cannot be used at a door.
    let db = house.app.db();
    let known: Vec<Vec<u8>> =
        db.prepare("SELECT mark FROM visits").unwrap().query_map([], |row| row.get(0)).unwrap().flatten().collect();
    assert!(!known.is_empty() && known.iter().all(|mark| mark.len() == 32 && !mark.starts_with(token.as_bytes())));
}

#[tokio::test]
async fn a_learner_does_not_get_behind_the_desk() {
    let house = House::open().await;
    let noor = house.signed_in("learn", "noor.rahman").await;
    let token = noor.cookies["learn"].clone();
    let moon = house.course("moon");
    for (site, line) in [
        ("teach", "GET teach/home".to_string()),
        ("teach", format!("GET teach/courses/{moon}")),
        ("teach", "POST teach/classes".to_string()),
        ("office", "GET office/people".to_string()),
        ("office", "POST office/people".to_string()),
        ("office", format!("PUT office/courses/{moon}")),
        ("office", "GET office/certificates".to_string()),
    ] {
        let (method, path) = line.split_once(' ').unwrap();
        // With the own cookie, with the own token under another name, and with both.
        for cookie in [
            format!("sabbura-learn={token}"),
            format!("sabbura-{site}={token}"),
            format!("sabbura-learn={token}; sabbura-{site}={token}"),
        ] {
            let head = [("cookie", cookie.as_str()), ("content-type", "application/json")];
            let reply = letter(house.at, &format!("{method} /api/{path}"), &head, b"{}").await;
            assert_eq!(reply.status, 401, "{line} with {cookie}");
        }
    }
    // Teachers keep their hands off the courses of others, and off the office.
    let mut mariam = house.signed_in("teach", "mariam.haddad").await;
    let bread = house.course("bread");
    for (line, body) in [
        (format!("GET teach/courses/{bread}"), Value::Null),
        (format!("POST teach/courses/{bread}"), json!({ "line": "Bread is mine now." })),
        (format!("POST teach/courses/{bread}/lessons"), json!({ "title": "My bread" })),
        ("POST teach/classes".to_string(), json!({ "course": bread, "title": "Bread", "minutes": 30 })),
    ] {
        assert_eq!(mariam.no(&line, body).await.0, 404, "{line}");
    }
    mariam.get(&format!("teach/courses/{moon}")).await;
}

#[tokio::test]
async fn a_practice_school_opens_with_its_key() {
    let house = House::with(|config| config.most = 2).await;
    let mut browser = house.browser();
    let key = browser.yes("POST practice", json!({})).await["key"].clone();
    assert!(key.as_str().unwrap().len() >= 20);
    for (site, name) in [("learn", "Noor Rahman"), ("teach", "Mariam Haddad"), ("office", "Front office")] {
        let told = browser.yes(&format!("POST {site}/practice"), json!({ "key": key })).await;
        assert_eq!((&told["me"]["name"], &told["school"]["practice"]), (&json!(name), &key));
        assert_eq!(browser.get(&format!("{site}/me")).await, told);
    }
    // Whoever comes back with the key finds the same school, on another computer as well.
    let courses = browser.get("learn/home").await["courses"].clone();
    let id = courses.as_array().unwrap().iter().find(|course| course["joined"].is_null()).unwrap()["id"].clone();
    browser.yes(&format!("POST learn/courses/{id}/join"), Value::Null).await;
    let mut other = house.browser();
    assert_eq!(other.yes("POST practice", json!({ "key": key })).await["key"], key);
    other.yes("POST learn/practice", json!({ "key": key })).await;
    assert!(other.get(&format!("learn/courses/{id}")).await["joined"].is_i64());

    let closed = (404, "This practice school is closed.".to_string());
    assert_eq!(other.no("POST learn/practice", json!({ "key": "aaaabbbbccccddddeeeeff" })).await, closed);
    assert_eq!(other.no("POST learn/practice", json!({ "key": null })).await, closed);
    // A key that is not known any more gets a new school, and when all of them are taken, a kind word.
    let new = other.yes("POST practice", json!({ "key": "aaaabbbbccccddddeeeeff" })).await["key"].clone();
    assert_ne!(new, key);
    assert_eq!(other.no("POST practice", json!({})).await.0, 503);
    assert_eq!(other.yes("POST practice", json!({ "key": new })).await["key"], new);
}

#[tokio::test]
async fn a_slip_from_a_practice_school_opens_that_school() {
    let house = House::open().await;
    let mut guest = house.browser();
    let key = guest.yes("POST practice", json!({})).await["key"].clone();
    let other = guest.yes("POST practice", json!({})).await["key"].clone();
    guest.yes("POST office/practice", json!({ "key": key })).await;
    let new = json!({ "site": "learn", "names": ["Lina Saab"], "courses": [] });
    let slip = guest.yes("POST office/people", new.clone()).await["slips"][0].clone();
    assert_eq!(slip["login"], "lina.saab");

    let mut lina = house.browser();
    let first = json!({ "login": "lina.saab", "password": slip["password"] });
    let with = |letter: &Value, key: &Value| {
        let mut letter = letter.clone();
        letter["key"] = key.clone();
        letter
    };
    let wrong = (401, "The ID or the password is not right.".to_string());
    assert_eq!(lina.no("POST learn/enter", first.clone()).await, wrong);
    for key in [&Value::Null, &other, &json!("aaaabbbbccccddddeeeeff")] {
        assert_eq!(lina.no("POST learn/enter", with(&first, key)).await, wrong, "{key}");
    }
    assert_eq!(lina.no("POST teach/enter", with(&first, &key)).await, wrong);
    let told = lina.yes("POST learn/enter", with(&first, &key)).await;
    assert_eq!((&told["me"]["fresh"], &told["school"]["practice"]), (&json!(true), &key));
    assert_eq!(lina.no("GET learn/home", Value::Null).await.0, 403);
    lina.yes("POST learn/password", json!({ "old": slip["password"], "new": "umbrella stand" })).await;
    let people = guest.get("office/people").await["people"].clone();
    assert!(people.as_array().unwrap().iter().any(|one| one["id"] == told["me"]["id"]));
    assert_eq!(lina.get("learn/home").await["courses"][0]["joined"], Value::Null);

    // Somebody in our own school has the same ID, and one day the same password. Then it is our door that opens.
    let mut office = house.signed_in("office", "office").await;
    let slip = office.yes("POST office/people", new).await["slips"][0].clone();
    let (mut ours, second) = (house.browser(), json!({ "login": "lina.saab", "password": "umbrella stand" }));
    ours.enter("learn", "lina.saab", slip["password"].as_str().unwrap()).await;
    assert_eq!(lina.yes("POST learn/enter", with(&second, &key)).await["school"]["practice"], key);
    ours.yes("POST learn/password", json!({ "old": slip["password"], "new": "umbrella stand" })).await;
    assert_eq!(lina.yes("POST learn/enter", with(&second, &key)).await["school"]["practice"], Value::Null);
}

#[tokio::test]
async fn a_practice_school_is_no_place_to_guess_our_passwords() {
    let house = House::open().await;
    let mut guest = house.browser();
    let key = guest.yes("POST practice", json!({})).await["key"].clone();
    guest.yes("POST office/practice", json!({ "key": key })).await;
    let new = json!({ "site": "learn", "names": ["Lina Saab"], "courses": [] });
    let slip = guest.yes("POST office/people", new).await["slips"][0].clone();
    // The door to the practice school opens each time, but each time it was a wrong password for our school as well.
    let enter = json!({ "login": "lina.saab", "password": slip["password"], "key": key });
    for _ in 0..10 {
        guest.yes("POST learn/enter", enter.clone()).await;
    }
    assert_eq!(guest.no("POST learn/enter", enter).await.0, 429);
}

#[tokio::test]
async fn two_practice_schools_never_see_each_other() {
    let house = House::open().await;
    let (mut mine, mut theirs) = (house.browser(), house.browser());
    for browser in [&mut mine, &mut theirs] {
        let key = browser.yes("POST practice", json!({})).await["key"].clone();
        for site in ["learn", "teach", "office"] {
            browser.yes(&format!("POST {site}/practice"), json!({ "key": key })).await;
        }
    }
    // Everything of the one school that has a number, asked for in the other one.
    let courses = theirs.get("learn/home").await["courses"].clone();
    let course = courses.as_array().unwrap().iter().find(|course| course["slug"] == "moon").unwrap()["id"].clone();
    let page = theirs.get(&format!("learn/courses/{course}")).await;
    let lesson = page["lessons"][0]["id"].clone();
    let question = theirs.get(&format!("learn/lessons/{lesson}")).await["questions"][0]["id"].clone();
    let past = page["classes"].as_array().unwrap().iter().find(|class| class["state"] == "over").unwrap()["id"].clone();
    let next = page["classes"].as_array().unwrap().iter().find(|class| class["state"] == "planned").unwrap();
    let (next, starts) = (next["id"].clone(), next["starts"].clone());
    let person = theirs.get("office/people").await["people"][0]["id"].clone();
    let paper = theirs.get("office/certificates").await["certificates"][0]["number"].as_str().unwrap().to_string();
    let when = json!({ "course": course, "title": "Mine", "starts": starts, "minutes": 30 });
    for (line, body) in [
        (format!("GET learn/courses/{course}"), Value::Null),
        (format!("POST learn/courses/{course}/join"), Value::Null),
        (format!("GET learn/lessons/{lesson}"), Value::Null),
        (format!("POST learn/lessons/{lesson}/done"), Value::Null),
        (format!("POST learn/questions/{question}"), json!({ "given": {} })),
        (format!("GET learn/classes/{past}"), Value::Null),
        (format!("GET learn/classes/{past}/lane/voice"), Value::Null),
        (format!("GET teach/courses/{course}"), Value::Null),
        (format!("PUT teach/lessons/{lesson}"), json!({ "title": "Mine" })),
        (format!("DELETE teach/questions/{question}"), Value::Null),
        (format!("GET teach/classes/{past}"), Value::Null),
        (format!("POST teach/classes/{next}/begin"), Value::Null),
        (format!("DELETE teach/classes/{next}"), Value::Null),
        (format!("GET office/people/{person}"), Value::Null),
        (format!("PUT office/people/{person}"), json!({ "open": false })),
        (format!("PUT office/courses/{course}"), json!({ "pass": 10 })),
        ("POST office/classes".to_string(), when.clone()),
        (format!("PUT office/classes/{next}"), when.clone()),
        (format!("DELETE office/classes/{next}"), Value::Null),
        (format!("GET office/free?course={course}&starts={starts}&minutes=30"), Value::Null),
        (format!("POST office/certificates/{paper}/back"), json!({ "why": "I can." })),
    ] {
        assert_eq!(mine.no(&line, body).await.0, 404, "{line}");
    }
    assert_eq!(mine.try_line("office", next.as_i64().unwrap(), "x").await.err(), Some(404));
    // Lists of people do not mix either, and somebody cannot be put into a course of another school.
    let people =
        |all: &Value| all["people"].as_array().unwrap().iter().map(|one| one["id"].as_i64()).collect::<Vec<_>>();
    let (all, others) = (people(&mine.get("office/people").await), people(&theirs.get("office/people").await));
    assert!(all.len() > 50 && all.iter().all(|id| !others.contains(id)));
    let id = all[0].unwrap();
    mine.yes(&format!("PUT office/people/{id}"), json!({ "courses": [course] })).await;
    assert_eq!(mine.get(&format!("office/people/{id}")).await["courses"], json!([]));
}

#[tokio::test]
async fn leaving_ends_the_visit() {
    let house = House::open().await;
    let mut here = house.signed_in("learn", "noor.rahman").await;
    let there = house.signed_in("learn", "noor.rahman").await;
    // Somebody has copied the cookie.
    let mut copy = here.clone();
    copy.get("learn/home").await;
    here.yes("POST learn/leave", Value::Null).await;
    assert!(here.cookies.is_empty());
    for browser in [&mut here, &mut copy] {
        assert_eq!(browser.no("GET learn/home", Value::Null).await.0, 401);
    }
    let mut there = there;
    there.get("learn/home").await;
    // Whoever comes in again gets another cookie, and the one before is worth nothing.
    let mut old = there.clone();
    there.enter("learn", "noor.rahman", PASSWORD).await;
    assert_eq!(old.no("GET learn/me", Value::Null).await.0, 401);
    // A visit that nobody uses for a month is over.
    house.sql("UPDATE visits SET seen = seen - 31 * 86400", []);
    tidy(&house.app).unwrap();
    assert_eq!(there.no("GET learn/me", Value::Null).await.0, 401);
}

#[tokio::test]
async fn another_website_cannot_use_our_cookies() {
    let house = House::open().await;
    let noor = house.signed_in("learn", "noor.rahman").await;
    let cookie = noor.cookie("learn");
    let home = format!("http://{}", house.at);
    for (origin, status) in [(home.as_str(), 200), ("https://evil.example", 403), ("null", 403)] {
        let head = [("cookie", cookie.as_str()), ("origin", origin), ("content-type", "application/json")];
        let (home, new) = ("GET /api/learn/home", "POST /api/practice");
        assert_eq!(letter(house.at, home, &head, b"").await.status, status, "{origin}");
        assert_eq!(letter(house.at, new, &head, b"{}").await.status, status, "{origin}");
        let line = "GET /api/learn/classes/1/live";
        let key = ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        let upgrade = [("upgrade", "websocket"), ("sec-websocket-version", "13"), key];
        let status = letter(house.at, line, &[&head[..], &upgrade].concat(), b"").await.status;
        assert_eq!(status == 403, origin != home_of(&house), "{origin}: {status}");
    }
}

fn home_of(house: &House) -> String {
    format!("http://{}", house.at)
}

#[tokio::test]
async fn a_school_with_a_password_of_its_own_shows_none() {
    // First somebody tries it out, with the password that stands on the sign-in pages.
    let house = House::open().await;
    let mut mariam = house.signed_in("teach", "mariam.haddad").await;
    mariam.get("teach/home").await;
    let ground = house.leave();
    // Then it becomes a real school.
    let house = House::again(ground, |config| config.password = "nobody knows it".into()).await;
    mariam.at = house.at;
    assert_eq!(mariam.no("GET teach/home", Value::Null).await.0, 401);
    let mut browser = house.browser();
    let doors = browser.get("doors").await;
    assert_eq!((&doors["accounts"], &doors["password"]), (&Value::Null, &Value::Null));
    for (site, login) in
        [("office", "office"), ("teach", "mariam.haddad"), ("teach", "tomas.lind"), ("learn", "noor.rahman")]
    {
        let told = browser.no(&format!("POST {site}/enter"), json!({ "login": login, "password": PASSWORD })).await;
        assert_eq!(told.0, 401, "the public password opens the door of {login}");
    }
    browser.enter("office", "office", "nobody knows it").await;
    // The office gives the people of the first days passwords of their own.
    let people = browser.get("office/people").await["people"].clone();
    let mariam = people.as_array().unwrap().iter().find(|one| one["login"] == "mariam.haddad").unwrap();
    let slip = browser.yes(&format!("POST office/people/{}/password", mariam["id"]), Value::Null).await;
    let password = slip["slips"][0]["password"].as_str().unwrap();
    assert_eq!(browser.enter("teach", "mariam.haddad", password).await["me"]["fresh"], true);
    // Somebody starts it without its password, and that opens no doors.
    let ground = house.leave();
    let config = Config { state: ground.path().to_owned(), ..Config::default() };
    assert!(App::new(config).is_err_and(|error| error.to_string().contains("OFFICE_PASSWORD")));
}

#[tokio::test]
async fn a_closed_account_is_closed_at_once() {
    let house = House::open().await;
    let mut office = house.signed_in("office", "office").await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let id = noor.get("learn/me").await["me"]["id"].clone();
    office.yes(&format!("PUT office/people/{id}"), json!({ "open": false })).await;
    assert_eq!(noor.no("GET learn/home", Value::Null).await.0, 401);
    let enter = json!({ "login": "noor.rahman", "password": PASSWORD });
    assert_eq!(noor.no("POST learn/enter", enter.clone()).await.0, 401);
    office.yes(&format!("PUT office/people/{id}"), json!({ "open": true })).await;
    noor.yes("POST learn/enter", enter).await;

    // In a practice school, the key does not open a closed account either.
    let key = office.yes("POST practice", json!({})).await["key"].clone();
    let mut guest = house.browser();
    let me = guest.yes("POST teach/practice", json!({ "key": key })).await["me"]["id"].clone();
    guest.yes("POST office/practice", json!({ "key": key })).await;
    guest.yes(&format!("PUT office/people/{me}"), json!({ "open": false })).await;
    let next = guest.yes("POST teach/practice", json!({ "key": key })).await["me"]["id"].clone();
    assert_ne!(next, me);
    guest.get("teach/home").await;
}
