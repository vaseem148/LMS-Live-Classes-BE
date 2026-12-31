//! What a learner does when no class is on: lessons, questions that come back, tests and certificates.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, House};
use ed25519_dalek::{SigningKey, VerifyingKey};
use rusqlite::params;
use sabbura_core::{Dice, certificate::Certificate, mark::Question};
use sabbura_server::{
    app::{millis, seconds},
    learn::seed_of,
};
use serde_json::{Value, json};

/// What somebody writes who knows everything. The options stand where this seed puts them.
fn right(house: &House, question: i64, seed: u64) -> Value {
    let sql = "SELECT what FROM questions WHERE id = ?1";
    let what: String = house.one(sql, [question]);
    json!(serde_json::from_str::<Question>(&what).unwrap().right(seed))
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}
fn number(value: &Value) -> i64 {
    value.as_i64().unwrap()
}

async fn me(browser: &mut Browser) -> u32 {
    number(&browser.get("learn/me").await["me"]["id"]) as u32
}

/// Lets some days go by for the memory of everybody.
fn sleep(house: &House, days: f64) {
    let long = (days * 86_400.0) as i64;
    house.sql("UPDATE cards SET at = at - ?1, due = due - ?1", [long]);
}

#[tokio::test]
async fn a_question_comes_back_before_it_is_forgotten() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let [mut omar, mut lina] = ["Omar Aziz", "Lina Saab"].map(|name| house.somebody("learn", name, &[moon]));
    let id = me(&mut omar).await;
    let lesson = omar.get("learn/home").await["courses"][0]["next"]["id"].clone();
    let page = omar.get(&format!("learn/lessons/{lesson}")).await;
    let questions: Vec<i64> = list(&page["questions"]).iter().map(|one| number(&one["id"])).collect();
    for question in list(&page["questions"]) {
        assert!(["right", "why", "answer"].iter().all(|key| question[key].is_null()), "{question}");
    }
    // One wrong, one right. Now the answer can be told.
    let wrong = json!({ "given": { "text": "?" }, "seconds": 9 });
    let told = omar.yes(&format!("POST learn/questions/{}", questions[0]), wrong).await;
    assert_eq!((&told["points"], &told["days"]), (&json!(0.0), &json!(1.0)));
    assert!(told["why"].as_str().unwrap().len() > 10 && told["right"].is_object());
    let good = |n: usize, review: bool| {
        let given = right(&house, questions[n], seed_of(id, questions[n]));
        json!({ "given": given, "seconds": 9, "review": review })
    };
    let second = format!("POST learn/questions/{}", questions[1]);
    let first_rest = omar.yes(&second, good(1, false)).await["days"].as_f64().unwrap();
    assert!((3.0..6.0).contains(&first_rest), "{first_rest} days");
    // Whoever says it again a minute later has shown nothing new.
    assert_eq!(omar.yes(&second, good(1, false)).await["days"], first_rest);
    let again = omar.yes(&format!("POST learn/questions/{}", questions[0]), good(0, false)).await;
    assert!(again["points"] == 1.0 && again["days"].as_f64().unwrap() <= 1.0);

    let review = omar.get("learn/review").await;
    assert_eq!((list(&review["cards"]).len(), &review["all"]), (0, &json!(2)));
    sleep(&house, 1.1);
    let due = |review: &Value| list(&review["cards"]).iter().map(|card| number(&card["id"])).collect::<Vec<_>>();
    assert_eq!(due(&omar.get("learn/review").await), [questions[0]]);
    assert_eq!(omar.get("learn/home").await["due"], 1);
    sleep(&house, first_rest);
    let review = omar.get("learn/review").await;
    assert_eq!(due(&review), questions[..2]);
    assert!(review["cards"][0]["options"].is_array() && review["cards"][0]["answer"].is_null());
    // The rests become longer.
    let next = omar.yes(&second, good(1, true)).await["days"].as_f64().unwrap();
    assert!(next > 2.0 * first_rest, "{next} days after {first_rest}");
    assert_eq!(due(&omar.get("learn/review").await), [questions[0]]);
    let days = omar.get("learn/review").await["days"].clone();
    assert_eq!(days[0], json!([0, 1]), "{days}");

    // The page of the lesson keeps the last answer, for the one who gave it.
    let answers = |page: &Value| list(&page["questions"]).iter().filter(|one| one["answer"].is_object()).count();
    assert_eq!(answers(&omar.get(&format!("learn/lessons/{lesson}")).await), 2);
    assert_eq!(answers(&lina.get(&format!("learn/lessons/{lesson}")).await), 0);
}

