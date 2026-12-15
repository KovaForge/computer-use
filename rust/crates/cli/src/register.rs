//! `hypr-computer register CLIENT...`: points each client's `hypr-computer`
//! server at this install's shim, editing the client's own config file. The
//! installer runs it; claude is registered through its own CLI instead.
//!
//! Everything else in the file stays: other servers, other keys, their order,
//! and the entry's own settings (`env`, `timeout`). A file already right is
//! not written. One that can't be read safely (JSON with comments) is left
//! alone, with the manual snippet's place named.
//!
//! With `--registered`, only a client that already has a `hypr-computer`
//! server is changed: an update points v0.8's registrations, and any stale
//! one, at the shim without registering clients the user didn't choose.
//!
//! With `--remove`, each client's `hypr-computer` server is taken out and
//! nothing else changes: the uninstall runs it.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Map, Value, json};

const NAME: &str = "hypr-computer";
const MANUAL: &str = "add the snippet from docs/clients.md \
                      (https://github.com/malik-na/hypr-computer/blob/main/docs/clients.md) by hand";

pub const USAGE: &str = "  register [--registered|--remove] CLIENT...
                   start this install's shim as the hypr-computer server of these
                   clients: codex, opencode, gemini, antigravity, cursor (with
                   --registered, only of those that have one; with --remove,
                   take it out)";

/// The clients whose files this edits.
#[derive(Clone, Copy)]
enum Client {
    Codex,
    Opencode,
    Gemini,
    Antigravity,
    Cursor,
}

/// What `register` does to each client's `hypr-computer` server.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Register,
    /// Only a server that is there already.
    Repoint,
    Remove,
}

