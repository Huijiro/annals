//! The git hooks end to end: installing them under each hook manager, and running them from
//! real git commands in temporary repositories.
#![cfg(unix)]

mod world;

use std::path::Path;
use std::time::{Duration, Instant};

use world::{Ran, WORD, World, program};

const PRE_PUSH: &str = ".git/hooks/pre-push";

/// A repository set up with the pre-push hook, a Doc about `src/auth.rs`, and a remote that
/// already has `main`.
fn pushed_world() -> World {
    let world = World::bare();
    world.setup(&["--yes", "--no-mcp"]);
    world
        .pipe(
            &["new", "doc", "--title", "Auth"],
            "How [auth](repo:src/auth.rs) works.\n",
        )
        .ok();
    world.git_in(
        world.root.path(),
        &["init", "--quiet", "--bare", "remote.git"],
    );
    world.git(&["remote", "add", "origin", "../remote.git"]);
    world.commit("set up");
    world.git(&["push", "--quiet", "-u", "origin", "main"]);
    world
}

fn change(world: &World, content: &str) {
    world.write("src/auth.rs", content);
    world.commit("change auth");
}

fn push(world: &World) -> Ran {
    world.git_in(&world.repo(), &["push", "--quiet", "origin", "main"])
}

fn lines(ran: &Ran) -> Vec<String> {
    ran.stderr().lines().map(str::to_owned).collect()
}

