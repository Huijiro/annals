//! `mcp-docs setup` end to end, in temporary repositories.
#![cfg(unix)]

mod world;

use world::{WORD, World};

const SKILL: &str = ".agents/skills/mcp-docs/SKILL.md";
const CLAUDE_SKILL: &str = ".claude/skills/mcp-docs/SKILL.md";
const LINE: &str = "<!-- mcp-docs:start -->\nThis project keeps agent memory in mcp-docs; call \
                    `brief` at session start.\n<!-- mcp-docs:end -->\n";

#[test]
fn a_first_run_sets_everything_up_and_a_second_changes_nothing() {
    let world = World::bare();
    let commits = world.git(&["rev-list", "--count", "HEAD"]).stdout();
    let first = world.setup(&["--yes"]).stdout();
    assert_eq!(world.read(".mcp-docs.toml"), "project = \"repo\"\n");
    assert!(world.read(SKILL).starts_with("---\nname: mcp-docs\n"));
    assert!(
        world
            .read(SKILL)
            .contains("\n<!-- mcp-docs skill v1, sha256:")
    );
    assert_eq!(world.read("AGENTS.md"), LINE);
    let registered: serde_json::Value = serde_json::from_str(&world.read(".mcp.json")).unwrap();
    assert_eq!(registered["mcpServers"]["mcp-docs"]["args"][0], "serve");
    // Registering means Claude Code is used, and it reads only its own folder.
    assert_eq!(world.read(CLAUDE_SKILL), world.read(SKILL));
    assert!(world.executable(".git/hooks/pre-push"));
    assert!(!world.exists(".git/hooks/post-commit"), "opt-in");
    // Setup looks at the Store but never makes one.
    assert!(!world.exists(".mcp-docs"));
    assert_eq!(
        world.git(&["rev-list", "--count", "HEAD"]).stdout(),
        commits
    );
    assert!(
        first.contains("git add -- .mcp-docs.toml .agents/skills/mcp-docs/SKILL.md"),
        "{first}"
    );
    assert!(first.contains("git commit -m"), "{first}");
    assert!(!first.contains("git add -- .git"), "{first}");

    let before = world.snapshot();
    for args in [&["--yes"][..], &[], &["--check"], &["--check", "--yes"]] {
        let again = world.setup(args).stdout();
        assert!(!again.contains("Suggested commit"), "{again}");
        assert_eq!(world.snapshot(), before, "{args:?}");
    }
}

#[test]
fn without_a_terminal_or_flags_nothing_optional_is_installed() {
    let world = World::bare();
    let said = world.setup(&[]).stdout();
    assert!(world.exists(".mcp-docs.toml") && world.exists(SKILL) && world.exists("AGENTS.md"));
    assert!(!world.exists(".mcp.json"));
    assert!(!world.exists(CLAUDE_SKILL));
    assert!(!world.exists(".git/hooks/pre-push"));
    assert!(said.contains("pass --yes"), "{said}");
    assert!(said.contains("--hooks pre-push"), "{said}");
    // What was not asked for is not out of date.
    world.setup(&["--check"]);
    assert_eq!(world.run(&["setup", "--check", "--yes"]).code(), Some(1));

    world.setup(&["--hooks", "post-commit,pre-push", "--no-mcp"]);
    assert!(world.exists(".git/hooks/pre-push") && world.exists(".git/hooks/post-commit"));
    assert!(!world.exists(".mcp.json"));

    let other = World::bare();
    other.setup(&["--yes", "--no-hooks", "--no-mcp"]);
    assert!(!other.exists(".git/hooks/pre-push") && !other.exists(".mcp.json"));
}

