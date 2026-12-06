//! Throwaway repositories made with the real `git` command.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mcp_docs_git::Repo;
use tempfile::TempDir;

pub struct Fixture {
    // Held so the directory outlives the test.
    _temp: TempDir,
    pub base: PathBuf,
    pub path: PathBuf,
}

impl Fixture {
    /// An initialised repository with no commits.
    pub fn empty() -> Fixture {
        let temp = TempDir::new().unwrap();
        // Git reports resolved paths, and the temp directory may sit behind a symlink.
        let base = temp.path().canonicalize().unwrap();
        let path = base.join("repo");
        fs::create_dir(&path).unwrap();
        git(&path, &["init", "--quiet", "--initial-branch=main"]);
        configure(&path);
        Fixture {
            _temp: temp,
            base,
            path,
        }
    }

    /// A repository with one commit holding `README.md` and a `src` directory.
    pub fn committed() -> Fixture {
        let fixture = Fixture::empty();
        fixture.write("README.md", "# A test repository\n");
        fixture.write("src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n");
        fixture.write("src/nested/mod.rs", "// nested\n");
        fixture.commit_all("first");
        fixture
    }

    pub fn repo(&self) -> Repo {
        Repo::discover(&self.path).unwrap()
    }

    pub fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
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

/// Local settings that shield tests from the developer's own git configuration.
pub fn configure(path: &Path) {
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", "no-hooks"),
        ("core.excludesFile", "no-global-excludes"),
    ] {
        git(path, &["config", key, value]);
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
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
