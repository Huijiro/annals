//! Throwaway repositories made with the real `git` command, and writers to go with them.

#![allow(dead_code, reason = "each test binary uses its own part")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mcp_docs_core::change::Author;
use mcp_docs_core::project::WriteContext;
use mcp_docs_git::Repo;
use tempfile::TempDir;

pub struct GitRepo {
    // Held so the directory outlives the test.
    _temp: TempDir,
    pub path: PathBuf,
}

impl GitRepo {
    /// A repository on `main` with one commit, shielded from the developer's git configuration.
    pub fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let fixture = Self { _temp: temp, path };
        fixture.git(&["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", "no-hooks"),
            ("core.excludesFile", "no-global-excludes"),
        ] {
            fixture.git(&["config", key, value]);
        }
        fixture.write("src/auth.rs", "pub fn login() {}\n// a\n// b\n// c\n");
        fixture.write("src/nested/mod.rs", "// nested\n");
        fixture.commit_all("first");
        fixture
    }

    pub fn repo(&self) -> Repo {
        Repo::discover(&self.path).unwrap()
    }

    pub fn context(&self) -> WriteContext {
        WriteContext::from_repo(self.repo()).unwrap()
    }

    pub fn full(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }

    pub fn write(&self, rel: &str, content: &str) {
        let full = self.full(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    pub fn git(&self, args: &[&str]) -> String {
        git(&self.path, args)
    }

    pub fn commit_all(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

pub fn author() -> Author {
    Author {
        name: "Test".to_owned(),
        email: "test@example.invalid".to_owned(),
    }
}

/// A writer with no checkout.
pub fn detached() -> WriteContext {
    WriteContext {
        author: author(),
        repo: None,
    }
}
