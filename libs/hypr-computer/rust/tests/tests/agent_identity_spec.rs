//! FORK PATCH: #8: the notice names the agent by the folder its shim runs in
//! (`[agent_names]`), never by what the client says, and says what it is
//! testing: the `project` of its first tool call, or else the one git
//! repository an app it launched was pointed at.
#![forbid(unsafe_code)]

#[path = "../spec29/mod.rs"]
mod spec29;
#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use serde_json::{Value, json};
use spec29::{Agent, Notify, Service, World, is_notice};
use support::{Env, Shim};

/// A known agent's notice, with desktop input off, as it is by default.
const BODY: &str = "OpenBot agent. Private screen by default. Watch with Super+0.";

/// Anyone else's: nothing vouches that it is an OpenBot agent.
const UNKNOWN_BODY: &str = "Private screen by default. Watch with Super+0.";

/// A daemon that knows the folder `work/one` as "Ada", by way of a link to it.
fn world() -> World {
    world_with("")
}

/// [`world`], with `settings` at the top of its config file.
fn world_with(settings: &str) -> World {
    World::prepared(Service::Up, &|env| {
        fs::create_dir_all(env.path("work/one/inner")).unwrap();
        fs::create_dir_all(env.path("work/other")).unwrap();
        symlink(env.path("work"), env.path("alias")).unwrap();
        let config = env.path("home/.config/hypr-computer");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            format!(
                "{settings}[agent_names]\n\"{}\" = \"Ada\"\n\"work/other\" = \"Relative\"\n",
                env.path("alias/one").display()
            ),
        )
        .unwrap();
    })
}

/// An agent whose shim runs in `folder`, calling itself `client`.
fn agent(world: &World, folder: &str, client: &str) -> Agent {
    let mut shim = world.env.command(&support::shim_bin());
    shim.current_dir(world.env.path(folder));
    let mut agent = Agent {
        shim: Shim::spawn(shim),
        name: String::new(),
        session: 0,
    };
    agent.introduce(client);
    agent
}

fn call(agent: &mut Agent, tool: &str, arguments: Value) -> Value {
    let response = agent
        .shim
        .request("tools/call", json!({"name": tool, "arguments": arguments}));
    assert!(
        response.get("error").is_none() && response["result"]["isError"] != json!(true),
        "{tool} failed: {response}"
    );
    response
}

/// The notice titled `title`, once the service has shown it.
fn titled(world: &World, title: &str) -> Notify {
    let shown = |n: &Notify| n.summary == title && n.id.is_some();
    let all = world
        .notifications()
        .wait_for(&format!("a notice titled {title:?}"), |all| {
            all.iter().any(shown)
        });
    all.into_iter().find(shown).unwrap()
}

#[test]
fn a_known_folder_names_the_agent_everywhere() {
    let world = world();
    let mut ada = agent(&world, "work/one", "some-client");
    call(&mut ada, "screenshot", json!({"project": "demo-project"}));

    let notice = titled(&world, "Ada is testing demo-project (session 1)");
    assert!(is_notice(&notice), "{notice:?}");
    assert_eq!(notice.body, BODY);
    assert_eq!(notice.label("ok"), Some("OK"));
    assert_eq!(notice.label("stop"), Some("Stop agent"));
    let status = world.user_runs(&["status"]).stdout;
    assert!(status.contains("Ada (session 1)"), "{status}");
    assert!(!status.contains("some-client"), "{status}");

    let id = notice.id.unwrap();
    ada.exit();
    let done = world.wait_for_replacement_of(id);
    assert_eq!(done.summary, "AI agent done: Ada (session 1)");
    assert_eq!(done.body, "It's no longer testing demo-project.");
}

#[test]
fn any_other_folder_is_an_unknown_program_whatever_it_calls_itself() {
    let world = world();
    // Not the folder itself, a folder under it, or a relative entry's.
    let cases = [
        ("work/other", "Ada", "Unknown program (Ada)"),
        ("work/one/inner", "tool", "Unknown program (tool)"),
        (
            "work/other",
            "<b>odd</b>\n\u{202e}name",
            "Unknown program (bodd/b name)",
        ),
    ];
    for (session, (folder, client, name)) in cases.iter().enumerate() {
        let mut unknown = agent(&world, folder, client);
        call(&mut unknown, "screenshot", json!({}));
        let title = format!("{name} is testing (session {})", session + 1);
        assert_eq!(titled(&world, &title).body, UNKNOWN_BODY);
        unknown.exit();
    }
}

#[test]
fn without_a_project_the_notice_leaves_it_out_and_later_calls_cannot_add_it() {
    let world = world();
    let mut ada = agent(&world, "work/one", "client");
    call(&mut ada, "screenshot", json!({}));
    titled(&world, "Ada is testing (session 1)");
    call(&mut ada, "screenshot", json!({"project": "too-late"}));
    let id = titled(&world, "Ada is testing (session 1)").id.unwrap();
    ada.exit();
    let done = world.wait_for_replacement_of(id);
    assert_eq!(done.body, "It's no longer working.");
    let all = world.notifications().notifies();
    assert!(
        all.iter().all(|n| !n.text().contains("too-late")),
        "{all:#?}"
    );
}

