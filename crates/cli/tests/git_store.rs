//! A Store in a git repository, end to end: added with `annals store add`, written and read
//! from several checkouts, and kept current on "GitHub" (a bare repository behind a fake `gh`).
#![cfg(unix)]

mod world;

use world::{WORD, World};

/// Makes a bare repository, as a git host would have it, and returns its URL.
fn remote(world: &World, name: &str) -> String {
    let path = world.path(name);
    std::fs::create_dir_all(&path).unwrap();
    world
        .git_in(
            &path,
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        )
        .ok();
    format!("file://{}", path.display())
}

/// What `git` says about the Store's branch on the remote.
fn at_remote(world: &World, name: &str, args: &[&str]) -> String {
    world.git_in(&world.path(name), args).ok().stdout()
}

/// Answers `gh repo view` and `gh repo create` for one repository, which starts out as
/// `visibility` or, when that is empty, not there at all.
fn fake_gh(world: &World, visibility: &str, permission: &str) {
    let state = world.path("gh-visibility");
    std::fs::write(&state, visibility).unwrap();
    world.fake(
        "gh",
        &format!(
            r#"state={state}
echo "$*" >> {log}
case "$1 $2" in
"repo view")
  seen=$(cat $state)
  if [ -z "$seen" ]; then
    echo "GraphQL: Could not resolve to a Repository with the name '$3'." >&2
    exit 1
  fi
  echo "{{\"nameWithOwner\":\"$3\",\"visibility\":\"$seen\",\"viewerPermission\":\"{permission}\"}}"
  ;;
"repo create") printf PRIVATE > $state ;;
*) exit 1 ;;
esac"#,
            state = state.display(),
            log = world.path("gh-log").display(),
        ),
    );
    // What github.com would serve.
    let url = remote(world, "hub/me/memory.git");
    let base = url.strip_suffix("me/memory.git").unwrap();
    std::fs::write(
        world.path(".gitconfig"),
        format!("[url \"{base}\"]\n\tinsteadOf = https://github.com/\n"),
    )
    .unwrap();
}

const ADD_GITHUB: [&str; 7] = [
    "store",
    "add",
    "memory",
    "--preset",
    "github",
    "--remote",
    "me/memory",
];

#[test]
fn a_git_store_is_shared_by_checkouts_and_can_be_erased() {
    let world = World::bare();
    world.write(".annals.toml", "project = \"demo\"\n");
    let url = remote(&world, "memory.git");
    world
        .run(&[
            "store",
            "add",
            "memory",
            "--preset",
            "git",
            "--remote",
            &url,
            "--default",
        ])
        .ok();
    let listed = world.run(&["store", "list"]).json();
    assert_eq!(listed["stores"][0]["url"], format!("git+{url}"));
    assert_eq!(world.run(&["store", "check"]).json()[0]["outcome"], "ok");

    let first = world.run(&["journal", "Found the cause"]).json();
    assert_eq!(first["document"], "journal/main");
    let before = at_remote(&world, "memory.git", &["rev-list", "--count", "annals"]);
    let secret = format!("Oops {WORD}");
    let entry = world.run(&["journal", &secret]).json();
    let after = at_remote(&world, "memory.git", &["rev-list", "--count", "annals"]);
    assert_eq!(
        before.trim().parse::<u32>().unwrap() + 1,
        after.trim().parse::<u32>().unwrap(),
        "an entry and its Current View are one commit"
    );
    let files = at_remote(
        &world,
        "memory.git",
        &["ls-tree", "-r", "--name-only", "annals"],
    );
    assert!(files.contains("projects/demo/log/"), "{files}");
    assert!(
        files.contains("projects/demo/current/journal/main/"),
        "{files}"
    );

    // Another machine: a different home, and so its own mirror, cache and config.
    let other = World::bare();
    other.write(".annals.toml", "project = \"demo\"\n");
    other
        .run(&[
            "store",
            "add",
            "memory",
            "--preset",
            "git",
            "--remote",
            &url,
            "--default",
        ])
        .ok();
    let brief = other.run(&["brief"]).json();
    assert!(
        brief["brief"].as_str().unwrap().contains("Found the cause"),
        "{brief}"
    );
    other.run(&["journal", "Seen from elsewhere"]).ok();
    let found = world.run(&["search", "elsewhere"]).json();
    assert_eq!(found["results"].as_array().unwrap().len(), 1, "{found}");

    let revision = entry["revision"].as_str().unwrap();
    world
        .run(&["erase", "journal/main", "--revision", revision, "--yes"])
        .ok();
    let history = at_remote(&world, "memory.git", &["log", "-p", "annals"]);
    assert!(!history.contains(WORD), "{history}");
    assert!(history.contains("Found the cause"));
}