#[tokio::test]
async fn somebody_who_looks_around_has_a_review_on_many_days() {
    let house = House::open().await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let id = me(&mut noor).await;
    let review = noor.get("learn/review").await;
    let days: Vec<(i64, i64)> = serde_json::from_value(review["days"].clone()).unwrap();
    let count = |day: i64| days.iter().find(|(one, _)| *one == day).map_or(0, |(_, count)| *count);
    assert_eq!(number(&review["all"]), days.iter().map(|(_, count)| count).sum::<i64>(), "nothing is months away");
    assert!((10..=14).contains(&count(0)) && list(&review["cards"]).len() as i64 == count(0), "{days:?}");
    let later: Vec<i64> = (1..=14).map(count).collect();
    assert!(later.iter().filter(|count| **count > 0).count() >= 7, "{later:?}");
    assert!(later.contains(&0) && later.iter().any(|count| *count >= 4), "{later:?}");
    // Every question has the past that its next day follows from.
    let odd = "SELECT count(*) FROM cards WHERE person = ?1 AND times <> (SELECT count(*) FROM answers
               WHERE answers.person = cards.person AND answers.question = cards.question)";
    assert_eq!(house.one::<i64>(odd, [id]), 0);
    let odd = "SELECT count(*) FROM cards WHERE person = ?1 AND (at > ?2 OR (due - at) / 86400 NOT IN
               (1, max(1, CAST(round(stability) AS INTEGER))))";
    assert_eq!(house.one::<i64>(odd, params![id, seconds()]), 0);
    assert!(house.one::<i64>("SELECT count(*) FROM cards WHERE person = ?1 AND times > 1", [id]) > 15);
}

#[tokio::test]
async fn a_lesson_belongs_to_those_who_are_in_the_course() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut lina = house.somebody("learn", "Lina Saab", &[]);
    let page = lina.get(&format!("learn/courses/{moon}")).await;
    assert!(page["joined"].is_null());
    let lesson = page["lessons"][0]["id"].clone();
    let not_yet = (409, "You are not in this course yet.".to_string());
    assert_eq!(lina.no(&format!("GET learn/lessons/{lesson}"), Value::Null).await, not_yet);
    assert_eq!(lina.no(&format!("POST learn/lessons/{lesson}/done"), Value::Null).await, not_yet);
    assert_eq!(lina.no(&format!("POST learn/courses/{moon}/test"), Value::Null).await, not_yet);
    for _ in 0..2 {
        lina.yes(&format!("POST learn/courses/{moon}/join"), Value::Null).await;
    }
    for (n, lesson) in list(&page["lessons"]).iter().enumerate() {
        let told = lina.yes(&format!("POST learn/lessons/{}/done", lesson["id"]), Value::Null).await;
        assert_eq!(told["progress"]["done"], n as i64 + 1);
    }
    // Everything is read, and in this school no class was held yet.
    let page = lina.get(&format!("learn/courses/{moon}")).await;
    assert_eq!((&page["progress"]["ready"], &page["progress"]["earned"]), (&json!(true), &json!(false)));
    assert_eq!(lina.no("GET learn/lessons/99999", Value::Null).await.0, 404);
}

/// Answers all questions of a test, right or not at all, and hands it in.
async fn take(house: &House, browser: &mut Browser, course: i64, well: bool) -> Value {
    let test = browser.yes(&format!("POST learn/courses/{course}/test"), Value::Null).await;
    let id = number(&test["id"]);
    for question in list(&test["questions"]).iter().filter(|_| well) {
        let question = number(&question["id"]);
        let given = right(house, question, Dice::seed(&[1, id as u64, question as u64]));
        browser.yes(&format!("POST learn/tests/{id}"), json!({ "question": question, "given": given })).await;
    }
    browser.yes(&format!("POST learn/tests/{id}/end"), Value::Null).await
}

