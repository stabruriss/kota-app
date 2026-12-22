//! Live status is added to the room response after native binding and history sync.

use super::{AgentWorkEvent, VioletRoomState, VioletSourceStatus};
use crate::harness_hooks::{self, Event, Status};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookModel {
    agent_id: String,
    shell: String,
    at: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

pub(super) fn supports(shell: &str) -> bool {
    matches!(shell, "claude" | "codex" | "antigravity")
}

fn latest_model(agent_id: &str, status: &Status) -> Option<HookModel> {
    let (line, model) = status.lines.iter().rev().find_map(|line| {
        let model = line
            .model
            .as_ref()
            .filter(|model| !model.trim().is_empty())?;
        Some((line, model))
    })?;
    // Antigravity reports a slug, while its replies use the display name.
    // Claude's extended-context launch aliases also differ from reply IDs.
    let effort = match status.harness {
        "codex" => None,
        "claude" if !model.ends_with("[1m]") => line.effort.clone(),
        _ => return None,
    };
    Some(HookModel {
        agent_id: agent_id.into(),
        shell: status.harness.into(),
        at: line.at.to_rfc3339(),
        model: model.clone(),
        effort,
    })
}

struct Cursor {
    launch: DateTime<Utc>,
    count: usize,
    last_at: DateTime<Utc>,
}

// Turning hooks off and on can replace the file within the same launch.
// Check the old tail as well as its index before skipping delivered lines.
fn delivered(memory: &Path, agent_id: &str, status: &Status) -> usize {
    static SEEN: Mutex<BTreeMap<(PathBuf, String), Cursor>> = Mutex::new(BTreeMap::new());
    let key = (harness_hooks::status_dir(memory), agent_id.into());
    let count = status.lines.len();
    let next = Cursor {
        launch: status.launched_at,
        count,
        last_at: status.lines[count - 1].at,
    };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.insert(key, next)
        .filter(|old| {
            old.launch == status.launched_at
                && status
                    .lines
                    .get(old.count - 1)
                    .is_some_and(|l| l.at == old.last_at)
        })
        .map_or(0, |old| old.count)
}

pub(super) fn apply(project_root: &Path, room: &mut VioletRoomState) {
    let memory = crate::project_memory_dir(project_root);
    for source in room.sources.iter().filter(|s| supports(&s.shell)) {
        if let Some(status) = harness_hooks::read(&memory, &source.agent_id)
            .filter(|status| status.harness == source.shell)
        {
            // Send the current model on every sync, but each work event and log only once.
            room.hook_models
                .extend(latest_model(&source.agent_id, &status));
            let seen = delivered(&memory, &source.agent_id, &status);
            append_work(source, &status, seen, &mut room.work_events);
        }
    }
}

fn append_work(
    source: &VioletSourceStatus,
    status: &Status,
    seen: usize,
    work: &mut Vec<AgentWorkEvent>,
) {
    let (old, new) = status.lines.split_at(seen);
    // Native sync replays cached events. A missing native stop must not
    // resurrect work already closed by a hook on a previous sync.
    if let Some(end) = old.iter().rev().find(|l| l.event == Event::TurnEnd) {
        work.retain(|event| {
            event.agent_id != source.agent_id
                || !matches!(event.state.as_str(), "working" | "maybeIdle")
                || DateTime::parse_from_rfc3339(&event.timestamp).map_or(true, |at| at >= end.at)
        });
    }
    let native_count = work.len();
    for line in new {
        if let (Some(bound), Some(reported)) = (&source.session_id, &line.session_id) {
            if bound != reported {
                crate::kota_debug_log(&format!(
                    "[violet] hook session mismatch agent={} bound={bound:?} reported={reported:?} at={}",
                    source.agent_id, line.at.to_rfc3339()
                ));
            }
        }
        let (state, reason, session_id) = match line.event {
            Event::SessionStart => continue,
            Event::PromptAccepted => {
                // Dropping a known session on a mid-turn prompt would reset
                // the timer on the next native activity. Never copy a turn ID.
                let session = work[..native_count]
                    .iter()
                    .rev()
                    .find(|event| event.agent_id == source.agent_id)
                    .and_then(|event| event.session_id.clone());
                ("working", "started", session)
            }
            Event::TurnEnd => ("idle", "completed", None),
        };
        work.push(AgentWorkEvent {
            agent_id: source.agent_id.clone(),
            timestamp: line.at.to_rfc3339(),
            state: state.into(),
            hook_turn_open: false,
            reason: Some(reason.into()),
            cli: Some(source.shell.clone()),
            session_id,
            turn_id: None,
            cwd: None,
            source_path: None,
            native_event_id: None,
        });
    }

    // The start is delivered once. Later syncs replay native activity, so
    // mark that activity too, but never earlier turns or terminal events.
    let open = status
        .lines
        .iter()
        .rev()
        .take_while(|line| line.event != Event::TurnEnd)
        .filter(|line| line.event == Event::PromptAccepted)
        .last();
    if let Some(start) = open {
        for event in work.iter_mut().filter(|e| e.agent_id == source.agent_id) {
            event.hook_turn_open = matches!(event.state.as_str(), "working" | "maybeIdle")
                && DateTime::parse_from_rfc3339(&event.timestamp).is_ok_and(|at| at >= start.at);
        }
    }
}