fn journal(world: &World) -> Vec<String> {
    let found = world.run(&["search", "--kind", "journal"]).json();
    found["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["snippet"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_push_that_leaves_a_document_stale_is_reported() {
    let world = pushed_world();
    change(&world, "fn auth() { changed() }\n");
    let pushed = push(&world).ok();
    let said = pushed.stderr();
    assert!(said.contains("Index as of entry 1"), "{said}");
    assert!(
        said.contains(
            "mcp-docs: doc/auth → src/auth.rs changed (read: mcp-docs read doc/auth; re-pin or \
             update)"
        ),
        "{said}"
    );

    // A push that touches nothing referenced says nothing.
    world.write("README.md", "x\n");
    world.commit("readme");
    assert!(!push(&world).ok().stderr().contains("mcp-docs"));

    // Once repinned, the same files can go without a word.
    world.write("src/auth.rs", "fn auth() { again() }\n");
    world.run(&["repin", "doc/auth"]).ok();
    world.commit("again");
    assert!(!push(&world).ok().stderr().contains("mcp-docs"));
}

#[test]
fn block_mode_stops_only_a_push_with_a_stale_document() {
    let world = pushed_world();
    world.git(&["config", "mcp-docs.prePush", "block"]);
    world.write("README.md", "x\n");
    world.commit("readme");
    push(&world).ok();

    change(&world, "fn auth() { changed() }\n");
    let refused = push(&world);
    assert_ne!(refused.code(), Some(0));
    assert!(refused.stderr().contains("doc/auth → src/auth.rs changed"));
    assert!(
        refused.stderr().contains("blocked the push"),
        "{}",
        refused.stderr()
    );

    // The User Config says the same for every repository; git config wins over it.
    world.git(&["config", "--unset", "mcp-docs.prePush"]);
    world.user_config("[hooks]\npre_push = \"block\"\n");
    assert_ne!(push(&world).code(), Some(0));
    world.git(&["config", "mcp-docs.prePush", "blok"]);
    let said = push(&world).ok().stderr();
    assert!(said.contains("use warn or block"), "{said}");
}

#[test]
fn a_long_report_fits_in_ten_lines_and_covers_directories() {
    let world = pushed_world();
    for n in 0..12 {
        world
            .pipe(
                &["new", "doc", "--title", &format!("Source {n}")],
                "All of [the source](repo:src/).\n",
            )
            .ok();
    }
    // A Journal Entry records a moment, so it is never stale.
    world
        .pipe(&["journal", "saw [it](repo:src/auth.rs)"], "")
        .ok();
    world.git(&["config", "mcp-docs.prePush", "block"]);
    change(&world, "fn auth() { changed() }\n");
    let refused = push(&world);
    let said: Vec<String> = lines(&refused)
        .into_iter()
        .filter(|line| line.contains("mcp-docs"))
        .collect();
    // git adds its own "failed to push" line, which does not name mcp-docs.
    assert_eq!(said.len(), 10, "{}", refused.stderr());
    assert!(said[0].contains("13 Document(s)"), "{said:?}");
    assert!(said[8].contains("+6 more"), "{said:?}");
    assert!(!refused.stderr().contains("journal/"));
}

#[test]
fn the_pre_push_hook_reads_only_git_and_the_index() {
    let world = pushed_world();
    // With the Change Log gone, the report still comes from the Index.
    std::fs::remove_dir_all(world.repo().join(".mcp-docs/projects")).unwrap();
    world.write("src/auth.rs", "changed\n");
    world.commit("change");
    let head = world.git(&["rev-parse", "HEAD"]).stdout();
    let base = world.git(&["rev-parse", "HEAD~1"]).stdout();
    let input = format!(
        "refs/heads/main {} refs/heads/main {}\n",
        head.trim(),
        base.trim()
    );
    let ran = world
        .pipe(&["hook", "pre-push", "origin", "../remote.git"], &input)
        .ok();
    assert!(ran.stderr().contains("doc/auth"), "{}", ran.stderr());
    assert!(
        !world.exists(".mcp-docs/projects"),
        "the Store was not touched"
    );

    // A deleted branch pushes no files; a commit the clone never saw is a new branch.
    let zero = "0".repeat(40);
    let deleted = format!("(delete) {zero} refs/heads/x {}\n", base.trim());
    assert_eq!(
        world.pipe(&["hook", "pre-push"], &deleted).ok().stderr(),
        ""
    );
    let unknown = format!(
        "refs/heads/main {} refs/heads/main {}\n",
        head.trim(),
        "1".repeat(40)
    );
    let ran = world.pipe(&["hook", "pre-push"], &unknown).ok();
    assert!(ran.stderr().contains("doc/auth"), "{}", ran.stderr());

    // pre-commit keeps git's input to itself and sets variables.
    let ran = world.run_in(&world.repo(), &["hook", "pre-push"], "");
    assert_eq!(ran.ok().stderr(), "");
    let mut command = world.command(Path::new(env!("CARGO_BIN_EXE_mcp-docs")), &world.repo());
    let ran = Ran(command
        .args(["hook", "pre-push"])
        .env("PRE_COMMIT", "1")
        .env("PRE_COMMIT_FROM_REF", base.trim())
        .env("PRE_COMMIT_TO_REF", head.trim())
        .output()
        .unwrap())
    .ok();
    assert!(ran.stderr().contains("doc/auth"), "{}", ran.stderr());
}

#[test]
fn whatever_goes_wrong_a_hook_says_one_line_and_succeeds() {
    let world = World::bare();
    let head = world.git(&["rev-parse", "HEAD"]).stdout();
    let input = format!(
        "refs/heads/main {} refs/heads/main {}\n",
        head.trim(),
        "0".repeat(40)
    );
    let none = world.pipe(&["hook", "pre-push"], &input).ok();
    assert!(
        none.stderr().contains("no local Index yet"),
        "{}",
        none.stderr()
    );
    assert!(!world.exists(".mcp-docs"), "the hook creates nothing");
    assert!(!world.path("cache/mcp-docs").exists());

    for (args, input) in [
        (&["hook", "pre-push"][..], "nonsense\n"),
        (&["hook", "post-merge"], ""),
    ] {
        let ran = world.pipe(args, input).ok();
        assert_eq!(lines(&ran).len(), 1, "{}", ran.stderr());
    }
    for hook in ["pre-push", "post-commit"] {
        let ran = world.run_in(world.root.path(), &["hook", hook], "").ok();
        assert_eq!(lines(&ran).len(), 1, "{}", ran.stderr());
    }
    world.user_config("not toml [");
    for hook in ["pre-push", "post-commit"] {
        let ran = world.pipe(&["hook", hook], &input).ok();
        assert_eq!(lines(&ran).len(), 1, "{}", ran.stderr());
        assert!(ran.stderr().contains("config.toml"), "{}", ran.stderr());
    }
}

#[test]
fn a_hook_that_is_stuck_gives_up_and_lets_git_carry_on() {
    let world = pushed_world();
    let head = world.git(&["rev-parse", "HEAD"]).stdout();
    let base = world.git(&["rev-parse", "HEAD~1"]).stdout();
    let input = format!(
        "refs/heads/main {} refs/heads/main {}\n",
        head.trim(),
        base.trim()
    );
    let real = program("git");
    world.fake(
        "git",
        &format!(
            "case \" $* \" in *\" diff \"*|*\" show \"*) sleep 30 ;; esac\nexec '{}' \"$@\"",
            real.display()
        ),
    );
    for hook in ["pre-push", "post-commit"] {
        let started = Instant::now();
        let ran = world.pipe(&["hook", hook], &input).ok();
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(3) && took < Duration::from_secs(10),
            "{took:?}"
        );
        assert!(
            ran.stderr().contains("gave up after 3 s"),
            "{}",
            ran.stderr()
        );
    }
}

