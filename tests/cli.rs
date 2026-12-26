//! Black-box tests of the `anthroxy` binary.

mod support;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use predicates::prelude::*;
use support::MockUpstream;
use support::mock_upstream::echo;
use support::router::{TOKEN, config_with_backend, messages_body};

/// For tests that keep the process running and read its output live.
fn spawnable() -> std::process::Command {
    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("anthroxy"));
    cmd.env_remove("ANTHROXY_CONFIG")
        .env_remove("RUST_LOG")
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR")
        .env("NO_COLOR", "1");
    cmd
}

fn bin() -> Command {
    Command::from_std(spawnable())
}

/// The shared test configuration, pointing at a port nothing listens on.
fn write_config(dir: &std::path::Path, extra: &str) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        with_stats_in(dir, config_with_backend("http://127.0.0.1:1", extra)),
    )
    .unwrap();
    path
}

/// `text` with statistics under `dir`. The default directory is in the
/// user's home, and only Linux moves it for `XDG_STATE_HOME`.
fn with_stats_in(dir: &std::path::Path, text: String) -> String {
    let stats = toml::Value::String(dir.join("stats").display().to_string());
    format!("{text}\n[stats]\ndir = {stats}\n")
}

#[test]
fn help_lists_every_command() {
    bin()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("serve"))
        .stdout(predicate::str::contains("check"))
        .stdout(predicate::str::contains("models"))
        .stdout(predicate::str::contains("init"))
        .stdout(predicate::str::contains("env"))
        .stdout(predicate::str::contains("service"))
        .stdout(predicate::str::contains("Getting started"));
}

#[test]
fn version_shows_git_state_and_help_shows_author() {
    let out = bin().arg("--version").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let re =
        regex_lite::Regex::new(r"^anthroxy \d+\.\d+\.\d+ \(([0-9a-f]{7,}(-dirty)?|unknown)\)\n$")
            .unwrap();
    assert!(re.is_match(&text), "unexpected version line: {text:?}");

    bin()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Luke Lee"))
        .stdout(predicate::str::is_match(r"anthroxy \d+\.\d+\.\d+ \(").unwrap());
}

#[test]
fn init_writes_a_loadable_config_and_refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    bin()
        .args(["--config", path.to_str().unwrap(), "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("wrote"))
        .stdout(predicate::str::contains("anthroxy check"));
    assert!(path.exists());

    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .assert()
        .success()
        .stdout(predicate::str::contains("valid"))
        .stdout(predicate::str::contains("local-default"));

    bin()
        .args(["--config", path.to_str().unwrap(), "init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"))
        .stderr(predicate::str::contains("--force"));

    bin()
        .args(["--config", path.to_str().unwrap(), "init", "--force"])
        .assert()
        .success();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the file holds the client token");
    }
}

#[test]
#[cfg(unix)]
fn init_never_writes_through_a_symbolic_link() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.toml");
    std::fs::write(&target, "theirs").unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    bin()
        .args(["--config", link.to_str().unwrap(), "init"])
        .assert()
        .failure();
    bin()
        .args(["--config", link.to_str().unwrap(), "init", "--force"])
        .assert()
        .failure();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs");

    let dangling = dir.path().join("dangling.toml");
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();
    bin()
        .args(["--config", dangling.to_str().unwrap(), "init"])
        .assert()
        .failure();
    assert!(!dir.path().join("nowhere").exists());
}

#[test]
fn init_stdout_prints_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    bin()
        .args(["--config", path.to_str().unwrap(), "init", "--stdout"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("# anthroxy configuration"))
        .stdout(predicate::str::contains("[[models]]"));
    assert!(!path.exists());
}

#[test]
fn check_reports_every_problem_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[server]\ntoken = \"\"\n[[models]]\nid = \"m\"\nbackend = \"ghost\"\n",
    )
    .unwrap();
    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("server.token"))
        .stdout(predicate::str::contains("models[0].backend"))
        .stdout(predicate::str::contains("at least one [backends"));
}

/// The file carries the router token and any `static` backend credential.
#[cfg(unix)]
#[test]
fn check_reports_a_configuration_other_users_can_read() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let chmod = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };

    chmod(0o644);
    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .assert()
        .success()
        .stdout(predicate::str::contains("644"))
        .stdout(predicate::str::contains("chmod 600"));

    chmod(0o600);
    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .assert()
        .success()
        .stdout(predicate::str::contains("chmod 600").not());
}

#[test]
fn check_probe_reports_unreachable_backend() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    bin()
        .args([
            "--config",
            path.to_str().unwrap(),
            "check",
            "--timeout",
            "2s",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("unreachable"))
        .stdout(predicate::str::contains("1 problem(s)"));
}

#[test]
fn check_names_a_backends_header_command() {
    let dir = tempfile::tempdir().unwrap();
    let extra = "[backends.mock.header_command]\ncommand = \"sign ${KEY}\"\ntimeout = \"2s\"\n";
    let path = write_config(dir.path(), extra);
    for probe in [&["--no-probe"][..], &["--timeout", "2s"][..]] {
        bin()
            .args(["--config", path.to_str().unwrap(), "check"])
            .args(probe)
            .env("KEY", "k")
            .assert()
            .stdout(predicate::str::contains(
                "header command: command `sign ${KEY}` (timeout 2s)",
            ));
    }
}

