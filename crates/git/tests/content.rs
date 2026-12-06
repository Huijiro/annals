mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::Fixture;
use mcp_docs_git::{GitError, Repo, StatusKind};

fn leftovers(git_dir: &Path) -> Vec<String> {
    fs::read_dir(git_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("mcp-docs"))
        .collect()
}

#[test]
fn hash_object_matches_the_committed_blob() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    let committed = fixture.git(&["rev-parse", "HEAD:src/lib.rs"]);
    assert_eq!(
        repo.hash_object("src/lib.rs").unwrap(),
        Some(committed.clone())
    );
    assert_eq!(
        repo.hash_object("./src/lib.rs").unwrap(),
        Some(committed.clone())
    );

    fixture.write("src/lib.rs", "changed\n");
    assert_ne!(repo.hash_object("src/lib.rs").unwrap(), Some(committed));
}

#[test]
fn hash_object_applies_the_repository_filters() {
    let fixture = Fixture::empty();
    fixture.write(".gitattributes", "*.txt text eol=crlf\n");
    fixture.write("a.txt", "one\r\ntwo\r\n");
    fixture.commit_all("crlf");
    assert_eq!(
        fixture.repo().hash_object("a.txt").unwrap(),
        Some(fixture.git(&["rev-parse", "HEAD:a.txt"]))
    );
}

#[test]
fn there_is_no_hash_without_a_file() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    assert_eq!(repo.hash_object("absent").unwrap(), None);
    assert_eq!(repo.hash_object("README.md/below").unwrap(), None);
    assert_eq!(repo.hash_object("src").unwrap(), None);
    assert_eq!(repo.hash_tree("absent").unwrap(), None);
    assert_eq!(repo.hash_tree("README.md").unwrap(), None);
    fs::create_dir(fixture.path.join("hollow")).unwrap();
    assert_eq!(repo.hash_tree("hollow").unwrap(), None);
}

#[test]
fn paths_cannot_leave_the_repository() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    for path in ["../outside", "src/../../outside", "/etc/hostname"] {
        assert!(matches!(
            repo.hash_object(path),
            Err(GitError::OutsideRepository { .. })
        ));
        assert!(matches!(
            repo.hash_tree(path),
            Err(GitError::OutsideRepository { .. })
        ));
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_hashes_as_git_stores_it() {
    let fixture = Fixture::committed();
    std::os::unix::fs::symlink("README.md", fixture.path.join("link")).unwrap();
    fixture.commit_all("link");
    assert_eq!(
        fixture.repo().hash_object("link").unwrap(),
        Some(fixture.git(&["rev-parse", "HEAD:link"]))
    );
    assert_eq!(leftovers(&fixture.path.join(".git")), [""; 0]);
}

#[test]
fn hash_tree_follows_the_working_tree_and_leaves_the_index_alone() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    let committed = fixture.git(&["rev-parse", "HEAD:src"]);
    let index = fixture.path.join(".git/index");
    let before = fs::read(&index).unwrap();

    assert_eq!(repo.hash_tree("src").unwrap(), Some(committed.clone()));
    assert_eq!(repo.hash_tree("src/").unwrap(), Some(committed.clone()));
    assert_eq!(
        repo.hash_tree("src/nested").unwrap(),
        Some(fixture.git(&["rev-parse", "HEAD:src/nested"]))
    );
    assert_eq!(
        repo.hash_tree(".").unwrap(),
        Some(fixture.git(&["rev-parse", "HEAD^{tree}"]))
    );

    fixture.write("src/new.rs", "untracked\n");
    let with_untracked = repo.hash_tree("src").unwrap().unwrap();
    assert_ne!(with_untracked, committed);

    fixture.write(".gitignore", "*.log\n");
    fixture.write("src/debug.log", "ignored\n");
    assert_eq!(repo.hash_tree("src").unwrap(), Some(with_untracked));

    fs::remove_file(fixture.path.join("src/new.rs")).unwrap();
    assert_eq!(repo.hash_tree("src").unwrap(), Some(committed.clone()));
    fs::remove_file(fixture.path.join("src/nested/mod.rs")).unwrap();
    fs::write(fixture.path.join("src/lib.rs"), "changed\n").unwrap();
    assert_ne!(repo.hash_tree("src").unwrap(), Some(committed));

    assert_eq!(fs::read(&index).unwrap(), before);
    assert_eq!(leftovers(&fixture.path.join(".git")), [""; 0]);
}