#[test]
fn the_post_commit_hook_journals_each_commit() {
    let world = World::bare();
    world.setup(&["--hooks", "post-commit"]);
    world.write("src/auth.rs", "changed\n");
    let committed = world.commit(&format!("feat: {WORD}"));
    let said = committed.stderr();
    assert!(said.contains("mcp-docs: journalled "), "{said}");
    assert!(said.contains(" in journal/main"), "{said}");
    let entries = journal(&world);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].contains(&format!("feat: {WORD}")), "{entries:?}");
    assert!(entries[0].contains("file"), "the short stat: {entries:?}");

    // A linked worktree shares the hook, and the In-repo Store.
    world.git(&["worktree", "add", "--quiet", "-b", "side", "../side"]);
    let side = world.path("side");
    let committed = world
        .git_in(
            &side,
            &["commit", "--quiet", "--allow-empty", "-m", "aside"],
        )
        .ok();
    assert!(
        committed.stderr().contains("journal/side"),
        "{}",
        committed.stderr()
    );
    assert!(!side.join(".mcp-docs").exists());

    world.git(&["switch", "--quiet", "--detach"]);
    let committed = world.commit("loose");
    assert!(
        committed.stderr().contains("detached HEAD"),
        "{}",
        committed.stderr()
    );
}

#[test]
fn the_post_commit_hook_never_asks_for_credentials() {
    let world = World::bare();
    world.write(".mcp-docs.toml", "project = \"demo\"\n");
    world.fake("asked", "echo asked >> \"$HOME/asked\"\nexit 1");
    world.user_config(
        "default_store = \"bucket\"\n[stores.bucket]\nurl = \"s3://bucket/prefix\"\n\
         store_id = \"6f2a1f0e-0f4f-4c54-9d2e-1b9d2f6a7c11\"\nendpoint = \"http://127.0.0.1:9\"\n\
         credentials = { command = [\"asked\"] }\n",
    );
    let ran = world.run(&["hook", "post-commit"]).ok();
    let said = ran.stderr();
    assert_eq!(lines(&ran).len(), 1, "{said}");
    assert!(said.contains("no Journal Entry"), "{said}");
    assert!(said.contains("holds no usable keys"), "{said}");
    assert!(!world.path("asked").exists());

    let input = format!(
        "refs/heads/main {} refs/heads/main {}\n",
        world.git(&["rev-parse", "HEAD"]).stdout().trim(),
        "0".repeat(40)
    );
    let ran = world.pipe(&["hook", "pre-push"], &input).ok();
    assert!(ran.stderr().contains("no local Index"), "{}", ran.stderr());
    assert!(!world.path("asked").exists());
}

#[test]
fn an_existing_git_hook_keeps_working_beside_ours() {
    let world = pushed_world();
    // Removed and written again as someone else's hook that reads git's input and exits.
    world.write(
        PRE_PUSH,
        "#!/bin/sh\ncat > \"$HOME/seen\"\necho theirs >&2\nexit 0\n",
    );
    let found = world.run(&["setup", "--check", "--hooks", "pre-push", "--no-mcp"]);
    assert_eq!(found.code(), Some(1));
    world.setup(&["--hooks", "pre-push", "--no-mcp"]);
    let hook = world.read(PRE_PUSH);
    assert!(
        hook.starts_with("#!/bin/sh\n# >>> mcp-docs pre-push >>>\n"),
        "{hook}"
    );
    assert!(hook.ends_with("echo theirs >&2\nexit 0\n"), "{hook}");
    change(&world, "changed\n");
    let said = push(&world).ok().stderr();
    assert!(
        said.contains("doc/auth") && said.contains("theirs"),
        "{said}"
    );
    let seen = std::fs::read_to_string(world.path("seen")).unwrap();
    assert!(seen.starts_with("refs/heads/main "), "{seen:?}");
    assert_eq!(seen.lines().count(), 1, "{seen:?}");

    // An installed block that has fallen behind is brought up to date without being asked.
    world.write(PRE_PUSH, &hook.replace("exec </dev/null", "true"));
    assert_eq!(world.run(&["setup", "--check", "--no-mcp"]).code(), Some(1));
    world.setup(&["--no-mcp"]);
    assert_eq!(world.read(PRE_PUSH), hook);

    // Without mcp-docs installed, the hook gets out of the way.
    std::fs::remove_file(world.path("bin/mcp-docs")).unwrap();
    change(&world, "changed again\n");
    let said = push(&world).ok().stderr();
    assert!(!said.contains("mcp-docs"), "{said}");
}

