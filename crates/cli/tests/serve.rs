//! `annals serve` end to end: the built binary, speaking newline-delimited JSON-RPC over
//! stdio in a temporary repository.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(30);
const BODY: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE in [auth](repo:src/auth.rs).";
const READ_TOOLS: [&str; 4] = ["search", "read", "history", "brief"];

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

    /// Keeps the developer's own configuration out of a command.
    fn isolated(&self, mut command: Command) -> Command {
        command
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", self.root.path());
        command
    }

    fn serve(&self, cwd: &Path, args: &[&str], roots: Option<Vec<PathBuf>>) -> Client {
        let mut child = self
            .isolated(Command::new(env!("CARGO_BIN_EXE_annals")))
            .current_dir(cwd)
            .arg("serve")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in stdout.lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let log = thread::spawn(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text).unwrap();
            text
        });
        let mut client = Client {
            input: child.stdin.take(),
            child,
            messages,
            log: Some(log),
            roots,
            next: 0,
        };
        client.initialize();
        client
    }
}

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    messages: Receiver<String>,
    log: Option<JoinHandle<String>>,
    /// The workspace folders, if the client offers them.
    roots: Option<Vec<PathBuf>>,
    next: u64,
}

impl Client {
    fn send(&mut self, message: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    /// The response to a request, answering whatever the server asks meanwhile.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.receive();
            if message["id"] == id && message.get("method").is_none() {
                return message;
            }
        }
    }

    /// Sends every request before waiting for any response.
    fn pipeline(&mut self, method: &str, requests: Vec<Value>) -> Vec<Value> {
        let first = self.next + 1;
        for params in &requests {
            self.next += 1;
            self.send(
                &json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}),
            );
        }
        let mut results = Vec::new();
        while results.len() < requests.len() {
            let message = self.receive();
            if message["id"].as_u64().is_some_and(|id| id >= first) {
                results.push(message["result"].clone());
            }
        }
        results
    }

    /// The next message from the server that is not a question, which it answers.
    fn receive(&mut self) -> Value {
        loop {
            let line = self.messages.recv_timeout(PATIENCE).unwrap();
            // Anything but protocol messages on stdout would break a client.
            let message: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(message["jsonrpc"], "2.0", "{line}");
            if message["method"] != "roots/list" {
                return message;
            }
            let roots: Vec<Value> = self
                .roots
                .iter()
                .flatten()
                .map(|root| json!({"uri": format!("file://{}", root.display())}))
                .collect();
            self.send(&json!({"jsonrpc": "2.0", "id": message["id"], "result": {"roots": roots}}));
        }
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.request(method, params);
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    fn initialize(&mut self) {
        let capabilities = match self.roots {
            Some(_) => json!({"roots": {}}),
            None => json!({}),
        };
        let result = self.result(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": capabilities,
                   "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert_eq!(result["serverInfo"]["name"], "annals");
        assert!(result["capabilities"]["tools"].is_object());
        assert!(result["capabilities"]["resources"].is_object());
        assert!(result["instructions"].as_str().unwrap().contains("`brief`"));
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn tools(&mut self) -> Vec<Value> {
        self.result("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.result("tools/call", json!({"name": name, "arguments": arguments}))
    }

    /// The structured content of a call that must succeed.
    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        assert_ne!(result["isError"], true, "{name}: {result}");
        assert!(!text(&result).is_empty(), "{name}");
        let structured = result["structuredContent"].clone();
        assert!(structured["project"].is_string(), "{name}: {structured}");
        assert!(structured["store"]["url"].is_string());
        assert!(structured["warnings"].is_array());
        structured
    }

    /// The message of a call that must fail.
    fn refused(&mut self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], true, "{name}: {result}");
        text(&result)
    }

    /// Closes the connection and returns what the server logged.
    fn close(mut self) -> String {
        drop(self.input.take());
        let status = self.child.wait().unwrap();
        let log = self.log.take().unwrap().join().unwrap();
        assert!(status.success(), "{status}: {log}");
        log
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Only a failed test leaves the server running; it may already have exited.
        if self.input.is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn text(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

fn names(tools: &[Value]) -> Vec<&str> {
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

#[test]
fn a_session_over_stdio() {
    let world = World::new();
    let mut client = world.serve(&world.repo(), &[], None);

    let tools = client.tools();
    assert_eq!(
        names(&tools),
        [
            "search",
            "read",
            "history",
            "brief",
            "create",
            "revise",
            "append_journal",
            "set_adr_status",
            "repin",
            "remove",
            "restore"
        ]
    );
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        let reads = READ_TOOLS.contains(&name);
        assert_eq!(tool["annotations"]["readOnlyHint"], reads, "{name}");
        if !reads {
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
        }
    }

    let created = client.ok(
        "create",
        json!({"kind": "doc", "title": "Auth", "body": BODY}),
    );
    assert_eq!(created["document"], "doc/auth");
    let base = created["current_revision"].clone();

    let read = client.ok("read", json!({"document": "doc/auth"}));
    assert_eq!(read["body"], BODY);
    assert_eq!(read["references"][0]["state"], "fresh");

    let found = client.ok(
        "search",
        json!({"query": "thisisaverylongandveryobvioustestvalue"}),
    );
    assert_eq!(found["results"][0]["document"], "doc/auth");

    client.ok(
        "revise",
        json!({"document": "doc/auth", "base_revision": base, "body": "Second."}),
    );
    let conflict = client.refused(
        "revise",
        json!({"document": "doc/auth", "base_revision": base, "body": "Third."}),
    );
    assert!(
        conflict.contains("doc/auth") && conflict.contains("Read it"),
        "{conflict}"
    );

    let invalid = client.refused("search", json!({"qurey": "x"}));
    assert!(invalid.contains("qurey"), "{invalid}");
    let missing = client.refused("read", json!({"document": "doc/zzz"}));
    assert!(missing.contains("was not found"), "{missing}");
    let unknown = client.request("tools/call", json!({"name": "purge", "arguments": {}}));
    assert!(unknown["error"]["message"].is_string(), "{unknown}");

    // Writes that overlap in one process wait for each other rather than collide.
    let appends = (0..8)
        .map(|n| json!({"name": "append_journal", "arguments": {"body": format!("Step {n}.")}}));
    for result in client.pipeline("tools/call", appends.collect()) {
        assert_ne!(result["isError"], true, "{result}");
    }
    let brief = client.ok("brief", json!({}));
    assert!(brief["brief"].as_str().unwrap().contains("Step "));
    client.ok("history", json!({"document": "doc/auth"}));

    let listed = client.result("resources/list", json!({}));
    let uris: Vec<&str> = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        ["annals://demo/doc/auth", "annals://demo/journal/main"]
    );
    let contents = client.result("resources/read", json!({"uri": uris[0]}));
    assert_eq!(contents["contents"][0]["mimeType"], "text/markdown");
    assert!(
        contents["contents"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("Second.")
    );
    let nothing = client.request("resources/read", json!({"uri": "annals://demo/doc/zzz"}));
    assert!(nothing["error"]["message"].is_string(), "{nothing}");

    let log = client.close();
    assert!(!log.contains("THISISAVERYLONG"), "{log}");
}

#[test]
fn a_read_only_server_offers_and_allows_only_reads() {
    let world = World::new();
    let mut writer = world.serve(&world.repo(), &[], None);
    let created = writer.ok(
        "create",
        json!({"kind": "doc", "title": "Auth", "body": BODY}),
    );
    writer.close();

    let mut client = world.serve(&world.repo(), &["--read-only"], None);
    assert_eq!(names(&client.tools()), READ_TOOLS);
    client.ok("read", json!({"document": "doc/auth"}));
    let refused = client.refused(
        "remove",
        json!({"document": "doc/auth", "base_revision": created["current_revision"],
               "reason": "no"}),
    );
    assert!(refused.contains("read-only"), "{refused}");
    client.close();
}

#[test]
fn a_new_server_says_that_the_store_has_disappeared() {
    let world = World::new();
    let mut client = world.serve(&world.repo(), &[], None);
    client.ok(
        "create",
        json!({"kind": "doc", "title": "Auth", "body": BODY}),
    );
    client.close();
    std::fs::remove_dir_all(world.repo().join(".annals")).unwrap();

    let mut client = world.serve(&world.repo(), &["--read-only"], None);
    let gone = client.refused("brief", json!({}));
    assert!(gone.contains("has disappeared"), "{gone}");
    client.close();

    let mut client = world.serve(&world.repo(), &[], None);
    let brief = client.ok("brief", json!({}));
    assert_eq!(brief["warnings"][0]["code"], "store_disappeared", "{brief}");
    client.close();
}

#[test]
fn the_clients_roots_say_which_repository_is_meant() {
    let world = World::new();
    let mut client = world.serve(&world.outside(), &[], Some(vec![world.repo()]));
    let written = client.ok("append_journal", json!({"body": "From the root."}));
    assert_eq!(written["project"], "demo");
    client.close();

    // Without them there is nothing to go on, and that is an error, not an empty result.
    let mut client = world.serve(&world.outside(), &[], None);
    let lost = client.refused("search", json!({}));
    assert!(lost.contains("repo_path"), "{lost}");
    let named = client.ok("search", json!({"repo_path": world.repo()}));
    assert_eq!(named["results"][0]["document"], "journal/main");
    client.close();
}
