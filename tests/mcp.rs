mod common;

use std::time::{Duration, Instant};

use common::TestEnv;
use reqwest::Method;
use serde_json::{Value, json};

/// Latest protocol version rmcp 3.12 can answer `initialize` with.
const PROTOCOL: &str = "2025-11-25";

/// POST a JSON-RPC message to `/mcp`; returns (status, parsed body or Null).
/// Handles both `application/json` and SSE (`data:` lines) responses.
async fn rpc(env: &TestEnv, body: Value) -> (u16, Value) {
    let resp = env
        .req(Method::POST, "/mcp")
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let is_sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    let text = resp.text().await.unwrap();
    // Stateless mode with JSON responses: plain tool calls must not stream.
    assert!(!is_sse, "expected application/json, got SSE: {text}");
    let value = if is_sse {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
            .next_back()
            .unwrap_or(Value::Null)
    } else {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn handshake(env: &TestEnv) -> Value {
    let (status, init) = rpc(
        env,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }}),
    )
    .await;
    assert_eq!(status, 200, "{init}");
    let (status, _) = rpc(
        env,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert!(status == 200 || status == 202, "initialized: {status}");
    init
}

async fn call(env: &TestEnv, id: u64, name: &str, args: Value) -> Value {
    let (status, v) = rpc(
        env,
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
               "params":{"name":name,"arguments":args}}),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    v["result"].clone()
}

fn text_of(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn mcp_requires_token() {
    let env = TestEnv::start().await;
    let resp = env
        .client
        .post(env.url("/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn mcp_get_requires_token() {
    let env = TestEnv::start().await;
    let resp = env.client.get(env.url("/mcp")).send().await.unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn initialize_then_tools_list() {
    let env = TestEnv::start().await;
    let init = handshake(&env).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "geekom-updater");
    let (_, v) = rpc(&env, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await;
    let mut names: Vec<&str> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["get_job", "list_projects", "update_project"]);
}

#[tokio::test]
async fn list_projects_matches_rest() {
    let env = TestEnv::builder().project("demo", "echo hi").start().await;
    handshake(&env).await;
    let result = call(&env, 2, "list_projects", json!({})).await;
    let mut mcp: Value = serde_json::from_str(&text_of(&result)).unwrap();
    let mut rest: Value = env
        .req(Method::GET, "/api/projects")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // The background upstream check may finish between the two calls.
    for v in [&mut mcp, &mut rest] {
        for p in v.as_array_mut().unwrap() {
            p.as_object_mut().unwrap().remove("upstream");
        }
    }
    assert_eq!(mcp, rest);
    assert_eq!(mcp[0]["name"], "demo");
}

#[tokio::test]
async fn call_update_then_get_job() {
    let env = TestEnv::builder()
        .project("demo", "echo hello-from-demo")
        .start()
        .await;
    handshake(&env).await;
    let result = call(&env, 2, "update_project", json!({"project": "demo"})).await;
    assert_ne!(result["isError"], true, "{result}");
    let job: Value = serde_json::from_str(&text_of(&result)).unwrap();
    let id = job["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut n = 3;
    loop {
        let result = call(&env, n, "get_job", json!({"job_id": id, "tail_lines": 50})).await;
        let view: Value = serde_json::from_str(&text_of(&result)).unwrap();
        if view["state"] == "succeeded" {
            assert!(
                view["log_tail"]
                    .as_str()
                    .unwrap()
                    .contains("hello-from-demo"),
                "{view}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "job did not succeed in time: {view}"
        );
        n += 1;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn unknown_project_is_tool_error() {
    let env = TestEnv::start().await;
    handshake(&env).await;
    let result = call(&env, 2, "update_project", json!({"project": "nope"})).await;
    assert_eq!(result["isError"], true);
    assert_eq!(text_of(&result), "unknown project: nope");
}

#[tokio::test]
async fn unknown_job_is_tool_error() {
    let env = TestEnv::start().await;
    handshake(&env).await;
    let result = call(&env, 2, "get_job", json!({"job_id": "nope"})).await;
    assert_eq!(result["isError"], true);
    assert_eq!(text_of(&result), "unknown job: nope");
}