#[test]
fn hash_tree_in_a_linked_worktree_and_before_any_commit() {
    let empty = Fixture::empty();
    empty.write("docs/a.md", "a\n");
    let unborn = empty.repo().hash_tree("docs").unwrap();
    empty.commit_all("docs");
    assert_eq!(unborn, Some(empty.git(&["rev-parse", "HEAD:docs"])));

    let fixture = Fixture::committed();
    let linked = fixture.base.join("linked");
    fixture.git(&["worktree", "add", "--quiet", linked.to_str().unwrap()]);
    fs::write(linked.join("src/lib.rs"), "only here\n").unwrap();
    let repo = mcp_docs_git::Repo::discover(&linked).unwrap();
    assert_ne!(
        repo.hash_tree("src").unwrap(),
        fixture.repo().hash_tree("src").unwrap()
    );
}

#[test]
fn hash_tree_keeps_tracked_files_in_ignored_directories() {
    let fixture = Fixture::empty();
    fixture.write(".gitignore", "vendor/\n");
    fixture.write("vendor/kept", "forced\n");
    fixture.git(&["add", "--force", "vendor/kept"]);
    fixture.commit_all("vendor");
    let repo = fixture.repo();
    let committed = fixture.git(&["rev-parse", "HEAD:vendor"]);

    fixture.write("vendor/stray", "ignored\n");
    assert_eq!(repo.hash_tree("vendor").unwrap(), Some(committed.clone()));
    fixture.write("vendor/kept", "edited\n");
    assert_ne!(repo.hash_tree("vendor").unwrap(), Some(committed));
}

#[test]
fn hash_tree_ignores_conflicts_elsewhere() {
    let fixture = Fixture::committed();
    let src = fixture.git(&["rev-parse", "HEAD:src"]);
    fixture.git(&["checkout", "--quiet", "-b", "other"]);
    fixture.write("README.md", "theirs\n");
    fixture.commit_all("theirs");
    fixture.git(&["checkout", "--quiet", "main"]);
    fixture.write("README.md", "ours\n");
    fixture.commit_all("ours");
    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(&fixture.path)
        .args(["merge", "--quiet", "other"])
        .output()
        .unwrap();
    assert!(!merge.status.success());

    let repo = fixture.repo();
    assert_eq!(repo.hash_tree("src").unwrap(), Some(src));
    assert!(
        !repo
            .ls_files_stage()
            .unwrap()
            .contains_key(Path::new("README.md"))
    );
    let status = repo.status().unwrap();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].kind, StatusKind::Modified);
}

#[test]
fn is_dirty_reports_any_difference_from_head() {
    let fixture = Fixture::committed();
    let repo = fixture.repo();
    assert!(!repo.is_dirty("src").unwrap());
    assert!(!repo.is_dirty(".").unwrap());

    fixture.write("src/lib.rs", "changed\n");
    assert!(repo.is_dirty("src/lib.rs").unwrap());
    assert!(repo.is_dirty("src").unwrap());
    assert!(!repo.is_dirty("README.md").unwrap());

    fixture.git(&["add", "src/lib.rs"]);
    assert!(repo.is_dirty("src/lib.rs").unwrap());

    fixture.write("new", "untracked\n");
    assert!(repo.is_dirty("new").unwrap());
}

#[test]
fn glob_characters_in_names_are_literal() {
    let fixture = Fixture::empty();
    fixture.write("app/[id]/page.tsx", "page\n");
    fixture.write("app/i/page.tsx", "other\n");
    fixture.commit_all("routes");
    fixture.write("app/i/page.tsx", "changed\n");
    let repo = fixture.repo();
    assert!(!repo.is_dirty("app/[id]").unwrap());
    assert_eq!(
        repo.hash_tree("app/[id]").unwrap(),
        Some(fixture.git(&["rev-parse", "HEAD:app/[id]"]))
    );
}