#[test]
fn a_hook_that_cannot_be_edited_safely_is_left_alone() {
    let world = World::bare();
    world.write(PRE_PUSH, "#!/usr/bin/env python3\nprint()\n");
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(world.repo().join(PRE_PUSH))
        .status()
        .unwrap();
    let said = world.setup(&["--yes", "--no-mcp"]).stdout();
    assert!(said.contains("is not a shell script"), "{said}");
    assert_eq!(world.read(PRE_PUSH), "#!/usr/bin/env python3\nprint()\n");

    let disabled = World::bare();
    disabled.write(PRE_PUSH, "#!/bin/sh\nexit 1\n");
    let said = disabled.setup(&["--yes", "--no-mcp"]).stdout();
    assert!(said.contains("is not executable"), "{said}");
    assert!(!disabled.executable(PRE_PUSH));
}

#[test]
fn each_hook_manager_gets_the_hook_its_own_way() {
    let husky = World::bare();
    husky.write(".husky/pre-commit", "npm test\n");
    husky.git(&["config", "core.hooksPath", ".husky/_"]);
    let said = husky.setup(&["--yes", "--no-mcp"]).stdout();
    assert!(
        husky
            .read(".husky/pre-push")
            .contains("mcp-docs hook pre-push")
    );
    assert!(husky.executable(".husky/pre-push"));
    assert!(!husky.exists(PRE_PUSH));
    assert!(
        said.contains("git add") && said.contains(".husky/pre-push"),
        "{said}"
    );
    husky.setup(&["--check", "--yes", "--no-mcp"]);

    for (file, before, expected, follow_up) in [
        (
            "lefthook.yml",
            "pre-commit:\n  commands:\n    lint:\n      run: lint\n",
            "use_stdin: true",
            "lefthook install",
        ),
        (
            ".pre-commit-config.yaml",
            "repos:\n  - repo: local\n    hooks: []\n",
            "stages: [pre-push]",
            "pre-commit install --hook-type pre-push",
        ),
    ] {
        let world = World::bare();
        world.write(file, before);
        let said = world.setup(&["--hooks", "pre-push,post-commit"]).stdout();
        let after = world.read(file);
        assert!(after.contains(expected), "{after}");
        assert!(after.contains("mcp-docs hook post-commit"), "{after}");
        assert!(before.lines().all(|line| after.contains(line)), "{after}");
        assert!(said.contains(follow_up), "{said}");
        assert!(!world.exists(PRE_PUSH) && !world.executable(file));
        world.setup(&["--check", "--hooks", "pre-push,post-commit"]);
        assert_eq!(world.read(file), after);
    }

    let own = World::bare();
    own.git(&["config", "core.hooksPath", ".githooks"]);
    own.setup(&["--yes", "--no-mcp"]);
    assert!(own.executable(".githooks/pre-push"));
    assert!(!own.exists(PRE_PUSH));

    // A directory that every repository of the user shares is not ours to write.
    let shared = World::bare();
    let global = shared.path("global-hooks");
    std::fs::create_dir_all(&global).unwrap();
    shared.git(&[
        "config",
        "--global",
        "core.hooksPath",
        global.to_str().unwrap(),
    ]);
    let said = shared.setup(&["--yes", "--no-mcp"]).stdout();
    assert!(said.contains("other repositories share"), "{said}");
    assert!(!global.join("pre-push").exists());
}

#[test]
fn hooks_installed_from_a_linked_worktree_are_shared_by_all() {
    let world = World::bare();
    world.git(&["worktree", "add", "--quiet", "--detach", "../side"]);
    world
        .run_in(&world.path("side"), &["setup", "--yes", "--no-mcp"], "")
        .ok();
    assert!(world.executable(PRE_PUSH));
    assert!(
        !world.repo().join(".mcp-docs.toml").exists(),
        "files stay in the worktree"
    );
    assert!(world.path("side/.mcp-docs.toml").exists());
}