#[test]
fn check_and_models_show_the_preset_in_effect() {
    use support::config_dir::ConfigDir;
    use support::openai::config_with_openai_backend;

    let preset = "[variables]\nversion = \"1.19.6\"\nos = \"linux\"\n\n[headers]\nuser-agent = \"client/{version} ({os})\"\n";
    let stats = tempfile::tempdir().unwrap();
    let emulating = |backend: &str, other: &str| {
        let text = config_with_openai_backend("http://127.0.0.1:1", other).replace(
            "kind = \"openai\"",
            &format!("kind = \"openai\"\n{backend}"),
        );
        ConfigDir::new(
            &with_stats_in(stats.path(), text),
            &[("client", preset), ("plain", "")],
        )
    };

    let dir = emulating(
        "emulate = \"client\"",
        "emulate = { preset = \"client\", version = \"1.20.0\" }",
    );
    let path = dir.config();
    for probe in [&["--no-probe"][..], &["--timeout", "2s"][..]] {
        bin()
            .args(["--config", path.to_str().unwrap(), "check"])
            .args(probe)
            .assert()
            .stdout(predicate::str::contains(
                "       emulate: client (os = linux, version = 1.19.6)\n",
            ))
            .stdout(
                predicate::str::is_match(
                    r"qwen +mock +qwen-32b +Qwen +claude-haiku-4-5 +client \(os = linux, version = 1\.19\.6\)\n",
                )
                .unwrap(),
            )
            .stdout(
                predicate::str::is_match(
                    r"other +mock +other +other +- +client \(os = linux, version = 1\.20\.0\)\n",
                )
                .unwrap(),
            );
    }
    bin()
        .args(["--config", path.to_str().unwrap(), "models"])
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"aliases +emulate\n").unwrap())
        .stdout(predicate::str::contains(
            "client (os = linux, version = 1.20.0)",
        ));

    let dir = emulating("", "emulate = \"plain\"");
    bin()
        .args([
            "--config",
            dir.config().to_str().unwrap(),
            "check",
            "--no-probe",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("       emulate:").not())
        .stdout(
            predicate::str::is_match(r"qwen +mock +qwen-32b +Qwen +claude-haiku-4-5 +-\n").unwrap(),
        )
        .stdout(predicate::str::is_match(r"other +mock +other +other +- +plain\n").unwrap());

    let dir = emulating("", "");
    for command in [&["check", "--no-probe"][..], &["models"][..]] {
        bin()
            .args(["--config", dir.config().to_str().unwrap()])
            .args(command)
            .assert()
            .success()
            .stdout(predicate::str::contains("emulate").not());
    }
}

#[test]
fn check_reports_an_unreadable_ca_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(
        dir.path(),
        "\n[upstream]\nca_certificate = \"/nonexistent/corp-ca.pem\"\n",
    );
    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("/nonexistent/corp-ca.pem"));
}

#[test]
fn check_trusts_the_ca_named_by_ssl_cert_file() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (upstream, ca_pem) = runtime.block_on(MockUpstream::start_tls(echo));
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("corp-ca.pem");
    std::fs::write(&ca, ca_pem).unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config_with_backend(&upstream.url(), "")).unwrap();
    let args = [
        "--config",
        path.to_str().unwrap(),
        "check",
        "--timeout",
        "5s",
    ];

    bin()
        .args(args)
        .assert()
        .failure()
        .stdout(predicate::str::contains("UnknownIssuer"));

    bin()
        .args(args)
        .env("SSL_CERT_FILE", &ca)
        .assert()
        .success()
        .stdout(predicate::str::contains("ready"));
}

#[test]
fn missing_config_is_a_clear_error() {
    let out = bin()
        .args(["--config", "/nonexistent/anthroxy.toml", "models"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot read"), "{stderr}");
    assert!(stderr.contains("anthroxy init"), "{stderr}");
    assert_eq!(
        stderr.matches("/nonexistent/anthroxy.toml").count(),
        1,
        "the file is named twice: {stderr}"
    );
}

/// Backends covering each credential kind, one of them broken.
fn credential_config(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        r#"
[server]
token = "t"
listen = "127.0.0.1:0"

[backends.good]
url = "http://127.0.0.1:1"
credential = { kind = "command", command = "printf '  tok-abcdefghijkl \n'", refresh = "90s" }

[backends.bad]
url = "http://127.0.0.1:1"
credential = { kind = "command", command = "echo boom >&2; exit 3" }

[backends.from-env]
url = "http://127.0.0.1:1"
credential = { kind = "env", name = "ANTHROXY_TEST_ABSENT" }

[[models]]
id = "m"
backend = "good"
"#,
    )
    .unwrap();
    path
}

/// A router whose token is in `ANTHROXY_TEST_TOKEN`.
fn env_token_config(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        r#"
[server]
listen = "127.0.0.1:0"
token = { kind = "env", name = "ANTHROXY_TEST_TOKEN" }

[backends.none]
url = "http://127.0.0.1:1"

[[models]]
id = "m"
backend = "none"
"#,
    )
    .unwrap();
    path
}