pub fn run(args: &[String]) -> Option<ExitCode> {
    let (mode, args) = match args {
        [flag, rest @ ..] if flag == "--registered" => (Mode::Repoint, rest),
        [flag, rest @ ..] if flag == "--remove" => (Mode::Remove, rest),
        _ => (Mode::Register, args),
    };
    let clients = args
        .iter()
        .map(|a| match a.as_str() {
            "codex" => Some(Client::Codex),
            "opencode" => Some(Client::Opencode),
            "gemini" => Some(Client::Gemini),
            "antigravity" => Some(Client::Antigravity),
            "cursor" => Some(Client::Cursor),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .filter(|c| !c.is_empty())?;
    let shim = match shim() {
        Ok(shim) => shim,
        Err(why) => {
            eprintln!("hypr-computer: {why}");
            return Some(ExitCode::FAILURE);
        }
    };
    let mut failed = false;
    for client in clients {
        let done = match mode {
            Mode::Remove => unregister(client),
            _ => register(client, &shim, mode == Mode::Repoint),
        };
        match done {
            Ok(Some(said)) => println!("{said}"),
            Ok(None) => {}
            Err(why) => {
                eprintln!("{why}");
                failed = true;
            }
        }
    }
    Some(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// The shim next to this program, named through `~/.local/lib/hypr-computer`
/// when that is where it is, as the user knows it.
fn shim() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find my own program: {e}"))?;
    let dir = exe.parent().unwrap_or(Path::new("/")).to_path_buf();
    let named = home()
        .map(|h| h.join(".local/lib/hypr-computer"))
        .filter(|lib| fs::canonicalize(lib).is_ok_and(|l| l == dir))
        .unwrap_or(dir);
    named
        .join("hypr-computer-shim")
        .into_os_string()
        .into_string()
        .map_err(|p| format!("the shim's path isn't text: {}", Path::new(&p).display()))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

fn env_dir(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| Some(home()?.join(default)))
}

/// The config file of `client`.
fn config_file(client: Client) -> Result<PathBuf, String> {
    let nowhere = || "HOME isn't set to an absolute path".to_owned();
    Ok(match client {
        Client::Codex => env_dir("CODEX_HOME", ".codex")
            .ok_or_else(nowhere)?
            .join("config.toml"),
        Client::Opencode => env_dir("XDG_CONFIG_HOME", ".config")
            .ok_or_else(nowhere)?
            .join("opencode/opencode.json"),
        Client::Gemini => home().ok_or_else(nowhere)?.join(".gemini/settings.json"),
        Client::Antigravity => home()
            .ok_or_else(nowhere)?
            .join(".gemini/config/mcp_config.json"),
        Client::Cursor => home().ok_or_else(nowhere)?.join(".cursor/mcp.json"),
    })
}

/// Registers the shim with `client`; `None` when `only_registered` and it
/// has no `hypr-computer` server.
fn register(client: Client, shim: &str, only_registered: bool) -> Result<Option<String>, String> {
    let file = config_file(client)?;
    if only_registered && !has_server(client, &read(&file)?) {
        return Ok(None);
    }
    edit(client, &file, shim).map(Some)
}

/// Takes `client`'s `hypr-computer` server out of its file; `None` when it
/// has none. Every other server and key stays.
fn unregister(client: Client) -> Result<Option<String>, String> {
    let file = config_file(client)?;
    let text = read(&file)?;
    if !has_server(client, &text) {
        return Ok(None);
    }
    let removed = format!("removed {NAME}");
    let out = match client {
        Client::Codex => save(
            &file,
            Some(
                codex_without(&text)
                    .map_err(|why| format!("{}: {why}, so it was left alone", file.display()))?,
            ),
            &removed,
        ),
        Client::Opencode => json_file(
            &file,
            |doc| {
                if let Some(mcp) = doc.get_mut("mcp").and_then(Value::as_object_mut) {
                    mcp.remove(NAME);
                    if let Some(servers) = mcp.get_mut("servers").and_then(Value::as_object_mut) {
                        servers.remove(NAME);
                    }
                }
                Ok(())
            },
            &removed,
        ),
        Client::Gemini | Client::Antigravity | Client::Cursor => json_file(
            &file,
            |doc| {
                if let Some(servers) = doc.get_mut("mcpServers").and_then(Value::as_object_mut) {
                    servers.remove(NAME);
                }
                Ok(())
            },
            &removed,
        ),
    };
    // A file it can't read safely is named and left alone; no snippet to add.
    out.map(Some)
        .map_err(|why| why.replace(&format!("; {MANUAL}"), ""))
}

/// Whether the config `text` of `client` may have a `hypr-computer` server:
/// it has one, or it can't be read to tell (then editing it says why).
fn has_server(client: Client, text: &str) -> bool {
    if !text.contains(NAME) {
        return false;
    }
    let paths: &[&[&str]] = match client {
        Client::Codex => {
            return text.parse::<toml::Table>().map_or(true, |doc| {
                doc.get("mcp_servers").and_then(|s| s.get(NAME)).is_some()
            });
        }
        Client::Opencode => &[&["mcp", NAME], &["mcp", "servers", NAME]],
        Client::Gemini | Client::Antigravity | Client::Cursor => &[&["mcpServers", NAME]],
    };
    serde_json::from_str::<Value>(text).map_or(true, |doc| {
        paths
            .iter()
            .any(|path| path.iter().try_fold(&doc, |v, key| v.get(key)).is_some())
    })
}

fn edit(client: Client, file: &Path, shim: &str) -> Result<String, String> {
    match client {
        Client::Codex => {
            let text = read(file)?;
            save(
                file,
                codex(&text, shim).map_err(|why| format!("{}: {why}; {MANUAL}", file.display()))?,
                &format!("registered {NAME}"),
            )
        }
        Client::Opencode => {
            let dir = file.parent().unwrap_or(Path::new("/"));
            if dir.join("opencode.jsonc").exists() && !file.exists() {
                return Err(format!(
                    "{} may hold comments, so it was left alone; {MANUAL}",
                    dir.join("opencode.jsonc").display()
                ));
            }
            json_file(
                file,
                |doc| {
                    doc.entry("$schema")
                        .or_insert_with(|| json!("https://opencode.ai/config.json"));
                    let mcp = object(doc.entry("mcp").or_insert_with(|| json!({})))?;
                    // opencode reads mcp.servers.<name>; a server its older
                    // releases read at mcp.<name> is changed where it is.
                    let entry = if mcp.contains_key(NAME) {
                        mcp.entry(NAME).or_insert_with(|| json!({}))
                    } else {
                        object(mcp.entry("servers").or_insert_with(|| json!({})))?
                            .entry(NAME)
                            .or_insert_with(|| json!({}))
                    };
                    let entry = object(entry)?;
                    entry.insert("type".to_owned(), json!("local"));
                    entry.insert("command".to_owned(), json!([shim]));
                    entry.remove("args");
                    Ok(())
                },
                &format!("registered {NAME}"),
            )
        }
        Client::Gemini | Client::Antigravity => json_file(
            file,
            |doc| server(doc, shim, None),
            &format!("registered {NAME}"),
        ),
        Client::Cursor => json_file(
            file,
            |doc| server(doc, shim, Some("stdio")),
            &format!("registered {NAME}"),
        ),
    }
}

/// The `mcpServers.hypr-computer` entry of gemini's or cursor's file.
fn server(doc: &mut Map<String, Value>, shim: &str, kind: Option<&str>) -> Result<(), String> {
    let servers = object(doc.entry("mcpServers").or_insert_with(|| json!({})))?;
    let entry = object(servers.entry(NAME).or_insert_with(|| json!({})))?;
    if let Some(kind) = kind {
        entry.insert("type".to_owned(), json!(kind));
    }
    entry.insert("command".to_owned(), json!(shim));
    entry.remove("args");
    Ok(())
}

fn object(value: &mut Value) -> Result<&mut Map<String, Value>, String> {
    value
        .as_object_mut()
        .ok_or_else(|| "it isn't laid out as expected (an object is something else)".to_owned())
}

fn read(file: &Path) -> Result<String, String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("can't read {}: {e}", file.display())),
    }
}

