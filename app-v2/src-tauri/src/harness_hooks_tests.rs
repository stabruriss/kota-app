use super::*;
use std::cell::Cell;

thread_local! {
    pub(crate) static SWITCH: Cell<bool> = const { Cell::new(true) };
}

/// A project folder that is gone with the test.
struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("kota-harness-hooks-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(root.join("project-memory")).unwrap();
        Self(root)
    }

    fn memory(&self) -> PathBuf {
        self.0.join("project-memory")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A line of a harness that accepted a prompt at `at`.
pub(crate) fn tell(memory_dir: &Path, agent_id: &str, harness: &str, at: DateTime<Utc>) {
    let line = line_from(harness, br#"{"hook_event_name":"UserPromptSubmit","session_id":"s-1"}"#, at).unwrap();
    append(&status_path(memory_dir, agent_id), &line).unwrap();
}

fn line(harness: &str, input: Value) -> Option<Value> {
    line_from(harness, input.to_string().as_bytes(), "2026-12-16T10:00:00.250Z".parse().unwrap())
}

#[test]
fn a_hook_event_keeps_its_status_fields_and_nothing_else() {
    let told = line("claude", json!({"hook_event_name": "Stop", "session_id": "s-1", "model": "cedar-5",
        "effort": {"level": "high"}, "last_assistant_message": "private", "transcript_path": "/private"}));
    assert_eq!(told, Some(json!({"v": 1, "at": "2026-12-16T10:00:00.250Z", "harness": "claude", "event": "turn_end",
        "session_id": "s-1", "model": "cedar-5", "effort": "high"})));
    let told = line("codex", json!({"hook_event_name": "UserPromptSubmit", "session_id": "s-2", "model": "birch-6", "prompt": "private"}));
    assert_eq!(told, Some(json!({"v": 1, "at": "2026-12-16T10:00:00.250Z", "harness": "codex", "event": "prompt_accepted",
        "session_id": "s-2", "model": "birch-6", "effort": null})));

    let call = |number: u8, root: &str| line("antigravity", json!({"hookEventName": "PreInvocation", "invocationNum": number,
        "conversationId": "c-1", "rootConversationId": root, "modelName": "maple-4-low", "lastUserInput": "private"}));
    assert_eq!(call(0, "c-1"), Some(json!({"v": 1, "at": "2026-12-16T10:00:00.250Z", "harness": "antigravity",
        "event": "prompt_accepted", "session_id": "c-1", "model": "maple-4-low", "effort": null})));
    assert_eq!(call(1, "c-1"), None, "a later model call of the same turn");
    assert_eq!(call(0, "c-0"), None, "a subagent's conversation");
    assert_eq!(line("antigravity", json!({"hookEventName": "PreInvocation", "conversationId": "c-1"})), None, "any model call");
    assert_eq!(line("codex", json!({"hook_event_name": "Stop", "session_id": "s-2", "agent_id": "a-1"})), None, "a subagent");
    assert_eq!(line("claude", json!({"hook_event_name": "PreToolUse", "session_id": "s-1"})), None);
}

#[test]
fn only_lines_of_the_running_launch_are_read() {
    let project = Project::new();
    let memory = project.memory();
    let path = status_path(&memory, "agent-cedar");
    let accepted = |harness: &str, at: DateTime<Utc>| {
        line_from(harness, br#"{"hook_event_name":"UserPromptSubmit","session_id":"s-1"}"#, at).unwrap()
    };
    let hour = chrono::Duration::hours(1);

    append(&path, &accepted("codex", Utc::now())).unwrap();
    assert_eq!(read(&memory, "agent-cedar"), None, "not launched by this App run");

    begin(&memory, "agent-cedar", Some("codex"));
    assert!(!path.exists() && status_dir(&memory).is_dir());
    append(&path, &accepted("codex", Utc::now() - hour)).unwrap();
    append(&path, &accepted("claude", Utc::now())).unwrap();
    fs::OpenOptions::new().append(true).open(&path).unwrap()
        .write_all(b"{\"v\":1,\"at\":\"soon\"}\n\xff\xfe\n{\"v\":2}\nnot json\n").unwrap();
    assert_eq!(read(&memory, "agent-cedar"), None, "older, another harness, broken");

    append(&path, &accepted("codex", Utc::now())).unwrap();
    let told = read(&memory, "agent-cedar").unwrap();
    assert_eq!(told.lines.len(), 1);
    assert_eq!(told.lines[0].event, Event::PromptAccepted);
    assert!(Arc::ptr_eq(&told, &read(&memory, "agent-cedar").unwrap()), "unchanged");
    assert_eq!(read(&memory, "agent-birch"), None, "another seat");

    SWITCH.set(false);
    assert_eq!(read(&memory, "agent-cedar"), None);
    SWITCH.set(true);
    begin(&memory, "agent-cedar", None);
    append(&path, &accepted("codex", Utc::now())).unwrap();
    assert_eq!(read(&memory, "agent-cedar"), None, "now a harness without hooks");
}

fn seat<'a>(harness: &'static str, root: &'a Path, program: &'a str, args: &'a [String]) -> launch::Seat<'a> {
    launch::Seat { harness, home: root, cwd: root, program, path: "/usr/bin:/bin", args, subcommand: false }
}

#[test]
fn a_launch_gets_three_hooks_or_exactly_its_own_arguments() {
    let project = Project::new();
    let root = project.0.as_path();
    let command = format!("'{}/Kota/bin/kota-agent-bus' hook-status claude >/dev/null 2>&1 || true", root.display());
    let args = launch::args(&seat("claude", root, "claude", &[]));
    assert_eq!(args[0], "--settings");
    let hook = json!([{"hooks": [{"type": "command", "command": command, "timeout": 3}]}]);
    assert_eq!(serde_json::from_str::<Value>(&args[1]).unwrap(),
        json!({"hooks": {"SessionStart": hook, "UserPromptSubmit": hook, "Stop": hook}}));
    assert!(launch::args(&seat("claude", root, "claude", &["--settings=/mine.json".into()])).is_empty());
    assert!(launch::args(&launch::Seat { subcommand: true, ..seat("claude", root, "claude", &[]) }).is_empty());

    let hooks = root.join(".agents/hooks.json");
    assert!(launch::args(&seat("antigravity", root, "agy", &[])).is_empty());
    let group = fs::read_to_string(&hooks).unwrap();
    let group = &serde_json::from_str::<Value>(&group).unwrap()[ANTIGRAVITY_GROUP];
    assert_eq!(group.as_object().unwrap().keys().collect::<Vec<_>>(), ["PreInvocation", "SessionStart", "Stop"]);

    SWITCH.set(false);
    for harness in ["claude", "codex", "antigravity"] {
        assert!(launch::args(&seat(harness, root, "/usr/bin/true", &[])).is_empty());
    }
    SWITCH.set(true);
    assert!(!hooks.exists());
}

#[test]
fn a_hook_runs_the_helper_of_the_app_that_launches_it() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new();
    let macos = project.0.join("Kota Test.app/Contents/MacOS");
    fs::create_dir_all(&macos).unwrap();
    let helper = macos.join("kota-agent-bus");
    fs::write(&helper, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(launch::hook_command(&project.0, Some(&macos), "codex"),
        format!("'{}' hook-status codex >/dev/null 2>&1 || true", fs::canonicalize(&helper).unwrap().display()));
}

/// Codex in a shell script: it lists the hooks of `<program>.json` and trusts them once it is given hashes.
#[test]
fn codex_gets_hooks_only_after_it_says_it_trusts_them() {
    let project = Project::new();
    let root = project.0.as_path();
    let command = format!("'{}/Kota/bin/kota-agent-bus' hook-status codex >/dev/null 2>&1 || true", root.display());
    let program = |name: &str, trusted: &str| {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(name);
        let hooks = ["start", "prompt", "stop"].map(|key| json!({"key": key, "currentHash": format!("sha256:{key}"),
            "command": command, "trustStatus": "TRUST"}));
        fs::write(path.with_extension("json"), json!({"id": 2, "result": {"data": [{"hooks": hooks}]}}).to_string()).unwrap();
        fs::write(&path, format!("#!/bin/sh\necho asked >> \"$0.asked\"\ntrust=untrusted\n\
            case \"$*\" in *trusted_hash*) trust={trusted};; esac\nwhile read -r line; do case \"$line\" in\n\
            *initialize\\\"*) echo '{{\"id\":1,\"result\":{{}}}}';;\n\
            *hooks/list*) sed \"s/TRUST/$trust/g\" \"$0.json\"; echo;;\nesac; done\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    };

    let codex = program("codex", "trusted");
    let args = launch::args(&seat("codex", root, &codex, &[]));
    assert_eq!(args.iter().step_by(2).collect::<Vec<_>>(), ["-c"; 4]);
    assert_eq!(args[1], format!("hooks.SessionStart=[{{hooks=[{{type=\"command\",command=\"{command}\",timeout=3}}]}}]"));
    assert_eq!(args[7], r#"hooks.state={"start"={trusted_hash="sha256:start"},"prompt"={trusted_hash="sha256:prompt"},"stop"={trusted_hash="sha256:stop"}}"#);
    assert_eq!(launch::args(&seat("codex", root, &codex, &[])), args);
    let asked = fs::read_to_string(root.join("codex.asked")).unwrap();
    assert_eq!(asked.lines().count(), 2, "asked twice, then remembered");

    assert!(launch::args(&seat("codex", root, &codex, &["-c".into(), "hooks.Stop=[]".into()])).is_empty());
    assert!(launch::args(&seat("codex", root, &program("doubtful", "modified"), &[])).is_empty());
    assert!(launch::args(&seat("codex", root, "/usr/bin/false", &[])).is_empty());
    assert!(launch::args(&seat("codex", root, "/nowhere/codex", &[])).is_empty());
}

#[test]
fn switching_off_takes_back_only_what_hooks_left() {
    let account = Project::new();
    let project = account.0.join("Workspaces/cedar-project");
    let seat = |name: &str| project.join(".agent-workspaces").join(name);
    let hooks = |name: &str| seat(name).join(".agents/hooks.json");
    for name in ["agent-own", "agent-shared", "agent-broken"] {
        fs::create_dir_all(seat(name).join(".agents")).unwrap();
    }
    let others = r#"{"lint": {"Stop": []}}"#;
    fs::write(hooks("agent-shared"), others).unwrap();
    fs::write(hooks("agent-broken"), "{ nobody can read this").unwrap();
    let group = Some(json!({"Stop": [{"command": "true"}]}));
    set_antigravity_group(&seat("agent-own"), group.clone()).unwrap();
    set_antigravity_group(&seat("agent-shared"), group.clone()).unwrap();
    assert!(set_antigravity_group(&seat("agent-broken"), group).is_err());
    assert!(fs::read_to_string(hooks("agent-shared")).unwrap().contains(ANTIGRAVITY_GROUP));
    let status = status_path(&project.join("project-memory"), "agent-own");
    append(&status, &json!({})).unwrap();

    clear(&account.0.join("Workspaces"));
    assert!(!hooks("agent-own").exists() && !status.exists());
    let left = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    assert_eq!(left(&fs::read_to_string(hooks("agent-shared")).unwrap()), left(others));
    assert_eq!(fs::read_to_string(hooks("agent-broken")).unwrap(), "{ nobody can read this");

    let switch = account.0.join("harness-hooks.json");
    assert!(enabled_in(&switch));
    fs::write(&switch, "{").unwrap();
    assert!(enabled_in(&switch));
    fs::write(&switch, r#"{"enabled":false}"#).unwrap();
    assert!(!enabled_in(&switch));
}