#[test]
fn check_reports_and_writes_nothing() {
    let world = World::bare();
    let before = world.snapshot();
    let found = world.run(&["setup", "--check", "--yes"]);
    assert_eq!(found.code(), Some(1), "{}", found.stderr());
    let said = found.stdout();
    for expected in [
        "create .mcp-docs.toml",
        "create .agents/skills/mcp-docs/SKILL.md",
        "create AGENTS.md",
        "register the MCP server",
        "install the pre-push hook",
    ] {
        assert!(said.contains(expected), "{expected}: {said}");
    }
    assert!(found.stderr().contains("out of date"), "{}", found.stderr());
    assert_eq!(world.snapshot(), before);
    assert!(!world.exists(".mcp-docs"));
}

#[test]
fn the_skill_goes_into_every_agent_folder() {
    let world = World::bare();
    world.write(".claude/skills/other/SKILL.md", "x\n");
    world.write(".cursor/rules/mine.mdc", "x\n");
    world.setup(&["--no-mcp"]);
    assert!(world.exists(CLAUDE_SKILL));
    assert!(!world.exists(SKILL), "only the folders there are");
    let rule = world.read(".cursor/rules/mcp-docs.mdc");
    assert!(rule.starts_with("---\ndescription: "), "{rule}");
    assert!(
        rule.contains("alwaysApply: false\n---\n<!-- mcp-docs skill v1"),
        "{rule}"
    );

    // `.claude/skills` that is a link to `.agents/skills` is one folder.
    let linked = World::bare();
    linked.write(".agents/skills/other/SKILL.md", "x\n");
    std::fs::create_dir_all(linked.repo().join(".claude")).unwrap();
    std::os::unix::fs::symlink("../.agents/skills", linked.repo().join(".claude/skills")).unwrap();
    let said = linked.setup(&["--no-mcp"]).stdout();
    assert_eq!(said.matches("SKILL.md").count(), 2, "{said}");
    linked.setup(&["--check", "--no-mcp"]);
}

#[test]
fn an_untouched_skill_is_replaced_and_an_edited_one_is_kept() {
    let world = World::bare();
    world.setup(&[]);
    let current = world.read(SKILL);
    // An older install, as it was written: its header's hash matches its content.
    let old = mcp_docs_core::skill::stamp("---\nname: mcp-docs\n---\nold words\n", 0);
    world.write(SKILL, &old);
    let outdated = world.run(&["setup", "--check"]);
    assert_eq!(outdated.code(), Some(1));
    assert!(
        outdated.stdout().contains("update .agents"),
        "{}",
        outdated.stdout()
    );
    let brief = world.run(&["brief"]).json();
    let text = brief["brief"].as_str().unwrap();
    assert!(
        text.contains("Skill v0 at .agents/skills/mcp-docs/SKILL.md is older than v1"),
        "{text}"
    );
    world.setup(&[]);
    assert_eq!(world.read(SKILL), current);
    assert!(!world.exists(".agents/skills/mcp-docs/SKILL.md.new"));
    let brief = world.run(&["brief"]).json();
    assert!(!brief["brief"].as_str().unwrap().contains("older than"));

    // Edited, with nothing newer to offer.
    let mine = format!("{current}\n{WORD}\n");
    world.write(SKILL, &mine);
    world.setup(&["--check"]);
    world.setup(&[]);
    assert_eq!(world.read(SKILL), mine);
    assert!(!world.exists(".agents/skills/mcp-docs/SKILL.md.new"));

    // Edited and behind.
    let mine = format!("{old}\n{WORD}\n");
    world.write(SKILL, &mine);
    let said = world.setup(&[]).stdout();
    assert_eq!(world.read(SKILL), mine);
    assert_eq!(world.read(".agents/skills/mcp-docs/SKILL.md.new"), current);
    assert!(said.contains("SKILL.md.new"), "{said}");
    assert!(
        !said.contains("git add"),
        "a .new file is not for committing: {said}"
    );
    let before = world.snapshot();
    let again = world.setup(&[]).stdout();
    assert!(
        again.contains("Nothing to change.") && again.contains("Merge it"),
        "{again}"
    );
    assert_eq!(world.snapshot(), before);
    assert_eq!(
        world.run(&["setup", "--check"]).code(),
        Some(1),
        "still behind"
    );

    // A newer skill, from a teammate's newer binary, is not taken back.
    let newer = mcp_docs_core::skill::stamp("---\nname: mcp-docs\n---\nnewer\n", 99);
    world.write(SKILL, &newer);
    world.setup(&[]);
    assert_eq!(world.read(SKILL), newer);
}