#[tokio::test]
async fn a_test_has_a_clock() {
    let house = House::open().await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let mut omar = house.somebody("learn", "Omar Aziz", &[]);
    let [sound, moon] = ["sound", "moon"].map(|slug| house.course(slug));
    let closed = "The test opens when all lessons are done and the classes are heard.";
    assert_eq!(noor.no(&format!("POST learn/courses/{moon}/test"), Value::Null).await, (409, closed.into()));

    let begin = format!("POST learn/courses/{sound}/test");
    let test = noor.yes(&begin, Value::Null).await;
    let (id, questions) = (number(&test["id"]), list(&test["questions"]).clone());
    assert_eq!((questions.len(), number(&test["until"]) - number(&test["began"])), (10, 20 * 60));
    assert!(questions.iter().all(|one| one["answer"].is_null() && one["right"].is_null() && one["why"].is_null()));
    let path = format!("POST learn/tests/{id}");
    let fill = |n: usize| {
        let question = number(&questions[n]["id"]);
        let given = right(&house, question, Dice::seed(&[1, id as u64, question as u64]));
        json!({ "question": question, "given": given })
    };
    noor.yes(&path, fill(0)).await;
    // The window was closed. The same questions are there again, with what was written.
    let test = noor.yes(&begin, Value::Null).await;
    assert_eq!((number(&test["id"]), &test["questions"][0]["given"]), (id, &fill(0)["given"]));
    assert!(test["questions"][1]["given"].is_null());
    // It is nobody else's test, and has no other questions.
    assert_eq!(omar.no(&format!("GET learn/tests/{id}"), Value::Null).await.0, 404);
    assert_eq!(noor.no(&path, json!({ "question": 1, "given": {} })).await.0, 404);

    let later = |seconds: i64| house.sql("UPDATE tests SET began = began - ?1 WHERE id = ?2", params![seconds, id]);
    later(20 * 60 + 20);
    noor.yes(&path, fill(1)).await;
    later(15);
    assert_eq!(noor.no(&path, fill(2)).await, (409, "The time for this test is over.".into()));
    // It is handed in as it is, once.
    let end = format!("{path}/end");
    let test = noor.yes(&end, Value::Null).await;
    assert_eq!((&test["score"], test["ended"].is_i64()), (&json!(20), true));
    assert!(list(&test["questions"]).iter().all(|one| one["answer"]["why"].is_string()));
    assert_eq!(noor.no(&path, fill(3)).await.0, 409);
    assert_eq!(noor.yes(&end, Value::Null).await["score"], 20);

    // Not all day long. A test that nobody has handed in counts as well.
    let left = async |noor: &mut Browser| noor.get(&format!("learn/courses/{sound}")).await["test"]["left"].clone();
    assert_eq!(left(&mut noor).await, 4);
    let lost = number(&noor.yes(&begin, Value::Null).await["id"]);
    assert_ne!(lost, id);
    house.sql("UPDATE tests SET began = began - 3600 WHERE id = ?1", [lost]);
    assert_eq!(left(&mut noor).await, 3);
    for _ in 0..3 {
        take(&house, &mut noor, sound, false).await;
    }
    assert_eq!(left(&mut noor).await, 0);
    let (status, text) = noor.no(&begin, Value::Null).await;
    assert_eq!((status, text.starts_with("That was enough for one day.")), (409, true), "{text}");
    house.sql("UPDATE tests SET began = began - 86400, ended = ended - 86400", []);
    noor.yes(&begin, Value::Null).await;
}

#[tokio::test]
async fn a_question_that_is_thrown_away_during_a_test_does_not_count() {
    let house = House::open().await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let mut leila = house.signed_in("teach", "leila.farouk").await;
    let sound = house.course("sound");
    let test = noor.yes(&format!("POST learn/courses/{sound}/test"), Value::Null).await;
    let id = number(&test["id"]);
    let questions: Vec<i64> = list(&test["questions"]).iter().map(|one| number(&one["id"])).collect();
    for question in &questions[..8] {
        let given = right(&house, *question, Dice::seed(&[1, id as u64, *question as u64]));
        noor.yes(&format!("POST learn/tests/{id}"), json!({ "question": question, "given": given })).await;
    }
    for question in &questions[8..] {
        leila.yes(&format!("DELETE teach/questions/{question}"), Value::Null).await;
    }
    let test = noor.yes(&format!("POST learn/tests/{id}/end"), Value::Null).await;
    assert_eq!((&test["score"], list(&test["questions"]).len()), (&json!(100), 8));
}