#[test]
fn a_token_variable_is_needed_only_by_what_uses_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = env_token_config(dir.path());
    let config = path.to_str().unwrap();
    let run = |args: &[&str]| {
        let mut command = bin();
        command
            .args(["--config", config])
            .args(args)
            .env_remove("ANTHROXY_TEST_TOKEN");
        command.assert()
    };

    run(&["credential"]).success();
    run(&["models"]).success();
    run(&["env"])
        .failure()
        .stderr(predicate::str::contains("ANTHROXY_TEST_TOKEN"));
    run(&["serve"])
        .failure()
        .stderr(predicate::str::contains("server.token"))
        .stderr(predicate::str::contains("ANTHROXY_TEST_TOKEN"));
    run(&["check", "--no-probe"])
        .failure()
        .stdout(predicate::str::contains("server.token"))
        .stdout(predicate::str::contains("Backends"))
        .stderr(predicate::str::contains("1 problem(s)"));
}

#[cfg(unix)]
#[test]
fn check_warns_about_an_env_file_others_can_read() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = env_token_config(dir.path());
    let env_file = dir.path().join("env");
    std::fs::write(&env_file, "ANTHROXY_TEST_TOKEN=t\n").unwrap();
    let check = || {
        let mut command = bin();
        command
            .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
            .env("ANTHROXY_TEST_TOKEN", "t");
        command.assert().success()
    };

    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    check().stdout(predicate::str::contains("chmod 600").and(predicate::str::contains("/env")));
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    check().stdout(predicate::str::contains("chmod 600").not());
}

#[test]
fn a_token_variable_reaches_the_client_without_its_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let path = env_token_config(dir.path());
    bin()
        .args(["--config", path.to_str().unwrap(), "env"])
        .env("ANTHROXY_TEST_TOKEN", " router-secret\n")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "export ANTHROPIC_AUTH_TOKEN='router-secret'\n",
        ));
    bin()
        .args(["--config", path.to_str().unwrap(), "check", "--no-probe"])
        .env("ANTHROXY_TEST_TOKEN", "")
        .assert()
        .failure()
        .stdout(predicate::str::contains("is empty"));
}

#[test]
fn credential_reports_every_command_and_fails_on_a_broken_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = credential_config(dir.path());
    bin()
        .args(["--config", path.to_str().unwrap(), "credential"])
        .env_remove("ANTHROXY_TEST_ABSENT")
        .assert()
        .failure()
        .stdout(predicate::str::contains("credential  tok-…ijkl (16 chars)"))
        .stdout(predicate::str::contains("re-run in   1m 30s"))
        .stdout(predicate::str::contains("✗ exit 3 in"))
        .stdout(predicate::str::contains("stderr      boom"))
        .stdout(predicate::str::contains(
            "from-env  env $ANTHROXY_TEST_ABSENT",
        ))
        .stdout(predicate::str::contains("✗ not set"))
        .stdout(predicate::str::contains("2 credential problem(s)"))
        .stdout(predicate::str::contains("--reveal"));
}

