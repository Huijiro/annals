//! The human commands end to end: the built binary against an In-repo Store in a temporary
//! repository. Its output is a pipe here, so what comes back is JSON.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const WORD: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

/// A repository and a home directory, both temporary.
struct World {
    root: TempDir,
}

impl World {
    fn new() -> Self {
        let world = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let repo = world.repo();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(world.outside()).unwrap();
        std::fs::create_dir_all(world.temp()).unwrap();
        std::fs::write(repo.join("src/auth.rs"), "fn auth() {}\n").unwrap();
        std::fs::write(repo.join(".annals.toml"), "project = \"demo\"\n").unwrap();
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
                .current_dir(&repo)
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

    /// A directory that is in no repository.
    fn outside(&self) -> PathBuf {
        self.root.path().join("outside")
    }

    /// Where the commands under test put their temporary files.
    fn temp(&self) -> PathBuf {
        self.root.path().join("tmp")
    }

    /// Keeps the developer's own configuration out of a command.
    fn isolated(&self, mut command: Command) -> Command {
        command
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env("TMPDIR", self.temp())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", self.root.path())
            .env_remove("VISUAL")
            .env_remove("EDITOR")
            .env_remove("PAGER");
        command
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.isolated(Command::new(env!("CARGO_BIN_EXE_annals")));
        command.current_dir(self.repo()).args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Ran {
        Ran(self.command(args).stdin(Stdio::null()).output().unwrap())
    }

    fn pipe(&self, args: &[&str], input: &str) -> Ran {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that refuses its arguments exits without reading.
        if let Err(error) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
        }
        Ran(child.wait_with_output().unwrap())
    }

    /// Runs a command with `script`, run by `sh`, as the editor. It gets the file to edit
    /// as `$1`, and the binary under test as `$ANNALS`.
    #[cfg(unix)]
    fn edit(&self, args: &[&str], script: &str) -> Ran {
        let editor = self.root.path().join("editor.sh");
        std::fs::write(&editor, format!("set -e\n{script}\n")).unwrap();
        let output = self
            .command(args)
            .env("EDITOR", format!("sh '{}'", editor.display()))
            .env("ANNALS", env!("CARGO_BIN_EXE_annals"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Ran(output)
    }

    fn new_doc(&self, title: &str, body: &str) -> Value {
        self.pipe(&["new", "doc", "--title", title], body).json()
    }

    fn temporary_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.temp())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }
}

struct Ran(Output);

impl Ran {
    fn stdout(&self) -> String {
        String::from_utf8(self.0.stdout.clone()).unwrap()
    }

    fn stderr(&self) -> String {
        String::from_utf8(self.0.stderr.clone()).unwrap()
    }

    /// The answer of a command that must succeed, which carries what every MCP result does.
    fn json(&self) -> Value {
        assert_eq!(self.0.status.code(), Some(0), "{}", self.stderr());
        let value: Value = serde_json::from_str(&self.stdout()).unwrap();
        assert_eq!(value["project"], "demo", "{value}");
        assert!(value["store"]["url"].is_string(), "{value}");
        assert!(value["warnings"].is_array(), "{value}");
        value
    }

