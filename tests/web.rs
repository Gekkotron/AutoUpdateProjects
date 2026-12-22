mod common;

use common::TestEnv;
use geekom_updater::auth::hash_password;
use geekom_updater::autoupdate::{AutoUpdate, TimeOfDay};
use reqwest::{Client, StatusCode, redirect::Policy};

const PW: &str = "correct horse";

fn web_client() -> Client {
    Client::builder()
        .cookie_store(true)
        .redirect(Policy::none())
        .build()
        .unwrap()
}

async fn env_with(projects: &[(&str, &str)]) -> TestEnv {
    let mut b = TestEnv::builder().admin_password_hash(&hash_password(PW).unwrap());
    for (n, s) in projects {
        b = b.project(n, s);
    }
    b.start().await
}

async fn post_form(
    env: &TestEnv,
    c: &Client,
    path: &str,
    form: &[(&str, &str)],
) -> reqwest::Response {
    c.post(env.url(path))
        .header("Origin", &env.base)
        .form(form)
        .send()
        .await
        .unwrap()
}

async fn logged_in(env: &TestEnv) -> Client {
    let c = web_client();
    let r = post_form(env, &c, "/login", &[("password", PW)]).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    c
}

fn location(r: &reqwest::Response) -> &str {
    r.headers()["location"].to_str().unwrap()
}

async fn api_projects(env: &TestEnv) -> serde_json::Value {
    let mut v: serde_json::Value = env
        .req(reqwest::Method::GET, "/api/projects")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // heads can legitimately differ run to run only via jobs; none run here
    for p in v.as_array_mut().unwrap() {
        let p = p.as_object_mut().unwrap();
        p.remove("head");
        // Filled in by the background check at any moment.
        p.remove("upstream");
    }
    v
}

