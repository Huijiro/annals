//! Pins and Staleness against a real repository.

mod common;

use std::fs;
use std::path::PathBuf;

use annals_core::reference::{Pin, PinTarget, Staleness, pin, repo_references, staleness};
use common::GitRepo;

const BODY: &str = "[auth](repo:src/auth.rs) [nested](repo:src/nested/) <repo:absent.rs> \
                    <repo:src/auth.rs#login>";

fn pins(fixture: &GitRepo) -> Vec<Pin> {
    pin(&fixture.repo(), &repo_references(BODY).unwrap()).unwrap()
}

fn state(fixture: &GitRepo, pin: &Pin) -> Staleness {
    staleness(Some(&fixture.repo()), pin).unwrap()
}

#[test]
fn a_pin_records_what_is_on_disk() {
    let fixture = GitRepo::new();
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let pins = pins(&fixture);
    let [file, dir, absent] = pins.as_slice() else {
        panic!("one Pin per path: {pins:?}");
    };
    assert_eq!(
        *file,
        Pin {
            path: "src/auth.rs".to_owned(),
            target: PinTarget::File,
            hash: Some(fixture.git(&["rev-parse", "HEAD:src/auth.rs"])),
            head: Some(head.clone()),
            dirty: false,
            part: None,
        }
    );
    assert_eq!(dir.target, PinTarget::Dir);
    assert_eq!(
        dir.hash,
        Some(fixture.git(&["rev-parse", "HEAD:src/nested"]))
    );
    assert_eq!((&absent.hash, absent.target), (&None, PinTarget::File));

    fixture.write("src/auth.rs", "edited\n");
    let dirty = self::pins(&fixture).remove(0);
    assert!(dirty.dirty);
    assert_ne!(dirty.hash, file.hash);
    assert_eq!(dirty.head, Some(head));
}

#[test]
fn staleness_follows_content_not_history() {
    let fixture = GitRepo::new();
    let pins = pins(&fixture);
    let (file, dir, absent) = (&pins[0], &pins[1], &pins[2]);
    for pin in [file, dir] {
        assert_eq!(state(&fixture, pin), Staleness::Fresh);
    }
    assert_eq!(state(&fixture, absent), Staleness::Missing);

    // Rewriting history changes nothing.
    fixture.git(&["commit", "--quiet", "--amend", "-m", "reworded"]);
    assert_eq!(state(&fixture, file), Staleness::Fresh);

    let original = fs::read_to_string(fixture.full("src/auth.rs")).unwrap();
    fixture.write("src/auth.rs", "different\n");
    assert_eq!(state(&fixture, file), Staleness::Changed);
    fixture.write("src/auth.rs", &original);
    assert_eq!(state(&fixture, file), Staleness::Fresh);

    fixture.write("src/nested/extra.rs", "// new\n");
    assert_eq!(state(&fixture, dir), Staleness::Changed);

    fixture.write("absent.rs", "now here\n");
    assert_eq!(state(&fixture, absent), Staleness::Changed);

    fs::rename(fixture.full("src/auth.rs"), fixture.full("src/login.rs")).unwrap();
    assert_eq!(
        state(&fixture, file),
        Staleness::Moved {
            to: PathBuf::from("src/login.rs")
        }
    );

    fs::remove_file(fixture.full("src/login.rs")).unwrap();
    assert_eq!(state(&fixture, file), Staleness::Missing);
    fs::remove_dir_all(fixture.full("src/nested")).unwrap();
    assert_eq!(state(&fixture, dir), Staleness::Missing);
}

#[test]
fn what_cannot_be_checked_is_unverifiable() {
    let fixture = GitRepo::new();
    let mut file = pins(&fixture).remove(0);
    assert_eq!(staleness(None, &file).unwrap(), Staleness::Unverifiable);

    // The rename check needs the pinned commit.
    file.head = Some("0123456789012345678901234567890123456789".to_owned());
    assert_eq!(state(&fixture, &file), Staleness::Fresh);
    fs::remove_file(fixture.full("src/auth.rs")).unwrap();
    assert_eq!(state(&fixture, &file), Staleness::Unverifiable);
}

#[test]
fn a_file_replaced_by_a_directory_has_changed() {
    let fixture = GitRepo::new();
    let file = pins(&fixture).remove(0);
    fs::remove_file(fixture.full("src/auth.rs")).unwrap();
    fixture.write("src/auth.rs/mod.rs", "// split\n");
    assert_eq!(state(&fixture, &file), Staleness::Changed);
}

#[test]
fn a_reference_to_part_of_a_file_is_judged_by_that_part() {
    let fixture = GitRepo::new();
    fixture.write("src/auth.rs", "use a;\n\nfn login() {\n    check();\n}\n");
    fixture.write(
        "docs/guide.md",
        "# Guide\n\n## Login\nas it is\n\n## Other\nx\n",
    );
    let body = "[lines](repo:src/auth.rs#L3-5) [section](repo:docs/guide.md#login) \
                [file](repo:src/auth.rs) [name](repo:src/auth.rs#login) \
                [beyond](repo:src/auth.rs#L90)";
    let pins = pin(&fixture.repo(), &repo_references(body).unwrap()).unwrap();
    let labels: Vec<String> = pins.iter().map(Pin::label).collect();
    assert_eq!(
        labels,
        ["src/auth.rs#L3-5", "docs/guide.md#login", "src/auth.rs"],
        "what cannot be narrowed is judged by the whole file"
    );
    let states = || -> Vec<Staleness> { pins.iter().map(|pin| state(&fixture, pin)).collect() };
    assert_eq!(
        states(),
        [Staleness::Fresh, Staleness::Fresh, Staleness::Fresh]
    );

    // Edits elsewhere, which move the lines too.
    fixture.write(
        "src/auth.rs",
        "use a;\nuse b;\n\nfn new() {}\n\nfn login() {\n    check();\n}\n",
    );
    fixture.write(
        "docs/guide.md",
        "# Guide\nnew\n\n## Login\nas it is\n\n## Other\ny\n",
    );
    assert_eq!(
        states(),
        [Staleness::Fresh, Staleness::Fresh, Staleness::Changed]
    );

    fixture.write("src/auth.rs", "fn login() {\n    check_twice();\n}\n");
    fixture.write("docs/guide.md", "# Guide\n\n## Login\nas it is\nand more\n");
    assert_eq!(states(), [const { Staleness::Changed }; 3]);

    fixture.write("docs/guide.md", "# Guide\n");
    assert_eq!(state(&fixture, &pins[1]), Staleness::Changed);
}
