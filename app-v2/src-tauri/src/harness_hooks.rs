//! What Claude Code, Codex and Antigravity tell about themselves through their own hooks: the
//! session, an accepted prompt, the end of a turn, the model. Read only, and only ever an extra:
//! switched off, broken or unreadable, `read` has nothing and Kota works as it does without hooks.
//!
//! A hook runs `kota-agent-bus hook-status <harness>`, which adds one line to the seat's status
//! file. No prompt, reply, tool argument or log path is kept.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, SecondsFormat, SubsecRound, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) mod launch;

const VERSION: u8 = 1;
/// Kota's entry in an Antigravity seat's `.agents/hooks.json`; the other entries are not Kota's.
const ANTIGRAVITY_GROUP: &str = "kota-status";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Event {
    SessionStart,
    /// The main conversation began a turn: on a message, or woken by a background task of its own.
    PromptAccepted,
    TurnEnd,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Line {
    v: u8,
    harness: String,
    pub(crate) at: DateTime<Utc>,
    pub(crate) event: Event,
    pub(crate) session_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
}

/// What a seat's harness has told since its launch. `lines` is never empty. It grows, but starts over
/// within one launch when the switch was turned off and on: tell lines apart by `at`, not by position.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) harness: &'static str,
    pub(crate) launched_at: DateTime<Utc>,
    pub(crate) lines: Vec<Line>,
}

struct Launch {
    harness: &'static str,
    at: DateTime<Utc>,
    /// The file as last read.
    seen: Option<(String, Option<Arc<Status>>)>,
}

/// By status file: the launches of this App run. A seat it did not launch has nothing to tell.
static LAUNCHES: Mutex<BTreeMap<PathBuf, Launch>> = Mutex::new(BTreeMap::new());

fn launches() -> MutexGuard<'static, BTreeMap<PathBuf, Launch>> {
    LAUNCHES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folder of a project's status files.
pub(crate) fn status_dir(memory_dir: &Path) -> PathBuf {
    // The launch, Violet and the hook each bring their own spelling of this path.
    fs::canonicalize(memory_dir)
        .unwrap_or_else(|_| memory_dir.to_path_buf())
        .join(".violet")
        .join("harness-hooks")
}

fn status_path(memory_dir: &Path, agent_id: &str) -> PathBuf {
    status_dir(memory_dir).join(format!(
        "{}.jsonl",
        crate::violet::sanitize_path_segment(agent_id)
    ))
}

/// A seat is about to launch: what its last process told is gone. `None` is a harness without hooks.
pub(crate) fn begin(memory_dir: &Path, agent_id: &str, harness: Option<&'static str>) {
    if harness.is_some() && enabled() {
        // There before the first line, so that it can be watched, and before its path is kept: the
        // resolved path of a folder that is not there yet is another one.
        let _ = fs::create_dir_all(status_dir(memory_dir));
    }
    let path = status_path(memory_dir, agent_id);
    let _ = fs::remove_file(&path);
    let mut launches = launches();
    match harness {
        Some(harness) => {
            // Lines carry milliseconds.
            let at = Utc::now().trunc_subsecs(3);
            launches.insert(path, Launch { harness, at, seen: None });
        }
        None => {
            launches.remove(&path);
        }
    }
}

/// The only way to read a status file. Everything that is not a line of the running launch is
/// nothing: switched off, no file, a broken line, an older process, another harness. An unchanged
/// file gives the same `Arc`.
pub(crate) fn read(memory_dir: &Path, agent_id: &str) -> Option<Arc<Status>> {
    if !enabled() {
        return None;
    }
    let path = status_path(memory_dir, agent_id);
    let mut launches = launches();
    let launch = launches.get_mut(&path)?;
    let version = crate::file_preview::metadata_version(&fs::metadata(&path).ok()?)?;
    if launch.seen.as_ref().is_none_or(|(seen, _)| *seen != version) {
        let bytes = fs::read(&path).ok()?;
        let lines: Vec<Line> = bytes
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Line>(line).ok())
            .filter(|line| line.v == VERSION && line.harness == launch.harness && line.at >= launch.at)
            .collect();
        let status = (!lines.is_empty()).then(|| {
            Arc::new(Status { harness: launch.harness, launched_at: launch.at, lines })
        });
        launch.seen = Some((version, status));
    }
    launch.seen.as_ref()?.1.clone()
}

/// Whether the running harness told of a prompt it accepted at `since` or later. One more way to know
/// that a message was taken; a no says nothing.
pub(crate) fn prompt_accepted_since(memory_dir: &Path, agent_id: &str, since: DateTime<Utc>) -> bool {
    let since = since.trunc_subsecs(3);
    read(memory_dir, agent_id).is_some_and(|told| {
        told.lines.iter().any(|line| line.event == Event::PromptAccepted && line.at >= since)
    })
}

