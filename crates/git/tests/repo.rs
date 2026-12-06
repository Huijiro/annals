mod common;

use std::fs;

use common::{Fixture, configure, git};
use mcp_docs_git::{GitError, Identity, Repo};

#[test]
fn discovers_the_root_from_a_subdirectory() {
    let fixture = Fixture::committed();
    let repo = Repo::discover(fixture.path.join("src/nested")).unwrap();
    assert_eq!(repo.root(), fixture.path);
    assert_eq!(repo.common_dir(), fixture.path.join(".git"));
    assert_eq!(repo.main_worktree_root().unwrap(), fixture.path);
}

#[test]
fn outside_a_worktree_is_not_a_repository() {
    let fixture = Fixture::committed();
    for path in [
        fixture.base.clone(),
        fixture.base.join("does-not-exist"),
        fixture.path.join("README.md"),
        fixture.path.join(".git"),
    ] {
        assert!(
            matches!(Repo::discover(&path), Err(GitError::NotARepository { .. })),
            "{}",
            path.display()
        );
    }
}

#[test]
fn a_linked_worktree_finds_the_main_one() {
    let fixture = Fixture::committed();
    let linked = fixture.base.join("linked");
    fixture.git(&["worktree", "add", "--quiet", linked.to_str().unwrap()]);

    let repo = Repo::discover(linked.join("src")).unwrap();
    assert_eq!(repo.root(), linked);
    assert_eq!(repo.common_dir(), fixture.path.join(".git"));
    assert_eq!(repo.main_worktree_root().unwrap(), fixture.path);
    assert_eq!(repo.current_branch().unwrap().as_deref(), Some("linked"));
}

#[test]
fn a_worktree_of_a_bare_repository_has_no_main_worktree() {
    let fixture = Fixture::committed();
    let bare = fixture.base.join("bare.git");
    let linked = fixture.base.join("from-bare");
    git(
        &fixture.base,
        &["clone", "--quiet", "--bare", "repo", "bare.git"],
    );
    git(
        &bare,
        &["worktree", "add", "--quiet", linked.to_str().unwrap()],
    );

    assert!(matches!(
        Repo::discover(&bare),
        Err(GitError::NotARepository { .. })
    ));
    let error = Repo::discover(&linked)
        .unwrap()
        .main_worktree_root()
        .unwrap_err();
    assert!(error.to_string().contains("bare repository"), "{error}");
}

#[test]
fn a_submodule_is_its_own_main_worktree() {
    let library = Fixture::committed();
    let fixture = Fixture::committed();
    fixture.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        library.path.to_str().unwrap(),
        "vendor",
    ]);
    let submodule = fixture.path.join("vendor");
    configure(&submodule);
    let linked = fixture.base.join("vendor-linked");
    git(
        &submodule,
        &["worktree", "add", "--quiet", linked.to_str().unwrap()],
    );

    for path in [&submodule, &linked] {
        let repo = Repo::discover(path).unwrap();
        assert_eq!(repo.main_worktree_root().unwrap(), submodule);
    }
}

#[test]
fn unborn_head_has_a_branch_but_no_commit() {
    let repo = Fixture::empty();
    assert_eq!(repo.repo().head().unwrap(), None);
    assert_eq!(
        repo.repo().current_branch().unwrap().as_deref(),
        Some("main")
    );
}

#[test]
fn detached_head_has_a_commit_but_no_branch() {
    let fixture = Fixture::committed();
    let head = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["checkout", "--quiet", "--detach"]);
    assert_eq!(fixture.repo().head().unwrap(), Some(head));
    assert_eq!(fixture.repo().current_branch().unwrap(), None);
}

#[test]
fn branch_names_keep_their_slashes() {
    let fixture = Fixture::committed();
    fixture.git(&["checkout", "--quiet", "-b", "v1/m2-git"]);
    // A tag of the same name must not change the answer.
    fixture.git(&["tag", "v1/m2-git"]);
    assert_eq!(
        fixture.repo().current_branch().unwrap().as_deref(),
        Some("v1/m2-git")
    );
}

#[test]
fn remote_url_prefers_origin_then_the_first_remote() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    assert_eq!(repo.remote_url(None).unwrap(), None);

    fixture.git(&[
        "remote",
        "add",
        "upstream",
        "https://example.invalid/up.git",
    ]);
    assert_eq!(
        repo.remote_url(None).unwrap().as_deref(),
        Some("https://example.invalid/up.git")
    );

    fixture.git(&["remote", "add", "origin", "git@example.invalid:me/fork.git"]);
    assert_eq!(
        repo.remote_url(None).unwrap().as_deref(),
        Some("git@example.invalid:me/fork.git")
    );
    assert_eq!(
        repo.remote_url(Some("upstream")).unwrap().as_deref(),
        Some("https://example.invalid/up.git")
    );
    assert_eq!(repo.remote_url(Some("absent")).unwrap(), None);
}

#[test]
fn a_removed_git_directory_is_reported() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    fs::remove_dir_all(fixture.path.join(".git")).unwrap();
    assert!(matches!(repo.status(), Err(GitError::CommandFailed { .. })));
}

#[test]
fn user_identity_needs_both_a_name_and_an_email() {
    let fixture = Fixture::empty();
    let repo = fixture.repo();
    assert_eq!(
        repo.user_identity().unwrap(),
        Some(Identity {
            name: "Test".to_owned(),
            email: "test@example.invalid".to_owned(),
        })
    );
    // A local empty value overrides whatever the developer has configured globally.
    fixture.git(&["config", "user.email", ""]);
    assert_eq!(repo.user_identity().unwrap(), None);
}
