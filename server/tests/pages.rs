//! What everybody may see without signing in, the files of the website, and how long a browser may keep them.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;

use common::{House, folder, letter};
use sabbura_server::app::millis;
use serde_json::{Value, json};

#[tokio::test]
async fn a_file_is_kept_only_as_long_as_it_is_true() {
    let web = folder();
    for (name, text) in
        [("index.html", "<title>Sabbura</title>"), ("moon.webp", "webp"), ("assets/index-Ab12.js", "export default 1;")]
    {
        let path = web.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let house = House::with(|config| {
        config.empty = true;
        config.web_dir = Some(web.path().to_owned());
    })
    .await;
    for (path, status, kept) in [
        ("/assets/index-Ab12.js", 200, "public, max-age=31536000, immutable"),
        ("/assets/index-old.js", 404, ""),
        ("/moon.webp", 200, "no-cache"),
        ("/", 200, "no-cache"),
        ("/learn/classes/7", 200, "no-cache"),
        ("/api/front/moon/board", 200, "public, max-age=3600"),
        ("/api/front/moon/pictures", 404, ""),
        ("/api/front/sun/board", 404, ""),
        ("/api/nothing", 404, ""),
        ("/api/learn/home", 401, ""),
        ("/api/health", 200, ""),
    ] {
        let reply = letter(house.at, &format!("GET {path}"), &[], b"").await;
        assert_eq!((reply.status, reply.header("cache-control")), (status, kept), "{path}");
        assert_eq!(reply.header("x-content-type-options"), "nosniff", "{path}");
        assert!(reply.header("content-security-policy").starts_with("default-src 'self'"), "{path}");
        assert_eq!(reply.header("referrer-policy"), "no-referrer", "{path}");
    }
    // Every page of the website begins with the same file, and finds its way by itself.
    let page = letter(house.at, "GET /office/people/12", &[], b"").await;
    assert_eq!(page.body, b"<title>Sabbura</title>");
    // What belongs to somebody is kept by nobody in between.
    let mut office = house.signed_in("office", "office").await;
    assert_eq!(office.ask("GET office/home", &Value::Null).await.header("cache-control"), "private, no-store");
}

#[tokio::test]
async fn large_letters_come_back_and_answers_are_packed() {
    let house = House::empty().await;
    let head = [("content-type", "application/json"), ("accept-encoding", "gzip")];
    let long = json!({ "login": "x".repeat(70_000), "password": "" }).to_string();
    assert_eq!(letter(house.at, "POST /api/learn/enter", &head, long.as_bytes()).await.status, 413);
    assert_eq!(letter(house.at, "POST /api/learn/enter", &head, b"{\"login\":").await.status, 400);
    let packed = letter(house.at, "GET /api/front", &head, b"").await;
    let plain = letter(house.at, "GET /api/front", &[], b"").await;
    assert_eq!(packed.header("content-encoding"), "gzip");
    assert!(packed.body.len() < plain.body.len(), "{} of {}", packed.body.len(), plain.body.len());
}

#[tokio::test]
async fn the_start_page_shows_a_class_that_is_on() {
    let house = House::empty().await;
    let front = house.browser().get("front").await;
    let on = &front["on"][0];
    let (began, long) = (on["began"].as_i64().unwrap(), on["long"].as_i64().unwrap());
    assert!((began..began + long).contains(&millis()), "{on}");
    assert!(on["teacher"].is_string() && on["in"].is_string());
    assert_eq!((front["courses"].as_array().unwrap().len(), front["key"].as_array().unwrap().len()), (6, 32));
    // The answers to the questions are nowhere in it.
    assert!(!front.to_string().contains("\"why\""));
}
