//! A temporary repository and home directory, with a PATH that holds only what the tests
//! put there: the binary under test, `git`, and a few tools for hook scripts. Nothing of the
//! developer's machine, `claude` included, can be reached.

// Each test binary that declares this module uses its own part of it.
#![allow(dead_code)]

use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

pub const WORD: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

pub fn program(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is not on PATH"))
}

pub struct World {
    pub root: TempDir,
}

impl World {
    /// A repository with one commit holding `src/auth.rs`, and no mcp-docs setup.
    pub fn bare() -> Self {
        let world = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let bin = world.path("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["git", "sh", "cat", "sleep"] {
            symlink(program(name), bin.join(name)).unwrap();
        }
        symlink(env!("CARGO_BIN_EXE_mcp-docs"), bin.join("mcp-docs")).unwrap();
        std::fs::create_dir_all(world.path("repo/src")).unwrap();
        world.write("src/auth.rs", "fn auth() {}\n");
        world.git(&["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            world.git(&["config", key, value]);
        }
        world.commit("initial");
        world
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    pub fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    pub fn write(&self, file: &str, content: &str) {
        let path = self.repo().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.repo().join(file)).unwrap_or_else(|error| {
            panic!("{file}: {error}");
        })
    }

    pub fn exists(&self, file: &str) -> bool {
        self.repo().join(file).exists()
    }

    pub fn executable(&self, file: &str) -> bool {
        let mode = std::fs::metadata(self.repo().join(file))
            .unwrap()
            .permissions()
            .mode();
        mode & 0o111 != 0
    }

    /// Puts a script on PATH, in place of whatever was there under that name.
    pub fn fake(&self, name: &str, body: &str) {
        let path = self.path("bin").join(name);
        if path.symlink_metadata().is_ok() {
            std::fs::remove_file(&path).unwrap();
        }
        // Written by another process, so that no test thread holds it open when it is run.
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod +x \"$1\"", "sh"])
            .arg(&path)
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

    pub fn command(&self, program: &Path, directory: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(directory)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", self.root.path());
        command
    }

    pub fn git_in(&self, directory: &Path, args: &[&str]) -> Ran {
        Ran(self
            .command(&self.path("bin/git"), directory)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap())
    }

    /// A git command that must succeed.
    pub fn git(&self, args: &[&str]) -> Ran {
        self.git_in(&self.repo(), args).ok()
    }

    pub fn commit(&self, message: &str) -> Ran {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message])
    }

    pub fn run_in(&self, directory: &Path, args: &[&str], input: &str) -> Ran {
        let mut child = self
            .command(Path::new(env!("CARGO_BIN_EXE_mcp-docs")), directory)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that does not read its input may exit before taking it.
        if let Err(error) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
        }
        Ran(child.wait_with_output().unwrap())
    }

    pub fn run(&self, args: &[&str]) -> Ran {
        self.run_in(&self.repo(), args, "")
    }

    pub fn pipe(&self, args: &[&str], input: &str) -> Ran {
        self.run_in(&self.repo(), args, input)
    }

    pub fn setup(&self, args: &[&str]) -> Ran {
        let mut all = vec!["setup"];
        all.extend(args);
        self.run(&all).ok()
    }

    pub fn user_config(&self, text: &str) {
        std::fs::create_dir_all(self.path("config/mcp-docs")).unwrap();
        std::fs::write(self.path("config/mcp-docs/config.toml"), text).unwrap();
    }

    /// Every file of the repository's worktree and hooks directory, with its content.
    pub fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(directory: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().is_some_and(|name| name == ".git") {
                    walk(&path.join("hooks"), files);
                } else if path.is_dir() {
                    walk(&path, files);
                } else {
                    let content = std::fs::read(&path).unwrap();
                    files.push((path, content));
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.repo(), &mut files);
        files.sort();
        files
    }
}

pub struct Ran(pub Output);

impl Ran {
    pub fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }

    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }

    pub fn code(&self) -> Option<i32> {
        self.0.status.code()
    }

    pub fn ok(self) -> Self {
        assert_eq!(self.code(), Some(0), "{}{}", self.stdout(), self.stderr());
        self
    }

    pub fn json(self) -> serde_json::Value {
        serde_json::from_str(&self.ok().stdout()).unwrap()
    }
}