    /// The message of a command that must fail with `code`, saying nothing on stdout.
    fn fails(&self, code: i32) -> String {
        assert_eq!(self.0.status.code(), Some(code), "{}", self.stderr());
        assert_eq!(self.stdout(), "");
        self.stderr()
    }
}

fn documents(found: &Value) -> Vec<&str> {
    found["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["document"].as_str().unwrap())
        .collect()
}

#[test]
fn what_is_piped_in_can_be_read_back() {
    let world = World::new();
    let body = format!("{WORD} in [auth](repo:src/auth.rs).\n");
    let created = world
        .pipe(
            &["new", "doc", "--title", "Auth", "--tag", "security"],
            &body,
        )
        .json();
    assert_eq!(created["document"], "doc/auth");
    assert_eq!(created["committed"], 1);

    let titled = world
        .pipe(
            &["new", "adr", "--body-file", "-"],
            "# Use Postgres\n\nBecause.\n",
        )
        .json();
    assert_eq!(titled["document"], "adr/use-postgres");
    assert_eq!(titled["status"], "proposed");

    let read = world.run(&["read", "doc/auth"]).json();
    assert_eq!(read["body"], body);
    assert_eq!(read["tags"][0], "security");
    assert_eq!(read["references"][0]["state"], "fresh");
    let adr = world.run(&["read", "adr/use-postgres"]).json();
    assert_eq!(adr["body"], "Because.\n");

    let query = WORD.to_lowercase();
    assert_eq!(
        documents(&world.run(&["search", &query]).json()),
        ["doc/auth"]
    );
    let filtered = world
        .run(&[
            "search",
            "--kind",
            "doc",
            "--tag",
            "security",
            "--references-path",
            "src/auth.rs",
            "--limit",
            "5",
        ])
        .json();
    assert_eq!(documents(&filtered), ["doc/auth"]);
    let adrs = world.run(&["search", "--status", "proposed"]).json();
    assert_eq!(documents(&adrs), ["adr/use-postgres"]);

    // Staleness is a warning, in the answer and on stderr.
    std::fs::write(world.repo().join("src/auth.rs"), "fn changed() {}\n").unwrap();
    let stale = world.run(&["search", "--stale-only"]);
    assert_eq!(stale.json()["warnings"][0]["code"], "stale");
    assert!(stale.stderr().contains("warning:"), "{}", stale.stderr());
    let repinned = world.run(&["repin", "doc/auth"]).json();
    assert_eq!(repinned["references"][0]["state"], "fresh");

    let history = world.run(&["history", "doc/auth"]).json();
    assert_eq!(history["changes"][0]["operation"], "repin");

    let log = world.run(&["log", "--limit", "2"]).json();
    assert_eq!(log["as_of"], 3);
    let newest = &log["changes"][0];
    assert_eq!(newest["seq"], 3);
    assert_eq!(newest["operation"], "repin");
    assert_eq!(newest["document"], "doc/auth");
    assert_eq!(newest["envelope"]["author"]["name"], "Test");
    assert!(newest["envelope"]["at"].is_string());
    assert_eq!(log["next_cursor"], "2");
    let older = world.run(&["log", "--cursor", "2"]).json();
    assert_eq!(older["changes"][0]["document"], "doc/auth");
    assert!(older["next_cursor"].is_null());

    let brief = world.run(&["brief", "--json"]).json();
    assert!(brief["brief"].as_str().unwrap().contains("Docs: 1"));

    let then = world.run(&["read", "doc/auth", "--as-of", "1"]).json();
    assert_eq!(then["as_of"], 1);
    assert_eq!(then["current_revision"], created["current_revision"]);
    let before = world.run(&["read", "adr/use-postgres", "--as-of", "1"]);
    assert!(before.fails(1).contains("was not found"));
    let ahead = world.run(&["read", "doc/auth", "--as-of", "99"]);
    assert!(ahead.fails(1).contains("Change Log entry 99"));
    let first = created["revision"].as_str().unwrap();
    let earlier = world.run(&["read", "doc/auth", "--revision", first]).json();
    assert_eq!(earlier["revision"], first);
}

#[test]
fn failures_have_their_exit_codes() {
    let world = World::new();
    let missing = world.run(&["read", "doc/zzz"]).fails(1);
    assert!(missing.contains("was not found"), "{missing}");
    for usage in [
        &["read"][..],
        &["search", "--kind", "poem"],
        &["read", "doc/x", "--as-of", "0"],
        &["adr", "status", "adr/x", "superseded"],
        &["remove", "doc/x"],
        &["frobnicate"],
    ] {
        world.run(usage).fails(2);
    }
    world
        .pipe(&["new", "journal", "--title", "x"], "x")
        .fails(2);
    world.pipe(&["new", "doc"], "no title line").fails(2);
    let empty = world.pipe(&["new", "doc", "--title", "x"], " \n").fails(1);
    assert!(empty.contains("nothing was written"), "{empty}");
    world.pipe(&["journal"], "").fails(1);
    assert!(world.run(&["log"]).json()["as_of"].is_null());

    let lost = Ran(world
        .command(&["brief"])
        .current_dir(world.outside())
        .output()
        .unwrap())
    .fails(1);
    assert!(lost.contains("not inside a git worktree"), "{lost}");
    let named = Ran(world
        .command(&["brief", "--repo", "../repo"])
        .current_dir(world.outside())
        .output()
        .unwrap());
    named.json();
}

#[test]
fn journals_and_the_adr_lifecycle() {
    let world = World::new();
    let first = world.run(&["journal", "Started", "the", "work."]).json();
    assert_eq!(first["document"], "journal/main");
    let second = world
        .pipe(
            &["journal", "--journal", "release", "--tag", "ship"],
            "Tagged.\n",
        )
        .json();
    assert_eq!(second["document"], "journal/release");
    assert_eq!(
        world.run(&["read", "journal/main"]).json()["body"],
        "Started the work."
    );

    world
        .pipe(&["new", "adr", "--title", "Old way"], "Old.\n")
        .json();
    let accepted = world
        .run(&["adr", "status", "adr/old-way", "accepted"])
        .json();
    assert_eq!(accepted["status"], "accepted");
    let backwards = world
        .run(&["adr", "status", "adr/old-way", "rejected"])
        .fails(1);
    assert!(backwards.contains("cannot move"), "{backwards}");

    world
        .pipe(
            &[
                "new",
                "adr",
                "--title",
                "New way",
                "--supersedes",
                "adr/old-way",
            ],
            "New.\n",
        )
        .json();
    world
        .run(&["adr", "status", "adr/new-way", "accepted"])
        .json();
    let current = world.run(&["search", "--kind", "adr"]).json();
    assert_eq!(documents(&current), ["adr/new-way"]);
    let all = world
        .run(&["search", "--kind", "adr", "--include-superseded"])
        .json();
    assert_eq!(documents(&all).len(), 2);

    world.new_doc("Scratch", "Text.");
    let removed = world
        .run(&["remove", "doc/scratch", "--reason", "done with it"])
        .json();
    assert_eq!(removed["removed"], true);
    world.run(&["read", "doc/scratch"]).fails(1);
    let hidden = world
        .run(&["read", "doc/scratch", "--include-removed"])
        .json();
    assert_eq!(hidden["removed"], "done with it");
    let restored = world
        .run(&["restore", "doc/scratch", "--slug", "kept"])
        .json();
    assert_eq!(restored["document"], "doc/kept");
}

#[cfg(unix)]
#[test]
fn edit_revises_what_the_editor_saves() {
    let world = World::new();
    world.new_doc("Notes", "First.\n");

    let revised = world
        .edit(&["edit", "doc/notes"], "echo 'Second.' >> \"$1\"")
        .json();
    assert_eq!(revised["committed"], 2);
    assert_eq!(
        world.run(&["read", "doc/notes"]).json()["body"],
        "First.\nSecond.\n"
    );

    for nothing in ["true", "echo >> \"$1\"", ": > \"$1\""] {
        let message = world.edit(&["edit", "doc/notes"], nothing).fails(1);
        assert!(message.contains("nothing was written"), "{message}");
    }
    let quit = world.edit(&["edit", "doc/notes"], "exit 3").fails(1);
    assert!(quit.contains("failed"), "{quit}");
    assert_eq!(world.run(&["log"]).json()["as_of"], 2);
    assert_eq!(world.temporary_files(), Vec::<PathBuf>::new());

    // Refused before the editor opens, so nothing is typed in vain.
    world.run(&["journal", "Entry."]).json();
    let frozen = world.edit(&["edit", "journal/main"], "exit 3").fails(1);
    assert!(frozen.contains("cannot be edited"), "{frozen}");
}

#[cfg(unix)]
#[test]
fn a_conflict_keeps_what_was_typed() {
    let world = World::new();
    world.new_doc("Notes", "First.\n");

    // Someone else writes while the editor is open.
    let meanwhile = "\"$ANNALS\" repin doc/notes > /dev/null\n";
    let message = world
        .edit(
            &["edit", "doc/notes"],
            &format!("{meanwhile}echo {WORD} > \"$1\""),
        )
        .fails(1);
    assert!(message.contains("has changed since"), "{message}");
    let kept = world.temporary_files();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        message.contains(&format!("saved in {}", kept[0].display())),
        "{message}"
    );
    assert_eq!(
        std::fs::read_to_string(&kept[0]).unwrap(),
        format!("{WORD}\n")
    );
    assert_eq!(world.run(&["read", "doc/notes"]).json()["body"], "First.\n");
}

#[test]
fn export_writes_a_markdown_tree() {
    let world = World::new();
    world.new_doc("Notes", "Before.\n");
    world.run(&["journal", "One."]).json();
    world.run(&["journal", "Two."]).json();
    world.new_doc("Gone", "Removed later.");
    world.run(&["remove", "doc/gone", "--reason", "no"]).json();

    let out = world.root.path().join("export");
    let target = out.to_str().unwrap();
    let exported = world.run(&["export", target]).json();
    assert_eq!(exported["as_of"], 5);
    let files: Vec<&str> = exported["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap())
        .collect();
    assert_eq!(files.len(), 3, "{files:?}");
    assert_eq!(files[0], "doc/notes.md");
    assert!(files[1].starts_with("journal/main/"), "{files:?}");
    let notes = read(&out.join("doc/notes.md"));
    assert!(notes.starts_with("---\nid: "), "{notes}");
    assert!(notes.contains("title: Notes"), "{notes}");
    assert!(notes.ends_with("---\nBefore.\n"), "{notes}");
    let entries: String = files[1..]
        .iter()
        .map(|file| read(&out.join(file)))
        .collect();
    assert!(entries.contains("One.") && entries.contains("Two."));

    let refused = world.run(&["export", target]).fails(1);
    assert!(refused.contains("--force"), "{refused}");
    std::fs::write(out.join("mine.txt"), "mine").unwrap();
    world.run(&["export", target, "--force"]).json();
    assert_eq!(read(&out.join("mine.txt")), "mine");

    let earlier = world.root.path().join("earlier");
    let exported = world
        .run(&["export", earlier.to_str().unwrap(), "--as-of", "4"])
        .json();
    assert_eq!(exported["as_of"], 4);
    assert!(read(&earlier.join("doc/gone.md")).ends_with("Removed later."));
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn the_index_can_be_inspected_and_rebuilt() {
    let world = World::new();
    world.new_doc("Notes", WORD);

    let status = world.run(&["index", "status"]).json();
    assert_eq!(status["as_of"], 1);
    assert_eq!(status["head"], 1);
    assert_eq!(status["may_be_behind"], false);
    assert!(status["size"].as_u64().unwrap() > 0);
    let path = PathBuf::from(status["path"].as_str().unwrap());
    assert!(
        path.starts_with(world.root.path().join("cache")),
        "{path:?}"
    );

    // Status only looks: an Index that has lost everything is reported as behind.
    std::fs::remove_file(&path).unwrap();
    let empty = world.run(&["index", "status"]).json();
    assert!(empty["as_of"].is_null(), "{empty}");
    assert_eq!(empty["may_be_behind"], true);

    let rebuilt = world.run(&["index", "rebuild"]).json();
    assert_eq!(rebuilt["as_of"], 1);
    assert_eq!(rebuilt["may_be_behind"], false);
    assert!(rebuilt.get("set_aside").is_none(), "{rebuilt}");

    let garbage = "this is not a database\n".repeat(200);
    std::fs::write(&path, &garbage).unwrap();
    let broken = world.run(&["search"]).fails(1);
    assert!(broken.contains("index rebuild"), "{broken}");
    let rebuilt = world.run(&["index", "rebuild"]).json();
    assert_eq!(rebuilt["as_of"], 1);
    let aside = PathBuf::from(rebuilt["set_aside"].as_str().unwrap());
    let name = aside.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("demo.db.corrupt-"), "{name}");
    assert_eq!(read(&aside), garbage);
    let found = world.run(&["search", &WORD.to_lowercase()]).json();
    assert_eq!(documents(&found), ["doc/notes"]);
}

#[test]
fn store_upgrade_reports_the_layout_and_fails_on_a_newer_one() {
    let world = World::new();
    world.run(&["journal", WORD]).json();
    let marker = world.repo().join(".annals/annals.json");
    let before = std::fs::read_to_string(&marker).unwrap();

    let ran = world.run(&["store", "upgrade"]);
    assert_eq!(ran.0.status.code(), Some(0), "{}", ran.stderr());
    let current: Value = serde_json::from_str(&ran.stdout()).unwrap();
    assert_eq!(current["status"], "current");
    assert_eq!(current["layout_version"], 1);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), before);

