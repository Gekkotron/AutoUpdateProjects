mod common;

use common::TestEnv;
use geekom_updater::app::bind_with_retry;
use reqwest::{Method, StatusCode};
use std::time::Duration;

#[tokio::test]
async fn healthz_open() {
    let env = TestEnv::start().await;
    let r = reqwest::get(env.url("/healthz")).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.text().await.unwrap(), "ok");
}

#[tokio::test]
async fn api_requires_token() {
    let env = TestEnv::start().await;
    let r = env
        .client
        .get(env.url("/api/projects"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(r.headers()["www-authenticate"], "Bearer");
    let r = env
        .client
        .get(env.url("/api/projects"))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_shows_project_with_script_and_head() {
    let env = TestEnv::builder().project("demo", "echo hi").start().await;
    let v: serde_json::Value = env
        .req(Method::GET, "/api/projects")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p = &v[0];
    assert_eq!(p["name"], "demo");
    assert_eq!(p["repo"], "owner/demo");
    assert_eq!(p["script"], "update.sh");
    assert_eq!(p["head"].as_str().unwrap().len(), 40);
    assert!(p["last_job"].is_null());
}

#[tokio::test]
async fn update_runs_and_job_readable() {
    let env = TestEnv::builder()
        .project("demo", "echo hello-from-script")
        .start()
        .await;
    let r = env
        .req(Method::POST, "/api/projects/demo/update")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let job: serde_json::Value = r.json().await.unwrap();
    let done = env.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded");
    assert!(
        done["log_tail"]
            .as_str()
            .unwrap()
            .contains("hello-from-script")
    );
}

#[tokio::test]
async fn update_all_queues_every_project() {
    let env = TestEnv::builder()
        .project("one", "echo 1")
        .project("two", "echo 2")
        .start()
        .await;
    let r = env
        .req(Method::POST, "/api/update-all")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let jobs: serde_json::Value = r.json().await.unwrap();
    let jobs = jobs.as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        let done = env.wait_job(job["id"].as_str().unwrap()).await;
        assert_eq!(done["state"], "succeeded");
    }
}

#[tokio::test]
async fn unknown_project_404() {
    let env = TestEnv::start().await;
    let r = env
        .req(Method::POST, "/api/projects/nope/update")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["error"], "unknown project");
    let r = env.req(Method::GET, "/api/jobs/nope").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["error"], "unknown job");
}

#[tokio::test]
async fn tail_is_clamped() {
    let env = TestEnv::builder()
        .project(
            "demo",
            "i=0; while [ $i -lt 3000 ]; do echo line$i; i=$((i+1)); done",
        )
        .start()
        .await;
    let job: serde_json::Value = env
        .req(Method::POST, "/api/projects/demo/update")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = job["id"].as_str().unwrap();
    env.wait_job(id).await;
    let v: serde_json::Value = env
        .req(Method::GET, &format!("/api/jobs/{id}?tail=999999"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["log_tail"].as_str().unwrap().lines().count(), 2000);
    let v: serde_json::Value = env
        .req(Method::GET, &format!("/api/jobs/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["log_tail"].as_str().unwrap().lines().count(), 100);
}

#[tokio::test]
async fn bind_retry_gives_up() {
    let err = bind_with_retry(
        "203.0.113.1:7878".parse().unwrap(),
        Duration::from_millis(200),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("203.0.113.1:7878"));
}

#[tokio::test]
async fn update_all_queues_own_project_last() {
    let env = TestEnv::builder()
        .project("updater", "echo self")
        .project("app", "echo app")
        .start()
        .await;
    // The updater's own repo restarts the service after its job: it goes last.
    let input = geekom_updater::projects::ProjectInput {
        name: Some("updater".into()),
        repo: "gekkotron/autoupdateprojects".into(),
        folder: "updater".into(),
        timeout_minutes: None,
        health_url: None,
        env: Default::default(),
        auto_update: None,
    };
    env.state.store.update("updater", input).unwrap();
    let r = env
        .req(Method::POST, "/api/update-all")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let jobs: serde_json::Value = r.json().await.unwrap();
    let order: Vec<&str> = jobs
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["project"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["app", "updater"]);
    for job in jobs.as_array().unwrap() {
        env.wait_job(job["id"].as_str().unwrap()).await;
    }
}