#[test]
fn the_instruction_line_lives_between_its_markers() {
    let world = World::bare();
    world.write("CLAUDE.md", "# Claude\n");
    world.setup(&["--no-mcp"]);
    assert_eq!(world.read("CLAUDE.md"), format!("# Claude\n\n{LINE}"));
    assert!(!world.exists("AGENTS.md"));
    assert!(world.exists(CLAUDE_SKILL), "CLAUDE.md means Claude Code");

    let both = World::bare();
    both.write("AGENTS.md", "# Agents\n");
    both.write("CLAUDE.md", "Read @AGENTS.md\n");
    both.setup(&[]);
    assert_eq!(both.read("AGENTS.md"), format!("# Agents\n\n{LINE}"));
    assert_eq!(both.read("CLAUDE.md"), "Read @AGENTS.md\n");

    // Claude Code does not read an AGENTS.md that CLAUDE.md does not pull in.
    let apart = World::bare();
    apart.write("AGENTS.md", "# Agents\n");
    apart.write("CLAUDE.md", "# Claude\n");
    apart.setup(&[]);
    assert!(apart.read("AGENTS.md").ends_with(LINE));
    assert!(apart.read("CLAUDE.md").ends_with(LINE));

    let edited = World::bare();
    edited.write(
        "AGENTS.md",
        "before\n<!-- mcp-docs:start -->\nold\n<!-- mcp-docs:end -->\nafter\n",
    );
    edited.setup(&[]);
    assert_eq!(edited.read("AGENTS.md"), format!("before\n{LINE}after\n"));

    let broken = World::bare();
    broken.write("AGENTS.md", "<!-- mcp-docs:start -->\n");
    let refused = broken.run(&["setup"]);
    assert_eq!(refused.code(), Some(1));
    assert!(
        refused.stderr().contains("do not pair up"),
        "{}",
        refused.stderr()
    );
    assert!(!broken.exists(".mcp-docs.toml"), "nothing is half done");
}

#[test]
fn registration_keeps_the_servers_already_there() {
    let world = World::bare();
    world.write(
        ".mcp.json",
        "{\"mcpServers\": {\"zeta\": {\"command\": \"z\"}, \"alpha\": {\"command\": \"a\"}}, \
         \"other\": 1}",
    );
    world.setup(&["--yes", "--no-hooks"]);
    let text = world.read(".mcp.json");
    let file: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(file["mcpServers"]["zeta"]["command"], "z");
    assert_eq!(file["mcpServers"]["alpha"]["command"], "a");
    assert_eq!(file["mcpServers"]["mcp-docs"]["command"], "mcp-docs");
    assert_eq!(file["other"], 1);
    assert!(
        text.find("zeta").unwrap() < text.find("alpha").unwrap(),
        "{text}"
    );
    let before = world.snapshot();
    world.setup(&["--yes", "--no-hooks"]);
    assert_eq!(world.snapshot(), before);

    let broken = World::bare();
    broken.write(".mcp.json", "not json");
    let refused = broken.run(&["setup", "--yes"]);
    assert_eq!(refused.code(), Some(1));
    assert!(
        refused.stderr().contains("--no-mcp"),
        "{}",
        refused.stderr()
    );
    assert!(!broken.exists(".mcp-docs.toml"));
    broken.setup(&["--yes", "--no-mcp"]);
    assert_eq!(broken.read(".mcp.json"), "not json");
}