/// `kota-agent-bus hook-status <harness>`: run by a harness, so it says nothing and never fails.
pub(crate) fn report(harness: Option<&str>) {
    // Taken in full even when it is of no use: the harness is still writing it.
    let mut input = Vec::new();
    let _ = std::io::stdin().lock().read_to_end(&mut input);
    let set = |key| std::env::var(key).ok().filter(|value| !value.is_empty());
    let (Some(harness), Some(agent_id), Some(memory_dir)) =
        (harness, set("KOTA_AGENT_ID"), set("KOTA_PROJECT_MEMORY_DIR"))
    else {
        return;
    };
    if !enabled() {
        return;
    }
    if let Some(line) = line_from(harness, &input, Utc::now()) {
        let _ = append(&status_path(Path::new(&memory_dir), &agent_id), &line);
    }
}

fn append(path: &Path, line: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

fn line_from(harness: &str, input: &[u8], at: DateTime<Utc>) -> Option<Value> {
    let input: Value = serde_json::from_slice(input).ok()?;
    let text = |key: &str| input[key].as_str();
    let (event, session_id, model) = match harness {
        "claude" | "codex" => {
            // Only a subagent's events carry an agent of their own.
            if text("agent_id").is_some() {
                return None;
            }
            let event = match text("hook_event_name")? {
                "SessionStart" => Event::SessionStart,
                "UserPromptSubmit" => Event::PromptAccepted,
                "Stop" => Event::TurnEnd,
                _ => return None,
            };
            (event, text("session_id"), text("model"))
        }
        "antigravity" => {
            let session_id = text("conversationId");
            if text("rootConversationId").is_some_and(|root| Some(root) != session_id) {
                return None;
            }
            let event = match text("hookEventName")? {
                "SessionStart" => Event::SessionStart,
                // Comes before every model call; the first one of a turn is the prompt's. Without a
                // number it could be any of them.
                "PreInvocation" if input["invocationNum"].as_i64() == Some(0) => Event::PromptAccepted,
                "Stop" => Event::TurnEnd,
                _ => return None,
            };
            (event, session_id, text("modelName"))
        }
        _ => return None,
    };
    Some(json!({
        "v": VERSION,
        "at": at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "harness": harness,
        "event": event,
        "session_id": session_id,
        "model": model,
        "effort": input["effort"]["level"].as_str(),
    }))
}

/// The account's switch. Request, reply and file are the same one field.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Switch {
    enabled: bool,
}

fn switch_path() -> PathBuf {
    crate::kota_home_dir().join("harness-hooks.json")
}

/// On unless the file says otherwise.
fn enabled_in(path: &Path) -> bool {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Switch>(&bytes).ok())
        .is_none_or(|switch| switch.enabled)
}

#[cfg(not(test))]
pub(crate) fn enabled() -> bool {
    enabled_in(&switch_path())
}

/// Tests must not depend on the switch of the account that runs them.
#[cfg(test)]
pub(crate) fn enabled() -> bool {
    tests::SWITCH.get()
}

#[tauri::command]
pub(crate) fn harness_hooks_status() -> Switch {
    Switch { enabled: enabled() }
}

#[tauri::command]
pub(crate) fn harness_hooks_save(request: Switch) -> Result<Switch, String> {
    let path = switch_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(&request).map_err(|err| err.to_string())?;
    fs::write(&path, text).map_err(|err| err.to_string())?;
    if !request.enabled {
        clear(&crate::kota_home_dir().join("Workspaces"));
    }
    Ok(request)
}

/// Switched off: take back what hooks left in every project. What cannot be removed is logged and
/// does no harm, since nothing reads or writes a status file any more.
fn clear(workspaces: &Path) {
    let entries = |dir: &Path| {
        fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).collect::<Vec<_>>()
    };
    for root in entries(workspaces) {
        for seat in entries(&root.join(".agent-workspaces")) {
            if let Err(error) = set_antigravity_group(&seat, None) {
                crate::kota_debug_log(&format!("[harness-hooks] {}: {error}", seat.display()));
            }
        }
        for file in entries(&status_dir(&crate::project_memory_dir(&root))) {
            if file.extension().is_some_and(|extension| extension == "jsonl") {
                let _ = fs::remove_file(file);
            }
        }
    }
}

/// Sets or removes Kota's entry in a seat's `.agents/hooks.json` and leaves the others alone. A file
/// that is not a JSON object is somebody else's to repair.
fn set_antigravity_group(seat: &Path, group: Option<Value>) -> Result<(), String> {
    let path = seat.join(".agents").join("hooks.json");
    let mut hooks = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<serde_json::Map<String, Value>>(&text).map_err(|err| err.to_string())?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(err) => return Err(err.to_string()),
    };
    if hooks.get(ANTIGRAVITY_GROUP) == group.as_ref() {
        return Ok(());
    }
    match group {
        Some(group) => hooks.insert(ANTIGRAVITY_GROUP.into(), group),
        None => hooks.remove(ANTIGRAVITY_GROUP),
    };
    if hooks.is_empty() {
        return fs::remove_file(&path).map_err(|err| err.to_string());
    }
    fs::create_dir_all(seat.join(".agents")).map_err(|err| err.to_string())?;
    let text = serde_json::to_string_pretty(&hooks).map_err(|err| err.to_string())?;
    fs::write(&path, text).map_err(|err| err.to_string())
}

#[cfg(test)]
#[path = "harness_hooks_tests.rs"]
pub(crate) mod tests;
