//! The whole router, over HTTP, for a person who signed in.

use crate::web::Shared;
use reqwest::header::{CACHE_CONTROL, COOKIE, LOCATION};
use reqwest::{Client, StatusCode};

pub(crate) struct Site {
    pub base: String,
    pub client: Client,
}

pub(crate) async fn serve(app: Shared) -> Site {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, crate::web::router(app))
            .await
            .unwrap();
    });
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    Site { base, client }
}

pub(crate) struct Answer {
    pub status: StatusCode,
    pub cache: Option<String>,
    pub location: Option<String>,
    pub robots: Option<String>,
    pub body: String,
}

impl Site {
    async fn answer(&self, rb: reqwest::RequestBuilder) -> Answer {
        let r = rb.send().await.unwrap();
        let h = |n| {
            r.headers()
                .get(n)
                .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                .map(str::to_string)
        };
        let cache = h(CACHE_CONTROL);
        let location = h(LOCATION);
        let robots = h(reqwest::header::HeaderName::from_static("x-robots-tag"));
        Answer {
            status: r.status(),
            cache,
            location,
            robots,
            body: r.text().await.unwrap(),
        }
    }

    pub async fn get(&self, path: &str, session: Option<&str>) -> Answer {
        let mut rb = self.client.get(format!("{}{path}", self.base));
        if let Some(s) = session {
            rb = rb.header(COOKIE, format!("session={s}"));
        }
        self.answer(rb).await
    }

    pub async fn post(&self, path: &str, session: &str, form: &[(&str, &str)]) -> Answer {
        let rb = self
            .client
            .post(format!("{}{path}", self.base))
            .header(COOKIE, format!("session={session}"))
            .form(form);
        self.answer(rb).await
    }
}

const SID: &str = "e2e-session";

fn signed_in_app() -> Shared {
    let app = crate::sets::tests::app(&["hello"]);
    {
        let mut index = app.index.write().unwrap();
        index.by_pname.insert("hello".into(), "hello".into());
        index.pkgs.insert(
            "hello".into(),
            crate::area::Package {
                pname: "hello".into(),
                version: "2.12".into(),
                file: Some("pkgs/by-name/he/hello/package.nix".into()),
                maintainers: vec!["alice".into()],
                ..Default::default()
            },
        );
        // Nobody maintains it, and upstream is ahead: what a filter finds.
        index.by_pname.insert("world".into(), "world".into());
        index.pkgs.insert(
            "world".into(),
            crate::area::Package {
                pname: "world".into(),
                version: "1.0".into(),
                file: Some("pkgs/by-name/wo/world/package.nix".into()),
                ..Default::default()
            },
        );
        let mut h = crate::health::Health::clone(&app.health.read().unwrap());
        h.upstream.insert("world".into(), "1.1".into());
        *app.health.write().unwrap() = std::sync::Arc::new(h);
    }
    app.store
        .create_session(SID, "alice", "dummy-token")
        .unwrap();
    app.recompute().unwrap();
    app
}

fn private(a: &Answer, what: &str) {
    assert_eq!(
        a.cache.as_deref(),
        Some("private, no-store"),
        "{what}: Cache-Control"
    );
}

#[tokio::test]
async fn every_signed_in_page_answers_and_stays_private() {
    let app = signed_in_app();
    let site = serve(app.clone()).await;
    for path in [
        "/",
        "/inbox",
        "/packages?filter=mine",
        "/packages?filter=machines",
        "/packages?filter=maintain",
        "/packages?filter=watch",
        "/packages?filter=all",
        "/me/settings",
        "/me/progress",
        "/review",
        "/review?tab=ready",
        "/review?tab=bumps",
        "/review?tab=bumps&filter=mine&sort=newest&checks=pass",
        "/review?tab=all",
        "/u/alice",
        "/u/alice?tab=reviews",
        "/u/alice?tab=maintains",
        "/packages",
        "/p/hello",
        "/state",
    ] {
        let a = site.get(path, Some(SID)).await;
        assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.body);
        private(&a, path);
        assert!(a.body.contains("menu-login\">alice<"), "{path}: menu");
    }
}