#[test]
fn ls_files_stage_maps_paths_to_blobs() {
    let fixture = Fixture::committed();
    fixture.write("dir with space/naïve ünïcode.md", "x\n");
    fixture.commit_all("odd name");
    let files = fixture.repo().ls_files_stage().unwrap();
    assert_eq!(files.len(), 4);
    for path in ["src/lib.rs", "dir with space/naïve ünïcode.md"] {
        assert_eq!(
            files[Path::new(path)],
            fixture.git(&["rev-parse", &format!("HEAD:{path}")])
        );
    }
}

#[test]
fn status_reports_each_kind() {
    let fixture = Fixture::committed();
    fixture.write("old name.md", "a file that moves\nwith two lines\n");
    fixture.write("doomed", "bye\n");
    fixture.commit_all("more");
    let repo = fixture.repo();
    assert_eq!(repo.status().unwrap(), []);

    fixture.git(&["mv", "old name.md", "new nàme ✓.md"]);
    fixture.write("src/lib.rs", "changed\n");
    fs::remove_file(fixture.path.join("doomed")).unwrap();
    fixture.write("staged", "new\n");
    fixture.git(&["add", "staged"]);
    fixture.write("loose dir/ünd file", "untracked\n");

    let mut status = repo.status().unwrap();
    status.sort_by(|a, b| a.path.cmp(&b.path));
    let summary: Vec<_> = status
        .into_iter()
        .map(|entry| (entry.path, entry.kind))
        .collect();
    let entry = |path: &str, kind| (PathBuf::from(path), kind);
    assert_eq!(
        summary,
        [
            entry("doomed", StatusKind::Deleted),
            entry("loose dir/ünd file", StatusKind::Untracked),
            entry(
                "new nàme ✓.md",
                StatusKind::Renamed {
                    from: "old name.md".into()
                }
            ),
            entry("src/lib.rs", StatusKind::Modified),
            entry("staged", StatusKind::Added),
        ]
    );
}

#[test]
fn the_last_commit_of_a_file() {
    let fixture = Fixture::committed();
    let first = fixture.git(&["rev-parse", "HEAD"]);
    fixture.write("README.md", "# Changed\n");
    fixture.git(&["add", "README.md"]);
    fixture.git(&[
        "commit",
        "--quiet",
        "-m",
        "second",
        "--author=Original Writer <writer@example.invalid>",
        "--date=2019-05-06T07:08:09Z",
    ]);
    let repo = fixture.repo();

    let readme = repo.last_commit("README.md").unwrap().unwrap();
    assert_eq!(readme.sha, fixture.git(&["rev-parse", "HEAD"]));
    assert_eq!(readme.author.name, "Original Writer");
    assert_eq!(readme.author.email, "writer@example.invalid");
    assert_eq!(readme.at, 1_557_126_489);
    assert_eq!(repo.last_commit("src/lib.rs").unwrap().unwrap().sha, first);
    assert_eq!(repo.last_commit("nothing.md").unwrap(), None);

    let empty = Fixture::empty();
    empty.write("a.md", "a\n");
    assert_eq!(empty.repo().last_commit("a.md").unwrap(), None);
}

#[test]
fn files_are_listed_unless_ignored() {
    let fixture = Fixture::committed();
    fixture.write(".gitignore", "ignored.md\n");
    fixture.write("src/new file.md", "new\n");
    fixture.write("src/ignored.md", "ignored\n");
    let repo: Repo = fixture.repo();

    let listed = repo.list_files("src").unwrap();
    let expected: Vec<PathBuf> = ["src/lib.rs", "src/nested/mod.rs", "src/new file.md"]
        .map(PathBuf::from)
        .into();
    assert_eq!(listed, expected);
    assert!(
        repo.list_files("")
            .unwrap()
            .contains(&PathBuf::from("README.md"))
    );
}

#[test]
fn deleting_stages_what_git_tracks() {
    let fixture = Fixture::committed();
    fixture.write("README.md", "# Edited\n");
    fixture.write("loose.md", "loose\n");
    let repo = fixture.repo();

    repo.delete_file("README.md").unwrap();
    repo.delete_file("loose.md").unwrap();
    assert!(!fixture.path.join("README.md").exists());
    assert!(!fs::exists(fixture.path.join("loose.md")).unwrap());
    assert_eq!(fixture.git(&["status", "--porcelain"]), "D  README.md");
    assert!(repo.delete_file("loose.md").is_err());
}
