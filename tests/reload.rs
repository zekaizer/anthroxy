mod support;

use std::sync::{Arc, Mutex};

use anthroxy::config::{Config, process_env};
use anthroxy::server::{Loaded, ReloadOutcome, ReloadTrigger};
use serde_json::json;
use support::config_dir::ConfigDir;
use support::mock_upstream::echo;
use support::openai::{completion, config_with_openai_backend};
use support::router::{TOKEN, config_with_backend, model_ids};
use support::{MockUpstream, TestRouter};

fn parse(text: &str) -> Config {
    Config::parse(text, process_env).unwrap()
}

async fn list_models(router: &TestRouter, token: &str) -> (u16, Vec<String>) {
    let res = router
        .http
        .get(router.url("/v1/models"))
        .header("x-api-key", token)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let ids = if status == 200 {
        model_ids(&res.json().await.unwrap())
    } else {
        Vec::new()
    };
    (status, ids)
}

#[tokio::test]
async fn reload_swaps_models_backends_and_token_without_restart() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    assert_eq!(
        list_models(&router, TOKEN).await,
        (200, vec!["fast".into(), "smart".into()])
    );

    let second = MockUpstream::start(echo).await;
    let new_config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "rotated-token"

[backends.mock]
url = "{}"

[backends.other]
url = "{}"
credential = {{ kind = "static", value = "other-key", header = "x_api_key" }}

[[models]]
id = "fast"
backend = "mock"

[[models]]
id = "newcomer"
backend = "other"
upstream_model = "other-v2"
"#,
        upstream.url(),
        second.url()
    );
    let report = router.reload.apply(&parse(&new_config)).unwrap();
    assert_eq!(report.models, 2);
    assert_eq!(report.backends, 2);
    assert!(report.restart_needed.is_empty());

    // Old token is gone, new one works, the model table is the new one.
    assert_eq!(list_models(&router, TOKEN).await.0, 401);
    assert_eq!(
        list_models(&router, "rotated-token").await,
        (200, vec!["fast".into(), "newcomer".into()])
    );

    // The new backend is reachable through the new model.
    let body = json!({"model": "newcomer", "max_tokens": 1, "messages": []});
    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("x-api-key", "rotated-token")
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-anthroxy-backend"], "other");
    let seen = second.last();
    assert_eq!(seen.json()["model"], "other-v2");
    assert_eq!(seen.header("x-api-key"), Some("other-key"));
    assert!(
        upstream.received().is_empty()
            || upstream
                .received()
                .iter()
                .all(|r| r.path_and_query != "/v1/messages")
    );
}

#[tokio::test]
async fn a_reload_changes_the_windows_the_list_and_the_environment_report() {
    let upstream = MockUpstream::start(echo).await;
    let config =
        |window: u64| config_with_backend(&upstream.url(), &format!("context_window = {window}\n"));
    let router = TestRouter::start(&config(262144)).await;
    let report = |router: &TestRouter| {
        let list = router.get("/v1/models");
        let env = router.get("/api/env");
        async move {
            let list: serde_json::Value = list.send().await.unwrap().json().await.unwrap();
            let env: serde_json::Value = env.send().await.unwrap().json().await.unwrap();
            let json: serde_json::Value =
                serde_json::from_str(env["json"].as_str().unwrap()).unwrap();
            (
                list["data"][1]["context_window"].clone(),
                json["env"]["CLAUDE_CODE_MAX_CONTEXT_TOKENS"].clone(),
                json["modelSettings"]["smart"]["autoCompactWindow"].clone(),
            )
        }
    };
    assert_eq!(
        report(&router).await,
        (json!(262144), json!("262144"), json!(262144))
    );
    router.reload.apply(&parse(&config(131072))).unwrap();
    assert_eq!(
        report(&router).await,
        (json!(131072), json!("131072"), json!(131072))
    );
}