#[test]
fn odd_and_long_projects_are_cleaned_and_bounded() {
    let world = world();
    let long = "x".repeat(500);
    let cases = [
        (
            json!("  De<mo>\u{202e}\n\t app\u{7}&\u{200b} "),
            " Demo app",
        ),
        (json!(long), " xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
        (json!("<>\n\u{200f}"), ""),
        (json!(""), ""),
        (json!(42), ""),
        (json!({"name": "x"}), ""),
    ];
    for (session, (project, shown)) in cases.into_iter().enumerate() {
        let mut ada = agent(&world, "work/one", "client");
        call(&mut ada, "screenshot", json!({"project": project}));
        titled(
            &world,
            &format!("Ada is testing{shown} (session {})", session + 1),
        );
        ada.exit();
    }
}

#[test]
fn every_tool_offers_an_optional_project() {
    let world = world();
    let mut ada = agent(&world, "work/one", "client");
    let listed = ada.shim.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["properties"]["project"]["type"], "string", "{tool}");
        let required = schema["required"].as_array();
        assert!(
            required.is_none_or(|r| !r.contains(&json!("project"))),
            "{tool}"
        );
    }
}

/// A git repository, and a linked worktree of it, as git lays them out.
fn repositories(env: &Env) -> (PathBuf, PathBuf, PathBuf) {
    let main = env.path("src/sample-app");
    let other = env.path("src/second-app");
    let linked = env.path("trees/branch-checkout");
    fs::create_dir_all(main.join(".git/worktrees/branch-checkout")).unwrap();
    fs::create_dir_all(other.join(".git")).unwrap();
    fs::create_dir_all(&linked).unwrap();
    fs::write(
        linked.join(".git"),
        format!(
            "gitdir: {}\n",
            main.join(".git/worktrees/branch-checkout").display()
        ),
    )
    .unwrap();
    (main, other, linked)
}

fn launch(agent: &mut Agent, words: &[String]) {
    let mut args = vec!["-c".to_owned(), "true".to_owned()];
    args.extend_from_slice(words);
    call(agent, "launch_app", json!({"app": "sh", "args": args}));
}

#[test]
fn a_launched_apps_repository_names_the_project_in_the_same_notice() {
    let world = world();
    let (main, _, linked) = repositories(&world.env);
    let words = [
        main.display().to_string(),
        format!("--dir={}", linked.display()),
    ];
    for (session, word) in words.into_iter().enumerate() {
        let session = session + 1;
        let mut ada = agent(&world, "work/one", "client");
        call(&mut ada, "screenshot", json!({}));
        let id = titled(&world, &format!("Ada is testing (session {session})"))
            .id
            .unwrap();
        launch(&mut ada, &[word]);
        let update = titled(
            &world,
            &format!("Ada is testing sample-app (session {session})"),
        );
        assert_eq!(update.replaces_id, id, "{update:?}");
        assert_eq!(update.body, BODY);
        assert_eq!(update.label("stop"), Some("Stop agent"));
        ada.exit();
    }
}

#[test]
fn an_unclear_repository_or_a_given_project_changes_nothing() {
    let world = world();
    let (main, other, _) = repositories(&world.env);
    let mut ada = agent(&world, "work/one", "client");
    call(&mut ada, "screenshot", json!({}));
    let id = titled(&world, "Ada is testing (session 1)").id.unwrap();
    launch(
        &mut ada,
        &[main.display().to_string(), other.display().to_string()],
    );
    launch(&mut ada, &[world.env.path("work").display().to_string()]);
    ada.exit();
    let done = world.wait_for_replacement_of(id);
    assert_eq!(done.body, "It's no longer working.");

    let mut ada = agent(&world, "work/one", "client");
    call(&mut ada, "screenshot", json!({"project": "given"}));
    let id = titled(&world, "Ada is testing given (session 2)")
        .id
        .unwrap();
    launch(&mut ada, &[main.display().to_string()]);
    ada.exit();
    let done = world.wait_for_replacement_of(id);
    assert_eq!(done.body, "It's no longer testing given.");
}

#[test]
fn the_notice_mentions_the_mouse_and_keyboard_only_with_desktop_input_on() {
    let world = world_with("desktop_input = true\n");
    let mut ada = agent(&world, "work/one", "client");
    call(&mut ada, "screenshot", json!({}));
    assert_eq!(
        titled(&world, "Ada is testing (session 1)").body,
        "OpenBot agent. Private screen by default. Desktop tools can use your mouse and \
         keyboard. Watch with Super+0."
    );
    let mut unknown = agent(&world, "work/other", "tool");
    call(&mut unknown, "screenshot", json!({}));
    assert_eq!(
        titled(&world, "Unknown program (tool) is testing (session 2)").body,
        "Private screen by default. Desktop tools can use your mouse and keyboard. Watch with \
         Super+0."
    );
}