#[tokio::test]
async fn a_certificate_is_for_those_who_have_heard_and_passed() {
    let house = House::open().await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let mut office = house.signed_in("office", "office").await;
    let mut anybody = house.browser();
    let sound = house.course("sound");
    let ask = format!("POST learn/courses/{sound}/certificate");
    let not_yet = (409, "There is still something to do in this course.".to_string());
    assert_eq!(noor.no(&ask, Value::Null).await, not_yet);
    assert_eq!(take(&house, &mut noor, sound, false).await["score"], 0);
    assert_eq!(noor.no(&ask, Value::Null).await, not_yet);
    assert_eq!(take(&house, &mut noor, sound, true).await["score"], 100);
    let paper = noor.yes(&ask, Value::Null).await["number"].as_str().unwrap().to_string();
    assert_eq!(noor.yes(&ask, Value::Null).await["number"], paper.as_str());

    // The code on the paper can be read with the public key alone.
    let key = public_key(&mut anybody).await;
    let mine = noor.get("learn/certificates").await["certificates"].clone();
    let code = list(&mine).iter().find(|one| one["number"] == paper.as_str()).unwrap()["code"].as_str().unwrap();
    let what = Certificate::check(code, &key).unwrap();
    assert_eq!((what.name.as_str(), what.score, what.number.as_str()), ("Noor Rahman", 100, paper.as_str()));
    assert!(what.minutes >= 2 && what.day as i64 >= seconds() / 86_400);
    let told = anybody.get(&format!("check/{}", paper.to_lowercase())).await;
    assert_eq!((&told["what"], &told["back"]), (&json!(what), &Value::Null));

    // The office takes it back, and whoever looks it up reads why.
    let back = format!("POST office/certificates/{paper}/back");
    assert_eq!(office.no(&back, json!({ "why": " " })).await.0, 409);
    office.yes(&back, json!({ "why": "Somebody else has written the test." })).await;
    assert_eq!(office.no(&back, json!({ "why": "Twice." })).await.0, 404);
    let told = anybody.get(&format!("check/{paper}")).await;
    assert_eq!((&told["why"], told["back"].is_i64()), (&json!("Somebody else has written the test."), true));
    // The old test is not good for another one.
    assert_eq!(noor.no(&ask, Value::Null).await, not_yet);
    house.sql("UPDATE certificates SET taken_back = taken_back - 60 WHERE number = ?1", [&paper]);
    house.sql("UPDATE tests SET ended = ended - 120 WHERE course = ?1", [sound]);
    assert_eq!(noor.no(&ask, Value::Null).await, not_yet);
    assert_eq!(take(&house, &mut noor, sound, true).await["score"], 100);
    assert_ne!(noor.yes(&ask, Value::Null).await["number"], paper.as_str());
}

#[tokio::test]
async fn whoever_has_not_heard_the_classes_takes_no_test() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let id = me(&mut omar).await;
    // Two classes were held, of a hundred seconds each.
    let now = millis();
    let class = |ended: i64| {
        let sql =
            "INSERT INTO classes (course, title, starts, minutes, began, ended) VALUES (?1, 'Held', ?2, 45, ?3, ?4)";
        house.sql(sql, params![moon, ended / 1000 - 100, ended - 100_000, ended]);
        house.app.db().last_insert_rowid()
    };
    let classes = [class(now - 500_000), class(now - 300_000)];
    for lesson in list(&omar.get(&format!("learn/courses/{moon}")).await["lessons"]) {
        omar.yes(&format!("POST learn/lessons/{}/done", lesson["id"]), Value::Null).await;
    }
    let begin = format!("POST learn/courses/{moon}/test");
    let hear = |class: i64, seconds: u32| {
        let db = house.app.db();
        sabbura_server::hub::heard(&db, id, class, 0, seconds, false, 0).unwrap();
    };
    hear(classes[0], 100);
    hear(classes[1], 79);
    assert_eq!(omar.no(&begin, Value::Null).await.0, 409);
    let progress = omar.get(&format!("learn/courses/{moon}")).await["progress"].clone();
    assert_eq!((&progress["classes"], &progress["heard"], &progress["ready"]), (&json!(2), &json!(1), &json!(false)));
    hear(classes[1], 80);
    omar.yes(&begin, Value::Null).await;
}

