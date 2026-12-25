//! The whole service over its router, with a real database and real files.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use serde_json::Value;
use sharkdrop::{App, config::Config, db, router, uploads};
use tower::ServiceExt;

const ORIGIN: &str = "https://f.test";

struct Server {
    app: App,
    router: Router,
    dir: tempfile::TempDir,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("not json: {}", self.text()))
    }
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

/// A browser: remembers the cookie and says where it is.
#[derive(Clone, Default)]
struct Client {
    cookie: String,
    key: String,
}

impl Server {
    async fn new() -> Self {
        Self::with("").await
    }

    async fn with(extra: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::parse(&format!(
            "public_url = \"{ORIGIN}\"\nbind = \"127.0.0.1:0\"\ndata_dir = {:?}\nmin_free_mb = 1\n{extra}",
            dir.path()
        ))
        .unwrap();
        let app = App::open(config).await.unwrap();
        Self {
            router: router(app.clone()),
            app,
            dir,
        }
    }

    async fn raw(&self, req: Request<Body>) -> Answer {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = res.into_parts();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: to_bytes(body, usize::MAX).await.unwrap().to_vec(),
        }
    }

    async fn call(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        kind: &str,
        body: impl Into<Body>,
    ) -> Answer {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, kind);
        if !client.key.is_empty() {
            req = req.header(header::AUTHORIZATION, format!("Bearer {}", client.key));
        } else {
            req = req
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &client.cookie);
        }
        self.raw(req.body(body.into()).unwrap()).await
    }

    async fn get(&self, client: &Client, path: &str) -> Answer {
        self.call(client, Method::GET, path, "", Body::empty())
            .await
    }

    async fn form(&self, client: &Client, path: &str, body: &str) -> Answer {
        self.call(
            client,
            Method::POST,
            path,
            "application/x-www-form-urlencoded",
            body.to_string(),
        )
        .await
    }

    async fn join(&self, name: &str, admin: bool) -> Client {
        let code = db::create_invite(&self.app.db, admin, "", 7).await.unwrap();
        let answer = self
            .form(
                &Client::default(),
                &format!("/join/{code}"),
                &format!("name={name}&password=correct-horse"),
            )
            .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.text());
        session(&answer)
    }

    async fn key(&self, client: &Client) -> Client {
        let made = self
            .call(client, Method::POST, "/api/key", "", Body::empty())
            .await
            .json();
        Client {
            key: made["key"].as_str().unwrap().into(),
            ..Default::default()
        }
    }

    async fn upload(&self, client: &Client, name: &str, data: &[u8]) -> Answer {
        let mut body = format!(
            "--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n"
        )
        .into_bytes();
        body.extend(data);
        body.extend(b"\r\n--XX--\r\n");
        self.call(
            client,
            Method::POST,
            "/api/upload",
            "multipart/form-data; boundary=XX",
            body,
        )
        .await
    }

    async fn start(&self, client: &Client, name: &str, size: usize) -> Answer {
        self.call(
            client,
            Method::POST,
            "/api/uploads",
            "application/json",
            serde_json::json!({ "name": name, "size": size }).to_string(),
        )
        .await
    }

    async fn put(&self, client: &Client, id: &str, offset: usize, data: &[u8]) -> Answer {
        self.call(
            client,
            Method::PUT,
            &format!("/api/uploads/{id}?offset={offset}"),
            "",
            data.to_vec(),
        )
        .await
    }

    fn stored(&self) -> usize {
        ["files", "thumbs", "tmp"]
            .iter()
            .map(|d| count(&self.dir.path().join(d)))
            .sum()
    }
}

fn count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| if p.is_dir() { count(&p) } else { 1 })
        .sum()
}