/// Edits a JSON config file with `edit`, saying `done` when it wrote it.
fn json_file(
    file: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
    done: &str,
) -> Result<String, String> {
    let text = read(file)?;
    let mut doc = if text.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(doc)) => doc,
            Ok(_) => {
                return Err(format!(
                    "{} isn't a JSON object, so it was left alone; {MANUAL}",
                    file.display()
                ));
            }
            Err(_) => {
                return Err(format!(
                    "{} isn't plain JSON (comments?), so it was left alone; {MANUAL}",
                    file.display()
                ));
            }
        }
    };
    let before = doc.clone();
    edit(&mut doc)
        .map_err(|why| format!("{}: {why}, so it was left alone; {MANUAL}", file.display()))?;
    if doc == before {
        return save(file, None, done);
    }
    let mut out =
        serde_json::to_string_pretty(&doc).map_err(|e| format!("can't write JSON: {e}"))?;
    out.push('\n');
    save(file, Some(out), done)
}

/// Codex's `config.toml` with `[mcp_servers.hypr-computer]` starting `shim`,
/// edited as text so its comments and layout stay; `None` if already so.
fn codex(text: &str, shim: &str) -> Result<Option<String>, String> {
    let doc: toml::Table = text
        .parse()
        .map_err(|e| format!("isn't valid TOML ({e})"))?;
    if points_at(&doc, shim) {
        return Ok(None);
    }
    let headers = [
        format!("[mcp_servers.{NAME}]"),
        format!("[mcp_servers.\"{NAME}\"]"),
    ];
    let command = format!("command = {}", toml::Value::String(shim.to_owned()));
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    match lines
        .iter()
        .position(|l| headers.iter().any(|h| l.trim() == h))
    {
        Some(header) => {
            let end = lines
                .iter()
                .skip(header + 1)
                .position(|l| l.trim_start().starts_with('['))
                .map_or(lines.len(), |n| header + 1 + n);
            let mut body = Vec::new();
            let mut in_args = false;
            for line in lines.drain(header + 1..end) {
                let key = line.split('=').next().unwrap_or("").trim();
                if in_args {
                    in_args = !line.contains(']');
                } else if key == "args" {
                    in_args = line.contains('[') && !line.contains(']');
                } else if key != "command" {
                    body.push(line);
                }
            }
            body.insert(0, command);
            let at = header + 1;
            lines.splice(at..at, body);
        }
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(headers[0].clone());
            lines.push(command);
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    // The edit must leave valid TOML, the entry right, and the rest as it was.
    let after: toml::Table = out
        .parse()
        .map_err(|_| "its layout is one this can't edit".to_owned())?;
    if !points_at(&after, shim) || without_entry(&doc) != without_entry(&after) {
        return Err("its layout is one this can't edit".to_owned());
    }
    Ok(Some(out))
}

/// Codex's `config.toml` without `[mcp_servers.hypr-computer]` (and its
/// subtables), edited as text so the rest keeps its comments and layout.
fn codex_without(text: &str) -> Result<String, String> {
    let doc: toml::Table = text
        .parse()
        .map_err(|e| format!("isn't valid TOML ({e})"))?;
    let ours = |line: &str| {
        let line = line.trim();
        [
            format!("mcp_servers.{NAME}"),
            format!("mcp_servers.\"{NAME}\""),
        ]
        .iter()
        .any(|key| line == format!("[{key}]") || line.starts_with(&format!("[{key}.")))
    };
    let mut lines = Vec::new();
    let mut skipping = false;
    for line in text.lines() {
        if line.trim_start().starts_with('[') {
            skipping = ours(line);
        }
        if !skipping {
            lines.push(line);
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    // The edit must leave valid TOML with only the entry gone.
    let unmade = |mut doc: toml::Table| {
        if let Some(servers) = doc
            .get_mut("mcp_servers")
            .and_then(toml::Value::as_table_mut)
        {
            servers.remove(NAME);
            if servers.is_empty() {
                doc.remove("mcp_servers");
            }
        }
        doc
    };
    let after: toml::Table = out
        .parse()
        .map_err(|_| "its layout is one this can't edit".to_owned())?;
    if unmade(after.clone()) != unmade(doc)
        || after.get("mcp_servers").and_then(|s| s.get(NAME)).is_some()
    {
        return Err("its layout is one this can't edit".to_owned());
    }
    Ok(out)
}

/// Whether codex's `hypr-computer` starts `shim` with no arguments.
fn points_at(doc: &toml::Table, shim: &str) -> bool {
    let entry = doc.get("mcp_servers").and_then(|s| s.get(NAME));
    entry.is_some_and(|e| {
        e.get("command").and_then(toml::Value::as_str) == Some(shim)
            && e.get("args")
                .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty))
    })
}

/// The document with the entry's `command` and `args` left out.
fn without_entry(doc: &toml::Table) -> toml::Table {
    let mut doc = doc.clone();
    if let Some(servers) = doc
        .get_mut("mcp_servers")
        .and_then(toml::Value::as_table_mut)
        && let Some(entry) = servers.get_mut(NAME).and_then(toml::Value::as_table_mut)
    {
        entry.remove("command");
        entry.remove("args");
        if entry.is_empty() {
            servers.remove(NAME);
        }
    }
    if doc
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .is_some_and(toml::Table::is_empty)
    {
        doc.remove("mcp_servers");
    }
    doc
}

/// Writes `text` to `file` (a link's target), keeping its mode, through a temp
/// file and a rename. Says `done` when it wrote it.
fn save(file: &Path, text: Option<String>, done: &str) -> Result<String, String> {
    let Some(text) = text else {
        return Ok(format!("{}: already registered", file.display()));
    };
    let target = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let dir = target.parent().unwrap_or(Path::new("/"));
    let failed = |e: std::io::Error| format!("can't write {}: {e}", target.display());
    fs::create_dir_all(dir).map_err(failed)?;
    let mode = fs::metadata(&target).map_or(0o644, |m| m.permissions().mode() & 0o7777);
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = dir.join(format!(".{name}.hypr-computer.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .and_then(|mut f| {
            f.set_permissions(fs::Permissions::from_mode(mode))?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, &target));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(failed(e));
    }
    Ok(format!("{}: {done}", file.display()))
}
