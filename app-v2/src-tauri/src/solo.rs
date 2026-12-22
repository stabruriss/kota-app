//! Solo mode: while it is on, this agent and the other agents cannot reach each
//! other over the bus or the BBS. The switch is a key in the agent's own
//! `agent.yaml`, read by the App and both CLIs; nothing else is stored.
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use crate::agent_bus::{AgentBusManager, AgentBusRetryDeliveryResult};
use crate::{read_yaml_mapping, yaml_remove, yaml_set_string, yaml_set_value, yaml_string, yaml_value};

const SOLO: &str = "solo";
/// `on` or `off`: the state the agent has yet to be told about. `solo_note` delivers it.
const NOTE_PENDING: &str = "solo-note-pending";

// Room rows that mark a held-back message. The page folds them into that message.
pub(crate) const HELD_INTENT: &str = "delivery-solo";
pub(crate) const RELEASED_INTENT: &str = "delivery-solo-released";
pub(crate) const RELEASED_NOTE: &str = "Delivered after Solo mode ended.";

pub(crate) fn held_event_id(event_id: &str) -> String {
    format!("{event_id}:solo")
}

pub(crate) fn released_event_id(event_id: &str) -> String {
    format!("{event_id}:solo-delivered")
}

pub(crate) fn held_note(aka: &str) -> String {
    format!("Not delivered: {aka} is in Solo mode.")
}

/// What a Solo agent reads when it sends on the bus.
pub(crate) const BUS_FROM_SOLO: &str = "Not sent. The user has put your conversation in Solo mode: work with the user directly, you do not need to go through teammates or other projects. If this step needs a teammate, tell the user and let the user decide. The agent bus works again once the user ends Solo mode.";

/// What another agent reads when it sends to a Solo agent.
pub(crate) fn bus_to_solo(aka: &str) -> String {
    format!("Not delivered. {aka} is in Solo mode: the user is working with {aka} directly, so please do not disturb. Only {aka} is affected. The user ends Solo mode themselves. Your message is shown in the room and the user can let it through, so there is no need to resend it or to wait for a reply.")
}

/// What a Solo agent reads when it posts or replies on the BBS.
pub(crate) const BBS_FROM_SOLO: &str = "Not posted. The user has put your conversation in Solo mode: work with the user directly, you do not need to go through teammates or other projects. Posting to the BBS works again once the user ends Solo mode. Reading the BBS still works.";

pub(crate) fn on(yaml: &serde_yaml::Mapping) -> bool {
    yaml_value(yaml, SOLO) == Some(true)
}

pub(crate) fn is_on(agent_cwd: &Path) -> bool {
    read_yaml_mapping(&agent_cwd.join("agent.yaml")).is_ok_and(|yaml| on(&yaml))
}

/// Whether the agent running a Kota CLI is in Solo mode: the workspace the CLI
/// runs in, or outside one, the workspace Kota launched the agent for.
pub(crate) fn caller_is_on(cwd: Option<&Path>, env: impl Fn(&str) -> Option<String>) -> bool {
    let workdir = crate::cli_identity::resolve(cwd, &env).ok().flatten().map(|dir| dir.agent_cwd);
    workdir
        .or_else(|| env("KOTA_AGENT_CWD").map(PathBuf::from))
        .is_some_and(|cwd| is_on(&cwd))
}

pub(crate) fn set(agent_cwd: &Path, solo: bool) -> Result<(), String> {
    let lock = crate::shell_switch::metadata_lock(agent_cwd);
    let _state = lock.lock().unwrap();
    let path = agent_cwd.join("agent.yaml");
    let mut yaml = read_yaml_mapping(&path)?;
    if on(&yaml) == solo {
        return Ok(());
    }
    let (note, opposite) = if solo { ("on", "off") } else { ("off", "on") };
    if solo {
        yaml_set_value(&mut yaml, SOLO, &true)?;
    } else {
        yaml_remove(&mut yaml, SOLO);
    }
    // An undelivered note about the opposite state means the agent already
    // believes the new one, so the two cancel out.
    if yaml_string(&yaml, NOTE_PENDING).as_deref() == Some(opposite) {
        yaml_remove(&mut yaml, NOTE_PENDING);
    } else {
        yaml_set_string(&mut yaml, NOTE_PENDING, note);
    }
    crate::write_yaml_mapping(&path, &yaml)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetSoloRequest {
    #[serde(default)]
    project_root: Option<String>,
    agent_id: String,
    solo: bool,
}

#[tauri::command]
pub(crate) async fn project_agent_set_solo(app: AppHandle, request: SetSoloRequest) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<crate::IntegrationManager>();
        let ctx = crate::resolve_shell_context(&manager, request.project_root.as_deref(), &request.agent_id)?;
        set(&ctx.cwd, request.solo)?;
        Ok(request.solo)
    })
    .await
    .map_err(|err| format!("join project_agent_set_solo: {err}"))?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SoloReleaseRequest {
    #[serde(default)]
    project_root: Option<String>,
    event_id: String,
}

#[tauri::command]
pub(crate) async fn agent_bus_solo_release(
    app: AppHandle,
    request: SoloReleaseRequest,
) -> Result<AgentBusRetryDeliveryResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<crate::IntegrationManager>();
        let root = crate::resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
        app.state::<AgentBusManager>()
            .release_from_solo(&app, &root, &request.event_id)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join agent_bus_solo_release: {err}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_is_owed_a_note_only_while_it_believes_the_other_state() {
        let dir = std::env::temp_dir().join(format!("kota-solo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.yaml");
        std::fs::write(&path, "id: agent-fixture\nunknown-key: kept\n").unwrap();
        let state = || {
            let yaml = read_yaml_mapping(&path).unwrap();
            assert_eq!(yaml_string(&yaml, "unknown-key").as_deref(), Some("kept"));
            (yaml.contains_key(SOLO), yaml_string(&yaml, NOTE_PENDING))
        };
        let delivered = || {
            let mut yaml = read_yaml_mapping(&path).unwrap();
            yaml_remove(&mut yaml, NOTE_PENDING);
            crate::write_yaml_mapping(&path, &yaml).unwrap();
        };
        assert!(!is_on(&dir));

        // On and off again with no prompt in between: nothing to say.
        set(&dir, true).unwrap();
        assert!(is_on(&dir));
        assert_eq!(state(), (true, Some("on".into())));
        set(&dir, false).unwrap();
        assert_eq!(state(), (false, None));

        // Told it is on; asking for "on" again owes nothing new, "off" does.
        set(&dir, true).unwrap();
        delivered();
        set(&dir, true).unwrap();
        assert_eq!(state(), (true, None));
        set(&dir, false).unwrap();
        assert_eq!(state(), (false, Some("off".into())));
        set(&dir, true).unwrap();
        assert_eq!(state(), (true, None));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