#[tokio::test]
async fn a_visitor_gets_one_intro_one_list_and_one_row_of_links() {
    let site = serve(signed_in_app()).await;
    let a = site.get("/", None).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.body.matches("<h1").count(), 1, "{}", a.body);
    assert_eq!(a.body.matches("class=\"Box-title\"").count(), 1);
    assert!(a.body.contains("id=\"intro\""));
    assert!(
        a.body
            .contains("Box-title\">A first package to work on</h2>")
    );
    assert!(a.body.contains("class=\"search-inline"));
    let links = a
        .body
        .split("aria-label=\"More in nixpkgs\">")
        .nth(1)
        .and_then(|s| s.split("</nav>").next())
        .expect("a row of links");
    for href in ["/review?tab=unowned", "/packages", "/state"] {
        assert!(
            links.contains(&format!("class=\"btn btn-sm\" href=\"{href}\"")),
            "{href}"
        );
    }
    assert!(!a.body.contains("Hide"));
}

#[tokio::test]
async fn every_page_has_the_logo_and_the_icons() {
    let site = serve(signed_in_app()).await;
    let a = site.get("/", None).await;
    assert!(a.body.contains("class=\"site-logo\" aria-hidden=\"true\""));
    let svg = a
        .body
        .split("<link rel=\"icon\" href=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("an icon link");
    assert!(svg.starts_with("/static/favicon."), "{svg}");
    let icon = site.get(svg, None).await;
    assert_eq!(icon.status, StatusCode::OK);
    assert!(icon.body.starts_with("<svg"));
    for path in ["/favicon.ico", "/apple-touch-icon.png"] {
        let png = site.get(path, None).await;
        assert_eq!(png.status, StatusCode::OK, "{path}");
        assert_eq!(png.cache.as_deref(), Some("public, max-age=86400"));
    }
}

#[tokio::test]
async fn text_from_github_and_people_is_escaped() {
    let app = signed_in_app();
    {
        let mut index = app.index.write().unwrap();
        let p = index.pkgs.get_mut("hello").unwrap();
        p.facts = Some(crate::attrs::Facts {
            description: Some("<x> says hello".into()),
            ..Default::default()
        });
    }
    let mut p = crate::ledger::tests::pr(7, "alice", 0);
    p.title = "hello: <x> \"q\" & more".into();
    p.state = "OPEN".into();
    p.labels = vec!["<x>".into()];
    p.base = "<x>".into();
    app.store.put_prs(&[p]).unwrap();
    app.recompute().unwrap();
    let site = serve(app.clone()).await;
    site.post("/me/tags", SID, &[("tags", "<x>")]).await;
    for (path, raw) in [
        ("/pr/7", "hello: <x>"),
        ("/u/alice", "hello: <x>"),
        ("/", "hello: <x>"),
        ("/p/hello", "<x> says hello"),
        ("/me/settings", "<x></textarea>"),
    ] {
        let a = site.get(path, Some(SID)).await;
        assert_eq!(a.status, StatusCode::OK, "{path}");
        assert!(!a.body.contains(raw), "{path} has raw {raw}");
        assert!(!a.body.contains("<x>"), "{path} has <x>");
        assert!(a.body.contains("&lt;x&gt;"), "{path} has no escaped <x>");
    }
}

#[tokio::test]
async fn me_pages_show_their_parts() {
    let app = signed_in_app();
    let site = serve(app.clone()).await;
    for (filter, label) in [
        ("mine", "All"),
        ("machines", "On my machines"),
        ("maintain", "I maintain"),
        ("watch", "I watch"),
    ] {
        let a = site
            .get(&format!("/packages?filter={filter}"), Some(SID))
            .await;
        assert!(
            a.body.contains(&format!(
                "href=\"/packages?filter={filter}\" aria-current=\"page\">{label} <span class=\"Counter\">"
            )),
            "{filter}: {}",
            a.body
        );
        assert!(a.body.contains("href=\"/packages\" aria-current=\"page\""));
        assert!(a.body.contains("href=\"/packages?filter=all\">"));
        assert!(!a.body.contains(">All of nixpkgs <span class=\"Counter\">"));
    }
    for filter in ["mine", "machines"] {
        let a = site
            .get(&format!("/packages?filter={filter}"), Some(SID))
            .await;
        assert!(
            a.body
                .contains("href=\"/me/settings#upload\">Upload the packages of your machines"),
            "{filter}: {}",
            a.body
        );
    }
    let a = site.get("/packages?filter=all", Some(SID)).await;
    assert!(
        a.body.contains("Box-title\">Directories</h2>"),
        "{}",
        a.body
    );
    assert!(a.body.contains("href=\"/packages\">"));
    assert!(
        a.body
            .contains("href=\"/packages?filter=all\" aria-current=\"page\">All of nixpkgs")
    );
    let a = site.get("/packages", Some(SID)).await;
    assert!(
        a.body
            .contains("href=\"/packages?filter=mine\" aria-current=\"page\">All")
    );
    assert!(a.body.contains("href=\"/p/hello\""), "{}", a.body);
    assert!(a.body.contains("you maintain"));
    let a = site.get("/packages?q=hel", Some(SID)).await;
    assert_eq!(a.location.as_deref(), Some("/search?q=hel"));
    let a = site.get("/search?q=hel", Some(SID)).await;
    assert!(a.body.contains("href=\"/p/hello\""), "{}", a.body);
    assert!(a.body.contains("value=\"hel\""));
    let a = site.get("/search?q=%40alice", None).await;
    assert_eq!(a.location.as_deref(), Some("/u/alice"));
    // Qualifiers list the packages of all of nixpkgs with a trait.
    let a = site.get("/search?q=is:outdated", None).await;
    assert!(a.body.contains("href=\"/p/world\""), "{}", a.body);
    assert!(!a.body.contains("href=\"/p/hello\""), "{}", a.body);
    assert!(
        a.body.contains("Packages <span class=\"Counter\">1</span>"),
        "{}",
        a.body
    );
    let a = site
        .get("/search?q=-has:maintainer+-is:outdated", None)
        .await;
    assert!(!a.body.contains("href=\"/p/world\""), "{}", a.body);
    assert!(a.body.contains("Nothing matches"), "{}", a.body);
    let a = site.get("/search?q=is:unmaintained+wor", None).await;
    assert!(a.body.contains("href=\"/p/world\""), "{}", a.body);
    let a = site.get("/search?q=by:alice+sort:az", None).await;
    assert!(a.body.contains("href=\"/p/hello\""), "{}", a.body);
    assert!(!a.body.contains("href=\"/p/world\""), "{}", a.body);
    let a = site.get("/search?q=is:outdatd+colour:red", None).await;
    assert!(
        a.body.contains(
            "no is:outdatd: <a href=\"/search?q=is%3Aoutdated%20colour%3Ared\">is:outdated</a>?"
        ),
        "{}",
        a.body
    );
    assert!(a.body.contains("no colour: qualifier"), "{}", a.body);
    // The filter in the list of your packages.
    let a = site
        .get("/packages?filter=maintain&q=is:outdated", Some(SID))
        .await;
    assert!(!a.body.contains("href=\"/p/hello\""), "{}", a.body);
    assert!(a.body.contains("Nothing matches"), "{}", a.body);
    let a = site
        .get(
            "/packages?filter=maintain&q=-is:outdated+has:maintainer",
            Some(SID),
        )
        .await;
    assert!(a.body.contains("href=\"/p/hello\""), "{}", a.body);
    let a = site
        .get("/packages?filter=maintain&q=is:outdatd", Some(SID))
        .await;
    assert!(
        a.body.contains("no is:outdatd: <a href=\"/packages?filter=maintain&amp;q=is%3Aoutdated\">is:outdated</a>?"),
        "{}",
        a.body
    );
    // The same over the API, paged.
    let a = site.get("/api/v1/search?q=is:outdated&limit=1", None).await;
    let v: serde_json::Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["total"], 1, "{}", a.body);
    assert_eq!(v["results"][0]["name"], "world");
    assert!(v["next_cursor"].is_null());
    let a = site.get("/api/v1/search?q=sort:az&limit=1", None).await;
    let v: serde_json::Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["total"], 2, "{}", a.body);
    assert_eq!(v["results"][0]["name"], "hello");
    assert_eq!(v["next_cursor"], "1");
    let a = site
        .get("/api/v1/search?q=sort:az&limit=1&cursor=1", None)
        .await;
    let v: serde_json::Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["results"][0]["name"], "world");
    assert!(v["next_cursor"].is_null());
    let a = site.get("/api/v1/search?q=colour:red", None).await;
    let v: serde_json::Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["problems"][0]["message"], "no colour: qualifier");
    let a = site.get("/search?q=%23123", None).await;
    assert_eq!(a.location.as_deref(), Some("/pr/123"));
    let a = site.get("/packages", None).await;
    assert!(!a.body.contains("filter="), "a visitor sees no filter bar");
    assert!(!a.body.contains("Upload the packages"));
    let a = site.get("/inbox", Some(SID)).await;
    assert!(a.body.contains("<a href=\"/inbox\" aria-current=\"page\">"));
    assert!(!a.body.contains("site-tab\" href=\"/\" aria-current"));
    let a = site.get("/me/inbox", Some(SID)).await;
    assert_eq!(a.location.as_deref(), Some("/inbox"));
    let a = site.get("/me/settings", Some(SID)).await;
    assert!(
        a.body
            .contains("<a href=\"/me/settings\" aria-current=\"page\">")
    );
    for id in [
        "notifications",
        "feed",
        "upload",
        "api",
        "tags",
        "goal",
        "start",
    ] {
        assert!(a.body.contains(&format!(" id=\"{id}\">")), "#{id}");
    }
    let a = site.get("/review", Some(SID)).await;
    assert!(
        a.body
            .contains("href=\"/review?tab=foryou\" aria-current=\"page\">For you"),
        "{}",
        a.body
    );
    assert!(!a.body.contains("aria-label=\"Views\""));
    assert!(!a.body.contains("<details class=\"filter-more\" open>"));
    // A word of the box sets a filter; one the queue does not know is said.
    let a = site
        .get("/review?tab=all&q=checks:fail+checks:fal+hel", Some(SID))
        .await;
    assert!(
        a.body.contains("<option value=\"fail\" selected>"),
        "{}",
        a.body
    );
    assert!(
        a.body
            .contains("value=\"hel\" placeholder=\"Words in the title"),
        "{}",
        a.body
    );
    assert!(a.body.contains("<details class=\"filter-more\" open>"));
    assert!(
        a.body.contains("no checks:fal: <a href=\"/review?tab=all&amp;q=checks%3Afail%20checks%3Afail%20hel\">checks:fail</a>?"),
        "{}",
        a.body
    );
    let a = site.get("/review?tab=ready", Some(SID)).await;
    assert!(
        a.body
            .contains("href=\"/review?tab=ready\" aria-current=\"page\">Ready to merge")
    );
    assert!(a.body.contains("href=\"/review\">Needs review"));
    let a = site
        .post(
            "/me/review/hide",
            SID,
            &[("number", "42"), ("back", "/review?tab=all&checks=fail")],
        )
        .await;
    assert_eq!(a.location.as_deref(), Some("/review?tab=all&checks=fail"));
    assert!(app.store.hidden_prs("alice").unwrap().contains(&42));
    let a = site
        .get("/review?tab=all&hidden=1&checks=fail", Some(SID))
        .await;
    assert!(a.body.contains("Hidden by you"), "{}", a.body);
    assert!(a.body.contains("<option value=\"fail\" selected>"));
    assert!(a.body.contains("<details class=\"filter-more\" open>"));
    let a = site
        .post(
            "/me/review/hide",
            SID,
            &[("number", "42"), ("hide", "0"), ("back", "//evil.example")],
        )
        .await;
    assert_eq!(a.location.as_deref(), Some("/review"));
    assert!(app.store.hidden_prs("alice").unwrap().is_empty());
    let a = site.get("/me/progress", Some(SID)).await;
    assert!(a.body.contains(">This week<") && a.body.contains("Set a weekly goal"));
    assert!(a.body.contains("id=\"over-time\"") && a.body.contains("id=\"badges\""));
    assert!(!a.body.contains("These are the rules of Maintainer Mode"));
}

