//! #40: v1.0.0 deletes the Python server. The repo has no Python server, the
//! Claude Code plugin starts the Rust shim, and the user-facing docs no
//! longer tell anyone to run `server.py` or `uv run`. (`bench/` and its
//! tests stay: they are tooling.) Interface: tests/install/README.md,
//! "Layer 6".
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

#[test]
fn the_python_server_is_gone() {
    let left: Vec<&str> = [
        "server.py",
        "server.py.lock",
        "atspi_helper.py",
        "wl_input.py",
        "bin/hypr-computer",
    ]
    .into_iter()
    .filter(|f| repo().join(f).exists())
    .collect();
    assert_eq!(left, Vec::<&str>::new(), "v1.0.0 deletes the Python server");
}

fn python_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let path = e.path();
        let rel = path
            .strip_prefix(repo())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if [".git", "bench", "tests", "rust/target", "target"].contains(&rel.as_str()) {
            continue;
        }
        if path.is_dir() {
            python_files(&path, out);
        } else if rel.ends_with(".py") {
            out.push(path);
        }
    }
}

#[test]
fn no_python_is_shipped_outside_the_benchmark() {
    let mut found = Vec::new();
    python_files(&repo(), &mut found);
    assert_eq!(found, Vec::<PathBuf>::new());
}

#[test]
fn the_claude_code_plugin_starts_the_shim() {
    let text = fs::read_to_string(repo().join(".mcp.json")).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let command = doc["mcpServers"]["hypr-computer"]["command"]
        .as_str()
        .unwrap_or_default();
    assert!(
        command.ends_with("/hypr-computer-shim"),
        "the plugin's server must be the installed shim, not {command:?}\n{text}"
    );
    assert!(
        !text.contains("server.py") && !text.contains("\"uv\""),
        "{text}"
    );
}

#[test]
fn the_docs_no_longer_send_anyone_to_the_python_server() {
    for doc in [
        "README.md",
        "AGENTS.md",
        "docs/clients.md",
        "docs/reference.md",
        "docs/how-it-works.md",
    ] {
        let Ok(text) = fs::read_to_string(repo().join(doc)) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            assert!(
                !line.contains("server.py") && !line.contains("uv run"),
                "{doc}:{}: {line}",
                n + 1
            );
        }
    }
}