#[tokio::test]
async fn a_long_course_still_shows_its_next_class() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut omar = house.somebody("learn", "Omar Aziz", &[moon]);
    let sql = "INSERT INTO classes (course, title, starts, minutes, began, ended) VALUES (?1, 'Held', ?2, 45, ?3, ?4)";
    for week in 1..=60 {
        let starts = seconds() - week * 7 * 86_400;
        house.sql(sql, params![moon, starts, starts * 1000, starts * 1000 + 60_000]);
    }
    let classes = omar.get(&format!("learn/courses/{moon}")).await["classes"].clone();
    let count = |state: &str| list(&classes).iter().filter(|class| class["state"] == state).count();
    assert_eq!(count("over"), 60, "every one of them has to be heard");
    assert!(count("planned") >= 4, "{} are planned", count("planned"));
}

async fn public_key(browser: &mut Browser) -> VerifyingKey {
    let key: Vec<u8> = serde_json::from_value(browser.get("front").await["key"].clone()).unwrap();
    VerifyingKey::from_bytes(&key.try_into().unwrap()).unwrap()
}

#[tokio::test]
async fn a_forged_certificate_is_no_certificate() {
    let (house, other) = (House::empty().await, House::empty().await);
    let mut browser = house.browser();
    let sample = browser.get("front").await["sample"].clone();
    let (code, key) = (sample["code"].as_str().unwrap(), public_key(&mut browser).await);
    let what = Certificate::check(code, &key).unwrap();
    assert_eq!(json!(what), sample["what"]);
    // Nobody holds it, so nobody can ask the school about it.
    assert_eq!(browser.no("GET check/SPECIMEN", Value::Null).await.0, 404);

    for (i, letter) in code.char_indices() {
        for new in ['A', 'z', '9', '_', '+', ' '].into_iter().filter(|new| *new != letter) {
            let forged = format!("{}{new}{}", &code[..i], &code[i + 1..]);
            let same = Certificate::check(&forged, &key);
            assert_eq!(same, None, "letter {i} can be {new} as well");
        }
        assert_eq!(Certificate::check(&code[..i], &key), None);
    }
    // Somebody has the same program, but not the same key.
    let better = Certificate { name: "Somebody Else".into(), score: 100, ..what };
    assert_eq!(Certificate::check(&better.sign(&SigningKey::from_bytes(&[7; 32])), &key), None);
    assert_eq!(Certificate::check(code, &public_key(&mut other.browser()).await), None);
    assert!(Certificate::check(&better.sign(&house.app.key), &key).is_some());
}

