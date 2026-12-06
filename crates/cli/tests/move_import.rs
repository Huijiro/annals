//! `mcp-docs import` and `mcp-docs move` end to end: the built binary against temporary
//! folder Stores, with a User Config and Index of its own.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const WORD: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

struct World {
    root: TempDir,
}

impl World {
    fn new() -> Self {
        let world = Self {
            root: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(world.repo().join("docs/adr")).unwrap();
        std::fs::create_dir_all(world.config().parent().unwrap()).unwrap();
        std::fs::write(
            world.config(),
            format!(
                "# Mine.\n[stores.shared]\nurl = \"file://{}\"\n",
                world.shared().display()
            ),
        )
        .unwrap();
        world.write(".mcp-docs.toml", "project = \"demo\"\n");
        world.write(
            "docs/adr/0001-first.md",
            &format!("# 1. First\n\n## Status\n\nAccepted\n\n## Context\n\n{WORD}\n"),
        );
        for args in [
            &["init", "--quiet", "--initial-branch=main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["add", "."],
            &["commit", "--quiet", "-m", "initial"],
        ] {
            let status = world
                .isolated(Command::new("git"))
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        world
    }

    fn repo(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    fn shared(&self) -> PathBuf {
        self.root.path().join("shared")
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config/mcp-docs/config.toml")
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.repo().join(path), text).unwrap();
    }

    /// Keeps the developer's own configuration out of a command.
    fn isolated(&self, mut command: Command) -> Command {
        command
            .current_dir(self.repo())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", self.root.path());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.isolated(Command::new(env!("CARGO_BIN_EXE_mcp-docs")))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The answer of a command that must succeed.
    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

fn exists(path: &str) -> bool {
    Path::new(path).is_file()
}

#[test]
fn import_into_the_repository_then_move_to_a_shared_store() {
    let world = World::new();

    let planned = world.json(&["import", "--dry-run", "docs"]);
    assert_eq!(planned["documents"][0]["document"], "adr/first");
    assert!(!world.repo().join(".mcp-docs").exists());

    let imported = world.json(&["import", "docs", "--remove"]);
    assert_eq!(imported["documents"][0]["committed"], 1);
    assert_eq!(imported["removed"][0], "docs/adr/0001-first.md");
    assert!(!world.repo().join("docs/adr/0001-first.md").exists());
    let before = world.json(&["index", "status"]);
    assert_eq!(before["as_of"], 1);

    let moved = world.json(&["move", "--to", "shared", "--remove-source"]);
    assert_eq!(moved["name"], "shared");
    assert_eq!(moved["moved_entry"], 2);
    assert_eq!(moved["warnings"], Value::Array(Vec::new()), "{moved}");
    let config = std::fs::read_to_string(world.config()).unwrap();
    assert!(config.starts_with("# Mine.\n"), "{config}");
    assert!(config.contains("demo = \"shared\""), "{config}");

    // The Index is already there under the new Store's ID, before anything reads the Store.
    let after = world.json(&["index", "status"]);
    assert_eq!(after["store"]["id"], moved["store"]["id"]);
    assert_ne!(after["path"], before["path"]);
    assert!(exists(after["path"].as_str().unwrap()), "{after}");
    assert_eq!(after["as_of"], 1);

    let found = world.json(&["search", WORD]);
    assert_eq!(found["results"][0]["document"], "adr/first");
    assert_eq!(found["store"]["id"], moved["store"]["id"]);
}

#[test]
fn a_move_to_a_store_the_config_lacks_changes_nothing() {
    let world = World::new();
    world.json(&["import", "docs"]);
    let config = std::fs::read_to_string(world.config()).unwrap();
    let output = world.run(&["move", "--to", "elsewhere"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("elsewhere"));
    assert_eq!(std::fs::read_to_string(world.config()).unwrap(), config);
    assert!(!world.shared().exists());
}