#[test]
fn a_github_store_is_created_private_and_kept_up_to_date() {
    let world = World::bare();
    world.write(".annals.toml", "project = \"demo\"\n");
    fake_gh(&world, "", "ADMIN");
    let refused = world.run(&ADD_GITHUB);
    assert!(
        refused.stderr().contains("--create-repo"),
        "{}",
        refused.stderr()
    );
    let log = std::fs::read_to_string(world.path("gh-log")).unwrap();
    assert!(!log.contains("create"), "{log}");

    let mut add = ADD_GITHUB.to_vec();
    add.extend(["--create-repo", "--default"]);
    world.run(&add).ok();
    let log = std::fs::read_to_string(world.path("gh-log")).unwrap();
    assert!(log.contains("repo create me/memory --private"), "{log}");
    let listed = world.run(&["store", "list"]).json();
    assert_eq!(
        listed["stores"][0]["url"],
        "git+https://github.com/me/memory.git"
    );

    // Every write is on GitHub by the time it is reported.
    world
        .pipe(
            &["new", "doc", "--title", "How it works", "--body-file", "-"],
            "It just does.\n",
        )
        .ok();
    let shown = at_remote(
        &world,
        "hub/me/memory.git",
        &["show", "annals:projects/demo/current/doc/how-it-works.md"],
    );
    assert!(shown.contains("It just does."), "{shown}");
}

#[test]
fn a_github_repository_that_does_not_suit_is_refused() {
    let world = World::bare();
    fake_gh(&world, "PUBLIC", "ADMIN");
    let public = world.run(&ADD_GITHUB);
    assert!(public.stderr().contains("is public"), "{}", public.stderr());
    let mut accepted = ADD_GITHUB.to_vec();
    accepted.push("--allow-public");
    world.run(&accepted).ok();

    let world = World::bare();
    fake_gh(&world, "PRIVATE", "READ");
    let read_only = world.run(&ADD_GITHUB);
    assert!(
        read_only.stderr().contains("may not push"),
        "{}",
        read_only.stderr()
    );
    assert!(!world.path("config/annals/config.toml").exists());

    let without = World::bare();
    let missing = without.run(&ADD_GITHUB);
    assert!(
        missing.stderr().contains("gh auth login"),
        "{}",
        missing.stderr()
    );
}

#[test]
fn memory_kept_in_the_repository_moves_to_a_git_store() {
    let world = World::bare();
    world.write(".annals.toml", "project = \"demo\"\n");
    world.run(&["journal", "Before the move"]).ok();
    // Whoever insists on a Store first must still be able to bring their memory along.
    world.write(".annals.toml", "project = \"demo\"\nstore = \"required\"\n");
    let url = remote(&world, "memory.git");
    world
        .run(&[
            "store", "add", "memory", "--preset", "git", "--remote", &url,
        ])
        .ok();
    world.run(&["move", "--to", "memory"]).ok();
    let brief = world.run(&["brief"]).json();
    assert!(
        brief["store"]["url"]
            .as_str()
            .unwrap()
            .starts_with("git+file://"),
        "{brief}"
    );
    assert!(brief["brief"].as_str().unwrap().contains("Before the move"));
    let log = at_remote(
        &world,
        "memory.git",
        &["ls-tree", "-r", "--name-only", "annals"],
    );
    assert!(log.contains("projects/demo/current/journal/main/"), "{log}");
}

#[test]
fn an_import_is_a_single_commit() {
    let world = World::bare();
    world.write(".annals.toml", "project = \"demo\"\n");
    for name in ["one", "two", "three"] {
        world.write(&format!("docs/{name}.md"), &format!("# {name}\n\nText\n"));
    }
    world.commit("docs");
    let url = remote(&world, "memory.git");
    world
        .run(&[
            "store",
            "add",
            "m",
            "--preset",
            "git",
            "--remote",
            &url,
            "--default",
        ])
        .ok();
    world.run(&["journal", "Before"]).ok();
    let commits = || -> Vec<String> {
        at_remote(&world, "memory.git", &["log", "--format=%an: %s", "annals"])
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let before = commits();
    let imported = world.run(&["import", "docs"]).json();
    assert_eq!(imported["documents"].as_array().unwrap().len(), 3);
    let after = commits();
    assert_eq!(after[0], "Test: demo: import 3 file(s)");
    assert_eq!(after[1..], before);
    // Each Document still has a Change Log entry of its own.
    let log = world.run(&["log"]).json();
    assert_eq!(log["changes"].as_array().unwrap().len(), 4);

    // Nothing to import is nothing to commit.
    world.run(&["import", "docs"]).ok();
    assert_eq!(commits(), after);
}