#[tokio::test]
async fn a_teacher_writes_the_course() {
    let house = House::empty().await;
    let moon = house.course("moon");
    let mut mona = house.somebody("teach", "Mona Saleh", &[moon]);
    let mut learners = Vec::new();
    for name in ["Omar Aziz", "Lina Saab", "Noor Rahman"] {
        learners.push(house.somebody("learn", name, &[moon]));
    }
    let path = format!("teach/courses/{moon}");
    mona.yes(&format!("POST {path}"), json!({ "line": "  Why it is never quite dark.  " })).await;
    let new = mona.yes(&format!("POST {path}/lessons"), json!({ "title": "Eclipses", "body": "In a line." })).await;
    let lesson = number(&new["id"]);
    let long = json!({ "title": "Eclipses", "body": "x".repeat(20_001) });
    assert_eq!(mona.no(&format!("PUT teach/lessons/{lesson}"), long.clone()).await.0, 409);
    assert_eq!(mona.no(&format!("POST {path}/lessons"), long).await.0, 409);
    assert_eq!(mona.no(&format!("POST {path}/lessons"), json!({ "title": " " })).await.0, 409);
    mona.yes(&format!("PUT teach/lessons/{lesson}"), json!({ "title": "Eclipses", "body": "All in a line." })).await;
    mona.yes(&format!("POST teach/lessons/{lesson}/move"), json!({ "to": 0 })).await;

    let what = |text: &str, right: usize| json!({ "text": text, "kind": "one", "options": ["The sun", "The earth", "The moon"], "right": right, "why": "It is in the middle." });
    let question = json!({ "lesson": lesson, "what": what("What throws the shadow?", 1) });
    let question = number(&mona.yes(&format!("POST {path}/questions"), question).await["id"]);
    for wrong in [what("Which one?", 3), what(" ", 1)] {
        assert_eq!(mona.no(&format!("POST {path}/questions"), json!({ "lesson": lesson, "what": wrong })).await.0, 409);
    }
    // Two know it, and one of them says it only at the second time.
    for (n, learner) in learners.iter_mut().enumerate() {
        let id = me(learner).await;
        let seed = seed_of(id, question);
        let page = learner.get(&format!("learn/lessons/{lesson}")).await;
        assert_eq!(
            (&page["title"], &page["n"], &page["body"]),
            (&json!("Eclipses"), &json!(0), &json!("All in a line."))
        );
        let good = right(&house, question, seed);
        let options = list(&page["questions"][0]["options"]);
        let sun = options.iter().position(|one| one == "The sun").unwrap();
        let first = if n == 0 { good.clone() } else { json!({ "pick": [sun] }) };
        for given in [first, good] {
            learner.yes(&format!("POST learn/questions/{question}"), json!({ "given": given, "seconds": 5 })).await;
        }
    }
    let page = mona.get(&path).await;
    assert_eq!(
        (&page["line"], &page["lessons"][0]["title"]),
        (&json!("Why it is never quite dark."), &json!("Eclipses"))
    );
    let asked = &page["lessons"][0]["questions"][0];
    assert_eq!((&asked["answers"], &asked["picks"]), (&json!(3), &json!([2, 1, 0])), "only the first answers count");
    assert!((asked["share"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9);
    // Another word in the question changes nothing. Another right answer makes it another question.
    let change = format!("PUT teach/questions/{question}");
    mona.yes(&change, what("What throws the shadow on the moon?", 1)).await;
    assert_eq!(mona.get(&path).await["lessons"][0]["questions"][0]["answers"], 3);
    mona.yes(&change, what("What stands in the middle?", 2)).await;
    assert!(mona.get(&path).await["lessons"][0]["questions"][0]["answers"].is_null());

    let lessons = list(&page["lessons"]).clone();
    for lesson in &lessons[1..] {
        mona.yes(&format!("DELETE teach/lessons/{}", lesson["id"]), Value::Null).await;
    }
    assert_eq!(mona.no(&format!("DELETE teach/lessons/{lesson}"), Value::Null).await.0, 409, "the last one stays");
}

#[tokio::test]
async fn an_option_more_keeps_the_points_and_forgets_the_picks() {
    let house = House::open().await;
    let sound = house.course("sound");
    let mut leila = house.signed_in("teach", "leila.farouk").await;
    let mut noor = house.signed_in("learn", "noor.rahman").await;
    let path = format!("teach/courses/{sound}");
    let what = |options: &[&str], right: usize| {
        let text = "What does a string need to be heard?";
        json!({ "text": text, "kind": "one", "options": options, "right": right, "why": "Air has to carry it." })
    };
    // The only questions that are not in a lesson, so that every test asks them.
    house.sql("DELETE FROM questions WHERE course = ?1 AND lesson IS NULL", [sound]);
    let mut add = async |right: usize| {
        let new = json!({ "lesson": null, "what": what(&["Air", "Light", "Water"], right) });
        number(&leila.yes(&format!("POST {path}/questions"), new).await["id"])
    };
    let [question, other] = [add(0).await, add(0).await];
    let mut learners = Vec::new();
    for name in ["Omar Aziz", "Lina Saab", "Hadi Nasser"] {
        learners.push(house.somebody("learn", name, &[sound]));
    }
    let answer = async |learner: &mut Browser, option: &str| {
        let what: String = house.one("SELECT what FROM questions WHERE id = ?1", [question]);
        let shown = serde_json::from_str::<Question>(&what).unwrap().show(seed_of(me(learner).await, question));
        let pick = shown.options.iter().position(|one| one == option).unwrap();
        let given = json!({ "given": { "pick": [pick] }, "seconds": 5 });
        learner.yes(&format!("POST learn/questions/{question}"), given).await
    };
    answer(&mut learners[0], "Air").await;
    answer(&mut learners[1], "Light").await;
    // One test is over, and one is going on.
    let over = take(&house, &mut noor, sound, true).await;
    let running = noor.yes(&format!("POST learn/courses/{sound}/test"), Value::Null).await;
    let seed = Dice::seed(&[1, number(&running["id"]) as u64, other as u64]);
    let test = format!("learn/tests/{}", number(&running["id"]));
    noor.yes(&format!("POST {test}"), json!({ "question": other, "given": right(&house, other, seed) })).await;

    let counts = async |leila: &mut Browser| {
        let page = leila.get(&path).await;
        let asked = list(&page["final"]).iter().find(|one| number(&one["id"]) == question).unwrap().clone();
        (asked["answers"].clone(), asked["share"].clone(), asked["picks"].clone())
    };
    assert_eq!(counts(&mut leila).await, (json!(2), json!(0.5), json!([1, 1, 0])));
    // A better word in the same place changes nothing.
    let change = format!("PUT teach/questions/{question}");
    leila.yes(&change, what(&["Air", "Daylight", "Water"], 0)).await;
    assert_eq!(counts(&mut leila).await, (json!(2), json!(0.5), json!([1, 1, 0])));
    leila.yes(&change, what(&["Air", "Daylight", "Water", "A hall"], 0)).await;
    assert_eq!(counts(&mut leila).await, (json!(2), json!(0.5), json!([0, 0, 0, 0])));
    answer(&mut learners[2], "A hall").await;
    let (answers, share, picks) = counts(&mut leila).await;
    assert_eq!((answers, picks), (json!(3), json!([0, 0, 0, 1])));
    assert!((share.as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9);

    // In the test that is over the answer is still right. The one that is going on does without the question.
    let find = |test: &Value| list(&test["questions"]).iter().find(|one| number(&one["id"]) == question).cloned();
    let old = noor.get(&format!("learn/tests/{}", number(&over["id"]))).await;
    let asked = find(&old).unwrap();
    assert_eq!((&old["score"], &asked["answer"]["points"], &asked["given"]), (&json!(100), &json!(1.0), &Value::Null));
    assert!(find(&running).is_some());
    let running = noor.get(&test).await;
    assert!(find(&running).is_none());
    assert_eq!(list(&running["questions"]).len(), list(&old["questions"]).len() - 1);
    // Another right answer makes it another question, for the tests as well.
    leila.yes(&change, what(&["Air", "Daylight", "Water", "A hall"], 3)).await;
    assert!(counts(&mut leila).await.0.is_null());
    assert!(find(&noor.get(&format!("learn/tests/{}", number(&over["id"]))).await).is_none());
    assert_eq!(noor.get(&format!("learn/tests/{}", number(&over["id"]))).await["score"], 100);
}

#[tokio::test]
async fn a_teacher_sees_all_classes_of_a_course() {
    let house = House::open().await;
    let moon = house.course("moon");
    let mut mariam = house.signed_in("teach", "mariam.haddad").await;
    let home = mariam.get("teach/home").await;
    // The prepared class of last week is held once more.
    let again = "INSERT INTO classes (course, title, starts, minutes, began, ended, script, again)
                 SELECT course, title, starts + 600, minutes, began + 600000, ended + 600000, script, id FROM classes
                 WHERE course = ?1 AND script IS NOT NULL AND again IS NULL";
    assert_eq!(house.sql(again, [moon]), 1);
    let page = mariam.get(&format!("teach/courses/{moon}")).await;
    let classes = list(&page["classes"]);
    let count: i64 = house.one("SELECT count(*) FROM classes WHERE course = ?1 AND again IS NULL", [moon]);
    assert_eq!(classes.len() as i64, count);
    assert!(classes.iter().all(|class| class["again"] == false && class["course"] == moon));
    assert!(classes.is_sorted_by_key(|class| number(&class["starts"])));
    assert_eq!((&classes[0]["state"], &classes[classes.len() - 1]["state"]), (&json!("over"), &json!("planned")));
    let next = list(&home["next"]).iter().find(|class| class["course"] == moon).unwrap();
    assert!(classes.contains(next), "the same card as on the first page");
}