    let mut found: Value = serde_json::from_str(&before).unwrap();
    found["layout_version"] = Value::from(2);
    std::fs::write(&marker, found.to_string()).unwrap();
    let newer = world.run(&["store", "upgrade", "--json"]);
    assert_eq!(newer.0.status.code(), Some(1), "{}", newer.stderr());
    let report: Value = serde_json::from_str(&newer.stdout()).unwrap();
    assert_eq!(report["status"], "newer_layout");
    assert!(
        newer.stderr().contains("upgrade annals"),
        "{}",
        newer.stderr()
    );

    let unknown = world
        .run(&["store", "upgrade", "--store", "nowhere"])
        .fails(1);
    assert!(unknown.contains("nowhere"), "{unknown}");
}

#[test]
fn erasing_needs_yes_without_a_terminal_and_a_sweep_can_just_look() {
    let world = World::new();
    let entry = world.run(&["journal", WORD]).json();
    let revision = entry["revision"].as_str().unwrap();
    let args = ["erase", "journal/main", "--revision", revision];
    let unasked = world.run(&args).fails(2);
    assert!(unasked.contains("--yes"), "{unasked}");
    assert_eq!(world.run(&["read", "journal/main"]).json()["body"], WORD);

    let erased = world
        .run(&[&args[..], &["--yes", "--reason", "a mistake"]].concat())
        .json();
    assert_eq!(erased["erased"], revision);
    let shown = world.run(&["read", "journal/main"]).json();
    assert_eq!(shown["body"], "");
    assert_eq!(shown["erased"]["reason"], "a mistake");
    assert_eq!(
        documents(&world.run(&["search", WORD]).json()),
        Vec::<&str>::new()
    );
    let history = world.run(&["history", "journal/main"]).json();
    assert_eq!(history["changes"][0]["operation"], "erased");

    let unused = world.repo().join(
        ".annals/projects/demo/revisions/01ARZ3NDEKTSV4RRFFQ69G5FAV/01ARZ3NDEKTSV4RRFFQ69G5FAV.md",
    );
    std::fs::create_dir_all(unused.parent().unwrap()).unwrap();
    std::fs::File::create(&unused)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 60 * 60))
        .unwrap();
    let sweep = |args: &[&str]| -> Value {
        let ran = world.run(&[&["store", "sweep"][..], args].concat());
        assert_eq!(ran.0.status.code(), Some(0), "{}", ran.stderr());
        serde_json::from_str(&ran.stdout()).unwrap()
    };
    let planned = sweep(&["--dry-run", "--json"]);
    assert_eq!(planned["dry_run"], true);
    assert_eq!(
        planned["projects"][0]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(unused.exists());
    let done = sweep(&[]);
    assert_eq!(done["projects"], planned["projects"]);
    assert!(!unused.exists());
    let missing = world
        .run(&["store", "sweep", "--store", "nowhere"])
        .fails(1);
    assert!(missing.contains("nowhere"), "{missing}");
}
