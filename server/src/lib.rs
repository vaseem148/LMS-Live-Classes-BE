//! Sabbura's server. Learners, teachers and the office sign in at three websites, and meet in classes that are written down
//! while they happen. Whoever only wants to look gets a practice school of their own.

pub mod app;
pub mod content;
pub mod disk;
pub mod doors;
pub mod front;
pub mod hub;
pub mod learn;
pub mod live;
pub mod office;
pub mod people;
pub mod seed;
pub mod teach;

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::Context;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderValue, Response, StatusCode, header},
    middleware::{Next, from_fn},
    response::IntoResponse,
    routing::get,
    serve::ListenerExt,
};
use tokio::{net::TcpListener, time::timeout};
use tower_http::{
    compression::CompressionLayer,
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

use app::Shared;

/// The password of the first accounts. It is no secret: the sign-in pages show it as long as it is this one.
pub const PASSWORD: &str = "chalk-and-sponge";

pub struct Config {
    pub port: u16,
    pub state: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub school: String,
    /// The password of the office, and of the first accounts.
    pub password: String,
    /// Begin with the courses only, and nobody in them.
    pub empty: bool,
    /// How many practice schools there can be, and after how many days one that nobody opens is thrown away.
    pub most: i64,
    pub keep_days: i64,
    pub behind_proxy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 4029,
            state: "state".into(),
            web_dir: None,
            school: "Sabbura Evening School".into(),
            password: PASSWORD.into(),
            empty: false,
            most: 200,
            keep_days: 3,
            behind_proxy: false,
        }
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
        let yes = |name: &str| var(name).is_some_and(|value| value.trim() == "1");
        let number = |name: &str, usual: i64| match var(name) {
            Some(value) => value.trim().parse::<i64>().with_context(|| format!("{name} is not a number: {value}")),
            None => Ok(usual),
        };
        let usual = Self::default();
        let password = var("OFFICE_PASSWORD").map_or(usual.password, |value| value.trim().to_string());
        people::check_password(&password).map_err(|why| anyhow::anyhow!("OFFICE_PASSWORD: {why}"))?;
        let school = people::tidy_name(&var("SCHOOL").unwrap_or(usual.school));
        Ok(Self {
            port: number("PORT", usual.port.into())?.try_into().context("PORT")?,
            state: var("STATE").map_or(usual.state, PathBuf::from),
            web_dir: var("WEB_DIR").map(PathBuf::from),
            school: school.map_err(|why| anyhow::anyhow!("SCHOOL: {why}"))?,
            password,
            empty: yes("EMPTY"),
            most: number("MAX_SCHOOLS", usual.most)?,
            keep_days: number("KEEP_DAYS", usual.keep_days)?,
            behind_proxy: yes("BEHIND_PROXY"),
        })
    }

    /// Whether everybody may know the password.
    pub fn practice(&self) -> bool {
        self.password == PASSWORD
    }
}

/// The sound decoder is a small WebAssembly program, so the pages may run one of their own.
const POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; \
                      img-src 'self' data: blob:; connect-src 'self' ws: wss:; worker-src 'self' blob:; \
                      frame-ancestors 'self'; base-uri 'none'; form-action 'self'; object-src 'none'";

const MOST: usize = 64 * 1024;

/// Listens to the end before anybody answers. A phone on a slow line sends the body of a request a moment after its head,
/// and a server that has answered and hung up by then takes the answer away from it.
async fn hear_out(request: Request, next: Next) -> axum::response::Response {
    let (head, body) = request.into_parts();
    match timeout(Duration::from_secs(15), to_bytes(body, MOST)).await {
        Ok(Ok(body)) => next.run(Request::from_parts(head, Body::from(body))).await,
        Ok(Err(_)) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

/// Opens the door, until somebody says stop. A piece of voice is a hundred bytes and goes out at once. Usually it would wait
/// until the one before it has arrived, and in another country that is a syllable later.
pub async fn serve(
    door: TcpListener,
    app: Shared,
    stop: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let door = door.tap_io(|line| drop(line.set_nodelay(true)));
    let service = router(app).into_make_service_with_connect_info::<SocketAddr>();
    Ok(axum::serve(door, service).with_graceful_shutdown(stop).await?)
}

fn router(app: Shared) -> Router {
    let fixed = |name, value| SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value));
    let mut router = Router::new()
        .merge(doors::routes())
        .merge(front::routes())
        .merge(learn::routes())
        .merge(teach::routes())
        .merge(office::routes())
        .route("/api/health", get(|| async { "ok" }))
        .layer(from_fn(hear_out))
        .layer(CompressionLayer::new())
        .merge(live::routes())
        .with_state(app.clone());
    if let Some(dir) = &app.config.web_dir {
        let keep = |value| {
            let found = move |r: &Response<_>| r.status().is_success().then(|| HeaderValue::from_static(value));
            SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, found)
        };
        // The names of these files change with what is in them. Every other address is a page of the web app, which finds
        // its way by itself.
        let assets = ServeDir::new(dir.join("assets")).precompressed_gzip();
        let pages = ServeDir::new(dir).precompressed_gzip().fallback(ServeFile::new(dir.join("index.html")));
        let web = Router::new()
            .route("/api/{*rest}", get(|| async { StatusCode::NOT_FOUND }))
            .nest("/assets", Router::new().fallback_service(assets).layer(keep("public, max-age=31536000, immutable")))
            .fallback_service(Router::new().fallback_service(pages).layer(keep("no-cache")))
            .layer(CompressionLayer::new());
        router = router.fallback_service(web);
    }
    router
        .layer(fixed(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(fixed(header::REFERRER_POLICY, "no-referrer"))
        .layer(fixed(header::CONTENT_SECURITY_POLICY, POLICY))
}