#[test]
fn claude_registers_the_server_when_it_is_installed() {
    let world = World::bare();
    world.fake(
        "claude",
        "echo \"$*\" > ../claude-args\n\
         echo '{\"mcpServers\":{\"mcp-docs\":{\"command\":\"mcp-docs\"}}}' > .mcp.json",
    );
    world.setup(&["--yes", "--no-hooks"]);
    assert_eq!(
        std::fs::read_to_string(world.path("claude-args")).unwrap(),
        "mcp add --scope project mcp-docs -- mcp-docs serve\n"
    );

    let failing = World::bare();
    failing.fake("claude", "echo nope >&2; exit 1");
    let said = failing.setup(&["--yes", "--no-hooks"]).stdout();
    assert!(said.contains("written directly: nope"), "{said}");
    assert!(failing.read(".mcp.json").contains("\"serve\""));
}

#[test]
fn an_ignored_file_is_left_out_of_the_suggested_commit() {
    let world = World::bare();
    world.write(".gitignore", ".mcp.json\n");
    let said = world.setup(&["--yes", "--no-hooks"]).stdout();
    assert!(said.contains("git ignores .mcp.json"), "{said}");
    let command = said.lines().find(|line| line.contains("git add")).unwrap();
    assert!(!command.contains(".mcp.json"), "{command}");
}

#[test]
fn the_project_id_is_the_repositorys_name_or_what_it_already_uses() {
    let named = World::bare();
    named.git(&[
        "remote",
        "add",
        "origin",
        "git@example.invalid:Owner/The_Name.git",
    ]);
    named.setup(&[]);
    assert_eq!(named.read(".mcp-docs.toml"), "project = \"the-name\"\n");

    // Memory written before setup, under the id the remote implies, is not orphaned.
    let used = World::bare();
    used.git(&[
        "remote",
        "add",
        "origin",
        "git@example.invalid:owner/thing.git",
    ]);
    used.pipe(&["journal", "before setup"], "").ok();
    used.setup(&[]);
    assert_eq!(
        used.read(".mcp-docs.toml"),
        "project = \"example.invalid/owner/thing\"\n"
    );
    let found = used.run(&["search", "before"]).json();
    assert_eq!(found["results"].as_array().unwrap().len(), 1, "{found}");

    let chosen = World::bare();
    chosen.setup(&["--project", "mine"]);
    assert_eq!(chosen.read(".mcp-docs.toml"), "project = \"mine\"\n");
    let renamed = chosen.run(&["setup", "--project", "other"]);
    assert_eq!(renamed.code(), Some(1));
    assert!(
        renamed.stderr().contains("already names"),
        "{}",
        renamed.stderr()
    );
}

#[test]
fn an_id_another_repository_holds_in_a_shared_store_is_refused() {
    let first = World::bare();
    let store = first.path("shared");
    let config = format!(
        "default_store = \"shared\"\n[stores.shared]\nurl = \"file://{}\"\n",
        store.display()
    );
    first.user_config(&config);
    first.git(&["remote", "add", "origin", "git@example.invalid:one/app.git"]);
    first.setup(&[]);
    assert!(!store.exists(), "setup creates no Store");
    first.pipe(&["journal", "hello"], "").ok();

    let second = World::bare();
    second.user_config(&config);
    second.git(&["remote", "add", "origin", "git@example.invalid:two/app.git"]);
    let refused = second.run(&["setup"]);
    assert_eq!(refused.code(), Some(1), "{}", refused.stdout());
    assert!(
        refused.stderr().contains("already taken"),
        "{}",
        refused.stderr()
    );
    assert!(!second.exists(".mcp-docs.toml") && !second.exists("AGENTS.md"));
    second.setup(&["--project", "app-two"]);

    // The same repository, cloned again before its Project Config was committed.
    let clone = World::bare();
    clone.user_config(&config);
    clone.git(&["remote", "add", "origin", "git@example.invalid:one/app.git"]);
    clone.setup(&["--project", "app"]);
}