fn make_folder(env: &TestEnv, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    let d = env.projects_root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    let s = d.join("update.sh");
    std::fs::write(&s, "#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&s, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn redirects_to_login_without_session() {
    let env = env_with(&[]).await;
    let c = web_client();
    let r = c.get(env.url("/")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/login");
    let r = post_form(&env, &c, "/projects", &[("repo", "a/b")]).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/login");
}

#[tokio::test]
async fn login_wrong_password() {
    let env = env_with(&[]).await;
    let r = post_form(&env, &web_client(), "/login", &[("password", "nope")]).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.text().await.unwrap().contains("Wrong password"));
}

#[tokio::test]
async fn login_rate_limited_after_5() {
    let env = env_with(&[]).await;
    let c = web_client();
    for _ in 0..5 {
        let r = post_form(&env, &c, "/login", &[("password", "nope")]).await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    let r = post_form(&env, &c, "/login", &[("password", PW)]).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn concurrent_wrong_logins_limited() {
    let env = env_with(&[]).await;
    let mut tasks = Vec::new();
    for _ in 0..10 {
        let c = web_client();
        let (url, base) = (env.url("/login"), env.base.clone());
        tasks.push(tokio::spawn(async move {
            c.post(url)
                .header("Origin", base)
                .form(&[("password", "nope")])
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    let mut ok = 0;
    let mut limited = 0;
    for t in tasks {
        match t.await.unwrap() {
            StatusCode::OK => ok += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            s => panic!("unexpected {s}"),
        }
    }
    assert!(ok <= 5, "{ok} wrong logins passed the limiter");
    assert_eq!(ok + limited, 10);
}

#[tokio::test]
async fn login_then_list_shows_projects() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    let c = logged_in(&env).await;
    let r = c.get(env.url("/")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    let body = r.text().await.unwrap();
    assert!(
        body.contains("alpha") && body.contains("owner/alpha"),
        "{body}"
    );
    // logout clears the session
    let r = post_form(&env, &c, "/logout", &[]).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let r = c.get(env.url("/")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn footer_shows_version_only_when_logged_in() {
    let footer = format!("geekom-updater v{}", env!("CARGO_PKG_VERSION"));
    let env = env_with(&[]).await;
    let login_page = web_client()
        .get(env.url("/login"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!login_page.contains(&footer), "{login_page}");
    let c = logged_in(&env).await;
    let body = c
        .get(env.url("/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("<footer"), "{body}");
    assert!(body.contains(&footer), "{body}");
}

#[tokio::test]
async fn session_cookie_flags() {
    let env = env_with(&[]).await;
    let r = post_form(&env, &web_client(), "/login", &[("password", PW)]).await;
    let sc = r.headers()["set-cookie"].to_str().unwrap().to_string();
    for part in [
        "gu_session=",
        "HttpOnly",
        "SameSite=Strict",
        "Path=/",
        "Max-Age=43200",
    ] {
        assert!(sc.contains(part), "{sc}");
    }
}

#[tokio::test]
async fn add_project_via_form() {
    let env = env_with(&[]).await;
    make_folder(&env, "Newproj");
    let c = logged_in(&env).await;
    let page = c.get(env.url("/projects/new")).send().await.unwrap();
    assert!(
        page.text()
            .await
            .unwrap()
            .contains("<option value=\"Newproj\"")
    );
    let r = post_form(
        &env,
        &c,
        "/projects",
        &[
            ("repo", "me/newproj"),
            ("folder", "Newproj"),
            ("name", ""),
            ("timeout_minutes", "5"),
            ("health_url", ""),
            ("env", "FOO=bar\n\nBAZ=a=b\n"),
        ],
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::SEE_OTHER,
        "{}",
        r.text().await.unwrap()
    );
    let v = api_projects(&env).await;
    assert_eq!(v[0]["name"], "newproj");
    let p = env.state.store.get("newproj").unwrap();
    assert_eq!(p.timeout_minutes, 5);
    assert_eq!(p.env["BAZ"], "a=b");
}

#[tokio::test]
async fn add_rejects_folder_outside_root() {
    let env = env_with(&[]).await;
    let c = logged_in(&env).await;
    let r = post_form(
        &env,
        &c,
        "/projects",
        &[("repo", "me/x"), ("folder", "../x"), ("env", "")],
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        r.text()
            .await
            .unwrap()
            .contains("folder must be a direct child of the projects root")
    );
    assert!(env.state.store.list().is_empty());
}

#[tokio::test]
async fn env_line_without_equals_is_form_error() {
    let env = env_with(&[]).await;
    make_folder(&env, "p");
    let c = logged_in(&env).await;
    let r = post_form(
        &env,
        &c,
        "/projects",
        &[("repo", "me/p"), ("folder", "p"), ("env", "NOEQUALS")],
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.text().await.unwrap().contains("NOEQUALS"));
    assert!(env.state.store.list().is_empty());
}

#[tokio::test]
async fn project_named_new_is_editable() {
    let env = env_with(&[("new", "echo hi")]).await;
    let c = logged_in(&env).await;
    let page = c.get(env.url("/projects/new/edit")).send().await.unwrap();
    let body = page.text().await.unwrap();
    assert!(body.contains("action=\"/projects/new/edit\""), "{body}");
    let r = post_form(
        &env,
        &c,
        "/projects/new/edit",
        &[
            ("repo", "me/changed"),
            ("folder", "new"),
            ("name", "new"),
            ("timeout_minutes", "7"),
            ("health_url", ""),
            ("env", ""),
        ],
    )
    .await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(env.state.store.get("new").unwrap().repo, "me/changed");
}

#[tokio::test]
async fn add_form_shows_detected_script() {
    let env = env_with(&[]).await;
    make_folder(&env, "WithScript");
    std::fs::create_dir_all(env.projects_root.join("Bare")).unwrap();
    let c = logged_in(&env).await;
    let body = c
        .get(env.url("/projects/new"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("WithScript (update.sh)"), "{body}");
    assert!(body.contains("Bare (no update script)"), "{body}");
}

#[tokio::test]
async fn remove_form_asks_for_confirmation() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    let c = logged_in(&env).await;
    let body = c
        .get(env.url("/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("onsubmit=\"return confirm("), "{body}");
}

#[tokio::test]
async fn edit_and_remove() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    let c = logged_in(&env).await;
    let page = c.get(env.url("/projects/alpha/edit")).send().await.unwrap();
    let body = page.text().await.unwrap();
    assert!(
        body.contains("owner/alpha") && body.contains("update.sh"),
        "{body}"
    );
    let r = post_form(
        &env,
        &c,
        "/projects/alpha/edit",
        &[
            ("repo", "me/renamed"),
            ("folder", "alpha"),
            ("name", "alpha"),
            ("timeout_minutes", "7"),
            ("health_url", "http://localhost:80/h"),
            ("env", "K=v"),
        ],
    )
    .await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let p = env.state.store.get("alpha").unwrap();
    assert_eq!(p.repo, "me/renamed");
    assert_eq!(p.timeout_minutes, 7);
    let r = post_form(&env, &c, "/projects/alpha/remove", &[]).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert!(env.state.store.list().is_empty());
}

#[tokio::test]
async fn update_button_runs_job_and_log_pages_work() {
    let env = env_with(&[("alpha", "echo hello-log")]).await;
    let c = logged_in(&env).await;
    let r = post_form(&env, &c, "/projects/alpha/update", &[]).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let loc = location(&r).to_string();
    assert!(loc.starts_with("/projects/alpha/log?job="), "{loc}");
    let id = loc.split("job=").nth(1).unwrap().to_string();
    env.wait_job(&id).await;
    let txt = c
        .get(env.url(&format!("/projects/alpha/log.txt?job={id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(txt.status(), StatusCode::OK);
    assert!(
        txt.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert!(txt.text().await.unwrap().contains("hello-log"));
    let page = c
        .get(env.url(&loc))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        page.contains("hello-log") && page.contains("succeeded"),
        "{page}"
    );
    // list page shows state
    let list = c
        .get(env.url("/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(list.contains("succeeded"));
}

#[tokio::test]
async fn log_txt_requires_session_and_matching_project() {
    let env = env_with(&[("alpha", "echo a"), ("beta", "echo b")]).await;
    let job = env.state.runner.enqueue("alpha").unwrap();
    env.wait_job(&job.id).await;
    let anon = web_client();
    let r = anon
        .get(env.url(&format!("/projects/alpha/log.txt?job={}", job.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let c = logged_in(&env).await;
    let r = c
        .get(env.url(&format!("/projects/beta/log.txt?job={}", job.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn post_without_origin_403() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    let c = logged_in(&env).await;
    let r = c
        .post(env.url("/projects/alpha/remove"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = c
        .post(env.url("/projects/alpha/remove"))
        .header("Origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(env.state.store.get("alpha").is_some());
}

#[tokio::test]
async fn token_cannot_mutate_projects() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    make_folder(&env, "Other");
    let before = api_projects(&env).await;
    let c = web_client(); // no session cookie
    for (path, form) in [
        ("/projects", vec![("repo", "me/o"), ("folder", "Other")]),
        (
            "/projects/alpha/edit",
            vec![("repo", "me/o"), ("folder", "alpha")],
        ),
        ("/projects/alpha/remove", vec![]),
        ("/projects/alpha/update", vec![]),
    ] {
        let r = c
            .post(env.url(path))
            .header("Origin", &env.base)
            .bearer_auth(&env.token)
            .form(&form)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(location(&r), "/login", "{path}");
    }
    assert_eq!(api_projects(&env).await, before);
    assert!(env.state.runner.last_for("alpha").is_none());
}

#[tokio::test]
async fn log_page_escapes_html() {
    let env = env_with(&[(
        "alpha",
        "echo '<script>alert(1)</script>'; printf '\\377\\r50%%\\n'",
    )])
    .await;
    let c = logged_in(&env).await;
    let job = env.state.runner.enqueue("alpha").unwrap();
    env.wait_job(&job.id).await;
    let r = c
        .get(env.url(&format!("/projects/alpha/log?job={}", job.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body = r.text().await.unwrap();
    assert!(
        body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{body}"
    );
    assert!(!body.contains("<script>alert(1)"));
}

#[tokio::test]
async fn web_disabled_without_hash() {
    let env = TestEnv::start().await;
    let c = web_client();
    for path in ["/", "/login", "/projects/new"] {
        let r = c.get(env.url(path)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{path}");
        assert!(r.text().await.unwrap().contains("Web login disabled"));
    }
    let r = post_form(&env, &c, "/login", &[("password", "x")]).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.text().await.unwrap().contains("Web login disabled"));
}

#[tokio::test]
async fn edit_missing_folder_does_not_retarget() {
    let env = env_with(&[("alpha", "echo hi")]).await;
    make_folder(&env, "Other"); // a valid decoy that would sort first
    let dir_before = env.state.store.get("alpha").unwrap().dir;
    std::fs::remove_dir_all(&dir_before).unwrap();
    let c = logged_in(&env).await;
    let body = c
        .get(env.url("/projects/alpha/edit"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("<option value=\"alpha\" selected>alpha (missing)</option>"),
        "{body}"
    );
    let r = post_form(
        &env,
        &c,
        "/projects/alpha/edit",
        &[
            ("repo", "owner/alpha"),
            ("folder", "alpha"),
            ("name", "alpha"),
            ("timeout_minutes", "9"),
            ("health_url", ""),
            ("env", ""),
        ],
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(env.state.store.get("alpha").unwrap().dir, dir_before);
}

#[tokio::test]
async fn new_form_has_disabled_placeholder() {
    let env = env_with(&[]).await;
    make_folder(&env, "Aaa");
    let c = logged_in(&env).await;
    let body = c
        .get(env.url("/projects/new"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("<option value=\"\" disabled selected>"),
        "{body}"
    );
}

#[tokio::test]
async fn global_auto_update_persists_and_shows() {
    let env = env_with(&[("demo", "echo hi")]).await;
    let c = logged_in(&env).await;
    let r = post_form(
        &env,
        &c,
        "/settings/auto-update",
        &[("auto_update", "daily"), ("auto_update_at", "05:30")],
    )
    .await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/");
    assert_eq!(
        env.state.settings.get().auto_update,
        AutoUpdate::Daily {
            at: TimeOfDay::parse("05:30").unwrap()
        }
    );
    let page = c.get(env.url("/")).send().await.unwrap();
    let page = page.text().await.unwrap();
    assert!(page.contains("Auto-updates daily at 05:30 UTC"), "{page}");
    assert!(page.contains(r#"value="05:30""#), "{page}");

    let r = post_form(
        &env,
        &c,
        "/settings/auto-update",
        &[("auto_update", "daily"), ("auto_update_at", "")],
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let page = r.text().await.unwrap();
    assert!(page.contains("auto-update time must be HH:MM"), "{page}");
}

#[tokio::test]
async fn project_auto_update_override_persists() {
    let env = env_with(&[("demo", "echo hi")]).await;
    let c = logged_in(&env).await;
    let edit = |at: &'static str| {
        [
            ("repo", "owner/demo"),
            ("folder", "demo"),
            ("auto_update", "daily"),
            ("auto_update_at", at),
        ]
    };
    let r = post_form(&env, &c, "/projects/demo/edit", &edit("05:30")).await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let expected = Some(AutoUpdate::Daily {
        at: TimeOfDay::parse("05:30").unwrap(),
    });
    assert_eq!(env.state.store.get("demo").unwrap().auto_update, expected);
    let projects = api_projects(&env).await;
    assert_eq!(projects[0]["auto_update"]["at"], "05:30");
    assert_eq!(projects[0]["auto_update_default"], false);

    let r = post_form(&env, &c, "/projects/demo/edit", &edit("25:00")).await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let page = r.text().await.unwrap();
    assert!(page.contains("auto-update time must be HH:MM"), "{page}");
    assert_eq!(env.state.store.get("demo").unwrap().auto_update, expected);
}

#[tokio::test]
async fn favicon_is_public_and_pages_link_it() {
    // Served before login, and even with the web login disabled.
    for env in [env_with(&[]).await, TestEnv::start().await] {
        for path in ["/favicon.svg", "/favicon.ico"] {
            let r = web_client().get(env.url(path)).send().await.unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert_eq!(r.headers()["content-type"], "image/svg+xml");
            assert!(r.text().await.unwrap().starts_with("<svg"));
        }
    }
    let env = env_with(&[]).await;
    let r = web_client().get(env.url("/login")).send().await.unwrap();
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(csp.contains("img-src 'self'"), "{csp}");
    let body = r.text().await.unwrap();
    assert!(body.contains(r#"rel="icon""#) && body.contains(r#"href="/favicon.svg""#));
    assert!(body.contains(r#"<svg class="mark""#));
}