#[test]
fn credential_takes_backend_names_and_reveals_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = credential_config(dir.path());
    let path = path.to_str().unwrap();
    bin()
        .args(["--config", path, "credential", "good"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tok-…ijkl"))
        .stdout(predicate::str::contains("every credential acquired"))
        .stdout(predicate::str::contains("bad").not());

    bin()
        .args(["--config", path, "credential", "good", "--reveal"])
        .assert()
        .success()
        .stdout(predicate::str::contains("credential  tok-abcdefghijkl"));

    bin()
        .args(["--config", path, "credential", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no backend named `nope`"))
        .stderr(predicate::str::contains("good"));
}

#[test]
fn credential_as_service_needs_the_systemd_user_manager() {
    let dir = tempfile::tempdir().unwrap();
    let path = credential_config(dir.path());
    // Fails everywhere: without a user manager it cannot start, and where it
    // can, `bad` still exits 3.
    let out = bin()
        .args([
            "--config",
            path.to_str().unwrap(),
            "credential",
            "--as-service",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("systemd"), "{text}");
}

#[test]
fn models_prints_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "[routing]\ndefault_model = \"smart\"\n");
    bin()
        .args(["--config", path.to_str().unwrap(), "models"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fast"))
        .stdout(predicate::str::contains("mock-fast-v1"))
        .stdout(predicate::str::contains("Fast Mock"))
        .stdout(predicate::str::contains("claude-haiku-4-5"))
        .stdout(predicate::str::contains("unknown model ids → smart"));
}

#[test]
fn env_prints_shell_exports_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let path = path.to_str().unwrap();
    bin()
        .args(["--config", path, "env", "--host", "router.example"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "export ANTHROPIC_BASE_URL='http://router.example:0'",
        ))
        .stdout(predicate::str::contains(format!(
            "export ANTHROPIC_AUTH_TOKEN='{TOKEN}'"
        )))
        .stdout(predicate::str::contains(
            "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
        ))
        .stdout(predicate::str::contains(
            "export CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT='1'",
        ))
        .stdout(predicate::str::contains("export ANTHROPIC_MODEL='fast'"));
    bin()
        .args(["--config", path, "env", "--format", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"ANTHROPIC_BASE_URL\": \"http://127.0.0.1:0\"",
        ));
}

#[test]
fn env_sets_the_assumed_window_to_the_largest_declared_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "context_window = 262144\n");
    bin()
        .args(["--config", path.to_str().unwrap(), "env"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "export CLAUDE_CODE_MAX_CONTEXT_TOKENS='262144'\n",
        ));
    let path = write_config(dir.path(), "");
    bin()
        .args(["--config", path.to_str().unwrap(), "env"])
        .assert()
        .success()
        .stdout(predicate::str::contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS").not());
}

#[test]
fn env_leaves_the_unknown_model_window_enforced_once_a_window_is_declared() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "context_window = 262144\n");
    for format in ["sh", "powershell", "json"] {
        bin()
            .args([
                "--config",
                path.to_str().unwrap(),
                "env",
                "--format",
                format,
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS"))
            .stdout(
                predicate::str::contains("CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT")
                    .not(),
            );
    }
}

#[test]
fn env_prints_the_model_settings_beside_the_variables() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(
        dir.path(),
        "context_window = 262144\n\n[[models]]\nid = \"tiny\"\nbackend = \"mock\"\ncontext_window = 32768\n",
    );
    let run = |format: &str| -> String {
        let out = bin()
            .args([
                "--config",
                path.to_str().unwrap(),
                "env",
                "--format",
                format,
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(out).unwrap()
    };
    let expected = serde_json::json!({"smart": {"autoCompactWindow": 262144}});
    let json: serde_json::Value = serde_json::from_str(&run("json")).unwrap();
    assert_eq!(json["modelSettings"], expected);
    assert_eq!(json["env"]["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "262144");
    for format in ["sh", "powershell"] {
        let out = run(format);
        let line = out
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .find(|line| line.starts_with('{'))
            .unwrap_or_else(|| panic!("no fragment line in {out}"));
        let fragment: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(fragment["modelSettings"], expected, "{out}");
    }
}

#[test]
fn env_without_a_declared_window_prints_no_model_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    for format in ["sh", "powershell", "json"] {
        bin()
            .args([
                "--config",
                path.to_str().unwrap(),
                "env",
                "--format",
                format,
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("modelSettings").not());
    }
}

/// A configuration intercepting on `127.0.0.1:18788` with its CA under `dir`.
fn intercept_config(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let ca = dir.join("intercept");
    let extra = format!(
        "[intercept]\nlisten = \"127.0.0.1:18788\"\nca_dir = {}\n",
        toml::Value::String(ca.display().to_string())
    );
    (write_config(dir, &extra), ca)
}

#[test]
fn intercept_init_creates_the_ca_once() {
    let dir = tempfile::tempdir().unwrap();
    let (path, ca) = intercept_config(dir.path());
    let path = path.to_str().unwrap();
    bin()
        .args(["--config", path, "intercept", "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ca.pem"))
        .stdout(predicate::str::contains("anthroxy env --intercept"));
    assert!(ca.join("ca.pem").exists() && ca.join("ca.key").exists());
    bin()
        .args(["--config", path, "intercept", "init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

#[test]
fn intercept_off_and_on_flip_the_switch_status_reports() {
    let dir = tempfile::tempdir().unwrap();
    let (path, ca) = intercept_config(dir.path());
    let path = path.to_str().unwrap();
    bin()
        .args(["--config", path, "intercept", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("127.0.0.1:18788"))
        .stdout(predicate::str::contains("no intercept CA"));
    bin()
        .args(["--config", path, "intercept", "off"])
        .assert()
        .success();
    assert!(ca.join("tunnel").exists());
    bin()
        .args(["--config", path, "intercept", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("off"));
    bin()
        .args(["--config", path, "intercept", "on"])
        .assert()
        .success();
    assert!(!ca.join("tunnel").exists());
}

#[test]
fn intercept_desktop_script_prints_the_script_once_there_is_a_ca() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = intercept_config(dir.path());
    let script = |args: &[&str]| {
        bin()
            .args(["--config", path.to_str().unwrap(), "intercept"])
            .args(args)
            .assert()
    };
    script(&["desktop-script"])
        .failure()
        .stderr(predicate::str::contains("anthroxy intercept init"));
    script(&["init"]).success().stdout(predicate::str::contains(
        "anthroxy intercept desktop-script",
    ));
    script(&["desktop-script"])
        .success()
        .stdout(predicate::str::contains(
            "$ProxyUrl = 'http://127.0.0.1:18788'\n",
        ))
        .stdout(predicate::str::contains("PRIVATE KEY").not());
    script(&["desktop-script", "--host", "192.168.1.21"])
        .success()
        .stdout(predicate::str::contains(
            "$ProxyUrl = 'http://192.168.1.21:18788'\n",
        ));
}

#[test]
fn check_reports_a_missing_intercept_ca() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = intercept_config(dir.path());
    let path = path.to_str().unwrap();
    bin()
        .args(["--config", path, "check", "--no-probe"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("anthroxy intercept init"));
    bin()
        .args(["--config", path, "intercept", "init"])
        .assert()
        .success();
    bin()
        .args(["--config", path, "check", "--no-probe"])
        .assert()
        .success();
}

#[test]
fn intercept_needs_its_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    bin()
        .args(["--config", path.to_str().unwrap(), "intercept", "init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("[intercept]"));
}

#[test]
fn env_intercept_prints_the_proxy_and_the_ca() {
    let dir = tempfile::tempdir().unwrap();
    let (path, ca) = intercept_config(dir.path());
    let out = bin()
        .args([
            "--config",
            path.to_str().unwrap(),
            "env",
            "--intercept",
            "--format",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json["env"]["HTTPS_PROXY"], "http://127.0.0.1:18788");
    assert_eq!(
        json["env"]["NODE_EXTRA_CA_CERTS"],
        ca.join("ca.pem").display().to_string()
    );
    assert!(json["env"].get("ANTHROPIC_BASE_URL").is_none(), "{json}");
}

#[test]
fn service_install_print_renders_a_unit_anywhere() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    bin()
        .args([
            "--config",
            path.to_str().unwrap(),
            "service",
            "install",
            "--print",
        ])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("[Unit]"))
        .stdout(predicate::str::contains("serve"))
        .stdout(predicate::str::contains(path.to_str().unwrap()));
}

#[test]
fn a_failure_reports_its_cause_once() {
    // Hold the port so `serve` cannot bind it.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let out = bin()
        .args([
            "--config",
            path.to_str().unwrap(),
            "serve",
            "--listen",
            &addr,
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot listen on"), "{stderr}");
    assert_eq!(
        stderr.matches("in use").count(),
        1,
        "the cause is repeated: {stderr}"
    );
}

/// `RUST_LOG=` exported empty is not a filter; the file still decides.
#[test]
fn an_empty_rust_log_does_not_silence_the_router() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let mut child = spawnable()
        .env("RUST_LOG", "")
        .args([
            "--config",
            path.to_str().unwrap(),
            "serve",
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut logged = false;
    while !logged && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => logged = line.contains("anthroxy listening"),
            Err(_) => continue,
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(logged, "the router logged nothing at the file's `info`");
}

/// `http_proxy` in the environment would send a backend the configuration
/// named by URL — and the credential for it — to a host it never named.
#[test]
fn an_ambient_proxy_does_not_redirect_a_backend_request() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let upstream = runtime.block_on(MockUpstream::start(echo));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        with_stats_in(dir.path(), config_with_backend(&upstream.url(), "")),
    )
    .unwrap();

    let mut child = spawnable()
        // Nothing listens there, so a proxied request cannot be answered.
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .args([
            "--config",
            path.to_str().unwrap(),
            "serve",
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let url = wait_for_banner(&mut child).url;
    let status = runtime.block_on(async {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{url}/v1/messages"))
            .header("x-api-key", TOKEN)
            .json(&messages_body("fast"))
            .send()
            .await
            .unwrap()
            .status()
    });
    child.kill().unwrap();
    assert_eq!(status, 200, "the backend is reached directly");
    assert_eq!(upstream.received().len(), 1);
}

/// How each backend is reached is in the log before the router answers, and
/// no proxy password is.
#[test]
fn serve_logs_how_each_backend_is_reached() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(
        dir.path(),
        "\n[backends.far]\nurl = \"https://gw.corp\"\nproxy = \"http://alice:proxy-secret@127.0.0.1:3128\"\n",
    );
    let mut child = spawnable()
        .env("HTTPS_PROXY", "http://bob:env-secret@127.0.0.1:1")
        .args([
            "--config",
            path.to_str().unwrap(),
            "serve",
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut lines = Vec::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                let listening = line.contains("anthroxy listening");
                lines.push(line);
                if listening {
                    break;
                }
            }
            Err(_) => continue,
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let log = lines.join("\n");
    assert!(
        lines.iter().any(|l| l.contains("through a proxy")
            && l.contains("far")
            && l.contains("http://<redacted>@127.0.0.1:3128")),
        "{log}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("directly") && l.contains("mock")),
        "{log}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("ignored") && l.contains("HTTPS_PROXY")),
        "{log}"
    );
    assert!(
        !log.contains("proxy-secret") && !log.contains("env-secret"),
        "{log}"
    );
}

#[test]
fn serve_starts_answers_health_and_stops_on_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let stats_dir = dir.path().join("stats").display().to_string();
    let mut child = serve(&path);
    let banner = wait_for_banner(&mut child);
    assert!(
        banner.lines.iter().any(|l| l.contains("fast")),
        "{banner:?}"
    );
    assert!(
        banner.lines.iter().any(|l| l.contains("body log")),
        "{banner:?}"
    );
    assert!(
        banner
            .lines
            .iter()
            .any(|l| l.contains("stats") && l.contains(&stats_dir)),
        "statistics go where the file says: {banner:?}"
    );

    let body = http_get(&format!("{}/healthz", banner.url), None);
    assert!(body.contains("\"status\":\"ok\""), "{body}");

    let unauthenticated = http_get(&format!("{}/v1/models", banner.url), None);
    assert!(
        unauthenticated.contains("authentication_error"),
        "{unauthenticated}"
    );

    #[cfg(unix)]
    {
        // SAFETY: plain libc call on a pid this test owns.
        unsafe { libc_signal(child.id() as i32, 15) };
        let status = child.wait().unwrap();
        assert!(status.success(), "graceful shutdown exits 0, got {status}");
    }
    #[cfg(not(unix))]
    child.kill().unwrap();
}

#[cfg(unix)]
unsafe fn libc_signal(pid: i32, sig: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe {
        kill(pid, sig);
    }
}

#[cfg(unix)]
#[test]
fn sighup_reloads_the_configuration_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let mut child = serve(&path);
    let url = wait_for_banner(&mut child).url;

    let before = http_get(&format!("{url}/v1/models"), Some(TOKEN));
    assert!(
        before.contains("\"fast\"") && !before.contains("\"newcomer\""),
        "{before}"
    );

    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("\n[[models]]\nid = \"newcomer\"\nbackend = \"mock\"\n");
    std::fs::write(&path, text).unwrap();
    // SAFETY: plain libc call on a pid this test owns.
    unsafe { libc_signal(child.id() as i32, 1) };

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut after = String::new();
    while Instant::now() < deadline {
        after = http_get(&format!("{url}/v1/models"), Some(TOKEN));
        if after.contains("\"newcomer\"") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        after.contains("\"newcomer\""),
        "model table not reloaded: {after}"
    );
    child.kill().unwrap();
}

#[cfg(unix)]
#[test]
fn a_logging_change_on_reload_says_it_needs_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "[logging]\nlevel = \"info\"\n");
    let mut child = serve(&path);
    let _ = wait_for_banner(&mut child);
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    std::fs::write(
        &path,
        with_stats_in(
            dir.path(),
            config_with_backend("http://127.0.0.1:1", "[logging]\nlevel = \"debug\"\n"),
        ),
    )
    .unwrap();
    // SAFETY: plain libc call on a pid this test owns.
    unsafe { libc_signal(child.id() as i32, 1) };

    // A margin for a loaded machine, not a timing assertion: the loop ends as
    // soon as the line arrives.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut lines = Vec::new();
    while Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
            let done = line.contains("restart");
            lines.push(line);
            if done {
                break;
            }
        }
    }
    child.kill().unwrap();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("logging") && l.contains("restart")),
        "{lines:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_console_restart_runs_the_router_again_in_the_same_process() {
    let dir = tempfile::tempdir().unwrap();
    // A fixed port: the new process binds what the file says.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        with_stats_in(
            dir.path(),
            config_with_backend("http://127.0.0.1:1", "")
                .replace("127.0.0.1:0", &format!("127.0.0.1:{port}")),
        ),
    )
    .unwrap();
    let mut child = spawnable()
        .args(["--config", path.to_str().unwrap(), "serve"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let url = wait_for_banner(&mut child).url;
    // `None` while the router is not answering: a restart refuses and resets
    // connections on its way down.
    let started = |url: &str| -> Option<String> {
        let status = try_http_send("GET", &format!("{url}/api/status"), Some(TOKEN)).ok()?;
        let (_, body) = status.split_once("\r\n\r\n")?;
        serde_json::from_str::<serde_json::Value>(body).ok()?["started_at"]
            .as_str()
            .map(str::to_owned)
    };
    let before = started(&url).expect("the router answers /api/status");

    let answer = http_send("POST", &format!("{url}/api/restart"), Some(TOKEN));
    assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");

    let deadline = Instant::now() + Duration::from_secs(20);
    let after = loop {
        assert!(Instant::now() < deadline, "the router did not come back");
        if let Ok(Some(status)) = child.try_wait() {
            panic!("the process exited instead: {status}");
        }
        if let Some(after) = started(&url)
            && after != before
        {
            break after;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(after > before, "{before} then {after}");

    // SAFETY: plain libc call on a pid this test owns.
    unsafe { libc_signal(child.id() as i32, 15) };
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "the restarted router stops as usual: {status}"
    );
}

/// `anthroxy serve` on an ephemeral port with its output captured.
fn serve(config: &std::path::Path) -> std::process::Child {
    spawnable()
        .args([
            "--config",
            config.to_str().unwrap(),
            "serve",
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[derive(Debug)]
struct Banner {
    /// Base URL from the `listening on` line.
    url: String,
    lines: Vec<String>,
}

/// Reads the start-up banner through its last line.
fn wait_for_banner(child: &mut std::process::Child) -> Banner {
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut url = None;
    let mut lines = Vec::new();
    while Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
            if let Some(rest) = line.trim().strip_prefix("listening on ") {
                url = Some(rest.split_whitespace().next().unwrap().to_owned());
            }
            let last = line.contains("Ctrl-C");
            lines.push(line);
            if last {
                break;
            }
        }
    }
    let url = url.unwrap_or_else(|| panic!("no listening line in {lines:?}"));
    Banner { url, lines }
}

/// Minimal blocking GET; the test must not depend on tokio.
fn http_get(url: &str, token: Option<&str>) -> String {
    http_send("GET", url, token)
}

/// `method` with no body, the whole response as text.
fn http_send(method: &str, url: &str, token: Option<&str>) -> String {
    try_http_send(method, url, token).unwrap()
}

/// As [`http_send`], for a server that may not be answering.
fn try_http_send(method: &str, url: &str, token: Option<&str>) -> std::io::Result<String> {
    use std::io::Read;
    let without_scheme = url.strip_prefix("http://").unwrap();
    let (host, path) = without_scheme
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap();
    let mut stream = std::net::TcpStream::connect(host)?;
    let auth = token
        .map(|t| format!("x-api-key: {t}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Length: 0\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

#[tokio::test(flavor = "multi_thread")]
async fn check_skips_passthrough_probe_instead_of_failing_401() {
    use support::mock_upstream::json_response;
    let upstream = support::MockUpstream::start(|_| {
        json_response(
            401,
            serde_json::json!({
                "type": "error",
                "error": {"type": "authentication_error", "message": "x-api-key header is required"}
            }),
        )
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        with_stats_in(
            dir.path(),
            format!(
                r#"
[server]
listen = "127.0.0.1:0"
token = "t"
v1_auth = "none"

[backends.account]
kind = "passthrough"
url = "{url}"
"#,
                url = upstream.url()
            ),
        ),
    )
    .unwrap();
    let path = path.to_str().unwrap().to_owned();
    tokio::task::spawn_blocking(move || {
        bin()
            .args(["--config", &path, "check", "--timeout", "2s"])
            .assert()
            .success()
            .stdout(predicate::str::contains("(passthrough)"))
            .stdout(predicate::str::contains("skipped"))
            .stdout(predicate::str::contains("x-api-key").not())
            .stdout(predicate::str::contains("problem(s)").not());
    })
    .await
    .unwrap();
    assert!(
        upstream.received().is_empty(),
        "passthrough must not be GET /v1/models probed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn check_probes_an_openai_backend_without_anthropic_headers() {
    use support::mock_upstream::json_response;
    use support::openai::config_with_openai_backend;
    let upstream = support::MockUpstream::start(|_| {
        json_response(
            200,
            serde_json::json!({"object": "list", "data": [{"id": "qwen-32b", "object": "model"}]}),
        )
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config_with_openai_backend(&upstream.url(), "")).unwrap();
    let path = path.to_str().unwrap().to_owned();
    tokio::task::spawn_blocking(move || {
        bin()
            .args(["--config", &path, "check", "--timeout", "2s"])
            .assert()
            .success()
            .stdout(predicate::str::contains("(openai)"))
            .stdout(predicate::str::contains("1 model(s)"))
            .stdout(predicate::str::contains("qwen-32b"));
    })
    .await
    .unwrap();
    let received = upstream.received();
    let paths: Vec<&str> = received.iter().map(|r| r.path_and_query.as_str()).collect();
    assert_eq!(
        paths,
        ["/v1/models", "/api/v0/models"],
        "a list without context lengths is followed by LM Studio's native list"
    );
    for probe in &received {
        assert_eq!(probe.header("anthropic-version"), None);
        assert_eq!(
            probe.header("authorization"),
            Some("Bearer backend-secret-key")
        );
    }
}

/// A directory holding a fake `claude` that prints the variables and
/// arguments it was started with, one per line, and exits with `$EXIT`.
#[cfg(unix)]
fn fake_claude(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("claude");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         for name in ANTHROPIC_BASE_URL ANTHROPIC_AUTH_TOKEN ANTHROPIC_MODEL CLAUDE_CODE_MAX_CONTEXT_TOKENS CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT HTTPS_PROXY NODE_EXTRA_CA_CERTS CLAUDE_CODE_ENTRYPOINT KEPT; do\n\
           eval \"value=\\${$name-<unset>}\"; echo \"$name=$value\"\n\
         done\n\
         for arg in \"$@\"; do echo \"arg=$arg\"; done\n\
         exit ${EXIT:-0}\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A configuration whose router listens on a port the test holds open.
fn listening_config(
    dir: &std::path::Path,
    extra: &str,
) -> (std::path::PathBuf, std::net::TcpListener) {
    let router = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let path = write_config(dir, extra);
    let text = std::fs::read_to_string(&path).unwrap().replace(
        "listen = \"127.0.0.1:0\"",
        &format!("listen = \"{}\"", router.local_addr().unwrap()),
    );
    std::fs::write(&path, text).unwrap();
    (path, router)
}

#[cfg(unix)]
#[test]
fn claude_starts_with_the_gateway_variables_and_its_own_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let (path, router) = listening_config(dir.path(), "");
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args([
            "--config",
            path.to_str().unwrap(),
            "claude",
            "-p",
            "hi there",
            "--model",
            "x",
        ])
        .env("KEPT", "yes")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let port = router.local_addr().unwrap().port();
    assert!(
        stdout.contains(&format!("ANTHROPIC_BASE_URL=http://127.0.0.1:{port}\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("ANTHROPIC_AUTH_TOKEN={TOKEN}\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains("CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("KEPT=yes\n"),
        "the rest of the environment carries over"
    );
    assert!(
        stdout.ends_with("arg=-p\narg=hi there\narg=--model\narg=x\n"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("arg=--settings"),
        "no model declares a window"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("through the router"));
}

#[cfg(unix)]
#[test]
fn claude_passes_the_model_settings_before_its_own_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _router) = listening_config(dir.path(), "context_window = 262144\n");
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args(["--config", path.to_str().unwrap(), "claude", "-p", "hi"])
        .env_remove("CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.ends_with(
            "arg=--settings\narg={\"modelSettings\":{\"smart\":{\"autoCompactWindow\":262144}}}\narg=-p\narg=hi\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS=262144\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=<unset>\n"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn claude_leaves_the_arguments_alone_when_the_user_passes_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _router) = listening_config(dir.path(), "context_window = 262144\n");
    let bin = fake_claude(dir.path());

    for given in [
        &["--settings", "mine.json"][..],
        &["--settings=mine.json"][..],
    ] {
        let out = bin_with_path(&bin)
            .args(["--config", path.to_str().unwrap(), "claude"])
            .args(given)
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let passed: Vec<&str> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("arg="))
            .collect();
        assert_eq!(passed, given, "{stdout}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("the model windows are not passed"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn claude_intercept_starts_with_the_proxy_and_drops_gateway_variables() {
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("intercept");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let extra = format!(
        "context_window = 262144\n[intercept]\nlisten = \"{}\"\nca_dir = {}\n",
        listener.local_addr().unwrap(),
        toml::Value::String(ca.display().to_string())
    );
    let (path, _router) = listening_config(dir.path(), &extra);
    anthroxy::intercept::ca::init(&ca).unwrap();
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args([
            "--config",
            path.to_str().unwrap(),
            "claude",
            "--intercept",
            "--resume",
        ])
        .env("ANTHROPIC_BASE_URL", "http://left.over:1")
        .env("ANTHROPIC_AUTH_TOKEN", "left-over")
        .env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "123456")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "HTTPS_PROXY=http://{}\n",
            listener.local_addr().unwrap()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "NODE_EXTRA_CA_CERTS={}\n",
            ca.join("ca.pem").display()
        )),
        "{stdout}"
    );
    assert!(stdout.contains("ANTHROPIC_BASE_URL=<unset>\n"), "{stdout}");
    assert!(
        stdout.contains("ANTHROPIC_AUTH_TOKEN=<unset>\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS=<unset>\n"),
        "{stdout}"
    );
    assert!(
        stdout.ends_with(
            "arg=--settings\narg={\"modelSettings\":{\"smart\":{\"autoCompactWindow\":262144}}}\narg=--resume\n"
        ),
        "{stdout}"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("subscription"));
}

#[cfg(unix)]
#[test]
fn claude_started_inside_another_session_is_not_marked_as_its_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _router) = listening_config(dir.path(), "");
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args(["--config", path.to_str().unwrap(), "claude"])
        .env("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("CLAUDE_CODE_ENTRYPOINT=<unset>\n"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn claude_exits_as_claude_did() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _router) = listening_config(dir.path(), "");
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args(["--config", path.to_str().unwrap(), "claude"])
        .env("EXIT", "3")
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(3));
}

#[cfg(unix)]
#[test]
fn claude_is_not_started_when_the_router_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), "");
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("127.0.0.1:0", "127.0.0.1:9");
    std::fs::write(&path, text).unwrap();
    let bin = fake_claude(dir.path());

    let out = bin_with_path(&bin)
        .args(["--config", path.to_str().unwrap(), "claude"])
        .output()
        .unwrap();

    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "claude did not run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("127.0.0.1:9") && stderr.contains("anthroxy serve"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn claude_intercept_says_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_claude(dir.path());
    let (plain, _router) = listening_config(dir.path(), "");
    let out = bin_with_path(&bin)
        .args(["--config", plain.to_str().unwrap(), "claude", "--intercept"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("[intercept]"));

    let other = tempfile::tempdir().unwrap();
    let (path, _ca) = intercept_config(other.path());
    let out = bin_with_path(&bin)
        .args(["--config", path.to_str().unwrap(), "claude", "--intercept"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("anthroxy intercept init"));
}

#[cfg(unix)]
#[test]
fn claude_says_when_claude_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _router) = listening_config(dir.path(), "");
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();

    let out = bin_with_path(&empty)
        .args(["--config", path.to_str().unwrap(), "claude"])
        .output()
        .unwrap();

    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("PATH"));
}

/// The binary with `bin` as its whole PATH, so the fake `claude` is the one found.
#[cfg(unix)]
fn bin_with_path(bin: &std::path::Path) -> std::process::Command {
    let mut cmd = spawnable();
    cmd.env("PATH", bin);
    cmd
}