#[tokio::test]
async fn failed_reload_keeps_the_previous_configuration() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let broken = config_with_backend(&upstream.url(), "").replace(
        r#"credential = { kind = "static", value = "backend-secret-key" }"#,
        r#"credential = { kind = "env", name = "ANTHROXY_TEST_DEFINITELY_UNSET" }"#,
    );
    let never = tempfile::tempdir().unwrap().path().join("never");
    let broken = format!("{broken}\n[logging]\nbody_dir = \"{}\"\n", never.display());
    let err = router.reload.apply(&parse(&broken)).unwrap_err();
    assert!(
        err.to_string().contains("ANTHROXY_TEST_DEFINITELY_UNSET"),
        "{err}"
    );
    assert!(
        !never.exists(),
        "a rejected configuration leaves no directory"
    );
    assert_eq!(
        list_models(&router, TOKEN).await,
        (200, vec!["fast".into(), "smart".into()])
    );
}

#[tokio::test]
async fn a_token_variable_authenticates_and_its_absence_rejects_a_reload() {
    let upstream = MockUpstream::start(echo).await;
    // SAFETY: test-local variable, no other thread reads it concurrently.
    unsafe { std::env::set_var("ANTHROXY_TEST_RELOAD_TOKEN", " from-variable\n") };
    let text = config_with_backend(&upstream.url(), "");
    let with_env = text.replace(
        &format!("token = \"{TOKEN}\""),
        r#"token = { kind = "env", name = "ANTHROXY_TEST_RELOAD_TOKEN" }"#,
    );
    assert_ne!(with_env, text);
    let router = TestRouter::start(&with_env).await;
    assert_eq!(list_models(&router, "from-variable").await.0, 200);
    assert_eq!(list_models(&router, TOKEN).await.0, 401);

    let broken = with_env.replace("ANTHROXY_TEST_RELOAD_TOKEN", "ANTHROXY_TEST_RELOAD_UNSET");
    let err = router.reload.apply(&parse(&broken)).unwrap_err();
    assert!(err.to_string().contains("server.token"), "{err}");
    assert!(
        err.to_string().contains("ANTHROXY_TEST_RELOAD_UNSET"),
        "{err}"
    );
    assert_eq!(list_models(&router, "from-variable").await.0, 200);
}

#[tokio::test]
async fn reload_reports_a_changed_listen_address() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let moved = config_with_backend(&upstream.url(), "")
        .replace("listen = \"127.0.0.1:0\"", "listen = \"127.0.0.1:9\"");
    let report = router.reload.apply(&parse(&moved)).unwrap();
    assert_eq!(report.restart_needed, ["server.listen"]);
    // Still answering on the original socket.
    assert_eq!(list_models(&router, TOKEN).await.0, 200);
}

#[tokio::test]
async fn reload_reports_a_changed_intercept_listener() {
    let upstream = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    anthroxy::intercept::ca::init(ca.path()).unwrap();
    let with = |listen: &str| {
        config_with_backend(
            &upstream.url(),
            &format!(
                "[intercept]\nlisten = \"{listen}\"\nca_dir = \"{}\"\n",
                ca.path().display()
            ),
        )
    };
    let router = TestRouter::start(&with("127.0.0.1:0")).await;
    let needed = |text: &str| router.reload.apply(&parse(text)).unwrap().restart_needed;
    assert!(needed(&with("127.0.0.1:0")).is_empty());
    assert_eq!(
        needed(&with("127.0.0.1:9")),
        ["[intercept] listen or ca_dir"]
    );
    assert_eq!(
        needed(&config_with_backend(&upstream.url(), "")),
        ["[intercept] listen or ca_dir"]
    );
}

#[tokio::test]
async fn a_restart_refuses_an_intercept_address_it_cannot_bind() {
    let upstream = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    anthroxy::intercept::ca::init(ca.path()).unwrap();
    let with = |listen: &str| {
        config_with_backend(
            &upstream.url(),
            &format!(
                "[intercept]\nlisten = \"{listen}\"\nca_dir = \"{}\"\n",
                ca.path().display()
            ),
        )
    };
    let router = TestRouter::start(&with("127.0.0.1:0")).await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().unwrap().to_string();
    let next = with(&taken);
    router.reload.set_loader(
        "test.toml".into(),
        Arc::new(move || {
            Ok(Loaded {
                config: parse(&next),
                restart_needed: Vec::new(),
            })
        }),
    );

    let state = router.reload.clone();
    let gate = tokio::task::spawn_blocking(move || state.restart())
        .await
        .unwrap();

    let error = gate.expect_err("the gate refuses an address in use");
    assert!(error.contains(&taken), "{error}");
}

