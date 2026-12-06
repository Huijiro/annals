//! `mcp-docs store` and `mcp-docs credentials` without a terminal, in a temporary home with fake
//! tools on a private `PATH`.
#![cfg(unix)]

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const KEY_ID: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTACCESSKEY";

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        std::fs::create_dir(home.path("bin")).unwrap();
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.path("config/mcp-docs/config.toml")).unwrap_or_default()
    }

    /// Written by another process, so that no test thread holds it open when it is run.
    fn fake(&self, name: &str, body: &str) {
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(self.path("bin").join(name))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
    }

    /// Nothing of the developer's reaches the command: no tools, config or credentials.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_mcp-docs"))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .current_dir(self.0.path())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn succeeded(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

fn failed(output: Output) -> String {
    assert!(!output.status.success(), "{}", text(&output.stdout));
    text(&output.stderr)
}

fn json(output: Output) -> Value {
    serde_json::from_str(&succeeded(output)).unwrap()
}

#[test]
fn a_folder_store_is_added_listed_and_checked_by_flags_alone() {
    let home = Home::new();
    let folder = home.path("shared").display().to_string();
    let add = [
        "store", "add", "shared", "--preset", "folder", "--path", &folder,
    ];
    let mut mapped = add.to_vec();
    mapped.extend(["--project", "demo", "--default"]);
    succeeded(home.run(&mapped));
    assert!(home.path("shared/mcp-docs.json").is_file());

    let listed = json(home.run(&["store", "list"]));
    assert_eq!(listed["stores"][0]["name"], "shared");
    assert_eq!(listed["stores"][0]["url"], format!("file://{folder}"));
    assert_eq!(listed["stores"][0]["default"], true);
    assert_eq!(listed["projects"]["demo"], "shared");

    let checked = json(home.run(&["store", "check"]));
    assert_eq!(checked[0]["outcome"], "ok");
    assert!(checked[0]["store_id"].is_string());
    assert!(
        home.config()
            .contains(checked[0]["store_id"].as_str().unwrap())
    );

    let taken = failed(home.run(&add));
    assert!(taken.contains("--force"), "{taken}");
    succeeded(home.run(&[&add[..], &["--force"]].concat()));

    // Checking a Store that is gone reports it, and does not make a new one.
    std::fs::remove_dir_all(home.path("shared")).unwrap();
    let output = home.run(&["store", "check", "shared"]);
    assert!(!output.status.success());
    assert!(text(&output.stdout).contains("no Store at"));
    assert!(!home.path("shared").exists());
    let unknown = failed(home.run(&["store", "check", "nope"]));
    assert!(unknown.contains("store list"), "{unknown}");
}

#[test]
fn without_a_terminal_missing_flags_are_named_and_nothing_is_written() {
    let home = Home::new();
    let cases: [(&[&str], &str); 5] = [
        (&[], "--preset"),
        (&["--preset", "folder"], "--path"),
        (&["--preset", "minio", "--bucket", "b"], "--endpoint"),
        (&["--preset", "aws", "--bucket", "b"], "--region"),
        (
            &["--preset", "aws", "--bucket", "b", "--region", "r"],
            "--credentials",
        ),
    ];
    for (args, flag) in cases {
        let said = failed(home.run(&[&["store", "add"], args].concat()));
        assert!(said.contains(flag), "{args:?}: {said}");
    }

    // Several Wrangler accounts cannot be chosen between without asking.
    home.fake(
        "wrangler",
        "echo '{\"loggedIn\":true,\"accounts\":[{\"id\":\"a1\",\"name\":\"One\"},\
         {\"id\":\"a2\",\"name\":\"Two\"}]}'",
    );
    let said = failed(home.run(&[
        "store",
        "add",
        "--preset",
        "r2",
        "--bucket",
        "b",
        "--credentials",
        "wrangler",
    ]));
    assert!(said.contains("a1 (One), a2 (Two)"), "{said}");
    assert_eq!(home.config(), "");
}

#[test]
fn a_store_whose_credentials_fail_is_not_added() {
    let home = Home::new();
    home.fake("aws", "echo 'Error loading SSO Token' >&2; exit 255");
    let said = failed(home.run(&[
        "store",
        "add",
        "work",
        "--preset",
        "aws",
        "--bucket",
        "b",
        "--region",
        "eu-west-1",
        "--credentials",
        "aws-profile",
        "--profile",
        "work",
    ]));
    assert!(said.contains("aws sso login --profile work"), "{said}");
    assert_eq!(home.config(), "");
}

#[test]
fn the_credentials_commands_are_hidden_and_print_process_json() {
    let home = Home::new();
    home.fake(
        "aws",
        &format!(
            "echo '{{\"Version\":1,\"AccessKeyId\":\"{KEY_ID}\",\
             \"SecretAccessKey\":\"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET\"}}'"
        ),
    );
    let help = succeeded(home.run(&["--help"]));
    assert!(!help.contains("credentials"), "{help}");
    let printed = json(home.run(&["credentials", "aws-profile", "--profile", "work"]));
    assert_eq!(printed["Version"], 1);
    assert_eq!(printed["AccessKeyId"], KEY_ID);

    let said = failed(home.run(&["credentials", "aws-profile", "--profile=--debug"]));
    assert!(said.contains("profile"), "{said}");
    for helper in ["r2-token", "wrangler", "1password", "keychain"] {
        let help = succeeded(home.run(&["credentials", helper, "--help"]));
        assert!(help.contains(helper), "{help}");
    }
}