fn session(answer: &Answer) -> Client {
    let cookie = answer.header("set-cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
    Client {
        cookie: cookie.split(';').next().unwrap().into(),
        ..Default::default()
    }
}

fn path(url: &Value) -> String {
    url.as_str()
        .unwrap()
        .strip_prefix(ORIGIN)
        .unwrap()
        .to_string()
}

fn png() -> Vec<u8> {
    let mut out = Vec::new();
    image::RgbImage::from_pixel(600, 300, image::Rgb([200, 80, 90]))
        .write_with_encoder(image::codecs::png::PngEncoder::new(&mut out))
        .unwrap();
    out
}

#[tokio::test]
async fn sharex_upload_gets_an_embed() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    let sharex = s.key(&me).await;
    let up = s.upload(&sharex, "海 <1>.png", &png()).await;
    assert_eq!(up.status, StatusCode::OK, "{}", up.text());
    let up = up.json();

    let page = s.get(&Client::default(), &path(&up["url"])).await.text();
    let raw = up["raw_url"].as_str().unwrap();
    assert!(page.contains(&format!("property=\"og:image\" content=\"{raw}\"")));
    assert!(page.contains("property=\"og:title\" content=\"海 &lt;1&gt;.png\""));
    assert!(page.contains("property=\"og:image:width\" content=\"600\""));
    assert!(page.contains("summary_large_image"));
    assert!(!page.contains("<1>"));

    let slug = path(&up["url"]);
    let oembed = s.get(&Client::default(), &format!("/oembed{slug}")).await;
    assert_eq!(oembed.json()["author_name"], "same");

    let file = s.get(&Client::default(), &path(&up["raw_url"])).await;
    assert_eq!(file.body, png());
    assert_eq!(file.header("content-type"), "image/png");
    assert!(file.header("cache-control").contains("private"));
    let thumb = s.get(&Client::default(), &path(&up["thumb_url"])).await;
    assert_eq!(thumb.header("content-type"), "image/jpeg");

    assert!(
        s.get(&me, "/files")
            .await
            .text()
            .contains("海 &lt;1&gt;.png")
    );
}

#[tokio::test]
async fn uploaded_pages_cannot_run() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    for (name, data) in [
        ("x.html", "<html><script>alert(1)</script>"),
        (
            "x.svg",
            "<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>",
        ),
        ("x.png", "<html><script>alert(1)</script>"),
    ] {
        let up = s.upload(&me, name, data.as_bytes()).await.json();
        let file = s.get(&me, &path(&up["raw_url"])).await;
        assert_eq!(file.header("content-type"), "text/plain; charset=utf-8");
        assert_eq!(file.header("x-content-type-options"), "nosniff");
        assert!(file.header("content-security-policy").ends_with("sandbox"));
        assert!(
            !s.get(&me, &path(&up["url"]))
                .await
                .text()
                .contains("<script>alert")
        );
    }
    let up = s.upload(&me, "x.exe", b"MZ\x90\0\x03\0").await.json();
    let file = s.get(&me, &path(&up["raw_url"])).await;
    assert!(file.header("content-disposition").starts_with("attachment"));
}

#[tokio::test]
async fn ranges_work() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    let up = s.upload(&me, "a.txt", b"0123456789").await.json();
    let req = Request::get(path(&up["raw_url"]))
        .header(header::RANGE, "bytes=2-5")
        .body(Body::empty())
        .unwrap();
    let part = s.raw(req).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, b"2345");
    assert_eq!(part.header("content-range"), "bytes 2-5/10");
}

#[tokio::test]
async fn chunks_resume_after_a_break() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    let data: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    let id = s.start(&me, "big.dat", data.len()).await.json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(
        s.put(&me, &id, 0, &data[..100_000]).await.json()["received"],
        100_000
    );
    // The connection breaks in the middle of the second chunk.
    let broken = futures_util::stream::iter([
        Ok(data[100_000..150_000].to_vec()),
        Err(std::io::Error::other("gone")),
    ]);
    let answer = s
        .call(
            &me,
            Method::PUT,
            &format!("/api/uploads/{id}?offset=100000"),
            "",
            Body::from_stream(broken),
        )
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let status = s.get(&me, &format!("/api/uploads/{id}")).await.json();
    assert_eq!(status["received"], 100_000);

    // A wrong place, too early an end, and too much are all refused.
    assert_eq!(s.put(&me, &id, 0, b"x").await.status, StatusCode::CONFLICT);
    let finish = format!("/api/uploads/{id}/finish");
    let early = s.call(&me, Method::POST, &finish, "", Body::empty()).await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    let mut long = data[100_000..].to_vec();
    long.push(0);
    assert_eq!(
        s.put(&me, &id, 100_000, &long).await.status,
        StatusCode::BAD_REQUEST
    );

    // Another user cannot touch it.
    let other = s.join("other", false).await;
    assert_eq!(
        s.put(&other, &id, 100_000, &data[100_000..]).await.status,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        s.put(&me, &id, 100_000, &data[100_000..]).await.status,
        StatusCode::OK
    );
    let done = s.call(&me, Method::POST, &finish, "", Body::empty()).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text());
    let file = s.get(&me, &path(&done.json()["raw_url"])).await;
    assert_eq!(file.body, data);
    assert_eq!(s.stored(), 1);
}