#[tokio::test]
async fn reload_runs_the_loader_and_keeps_a_history() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let event = router.reload.reload(ReloadTrigger::Console);
    match &event.outcome {
        ReloadOutcome::Rejected { error } => {
            assert!(error.contains("without a configuration file"), "{error}")
        }
        other => panic!("{other:?}"),
    }

    let text = Arc::new(Mutex::new(format!(
        "{}\n[[models]]\nid = \"newcomer\"\nbackend = \"mock\"\n",
        config_with_backend(&upstream.url(), "")
    )));
    let source = text.clone();
    router.reload.set_loader(
        "test.toml".into(),
        Arc::new(move || {
            let config = Config::parse(&source.lock().unwrap(), process_env)?;
            Ok(Loaded {
                config,
                restart_needed: vec!["logging level or format".to_owned()],
            })
        }),
    );
    let event = router.reload.reload(ReloadTrigger::Signal);
    assert_eq!(
        event.outcome,
        ReloadOutcome::Applied {
            backends: 1,
            models: 3,
            restart_needed: vec!["logging level or format".to_owned()],
        }
    );
    assert!(
        list_models(&router, TOKEN)
            .await
            .1
            .contains(&"newcomer".to_owned())
    );

    *text.lock().unwrap() = "[server]\ntoken = \"\"\n".to_owned();
    let event = router.reload.reload(ReloadTrigger::Console);
    match &event.outcome {
        ReloadOutcome::Rejected { error } => assert!(error.contains("server.token"), "{error}"),
        other => panic!("{other:?}"),
    }
    assert!(
        list_models(&router, TOKEN)
            .await
            .1
            .contains(&"newcomer".to_owned()),
        "a rejected reload keeps the running configuration"
    );

    let triggers: Vec<ReloadTrigger> = router.reload.reloads().iter().map(|e| e.trigger).collect();
    assert_eq!(
        triggers,
        [
            ReloadTrigger::Startup,
            ReloadTrigger::Console,
            ReloadTrigger::Signal,
            ReloadTrigger::Console
        ]
    );
    assert!(matches!(
        router.reload.reloads()[0].outcome,
        ReloadOutcome::Applied { models: 2, .. }
    ));
}

#[tokio::test]
async fn a_reload_reads_the_preset_files_again() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let dir = ConfigDir::new(&config_with_openai_backend(&upstream.url(), ""), &[]);
    let router = TestRouter::start_at(&dir.config()).await;
    let path = dir.config();
    router.reload.set_loader(
        path.clone(),
        Arc::new(move || {
            Ok(Loaded {
                config: Config::load(&path)?,
                restart_needed: Vec::new(),
            })
        }),
    );
    let user_agent = || async {
        let body = json!({"model": "other", "max_tokens": 1, "messages": []});
        let res = router.post("/v1/messages", &body).send().await.unwrap();
        assert_eq!(res.status(), 200);
        upstream.last().header("user-agent").map(str::to_owned)
    };
    assert_eq!(user_agent().await, None);

    dir.write_preset("client", "[headers]\nuser-agent = \"client/1\"\n");
    dir.write_config(&config_with_openai_backend(
        &upstream.url(),
        "emulate = \"client\"",
    ));
    let event = router.reload.reload(ReloadTrigger::Signal);
    assert!(
        matches!(event.outcome, ReloadOutcome::Applied { .. }),
        "{event:?}"
    );
    assert_eq!(user_agent().await.as_deref(), Some("client/1"));

    dir.write_preset("client", "[headers]\nuser-agent = \"client/2\"\n");
    router.reload.reload(ReloadTrigger::Signal);
    assert_eq!(user_agent().await.as_deref(), Some("client/2"));

    dir.write_preset("client", "tool_choice = \"auto\"\n");
    let event = router.reload.reload(ReloadTrigger::Signal);
    match &event.outcome {
        ReloadOutcome::Rejected { error } => assert!(
            error.contains("presets/client.toml: `tool_choice` is not a preset key"),
            "{error}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        user_agent().await.as_deref(),
        Some("client/2"),
        "a rejected reload keeps the presets it had"
    );
}
