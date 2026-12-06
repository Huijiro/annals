mod common;

use std::fs;
use std::path::PathBuf;

use common::{Fixture, git};
use mcp_docs_git::{GitError, Repo};

const ZERO: &str = "0000000000000000000000000000000000000000";
const BODY: &str = "line one\nline two\nline three\nline four\nline five\n";

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

#[test]
fn commit_exists_only_for_commits() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    assert!(
        repo.commit_exists(&fixture.git(&["rev-parse", "HEAD"]))
            .unwrap()
    );
    assert!(
        !repo
            .commit_exists(&fixture.git(&["rev-parse", "HEAD:src"]))
            .unwrap()
    );
    assert!(!repo.commit_exists(&"1".repeat(40)).unwrap());
    assert!(!repo.commit_exists("--batch").unwrap());
}

#[test]
fn renamed_since_follows_committed_staged_and_plain_renames() {
    let fixture = Fixture::committed();
    fixture.write("a file", BODY);
    let pinned = fixture.commit_all("a");
    let repo = fixture.repo();
    assert_eq!(repo.renamed_since(&pinned, "a file").unwrap(), None);

    // Plain `mv`: the new file is untracked.
    fs::create_dir(fixture.path.join("moved")).unwrap();
    fs::rename(
        fixture.path.join("a file"),
        fixture.path.join("moved/bé file"),
    )
    .unwrap();
    let moved = Some(PathBuf::from("moved/bé file"));
    let index = fs::read(fixture.path.join(".git/index")).unwrap();
    assert_eq!(repo.renamed_since(&pinned, "a file").unwrap(), moved);
    assert_eq!(fs::read(fixture.path.join(".git/index")).unwrap(), index);

    fixture.git(&["add", "-A"]);
    assert_eq!(repo.renamed_since(&pinned, "a file").unwrap(), moved);

    fixture.commit_all("moved");
    assert_eq!(repo.renamed_since(&pinned, "./a file").unwrap(), moved);
}

#[test]
fn a_deletion_is_not_a_rename() {
    let fixture = Fixture::committed();
    let pinned = fixture.git(&["rev-parse", "HEAD"]);
    fs::remove_file(fixture.path.join("README.md")).unwrap();
    assert_eq!(
        fixture.repo().renamed_since(&pinned, "README.md").unwrap(),
        None
    );
}

#[test]
fn renamed_since_an_unknown_commit_fails() {
    let fixture = Fixture::committed();
    assert!(matches!(
        fixture.repo().renamed_since(&"1".repeat(40), "gone"),
        Err(GitError::CommandFailed { .. })
    ));
}

#[test]
fn changed_files_lists_both_sides_of_a_rename() {
    let fixture = Fixture::committed();
    fixture.write("old", BODY);
    let from = fixture.commit_all("old");
    fixture.git(&["mv", "old", "new ñ"]);
    fixture.write("src/lib.rs", "changed\n");
    let to = fixture.commit_all("changes");

    let mut changed = fixture.repo().changed_files(&from, &to).unwrap();
    changed.sort();
    assert_eq!(changed, paths(&["new ñ", "old", "src/lib.rs"]));
    assert_eq!(
        fixture.repo().changed_files(&from, ZERO).unwrap(),
        paths(&[])
    );
}

#[test]
fn a_new_branch_without_a_remote_lists_every_file() {
    let fixture = Fixture::committed();
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let mut changed = fixture.repo().changed_files(ZERO, &head).unwrap();
    changed.sort();
    assert_eq!(
        changed,
        paths(&["README.md", "src/lib.rs", "src/nested/mod.rs"])
    );
}

#[test]
fn a_new_branch_is_compared_with_the_remote() {
    let origin = Fixture::committed();
    git(&origin.base, &["clone", "--quiet", "repo", "clone"]);
    let clone = origin.base.join("clone");
    common::configure(&clone);
    let repo = Repo::discover(&clone).unwrap();
    let commit = |name: &str| {
        fs::write(clone.join(name), "x\n").unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "--quiet", "-m", name]);
        git(&clone, &["rev-parse", "HEAD"])
    };

    // No upstream on the new branch, so the remote's default branch is the base.
    git(
        &clone,
        &["checkout", "--quiet", "--no-track", "-b", "topic"],
    );
    let first = commit("first");
    assert_eq!(repo.changed_files(ZERO, &first).unwrap(), paths(&["first"]));

    // An upstream takes precedence.
    git(&clone, &["branch", "--quiet", "base"]);
    git(&clone, &["branch", "--quiet", "--set-upstream-to=base"]);
    let second = commit("second");
    assert_eq!(
        repo.changed_files(ZERO, &second).unwrap(),
        paths(&["second"])
    );
}