#[tokio::test]
async fn forms_change_what_the_pages_show() {
    let app = signed_in_app();
    let site = serve(app.clone()).await;

    let a = site.post("/me/watch", SID, &[("name", "hello")]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER, "{}", a.body);
    private(&a, "watch");
    assert_eq!(a.location.as_deref(), Some("/packages?filter=watch"));
    assert_eq!(app.store.watched("alice").unwrap(), vec!["pkg:hello"]);
    let a = site.get("/packages?filter=watch", Some(SID)).await;
    assert!(a.body.contains("value=\"pkg:hello\""), "{}", a.body);

    let a = site
        .post("/me/watch/remove", SID, &[("key", "pkg:hello")])
        .await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    assert_eq!(a.location.as_deref(), Some("/packages?filter=watch"));
    assert!(app.store.watched("alice").unwrap().is_empty());

    let a = site
        .post(
            "/me/inbox/view",
            SID,
            &[("show", "unread"), ("back", "/inbox?kind=pr")],
        )
        .await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    assert_eq!(a.location.as_deref(), Some("/inbox?kind=pr"));
    private(&a, "inbox/view");

    let a = site.post("/me/inbox/read", SID, &[]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    private(&a, "inbox/read");

    // a bare post, with no body and no content type, as the VM test sends it
    let rb = site
        .client
        .post(format!("{}/me/inbox/read", site.base))
        .header(COOKIE, format!("session={SID}"));
    let a = site.answer(rb).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER, "inbox/read without a form");

    // the same form with checked events: repeated `id` fields
    let a = site
        .post(
            "/me/inbox/read",
            SID,
            &[
                ("selected", "1"),
                ("id", "pr-1-opened"),
                ("id", "pr-2-opened"),
                ("back", "/inbox?kind=pr"),
            ],
        )
        .await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    assert_eq!(a.location.as_deref(), Some("/inbox?kind=pr"));
    private(&a, "inbox/read some");
    assert_eq!(app.store.read_ids("alice").unwrap().len(), 2);
    let a = site
        .post(
            "/me/inbox/read",
            SID,
            &[("id", "pr-3-opened"), ("back", "//evil.example")],
        )
        .await;
    assert_eq!(a.location.as_deref(), Some("/inbox"));

    let a = site
        .post(
            "/me/tags",
            SID,
            &[("tags", "pkgs/development/python-modules/\n\n")],
        )
        .await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    assert_eq!(a.location.as_deref(), Some("/me/settings#tags"));
    let a = site.get("/me/settings", Some(SID)).await;
    assert!(
        a.body
            .contains(">pkgs/development/python-modules</textarea>")
    );

    let a = site.post("/me/progress", SID, &[("goal", "3")]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let a = site.get("/me/progress", Some(SID)).await;
    assert!(
        a.body.contains("of your goal of 3 pull requests this week"),
        "{}",
        a.body
    );
    let a = site.post("/me/progress", SID, &[("goal", "many")]).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);

    let a = site.post("/me/feed", SID, &[]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let a = site.get("/me/settings", Some(SID)).await;
    let feed = a
        .body
        .split("/feed/")
        .nth(1)
        .and_then(|s| s.split(['"', '<']).next())
        .expect("a feed link")
        .to_string();
    let a = site.get(&format!("/feed/{feed}"), None).await;
    assert_eq!(a.status, StatusCode::OK);
    assert!(a.body.starts_with("<?xml"));
    assert!(
        a.body
            .contains("<feed xmlns=\"http://www.w3.org/2005/Atom\">")
    );

    let a = site.post("/me/upload-token", SID, &[]).await;
    assert_eq!(a.status, StatusCode::OK);
    private(&a, "upload-token");
    assert!(a.body.contains("aria-label=\"upload token\""));
}

#[tokio::test]
async fn public_pages_keep_private_data_out() {
    let app = signed_in_app();
    let site = serve(app.clone()).await;
    site.post("/me/watch", SID, &[("key", "area:pkgs/secret-watch")])
        .await;
    site.post("/me/feed", SID, &[]).await;
    site.post("/me/upload-token", SID, &[]).await;
    site.post("/me/tags", SID, &[("tags", "pkgs/secret-tag")])
        .await;
    let feed = app
        .store
        .feed_token("alice")
        .unwrap()
        .expect("a feed token");
    for path in [
        "/u/alice",
        "/u/alice?tab=reviews",
        "/u/alice?tab=maintains",
        "/api/v1/people/alice",
        "/p/hello",
    ] {
        let a = site.get(path, None).await;
        assert_eq!(a.status, StatusCode::OK, "{path}");
        for secret in [
            "secret-watch",
            "dummy-token",
            "pkgs/secret-tag",
            feed.as_str(),
            SID,
        ] {
            assert!(!a.body.contains(secret), "{path} shows {secret}");
        }
        assert_ne!(a.cache.as_deref(), Some("private, no-store"), "{path}");
        let person = path.starts_with("/u/");
        assert_eq!(a.robots.is_some(), person, "{path}: X-Robots-Tag");
    }
    let robots = site.get("/robots.txt", None).await.body;
    assert!(robots.lines().any(|l| l == "Disallow: /u/"), "{robots}");
}

#[tokio::test]
async fn settings_tokens_and_sign_out() {
    let app = signed_in_app();
    let site = serve(app.clone()).await;
    let a = site
        .post("/me/watch", SID, &[("key", "area:pkgs/development")])
        .await;
    assert_eq!(a.location.as_deref(), Some("/a/pkgs/development"));
    let a = site
        .post("/me/watch", SID, &[("name", "no-such-thing")])
        .await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    private(&a, "a refused watch");
    let a = site.post("/me/watch/maintained", SID, &[]).await;
    assert_eq!(a.location.as_deref(), Some("/packages?filter=maintain"));
    assert!(
        app.store
            .watched("alice")
            .unwrap()
            .contains(&"pkg:hello".to_string())
    );
    let a = site.get("/packages?filter=maintain", Some(SID)).await;
    assert!(a.body.contains("href=\"/p/hello\""));

    site.post("/me/tags", SID, &[("tags", "<script>x</script>")])
        .await;
    let a = site.get("/me/settings", Some(SID)).await;
    assert!(!a.body.contains("<script>x"));
    assert!(a.body.contains("&lt;script&gt;x&lt;"));

    let a = site.post("/me/api-token", SID, &[]).await;
    assert_eq!(a.status, StatusCode::OK);
    private(&a, "api-token");
    let token = a
        .body
        .split("readonly value=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap()
        .to_string();
    assert_eq!(
        crate::apitoken::login_of(&app, &token).as_deref(),
        Some("alice")
    );
    let a = site.post("/me/api-token/delete", SID, &[]).await;
    assert_eq!(a.location.as_deref(), Some("/me/settings#api"));
    assert!(crate::apitoken::login_of(&app, &token).is_none());
    let a = site.post("/me/upload-token/delete", SID, &[]).await;
    assert_eq!(a.location.as_deref(), Some("/me/settings#upload"));
    let a = site.post("/me/start", SID, &[("done", "1")]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);

    let a = site.post("/auth/logout", SID, &[]).await;
    assert_eq!(a.location.as_deref(), Some("/"));
    let a = site.get("/inbox", Some(SID)).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let a = site.get("/review", Some(SID)).await;
    assert!(!a.body.contains("menu-login"));
}

/// Hydra builds `python3Packages.certifi` as `python314Packages.certifi`:
/// the page names that job, and the Hydra name leads to the page.
#[tokio::test]
async fn a_package_of_an_alias_set_names_its_hydra_job_and_the_job_name_redirects() {
    let app = signed_in_app();
    {
        let mut index = app.index.write().unwrap();
        index.pkgs.insert(
            "python3Packages.certifi".into(),
            crate::area::Package {
                pname: "certifi".into(),
                version: "2026.07.22".into(),
                file: Some("pkgs/development/python-modules/certifi/default.nix".into()),
                maintainers: vec!["alice".into()],
                ..Default::default()
            },
        );
        index
            .hydra_sets
            .insert("python3Packages".into(), "python314Packages".into());
    }
    crate::builds::refresh(&app);
    let site = serve(app.clone()).await;
    let a = site.get("/p/python3Packages.certifi", None).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert!(
        a.body
            .contains("nixpkgs/unstable/python314Packages.certifi.x86_64-linux"),
        "{}",
        a.body
    );
    assert!(!a.body.contains("python3Packages.certifi.x86_64-linux"));
    let a = site.get("/p/python314Packages.certifi", None).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER, "{}", a.body);
    assert_eq!(a.location.as_deref(), Some("/p/python3Packages.certifi"));
    let a = site.get("/p/python313Packages.certifi", None).await;
    assert_eq!(
        a.status,
        StatusCode::NOT_FOUND,
        "another Python is no alias"
    );
    let a = site
        .get("/api/v1/packages/python314Packages.certifi", None)
        .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    let v: serde_json::Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["attr"], "python3Packages.certifi");
    assert_eq!(
        v["hydra_job"],
        "nixpkgs/unstable/python314Packages.certifi.x86_64-linux"
    );
}