#[tokio::test]
async fn quota_counts_unfinished_uploads() {
    let s = Server::with("default_quota_mb = 1").await;
    let me = s.join("same", false).await;
    let id = s.start(&me, "a", 700_000).await.json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        s.start(&me, "b", 700_000).await.status,
        StatusCode::INSUFFICIENT_STORAGE
    );
    assert_eq!(
        s.upload(&me, "b", &vec![1; 700_000]).await.status,
        StatusCode::INSUFFICIENT_STORAGE
    );
    // Its own reservation does not count against it when it is finished.
    s.put(&me, &id, 0, &vec![1; 700_000]).await;
    let done = s
        .call(
            &me,
            Method::POST,
            &format!("/api/uploads/{id}/finish"),
            "",
            Body::empty(),
        )
        .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text());
    assert_eq!(s.stored(), 1);
}

#[tokio::test]
async fn oversized_files_are_refused() {
    let s = Server::with("max_file_mb = 1").await;
    let me = s.join("same", false).await;
    let big = vec![1; 1024 * 1024 + 1];
    assert_eq!(
        s.start(&me, "a", big.len()).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        s.upload(&me, "a", &big).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(s.stored(), 0);
}

#[tokio::test]
async fn deleting() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    let other = s.join("other", false).await;
    let boss = s.join("boss", true).await;
    let up = s.upload(&me, "a.png", &png()).await.json();
    assert_eq!(s.stored(), 2);
    let api = format!("/api/files{}", path(&up["url"]));
    let denied = s
        .call(&other, Method::DELETE, &api, "", Body::empty())
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);

    // Opening the deletion link only asks.
    let link = path(&up["delete_url"]);
    assert_eq!(
        s.get(&Client::default(), &link).await.status,
        StatusCode::OK
    );
    assert_eq!(s.stored(), 2);
    assert_eq!(
        s.form(&Client::default(), &link, "").await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(s.stored(), 0);
    assert_eq!(
        s.get(&me, &path(&up["raw_url"])).await.status,
        StatusCode::NOT_FOUND
    );

    let up = s.upload(&me, "b.png", &png()).await.json();
    let api = format!("/api/files{}", path(&up["url"]));
    let ok = s.call(&boss, Method::DELETE, &api, "", Body::empty()).await;
    assert_eq!(ok.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn invites_work_once() {
    let s = Server::new().await;
    let code = db::create_invite(&s.app.db, false, "", 7).await.unwrap();
    let url = format!("/join/{code}");
    let nobody = Client::default();
    assert_eq!(s.get(&nobody, &url).await.status, StatusCode::OK);
    let short = s.form(&nobody, &url, "name=same&password=short").await;
    assert_eq!(short.status, StatusCode::BAD_REQUEST);
    let ok = s
        .form(&nobody, &url, "name=same&password=correct-horse")
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    let again = s
        .form(&nobody, &url, "name=two&password=correct-horse")
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);

    let old = db::create_invite(&s.app.db, false, "", -1).await.unwrap();
    let expired = s.get(&nobody, &format!("/join/{old}")).await;
    assert_eq!(expired.status, StatusCode::NOT_FOUND);
    assert_eq!(
        s.start(&nobody, "a", 1).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn other_sites_cannot_act_for_a_user() {
    let s = Server::new().await;
    let me = s.join("same", true).await;
    for origin in [Some("https://evil.test"), Some("null"), None] {
        let mut req = Request::post("/api/key").header(header::COOKIE, &me.cookie);
        if let Some(origin) = origin {
            req = req.header(header::ORIGIN, origin);
        }
        let answer = s.raw(req.body(Body::empty()).unwrap()).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn admin_pages_are_for_admins() {
    let s = Server::new().await;
    let boss = s.join("boss", true).await;
    let me = s.join("same", false).await;
    let key = s.key(&me).await;
    assert_eq!(s.get(&boss, "/admin").await.status, StatusCode::OK);
    assert_eq!(s.get(&me, "/admin").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        s.form(&me, "/admin/users/1", "quota_gb=1").await.status,
        StatusCode::NOT_FOUND
    );
    let own = s.upload(&boss, "secret-plan.txt", b"x").await;
    assert_eq!(own.status, StatusCode::OK);
    assert!(
        !s.get(&me, "/files?user=1")
            .await
            .text()
            .contains("secret-plan")
    );

    // A stopped user is out at once, with the session and with the key.
    s.form(&boss, "/admin/users/2", "quota_gb=1&disabled=1")
        .await;
    assert_eq!(s.get(&me, "/files").await.header("location"), "/login");
    assert_eq!(
        s.upload(&key, "a", b"x").await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn guessing_passwords_is_stopped() {
    let s = Server::new().await;
    s.join("same", false).await;
    let nobody = Client::default();
    let good = "name=same&password=correct-horse";
    let bad = "name=same&password=wrong-horse";
    assert_eq!(
        s.form(&nobody, "/login", good).await.status,
        StatusCode::SEE_OTHER
    );
    for _ in 0..10 {
        assert_eq!(
            s.form(&nobody, "/login", bad).await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        s.form(&nobody, "/login", good).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_new_password_ends_other_sessions() {
    let s = Server::new().await;
    let here = s.join("same", false).await;
    let login = s
        .form(
            &Client::default(),
            "/login",
            "name=same&password=correct-horse",
        )
        .await;
    let there = session(&login);
    let ok = s
        .form(
            &here,
            "/settings/password",
            "old=correct-horse&new=battery-staple",
        )
        .await;
    assert_eq!(ok.header("location"), "/settings?m=password");
    assert_eq!(s.get(&here, "/files").await.status, StatusCode::OK);
    assert_eq!(s.get(&there, "/files").await.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn embeds_can_be_turned_off() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    s.form(
        &me,
        "/settings/embed",
        "site=&author=&title=T&desc=&color=%23112233&strip=1",
    )
    .await;
    let up = s.upload(&me, "a.png", &png()).await.json();
    assert_eq!(up["url"], up["raw_url"]);
    let page = s.get(&me, &path(&up["page_url"])).await.text();
    assert!(!page.contains("og:title"));
    let bad = s
        .form(
            &me,
            "/settings/embed",
            "site=&author=&title=&desc=&color=red",
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn startup_removes_only_orphans() {
    let s = Server::new().await;
    let me = s.join("same", false).await;
    let id = s.start(&me, "a", 10).await.json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(s.app.tmp_path("sorphan"), b"x").unwrap();
    uploads::clean_tmp(&s.app).await.unwrap();
    assert!(s.app.tmp_path(&id).exists());
    assert!(!s.app.tmp_path("sorphan").exists());
}

#[tokio::test]
async fn plain_http_is_sent_to_https() {
    let s = Server::new().await;
    let req = Request::get("/login?m=bye")
        .header("x-forwarded-proto", "http")
        .body(Body::empty())
        .unwrap();
    let answer = s.raw(req).await;
    assert_eq!(answer.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(answer.header("location"), format!("{ORIGIN}/login?m=bye"));
    let normal = s.get(&Client::default(), "/login").await;
    assert_eq!(normal.status, StatusCode::OK);
    assert!(!normal.header("strict-transport-security").is_empty());
}
