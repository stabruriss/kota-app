//! Kota v2 backend entry point.
//!
//! M0 scaffold only — just registers Tauri plugins and a single `ping`
//! command so the frontend can verify IPC works. M4 brings PTY + terminal
//! rendering (modules declared below but empty). M6 brings Violet log
//! tailers and Dreams.

mod adapter_sync;
mod agent_directory;
pub mod agent_bus;
pub mod bartender;
pub mod bbs;
pub mod bbs_sync;
mod cli_identity;
mod claude_native_images;
mod file_clipboard;
mod github_accounts;
mod github_sign_in;
mod file_preview;
mod harness_hooks;
pub mod laughing_man;
pub mod ember;
mod integrations;
mod local_rpc;
mod orchestrator;
mod puppeteer;
mod puppeteer_setup;
mod puppeteer_prompts;
mod pty;
mod project_settings;
mod tavern_invite;
mod tavern_local;
mod shell_switch;
mod solo;
mod solo_note;
const CLI_SHIMS: &[(&str, fn() -> anyhow::Result<std::path::PathBuf>)] = &[
    ("kota-bbs", bbs::install_cli_shim),
    ("kota-agent-bus", agent_bus::install_cli_shim),
    ("kota-bartender", bartender::install_cli_shim),
    ("kota-ember", ember::install_cli_shim),
    ("kota-my-soul", soul::install_cli_shim),
    ("kota-dream", dream_entry::install_cli_shim),
];

pub mod dream_entry;
pub mod soul;
mod soul_push;
mod string_templates;
mod system_load;
mod temporal_context;
mod message_origin;
mod violet;
mod workspace_name_search;

use tauri::{AppHandle, Emitter, Manager, State};

use agent_bus::{ActorMessage, AgentBusManager};
use bartender::{BartenderManager, BartenderRequest, BartenderRoutePullConflictRequest};
use base64::{engine::general_purpose, Engine as _};
use ember::EmberManager;
use integrations::IntegrationManager;
use pty::PtyManager;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use temporal_context::TemporalContextManager;
use uuid::Uuid;

#[cfg(target_os = "macos")]
use objc2::runtime::{AnyObject, ProtocolObject};
#[cfg(target_os = "macos")]
use objc2::{define_class, msg_send, MainThreadOnly};
#[cfg(target_os = "macos")]
use objc2_app_kit::NSOpenSavePanelDelegate;
#[cfg(target_os = "macos")]
use objc2_foundation::{
    MainThreadMarker as ObjcMainThreadMarker, NSObject, NSObjectProtocol, NSURL,
};

#[cfg(target_os = "macos")]
define_class!(
    #[unsafe(super = NSObject)]
    #[name = "KotaSkillImportOpenPanelDelegate"]
    #[thread_kind = MainThreadOnly]
    struct SkillImportOpenPanelDelegate;

    unsafe impl NSObjectProtocol for SkillImportOpenPanelDelegate {}

    unsafe impl NSOpenSavePanelDelegate for SkillImportOpenPanelDelegate {
        #[unsafe(method(panel:shouldEnableURL:))]
        unsafe fn panel_should_enable_url(&self, _sender: &AnyObject, url: &NSURL) -> bool {
            skill_import_panel_url_supported(url)
        }
    }
);

#[cfg(target_os = "macos")]
impl SkillImportOpenPanelDelegate {
    fn new(mtm: ObjcMainThreadMarker) -> objc2::rc::Retained<Self> {
        let this = Self::alloc(mtm);
        let this: objc2::rc::Retained<Self> = unsafe { msg_send![this, init] };
        this
    }
}

#[cfg(target_os = "macos")]
fn skill_import_panel_url_supported(url: &NSURL) -> bool {
    let Some(path) = url.path() else {
        return false;
    };
    let path = PathBuf::from(path.to_string());
    path.is_dir()
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .map(is_supported_skill_import_archive_name)
            .unwrap_or(false)
}

/// Diagnostic log: writes to /tmp/kota-debug.log AND stderr. Used by
/// pty/agent.rs spawn / first-bytes / write tracing so we can tail
/// agent behavior regardless of how Kota was launched (Tauri's GUI
/// launch swallows stderr; this file makes it always reachable).
#[cfg(not(test))]
const KOTA_DEBUG_LOG_PATH: &str = "/tmp/kota-debug.log";
#[cfg(not(test))]
const KOTA_DEBUG_LOG_ROTATED_PATH: &str = "/tmp/kota-debug.log.1";
#[cfg(not(test))]
const KOTA_DEBUG_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;

pub fn kota_debug_log(msg: &str) {
    let line = format!(
        "{} {}",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        msg
    );
    eprintln!("{}", line);
    // Library tests keep diagnostics in captured stderr, including background
    // workers. Synthetic fixtures must not stat, append or rotate the live log.
    #[cfg(not(test))]
    {
        use std::io::Write as _;
        rotate_kota_debug_log_if_needed();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(KOTA_DEBUG_LOG_PATH)
        {
            let _ = writeln!(f, "{}", line);
        }
    }
}

#[cfg(not(test))]
fn rotate_kota_debug_log_if_needed() {
    let Ok(metadata) = std::fs::metadata(KOTA_DEBUG_LOG_PATH) else {
        return;
    };
    if metadata.len() < KOTA_DEBUG_LOG_MAX_BYTES {
        return;
    }
    let _ = std::fs::remove_file(KOTA_DEBUG_LOG_ROTATED_PATH);
    let _ = std::fs::rename(KOTA_DEBUG_LOG_PATH, KOTA_DEBUG_LOG_ROTATED_PATH);
}

/// Health-check command — used by the frontend smoke-test to confirm the
/// Rust side is alive. Returns a fixed marker so tests can assert equality.
#[tauri::command]
fn ping() -> &'static str {
    "pong"
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroFileRequest {
    hero_id: String,
    file_name: String,
    content: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroFileResult {
    path: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemPromptReadRequest {
    path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemPromptReadResult {
    path: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

struct SystemPromptTemplate {
    file_name: &'static str,
    hero_id: &'static str,
    bundled: &'static str,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemPromptDefaultsManifest {
    prompts: BTreeMap<String, SystemPromptDefaultRecord>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemPromptDefaultRecord {
    content_sha256: String,
}

const SYSTEM_PROMPT_DEFAULTS_MANIFEST_FILE: &str = ".system-prompt-defaults.json";

const SYSTEM_PROMPT_TEMPLATES: &[SystemPromptTemplate] = &[
    SystemPromptTemplate {
        file_name: puppeteer_prompts::FILE,
        hero_id: "system-puppeteer",
        bundled: puppeteer_prompts::BUNDLED,
    },
    SystemPromptTemplate {
        file_name: "magi-nl-translate.md",
        hero_id: "system-magi",
        bundled: include_str!("../prompts/magi-nl-translate.md"),
    },
    SystemPromptTemplate {
        file_name: "bbs-post-wrapper.md",
        hero_id: "system-bbs",
        bundled: include_str!("../prompts/bbs-post-wrapper.md"),
    },
    SystemPromptTemplate {
        file_name: "bbs-reply-wrapper.md",
        hero_id: "system-bbs",
        bundled: include_str!("../prompts/bbs-reply-wrapper.md"),
    },
    SystemPromptTemplate {
        file_name: "violet-summary.md",
        hero_id: "system-violet",
        bundled: include_str!("../prompts/violet-summary.md"),
    },
    SystemPromptTemplate {
        file_name: "ember-dream-agent.md",
        hero_id: "system-ember",
        bundled: include_str!("../prompts/ember-dream-agent.md"),
    },
    SystemPromptTemplate {
        file_name: "ember-dream-consolidate.md",
        hero_id: "system-ember",
        bundled: include_str!("../prompts/ember-dream-consolidate.md"),
    },
    SystemPromptTemplate {
        file_name: "bartender-sync-conflict.md",
        hero_id: "system-bartender",
        bundled: include_str!("../prompts/bartender-sync-conflict.md"),
    },
    SystemPromptTemplate {
        file_name: "bartender-pull-conflict.md",
        hero_id: "system-bartender",
        bundled: include_str!("../prompts/bartender-pull-conflict.md"),
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserHeroAvatar {
    id: String,
    label: String,
    data_url: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime: Option<String>,
    #[serde(default)]
    size_bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredUserHeroAvatar {
    id: String,
    label: String,
    file_name: String,
    mime: String,
    created_at: String,
    #[serde(default)]
    size_bytes: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeroAvatarSaveRequest {
    #[serde(default)]
    id: Option<String>,
    label: String,
    data_url: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeroAvatarDeleteRequest {
    avatar_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentNameFieldsWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title_id: Option<String>,
    given: String,
    #[serde(default)]
    middle: String,
    #[serde(default)]
    surname: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroProfileDraft {
    hero_id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name_fields: Option<ProjectAgentNameFieldsWire>,
    provider: String,
    model: String,
    #[serde(default)]
    effort: Option<String>,
    /// Mirrors the shell text's model group; the shell text is authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_route: Option<local_rpc::auto_route::Group>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    ghost: String,
    shell: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    dismissed: bool,
    #[serde(default)]
    kind: Option<String>,
    /// The incarnation an invited hero follows (SOUL-PLAN v4 §17). None: a native hero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<TavernHeroSource>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroSource {
    #[serde(default)]
    project_id: Option<String>,
    agent_id: String,
    /// Absolute: a project removed from the App keeps its directory, so the link resolves.
    agent_cwd: String,
    /// Set when the incarnation was dismissed and its soul copied here: the hero is a relic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dismissed_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroProfilesRequest {
    heroes: Vec<TavernHeroProfileDraft>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountUserIdentity {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountRuleDraft {
    file_name: String,
    title: String,
    load_policy: String,
    task_trigger: String,
    body: String,
    path: String,
    bundled_default: bool,
    modified: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountRuleSaveRequest {
    #[serde(default)]
    file_name: Option<String>,
    title: String,
    load_policy: String,
    #[serde(default)]
    task_trigger: String,
    body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountRuleDeleteRequest {
    file_name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRulesRequest {
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    rules_dir: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRuleSaveRequest {
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    rules_dir: Option<String>,
    #[serde(flatten)]
    rule: AccountRuleSaveRequest,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRuleDeleteRequest {
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    rules_dir: Option<String>,
    file_name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillDraft {
    id: String,
    name: String,
    description: String,
    path: String,
    kind: String,
    bundled_default: bool,
    valid: bool,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillRequest {
    skill_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillImportArchiveRequest {
    file_name: String,
    data_base64: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillImportFolderFile {
    relative_path: String,
    data_base64: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillImportFolderRequest {
    folder_name: String,
    files: Vec<AccountSkillImportFolderFile>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillImportPickerResult {
    result: Option<AccountSkillImportResult>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountSkillImportResult {
    skills: Vec<AccountSkillDraft>,
    imported: AccountSkillDraft,
    message: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroDeleteRequest {
    hero_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernIncarnateHeroRequest {
    agent_id: String,
    template_id: String,
    display_name: String,
    #[serde(default)]
    name_fields: Option<ProjectAgentNameFieldsWire>,
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    progress_id: Option<String>,
    profile: TavernHeroProfileDraft,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavernIncarnateHeroResult {
    request: pty::agent::AgentSpawnRequest,
    adapter_path: String,
    shell_path: String,
    matched_skills: Vec<String>,
    missing_skills: Vec<String>,
    project_root: String,
}

const INCARNATION_PROGRESS_EVENT: &str = "kota://incarnation-progress";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IncarnationProgressEvent {
    progress_id: String,
    step: String,
    status: String,
    message: String,
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq)]
struct ShellYaml {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    /// Local only: this model group stays while a concrete model is selected.
    #[serde(default, rename = "auto-route")]
    auto_route: Option<local_rpc::auto_route::ShellGroup>,
    /// Local only: the manual String choice every input uses while Auto is off.
    #[serde(default, rename = "auto-route-manual")]
    auto_route_manual: Option<local_rpc::auto_route::ShellManual>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    args: Vec<String>,
    /// By shell name: what each other shell was set to when this agent left it.
    #[serde(default, rename = "other-shells")]
    other_shells: BTreeMap<String, RememberedShell>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
struct RememberedShell {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, rename = "auto-route", skip_serializing_if = "Option::is_none")]
    auto_route: Option<local_rpc::auto_route::ShellGroup>,
    #[serde(default, rename = "auto-route-manual", skip_serializing_if = "Option::is_none")]
    auto_route_manual: Option<local_rpc::auto_route::ShellManual>,
}
impl RememberedShell {
    /// Nothing for a terminal shell on its defaults: no entry restores the same.
    fn leaving(shell: &ShellYaml, cli: pty::agent::AgentCli) -> Option<Self> {
        let local = cli == pty::agent::AgentCli::KotaLocal;
        if !local && shell.effort.is_none() && shell.model.as_deref().unwrap_or("default") == "default" { return None; }
        Some(Self { model: shell.model.clone(), effort: shell.effort.clone(),
            auto_route: shell.auto_route.clone().filter(|_| local), auto_route_manual: shell.auto_route_manual.clone().filter(|_| local) })
    }
    /// Kota Local only: whether this selection can still start. Reads Pi and auth, so never under the metadata lock.
    fn check_local(&self, backend: &local_rpc::auth::Backend) -> local_rpc::error::LocalResult<()> {
        let model = local_rpc::models::selected_model(self.model.as_deref())?;
        let group = self.auto_route.as_ref().map(|group| group.group());
        local_rpc::models::resolve_selection(backend, &model, local_rpc::models::saved_thinking(self.effort.as_deref()),
            group.as_ref(), &local_rpc::query::Query::standard()).map(|_| ())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentRequest {
    agent_id: String,
    #[serde(default)]
    project_root: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentIdentity {
    agent_id: String,
    display_name: String,
    source_hero_id: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentIdentityListing {
    identities: Vec<ProjectAgentIdentity>,
    workspace_entry_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TemporalContextPrepareRequest {
    #[serde(default)]
    project_root: Option<String>,
    message_id: String,
    timestamp: String,
    target_agent_ids: Vec<String>,
    payload: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentSaveRequest {
    agent_id: String,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    project_root: Option<String>,
    display_name: String,
    #[serde(default)]
    name_fields: Option<ProjectAgentNameFieldsWire>,
    model: String,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    auto_route: Option<local_rpc::auto_route::Group>,
    /// Explicit Apply opt-in. Other saves retain the agent's matching manual choice.
    #[serde(default)]
    enable_auto_string: bool,
    #[serde(default)]
    avatar_id: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    ghost: String,
    #[serde(default)]
    shell_revision: Option<String>,
    /// Quick switch: take the model and effort this agent last had on `provider` instead of the ones sent.
    #[serde(default)]
    restore_shell: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentLifecycleRequest {
    agent_id: String,
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    force_dirty: bool,
    /// Dismiss anyway: do not keep the soul in Tavern when it cannot be saved (老无 10-15).
    #[serde(default)]
    force: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentCommendRequest {
    agent_id: String,
    #[serde(default)]
    project_root: Option<String>,
    source: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentInviteRequest {
    agent_id: String,
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentBunshinRequest {
    agent_id: String,
    #[serde(default)]
    project_root: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentRecord {
    turns: u64,
    incarnations: u64,
    estimated_tokens: u64,
    commends: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_active_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentInviteEligibility {
    eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duplicate_hero_id: Option<String>,
    proposed_hero_id: String,
    proposed_display_name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentDetail {
    agent_id: String,
    display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name_fields: Option<ProjectAgentNameFieldsWire>,
    source_hero_id: String,
    source_hero_name: String,
    project_id: String,
    project_name: String,
    cli: pty::agent::AgentCli,
    provider: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_route: Option<local_rpc::auto_route::Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
    skills: Vec<String>,
    args: Vec<String>,
    ghost: String,
    adapter_path: String,
    shell_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    shell_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    applied_to_session: Option<bool>,
    agent_yaml_path: String,
    notes: ProjectAgentNotes,
    status: String,
    solo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived_at: Option<String>,
    invite_eligibility: ProjectAgentInviteEligibility,
    record: ProjectAgentRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    forkable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_source: Option<String>,
    dirty: bool,
    dirty_summary: String,
}

#[derive(Clone, Debug, Serialize)]
struct ProjectAgentNotes {
    exists: bool,
    path: String,
}

fn project_agent_notes(cwd: &Path) -> ProjectAgentNotes {
    let path = soul::SoulPaths::new(cwd).marks();
    ProjectAgentNotes { exists: path.is_file(), path: path_string(&path) }
}

fn project_agent_notes_path(cwd: &Path) -> Result<PathBuf, String> {
    let path = soul::SoulPaths::new(cwd).marks();
    if !path.is_file() { return Err("Notes file not found.".into()); }
    Ok(path)
}

#[tauri::command]
async fn project_agent_notes_open(app: AppHandle, request: ProjectAgentRequest) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Use exactly the same incarnation resolution as project_agent_load_detail.
        let manager = app.state::<IntegrationManager>();
        let ctx = resolve_shell_context(&manager, request.project_root.as_deref(), &request.agent_id)?;
        let path = project_agent_notes_path(&ctx.cwd)?;
        open_system_path(&path, false)
    }).await.map_err(|err| format!("join project_agent_notes_open: {err}"))?
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentLifecycleResult {
    ok: bool,
    dirty: bool,
    dirty_summary: String,
    /// Set when the soul could not be saved to Tavern: the dismissal did not happen; `force` skips it.
    #[serde(skip_serializing_if = "Option::is_none")]
    soul_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<ProjectAgentDetail>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentInviteResult {
    hero_id: String,
    display_name: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    duplicate_hero_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentBunshinResult {
    detail: ProjectAgentDetail,
    request: pty::agent::AgentSpawnRequest,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentFreshSessionResult {
    detail: ProjectAgentDetail,
    request: pty::agent::AgentSpawnRequest,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum ProjectAgentLaunchResolution {
    Ready {
        request: pty::agent::AgentSpawnRequest,
    },
    SessionUnavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalEnhancementSave {
    ghostty_terminal_enhancement_enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalEnhancementStatus {
    ghostty_terminal_enhancement_enabled: bool,
    settings_path: String,
    engine: &'static str,
    detail: &'static str,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum WorkspaceTreeRootKind {
    ProjectFiles,
    ProjectWorkspace,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreePathRequest {
    project_id: String,
    root_kind: WorkspaceTreeRootKind,
    #[serde(default)]
    relative_path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeChangeOverview {
    added: usize,
    modified: usize,
    deleted: usize,
    untracked: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeChangeParticipant {
    actor_id: String,
    display_name: String,
    aka: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
    status: String,
    added_lines: Option<usize>,
    deleted_lines: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeFileChange {
    status: String,
    added_lines: Option<usize>,
    deleted_lines: Option<usize>,
    participants: Vec<WorkspaceTreeChangeParticipant>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceDiffChangesRequest {
    project_id: String,
    scope: WorkspaceDiffScope,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum WorkspaceDiffScope {
    All,
    Folder { prefix: String },
    File { path: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceDiffChangeEntry {
    path: String,
    absolute_path: String,
    file_change: WorkspaceTreeFileChange,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileDiffRequest {
    project_id: String,
    relative_path: String,
    #[serde(default)]
    actor_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileDiffResult {
    path: String,
    segments: Vec<WorkspaceFileDiffSegment>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileDiffSegment {
    actor_id: String,
    display_name: String,
    aka: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_id: Option<String>,
    status: String,
    added_lines: Option<usize>,
    deleted_lines: Option<usize>,
    binary: bool,
    truncated: bool,
    hunks: Vec<WorkspaceFileDiffHunk>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileDiffHunk {
    header: String,
    lines: Vec<WorkspaceFileDiffLine>,
    omitted_lines: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileDiffLine {
    kind: String,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new_line: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeRootInfo {
    kind: WorkspaceTreeRootKind,
    label: String,
    absolute_path: String,
    change_overview: Option<WorkspaceTreeChangeOverview>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeEntry {
    name: String,
    path: String,
    absolute_path: String,
    kind: String,
    is_hidden: bool,
    size: Option<u64>,
    modified_at: Option<String>,
    symlink_target: Option<String>,
    is_worktree: bool,
    worktree_source: Option<String>,
    agent_display_name: Option<String>,
    change_overview: Option<WorkspaceTreeChangeOverview>,
    tree_has_changes: bool,
    is_ghost: bool,
    file_change: Option<WorkspaceTreeFileChange>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceTreeListing {
    root: WorkspaceTreeRootInfo,
    entries: Vec<WorkspaceTreeEntry>,
}

#[tauri::command]
fn tavern_write_and_reveal_hero_file(
    request: TavernHeroFileRequest,
) -> Result<TavernHeroFileResult, String> {
    let file_name = match request.file_name.as_str() {
        "GHOST.md" => "GHOST.md",
        "SHELL.yaml" => "SHELL.yaml",
        other => return Err(format!("unsupported tavern hero file: {other}")),
    };
    let hero_id = sanitize_tavern_hero_id(&request.hero_id);
    let dir = kota_home_dir().join("heroes").join(hero_id);
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let path = dir.join(file_name);
    std::fs::write(&path, request.content).map_err(|err| err.to_string())?;

    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg("-R")
            .arg(&path)
            .status()
            .map_err(|err| err.to_string())?;
        if !status.success() {
            return Err(format!("open -R failed with status {status}"));
        }
    }

    Ok(TavernHeroFileResult {
        path: path.display().to_string(),
    })
}

#[tauri::command]
fn system_prompt_read(request: SystemPromptReadRequest) -> Result<SystemPromptReadResult, String> {
    system_prompt_read_template(&request.path, false)
}

#[tauri::command]
fn system_prompt_reset(request: SystemPromptReadRequest) -> Result<SystemPromptReadResult, String> {
    system_prompt_read_template(&request.path, true)
}

fn system_prompt_read_template(
    path: &str,
    overwrite: bool,
) -> Result<SystemPromptReadResult, String> {
    let template = known_system_prompt_template(path)
        .ok_or_else(|| format!("unsupported system prompt template: {}", path))?;
    if template.file_name == puppeteer_prompts::FILE {
        if overwrite { ensure_system_prompt_template(template, true)?; }
        let loaded = puppeteer_prompts::read();
        return Ok(SystemPromptReadResult {
            path: path_string(&loaded.path), content: loaded.content,
            warning: loaded.warning.map(str::to_owned),
        });
    }
    let path = ensure_system_prompt_template(template, overwrite)?;
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|_| template.bundled.to_string())
        .trim_end()
        .to_string();
    Ok(SystemPromptReadResult {
        path: path_string(&path),
        content,
        warning: None,
    })
}

fn known_system_prompt_template(path: &str) -> Option<&'static SystemPromptTemplate> {
    let file_name = Path::new(path).file_name()?.to_str()?;
    system_prompt_template_by_file_name(file_name)
}

fn system_prompt_template_by_file_name(file_name: &str) -> Option<&'static SystemPromptTemplate> {
    SYSTEM_PROMPT_TEMPLATES
        .iter()
        .find(|template| template.file_name == file_name)
}

fn system_prompt_account_path(template: &SystemPromptTemplate) -> PathBuf {
    kota_home_dir()
        .join("heroes")
        .join(template.hero_id)
        .join(template.file_name)
}

fn ensure_system_prompt_template(
    template: &SystemPromptTemplate,
    overwrite: bool,
) -> Result<PathBuf, String> {
    let path = system_prompt_account_path(template);
    if template.file_name == puppeteer_prompts::FILE && !overwrite {
        match fs::symlink_metadata(&path) {
            Ok(_) if !puppeteer_prompts::valid_file(&path) => return Ok(path),
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Ok(path),
            _ => {}
        }
    }
    let mut manifest = read_system_prompt_defaults_manifest();
    if path.exists() && !overwrite {
        let existing = fs::read_to_string(&path).unwrap_or_default();
        if !should_upgrade_system_prompt_template(template, &existing, &manifest) {
            if record_current_system_prompt_default_if_needed(template, &existing, &mut manifest) {
                persist_system_prompt_defaults_manifest(&manifest);
            }
            return Ok(path);
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid system prompt path: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    if template.file_name == puppeteer_prompts::FILE {
        adapter_sync::atomic_replace(&path, template.bundled.as_bytes())?;
    } else {
        fs::write(&path, template.bundled).map_err(|err| format!("write {}: {err}", path.display()))?;
    }
    if record_system_prompt_default(template, &mut manifest) {
        persist_system_prompt_defaults_manifest(&manifest);
    }
    Ok(path)
}

fn should_upgrade_system_prompt_template(
    template: &SystemPromptTemplate,
    existing: &str,
    manifest: &SystemPromptDefaultsManifest,
) -> bool {
    let existing_hash = system_prompt_content_hash(existing);
    let bundled_hash = system_prompt_content_hash(template.bundled);
    let key = system_prompt_template_key(template);
    if let Some(record) = manifest.prompts.get(&key) {
        if record.content_sha256 == existing_hash && existing_hash != bundled_hash {
            return true;
        }
    }
    if existing_hash == bundled_hash {
        return false;
    }
    historical_system_prompt_default_candidates(template)
        .iter()
        .any(|candidate| {
            normalize_system_prompt_for_upgrade(existing)
                == normalize_system_prompt_for_upgrade(candidate)
        })
}

fn record_current_system_prompt_default_if_needed(
    template: &SystemPromptTemplate,
    existing: &str,
    manifest: &mut SystemPromptDefaultsManifest,
) -> bool {
    if system_prompt_content_hash(existing) == system_prompt_content_hash(template.bundled) {
        return record_system_prompt_default(template, manifest);
    }
    false
}

fn record_system_prompt_default(
    template: &SystemPromptTemplate,
    manifest: &mut SystemPromptDefaultsManifest,
) -> bool {
    let key = system_prompt_template_key(template);
    let content_sha256 = system_prompt_content_hash(template.bundled);
    if manifest
        .prompts
        .get(&key)
        .map(|record| record.content_sha256.as_str())
        == Some(content_sha256.as_str())
    {
        return false;
    }
    manifest
        .prompts
        .insert(key, SystemPromptDefaultRecord { content_sha256 });
    true
}

fn system_prompt_template_key(template: &SystemPromptTemplate) -> String {
    format!("{}/{}", template.hero_id, template.file_name)
}

fn system_prompt_content_hash(content: &str) -> String {
    sha256_hex(content.trim_end().as_bytes())
}

fn system_prompt_defaults_manifest_path() -> PathBuf {
    kota_home_dir()
        .join("heroes")
        .join(SYSTEM_PROMPT_DEFAULTS_MANIFEST_FILE)
}

fn read_system_prompt_defaults_manifest() -> SystemPromptDefaultsManifest {
    let path = system_prompt_defaults_manifest_path();
    fs::read_to_string(&path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

fn write_system_prompt_defaults_manifest(
    manifest: &SystemPromptDefaultsManifest,
) -> Result<(), String> {
    let path = system_prompt_defaults_manifest_path();
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid system prompt manifest path: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| format!("serialize system prompt manifest: {err}"))?;
    fs::write(&path, bytes).map_err(|err| format!("write {}: {err}", path.display()))
}

fn persist_system_prompt_defaults_manifest(manifest: &SystemPromptDefaultsManifest) {
    if let Err(err) = write_system_prompt_defaults_manifest(manifest) {
        eprintln!("Kota system prompt manifest update failed: {err}");
    }
}

fn historical_system_prompt_default_candidates(_template: &SystemPromptTemplate) -> Vec<String> {
    Vec::new()
}

fn normalize_system_prompt_for_upgrade(value: &str) -> String {
    value
        .trim_end()
        .replace("{{events_json}}", "{{chathistory_slice_json}}")
}

fn ensure_default_system_prompt_templates(overwrite: bool) -> Result<(), String> {
    for template in SYSTEM_PROMPT_TEMPLATES {
        if let Err(err) = ensure_system_prompt_template(template, overwrite) {
            if template.file_name != puppeteer_prompts::FILE { return Err(err); }
            // This one template has a validated runtime fallback; keep seeding the other agents.
            eprintln!("{}", puppeteer_prompts::UNREADABLE);
        }
    }
    Ok(())
}

pub(crate) fn read_system_prompt_template_content(file_name: &str, fallback: &str) -> String {
    let Some(template) = system_prompt_template_by_file_name(file_name) else {
        return fallback.trim_end().to_string();
    };
    let path = ensure_system_prompt_template(template, false)
        .unwrap_or_else(|_| system_prompt_account_path(template));
    fs::read_to_string(&path)
        .unwrap_or_else(|_| fallback.to_string())
        .trim_end()
        .to_string()
}

pub(crate) fn system_prompt_template_path(file_name: &str) -> String {
    system_prompt_template_by_file_name(file_name)
        .map(system_prompt_account_path)
        .map(|path| path_string(&path))
        .unwrap_or_else(|| format!("$KOTA_HOME/heroes/{file_name}"))
}

#[tauri::command]
fn tavern_save_hero_profiles(request: TavernHeroProfilesRequest) -> Result<(), String> {
    ensure_unique_tavern_profiles_for_save(&request.heroes)?;
    let heroes_root = kota_home_dir().join("heroes");
    for hero in request.heroes {
        let hero = tavern_profile_for_save_in(&heroes_root, hero)?;
        save_tavern_hero_profile(&hero).map_err(|err| err.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn tavern_delete_hero(request: TavernHeroDeleteRequest) -> Result<(), String> {
    delete_tavern_hero(&request.hero_id)
}

#[tauri::command]
fn tavern_load_hero_profiles(
    manager: State<'_, IntegrationManager>,
) -> Result<Vec<TavernHeroListing>, String> {
    Ok(load_all_tavern_hero_profiles()?
        .into_iter()
        .map(|profile| tavern_hero_listing(&manager, profile))
        .collect())
}

/// Every hero as saved in Tavern; one marked dismissed is removed on the way.
fn load_all_tavern_hero_profiles() -> Result<Vec<TavernHeroProfileDraft>, String> {
    let heroes_root = kota_home_dir().join("heroes");
    if !heroes_root.exists() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    for entry in fs::read_dir(&heroes_root).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(profile) = load_tavern_hero_profile(&path).map_err(|err| err.to_string())? else {
            continue;
        };
        if profile.dismissed {
            fs::remove_dir_all(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
            continue;
        }
        out.push(profile);
    }
    out.sort_by(|a, b| a.hero_id.cmp(&b.hero_id));
    Ok(out)
}

#[tauri::command]
fn account_user_identity_load() -> Result<AccountUserIdentity, String> {
    load_account_user_identity()
}

#[tauri::command]
async fn account_user_identity_save(
    identity: AccountUserIdentity,
) -> Result<AccountUserIdentity, String> {
    let (saved, roots) = adapter_sync::submit(move || {
        let before = load_account_user_identity()
            .ok()
            .map(|identity| identity.name);
        let saved = save_account_user_identity(identity)?;
        let roots = if before.as_deref() == Some(saved.name.as_str()) {
            Vec::new()
        } else {
            registered_adapter_projects()?
        };
        Ok((saved, roots))
    })
    .await?;
    sync_saved_account_projects(roots).await?;
    Ok(saved)
}

#[tauri::command]
fn account_rules_list() -> Result<Vec<AccountRuleDraft>, String> {
    ensure_default_account_rules(false)?;
    read_account_rule_drafts()
}

#[tauri::command]
async fn account_rule_save(
    request: AccountRuleSaveRequest,
) -> Result<Vec<AccountRuleDraft>, String> {
    let (saved, roots) = adapter_sync::submit(move || {
        let saved: Result<Vec<AccountRuleDraft>, String> = (|| {
            ensure_default_account_rules(false)?;
            save_account_rule_file(&request)?;
            read_account_rule_drafts()
        })();
        Ok((saved?, registered_adapter_projects()?))
    })
    .await?;
    sync_saved_account_projects(roots).await?;
    Ok(saved)
}

#[tauri::command]
async fn account_rule_delete(
    request: AccountRuleDeleteRequest,
) -> Result<Vec<AccountRuleDraft>, String> {
    let (saved, roots) = adapter_sync::submit(move || {
        let saved: Result<Vec<AccountRuleDraft>, String> = (|| {
            ensure_default_account_rules(false)?;
            let file_name = sanitize_rule_file_name(&request.file_name)?;
            if bundled_account_rule_content(&file_name).is_some() {
                return Err(
            "Kota default rules cannot be deleted. Use Reset to Factory to restore defaults."
                .into(),
        );
            }
            let path = account_rules_dir().join(file_name);
            if path.exists() {
                fs::remove_file(&path)
                    .map_err(|err| format!("remove {}: {err}", path.display()))?;
            }
            read_account_rule_drafts()
        })();
        Ok((saved?, registered_adapter_projects()?))
    })
    .await?;
    sync_saved_account_projects(roots).await?;
    Ok(saved)
}

#[tauri::command]
async fn account_rules_reset_defaults() -> Result<Vec<AccountRuleDraft>, String> {
    let (saved, roots) = adapter_sync::submit(move || {
        let saved: Result<Vec<AccountRuleDraft>, String> = (|| {
            reset_account_rules_to_factory()?;
            read_account_rule_drafts()
        })();
        Ok((saved?, registered_adapter_projects()?))
    })
    .await?;
    sync_saved_account_projects(roots).await?;
    Ok(saved)
}

#[tauri::command]
fn project_rules_list(request: ProjectRulesRequest) -> Result<Vec<AccountRuleDraft>, String> {
    let rules_dir = project_rules_dir_from_request(
        request.project_root.as_deref(),
        request.rules_dir.as_deref(),
    )?;
    fs::create_dir_all(&rules_dir)
        .map_err(|err| format!("create {}: {err}", rules_dir.display()))?;
    read_rule_drafts_from_dir(&rules_dir, false)
}

#[tauri::command]
async fn project_rule_save(
    request: ProjectRuleSaveRequest,
) -> Result<Vec<AccountRuleDraft>, String> {
    adapter_sync::submit(move || {
        let rules_dir = project_rules_dir_from_request(
            request.project_root.as_deref(),
            request.rules_dir.as_deref(),
        )?;
        save_rule_file_in_dir(&rules_dir, &request.rule)?;
        regenerate_project_adapters_for_rules_request(request.project_root.as_deref(), &rules_dir)
            .map_err(|err| format!("Source saved, but adapter sync failed: {err}"))?;
        read_rule_drafts_from_dir(&rules_dir, false)
    })
    .await
}

#[tauri::command]
async fn project_rule_delete(
    request: ProjectRuleDeleteRequest,
) -> Result<Vec<AccountRuleDraft>, String> {
    adapter_sync::submit(move || {
        let rules_dir = project_rules_dir_from_request(
            request.project_root.as_deref(),
            request.rules_dir.as_deref(),
        )?;
        let file_name = sanitize_rule_file_name(&request.file_name)?;
        let path = rules_dir.join(file_name);
        if path.exists() {
            fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
        }
        regenerate_project_adapters_for_rules_request(request.project_root.as_deref(), &rules_dir)
            .map_err(|err| format!("Source saved, but adapter sync failed: {err}"))?;
        read_rule_drafts_from_dir(&rules_dir, false)
    })
    .await
}

#[tauri::command]
fn account_skills_list() -> Result<Vec<AccountSkillDraft>, String> {
    ensure_default_account_skills(false)?;
    read_account_skill_drafts()
}

#[tauri::command]
async fn account_skill_delete(
    request: AccountSkillRequest,
) -> Result<Vec<AccountSkillDraft>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ensure_default_account_skills(false)?;
        let skill_id = sanitize_skill_id(&request.skill_id)?;
        if bundled_account_skill(&skill_id).is_some() {
            return Err("Kota default skills cannot be deleted.".into());
        }
        let path = account_skills_dir().join(&skill_id);
        if path.exists() {
            remove_account_skill_dir(&path)?;
        }
        sync_saved_skill_pool(&skill_id)?;
        read_account_skill_drafts()
    })
    .await
    .map_err(|error| format!("join account_skill_delete: {error}"))?
}

#[tauri::command]
async fn account_skill_import_archive(
    request: AccountSkillImportArchiveRequest,
) -> Result<AccountSkillImportResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ensure_default_account_skills(false)?;
        let imported = decode_account_skill_archive_payload(&request.data_base64)?;
        let skill_id = import_account_skill_archive(&request.file_name, &imported)?;
        sync_saved_skill_pool(&skill_id)?;
        account_skill_import_result(&skill_id)
    })
    .await
    .map_err(|error| format!("join account_skill_import_archive: {error}"))?
}

#[tauri::command]
async fn account_skill_import_folder(
    request: AccountSkillImportFolderRequest,
) -> Result<AccountSkillImportResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ensure_default_account_skills(false)?;
        let skill_id = import_account_skill_folder(&request.folder_name, request.files)?;
        sync_saved_skill_pool(&skill_id)?;
        account_skill_import_result(&skill_id)
    })
    .await
    .map_err(|error| format!("join account_skill_import_folder: {error}"))?
}

#[tauri::command]
async fn account_skill_import_from_picker() -> Result<AccountSkillImportPickerResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ensure_default_account_skills(false)?;
        let Some(path) = pick_account_skill_import_path()? else {
            return Ok(AccountSkillImportPickerResult { result: None });
        };
        let skill_id = import_account_skill_path(&path)?;
        sync_saved_skill_pool(&skill_id)?;
        Ok(AccountSkillImportPickerResult {
            result: Some(account_skill_import_result(&skill_id)?),
        })
    })
    .await
    .map_err(|error| format!("join account_skill_import_from_picker: {error}"))?
}

#[tauri::command]
fn account_skills_open_folder() -> Result<(), String> {
    ensure_default_account_skills(false)?;
    let dir = account_skills_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    open_system_path(&dir, false)
}

#[tauri::command]
fn account_skill_open_folder(request: AccountSkillRequest) -> Result<(), String> {
    ensure_default_account_skills(false)?;
    let skill_id = sanitize_skill_id(&request.skill_id)?;
    let dir = account_skills_dir().join(&skill_id);
    if !dir.is_dir() {
        return Err(format!("skill folder not found: {}", dir.display()));
    }
    open_system_path(&dir, false)
}

#[tauri::command]
fn hero_avatar_list() -> Result<Vec<UserHeroAvatar>, String> {
    load_user_hero_avatars()
}

#[tauri::command]
fn hero_avatar_save(request: HeroAvatarSaveRequest) -> Result<UserHeroAvatar, String> {
    save_user_hero_avatar(request)
}

#[tauri::command]
fn hero_avatar_delete(request: HeroAvatarDeleteRequest) -> Result<(), String> {
    delete_user_hero_avatar(&request.avatar_id)
}

#[tauri::command]
async fn tavern_incarnate_hero(
    app: AppHandle,
    request: TavernIncarnateHeroRequest,
) -> Result<TavernIncarnateHeroResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        let ctx = resolve_incarnation_context(
            &manager,
            request.project_root.as_deref(),
            &request.agent_id,
        )?;
        // A hero that follows an incarnation recruits from it (live or as the relic kept here).
        let (request, lineage) = tavern_recruit_lineage(&manager, request)?;
        // Validate Local defaults/auth before saving the template or creating
        // its worktree. The derived SHELL belongs only to this new agent.
        let local_shell = tavern_local::prepare(&request.profile, |selection| {
            let backend = local_rpc::auth::Backend::for_app(&app)?;
            local_rpc::models::resolve_local_recruit_config(&backend, selection)
        })?;
        if lineage.is_none() {
            save_profile_for_new_incarnation(&ctx, &request)?;
        } else {
            // The Tavern copy of a followed hero is the backend's; the recruit never rewrites it.
            ensure_new_incarnation_target(&ctx, &request.agent_id)?;
        }
        materialize_tavern_incarnation(&app, &manager, request, ctx, local_shell, lineage)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join tavern_incarnate_hero: {err}"))?
}

#[tauri::command]
async fn project_agent_load_detail(
    app: AppHandle,
    request: ProjectAgentRequest,
    read_only: Option<bool>,
) -> Result<ProjectAgentDetail, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        let started = Instant::now();
        let requested_root = request.project_root.as_deref().unwrap_or("<active>");
        let result = if read_only.unwrap_or(false) {
            load_project_agent_detail_with_repairs(&manager, request.project_root.as_deref(), &request.agent_id, false)
        } else {
            load_project_agent_detail(&manager, request.project_root.as_deref(), &request.agent_id)
        };
        if let Err(err) = &result {
            kota_debug_log(&format!(
                "[hydration] detail failed requested_root={} agent={} elapsed_ms={} error={}",
                requested_root,
                request.agent_id,
                started.elapsed().as_millis(),
                err
            ));
        }
        result
    })
    .await
    .map_err(|err| format!("join project_agent_load_detail: {err}"))?
}

#[tauri::command]
fn project_agent_commend(
    manager: State<'_, IntegrationManager>,
    request: ProjectAgentCommendRequest,
) -> Result<ProjectAgentRecord, String> {
    commend_project_agent(&manager, request)
}

#[tauri::command]
async fn project_agent_resolve_launch(
    app: AppHandle,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentLaunchResolution, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        let launch = resolve_project_agent_launch(
            &manager,
            request.project_root.as_deref(),
            &request.agent_id,
        )?;
        if claude_resume_target_availability(&launch) == ResumeTargetAvailability::Unavailable
            || !violet::ownership::availability(violet::ownership::check_launch(&launch))? {
            return Ok(ProjectAgentLaunchResolution::SessionUnavailable);
        }
        Ok(ProjectAgentLaunchResolution::Ready { request: launch })
    })
    .await
    .map_err(|err| format!("join project_agent_resolve_launch: {err}"))?
}

// User-triggered preflight only. Polling never requests a recovery dialog.
#[tauri::command]
async fn project_agent_check_session(app: AppHandle, request: ProjectAgentRequest) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let pty = app.state::<PtyManager>();
        if let Some(result) = pty.agent_check_session(&request.agent_id) {
            return violet::ownership::availability(result);
        }
        let manager = app.state::<IntegrationManager>();
        let launch = resolve_project_agent_launch(&manager, request.project_root.as_deref(), &request.agent_id)?;
        if claude_resume_target_availability(&launch) == ResumeTargetAvailability::Unavailable { return Ok(false); }
        violet::ownership::availability(violet::ownership::check_launch(&launch))
    }).await.map_err(|e| format!("join project_agent_check_session: {e}"))?
}

#[tauri::command]
async fn project_agent_start_fresh_session(
    app: AppHandle,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentFreshSessionResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        start_fresh_project_agent_session(&manager, request)
    })
    .await
    .map_err(|err| format!("join project_agent_start_fresh_session: {err}"))?
}

#[tauri::command]
async fn project_agent_clear_session_metadata(
    app: AppHandle,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentDetail, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        clear_project_agent_session_metadata_request(&manager, request)
    })
    .await
    .map_err(|err| format!("join project_agent_clear_session_metadata: {err}"))?
}

#[tauri::command]
async fn agent_bus_send(
    app: AppHandle,
    request: agent_bus::AgentBusSendRequest,
) -> Result<agent_bus::AgentBusSendResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let pty = app.state::<PtyManager>();
        let agent_bus = app.state::<AgentBusManager>();

        let project_root =
            resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
        let target_agent_id = agent_bus
            .resolve_target_agent_id(&project_root, &request.target)
            .map_err(|err| err.to_string())?;
        let launch_request = resolve_project_agent_launch(
            &manager,
            Some(&path_string(&project_root)),
            &target_agent_id,
        )
        .ok();
        agent_bus
            .send_request(&app, &pty, &project_root, request, launch_request)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join agent_bus_send: {err}"))?
}

#[tauri::command]
async fn agent_bus_retry_delivery(
    app: AppHandle,
    request: agent_bus::AgentBusRetryDeliveryRequest,
) -> Result<agent_bus::AgentBusRetryDeliveryResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let pty = app.state::<PtyManager>();
        let agent_bus = app.state::<AgentBusManager>();

        let project_root =
            resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
        let target_agent_id = agent_bus
            .resolve_target_agent_id(&project_root, &request.target_agent_id)
            .map_err(|err| err.to_string())?;
        let launch_request = resolve_project_agent_launch(
            &manager,
            Some(&path_string(&project_root)),
            &target_agent_id,
        )
        .ok();
        agent_bus
            .retry_delivery(&app, &pty, &project_root, request, launch_request)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join agent_bus_retry_delivery: {err}"))?
}

#[tauri::command]
async fn temporal_context_prepare_composer(
    app: AppHandle,
    manager: State<'_, IntegrationManager>,
    temporal_context: State<'_, TemporalContextManager>,
    request: TemporalContextPrepareRequest,
) -> Result<Vec<temporal_context::PreparedComposerPrompt>, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    let temporal_context = temporal_context.inner().clone();
    let root = project_root.clone();
    let (prepared, changed) = tauri::async_runtime::spawn_blocking(move || {
        temporal_context.prepare_composer(
            &root,
            &request.message_id,
            &request.timestamp,
            &request.target_agent_ids,
            &request.payload,
            chrono::Local::now(),
        )
    })
    .await
    .map_err(|err| format!("temporal context task panicked: {err}"))??;
    if !changed.is_empty() {
        violet::emit_room_changed(&app, &project_root, "composer-temporal", changed);
    }
    Ok(prepared)
}

#[tauri::command]
fn ember_schedule_state(
    app: AppHandle,
    manager: State<'_, IntegrationManager>,
    ember: State<'_, EmberManager>,
    request: ember::EmberProjectRequest,
) -> Result<ember::EmberStateFile, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    ember
        .refresh_dispatch_watcher(&app, &project_root)
        .map_err(|err| err.to_string())?;
    ember::load_project_state(&project_root).map_err(|err| err.to_string())
}

#[tauri::command]
fn ember_schedule_save(
    app: AppHandle,
    manager: State<'_, IntegrationManager>,
    request: ember::EmberStateSaveRequest,
) -> Result<ember::EmberStateFile, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    ember::save_project_state(&app, &project_root, request.state).map_err(|err| err.to_string())
}

#[tauri::command]
async fn ember_scheduler_tick(
    app: AppHandle,
    request: ember::EmberSchedulerTickRequest,
) -> Result<ember::EmberSchedulerTickResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        ember::scheduler_tick(&app, &request.project_roots, &request.working_agent_ids)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join ember_scheduler_tick: {err}"))?
}

#[tauri::command]
async fn ember_deliver_human_reminder(
    app: AppHandle,
    manager: State<'_, IntegrationManager>,
    request: ember::EmberHumanReminderRequest,
) -> Result<ember::EmberHumanReminderResult, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        ember::deliver_human_reminder(&app, &project_root, request).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join ember_deliver_human_reminder: {err}"))?
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmberPrepareDreamsRequest {
    #[serde(default)]
    project_root: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EmberPrepareDreamsResult {
    account_dreams_path: String,
    entries_dir: String,
    archive_dir: String,
    project_dreams_path: String,
    projected: bool,
}

#[tauri::command]
fn ember_prepare_dreams(
    manager: State<'_, IntegrationManager>,
    request: EmberPrepareDreamsRequest,
) -> Result<EmberPrepareDreamsResult, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    let dreams_root = kota_home_dir().join("dreams");
    let entries_dir = dreams_root.join("entries");
    let archive_dir = dreams_root.join("archive");
    fs::create_dir_all(&entries_dir)
        .map_err(|err| format!("create {}: {err}", entries_dir.display()))?;
    fs::create_dir_all(&archive_dir)
        .map_err(|err| format!("create {}: {err}", archive_dir.display()))?;

    let account_dreams = dreams_root.join("dreams.md");
    if !account_dreams.exists() {
        fs::write(&account_dreams, default_dreams_markdown())
            .map_err(|err| format!("write {}: {err}", account_dreams.display()))?;
    }

    let project_memory_dir = project_root.join("project-memory");
    fs::create_dir_all(&project_memory_dir)
        .map_err(|err| format!("create {}: {err}", project_memory_dir.display()))?;
    let project_dreams = project_memory_dir.join("dreams.md");
    let projected = ensure_dreams_projection(&account_dreams, &project_dreams)?;

    Ok(EmberPrepareDreamsResult {
        account_dreams_path: path_string(&account_dreams),
        entries_dir: path_string(&entries_dir),
        archive_dir: path_string(&archive_dir),
        project_dreams_path: path_string(&project_dreams),
        projected,
    })
}

#[tauri::command]
async fn project_agent_save_detail(
    app: AppHandle,
    request: ProjectAgentSaveRequest,
) -> Result<ProjectAgentDetail, String> {
    let original_revision = request.shell_revision.clone();
    let preparation_app = app.clone();
    let (request, root, applied) = tauri::async_runtime::spawn_blocking(move ||
        prepare_local_detail_selection(&preparation_app, request)
    ).await.map_err(|_| "Local settings save could not be confirmed. Reload and check the workbench.".to_string())??;
    let agent = request.agent_id.clone();
    let applied_revision = request.shell_revision.clone();
    let save_app = app.clone();
    let result = adapter_sync::submit(move || {
        save_project_agent_detail(&save_app.state::<IntegrationManager>(), request)
    }).await;
    match result {
        Ok(mut detail) => {
            detail.applied_to_session = applied;
            if detail.provider == "kota-local" && (applied.is_some() || detail.shell_revision != original_revision) {
                if let Some(revision) = &detail.shell_revision { local_rpc::configuration::emit_change(&app, &root, &agent, revision); }
            }
            Ok(detail)
        },
        Err(_) if applied == Some(true) => {
            if let Some(revision) = &applied_revision { local_rpc::configuration::emit_change(&app, &root, &agent, revision); }
            Err("local_model_applied_metadata_failed".into())
        },
        Err(error) => Err(error),
    }
}

/// No metadata lock or adapter worker is held while the existing owner talks to Pi.
fn prepare_local_detail_selection(app: &AppHandle, mut request: ProjectAgentSaveRequest)
    -> Result<(ProjectAgentSaveRequest, PathBuf, Option<bool>), String> {
    let ctx = resolve_shell_context(&app.state::<IntegrationManager>(), request.project_root.as_deref(), &request.agent_id)?;
    let shell = {
        let lock = shell_switch::metadata_lock(&ctx.cwd);
        let _guard = lock.lock().unwrap();
        parse_shell_yaml(&fs::read_to_string(ctx.cwd.join("SHELL.yaml")).map_err(|e| e.to_string())?)?
    };
    if request.restore_shell && request.provider.as_deref() == Some("kota-local") {
        if let Some(saved) = shell.other_shells.get("kota-local") {
            // One that cannot start any more counts as none: the agent picks a model again.
            local_rpc::auth::Backend::for_app(app).and_then(|backend| saved.check_local(&backend)).map_err(|_| "model_required")?;
        }
    }
    let selection = local_detail_selection_request(&shell, &request)?;
    let Some(selection) = selection else { return Ok((request, ctx.project_root, None)); };
    let actual = app.state::<PtyManager>().agent_local_detail_control(&ctx.project_root, &request.agent_id, selection)
        .map_err(|e| e.to_string())?;
    let applied = actual.is_some();
    if let Some(actual) = actual {
        request.model = format!("{}/{}", actual["model"]["provider"].as_str().ok_or("local_model_applied_metadata_failed")?,
            actual["model"]["id"].as_str().ok_or("local_model_applied_metadata_failed")?);
        request.effort = Some(actual["thinkingLevel"].as_str().ok_or("local_model_applied_metadata_failed")?.into());
        request.auto_route = serde_json::from_value(actual["autoRoute"].clone()).map_err(|_| "local_model_applied_metadata_failed")?;
        request.shell_revision = Some(actual["shellRevision"].as_str().ok_or("local_model_applied_metadata_failed")?.into());
    }
    Ok((request, ctx.project_root, Some(applied)))
}

fn local_detail_selection_request(shell: &ShellYaml, request: &ProjectAgentSaveRequest) -> Result<Option<serde_json::Value>, String> {
    if shell.provider.as_deref().or(shell.command.as_deref()) != Some("kota-local")
        || request.provider.as_deref().is_some_and(|provider| provider != "kota-local") { return Ok(None); }
    let model = request.model.trim();
    let effort = request.effort.as_deref().map(str::trim).filter(|effort| !effort.is_empty());
    let group = if model == local_rpc::auto_route::MODEL_ARG { request.auto_route.as_ref().map(local_rpc::auto_route::ShellGroup::from) }
        else { shell.auto_route.clone() };
    let model_changed = normalize_model_for_cli(pty::agent::AgentCli::KotaLocal, model)
        != normalize_model_for_cli(pty::agent::AgentCli::KotaLocal, shell.model.as_deref().unwrap_or("default"));
    let enable_auto = request.enable_auto_string && model == local_rpc::auto_route::MODEL_ARG;
    let clear_manual = enable_auto && shell.auto_route_manual.is_some();
    if !model_changed && !clear_manual && shell.effort.as_deref() == effort && shell.auto_route == group { return Ok(None); }
    local_rpc::models::validate_saved_selection(model, effort).map_err(|e| e.to_string())?;
    let selected = local_rpc::models::selected_model(Some(model)).map_err(|e| e.to_string())?;
    let mut selection = serde_json::json!({"type":"set_model","provider":selected.provider_id,"modelId":selected.model_id,
        "level":local_rpc::models::saved_thinking(effort),"autoRoute":request.auto_route,"shellRevision":request.shell_revision});
    if enable_auto { selection["manual"] = serde_json::Value::Null; }
    Ok(Some(selection))
}

#[tauri::command]
async fn project_agent_archive(
    app: AppHandle,
    request: ProjectAgentLifecycleRequest,
) -> Result<ProjectAgentLifecycleResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        if app.state::<PtyManager>().agent_is_local(&request.agent_id) { return local_rpc::commands::archive(&app, request); }
        archive_project_agent(&manager, request)
    })
    .await
    .map_err(|err| format!("join project_agent_archive: {err}"))?
}

#[tauri::command]
async fn project_agent_call_back(
    app: AppHandle,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentDetail, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        let ctx = resolve_incarnation_context(
            &manager,
            request.project_root.as_deref(),
            &request.agent_id,
        )?;
        set_project_agent_status(
            &manager,
            request.project_root.as_deref(),
            &request.agent_id,
            "active",
            None,
        )?;
        violet::preserve_project_agent_active_identity(&ctx.project_root, &request.agent_id)?;
        refresh_laughing_man_project_catalog(&manager);
        load_project_agent_detail(&manager, request.project_root.as_deref(), &request.agent_id)
    })
    .await
    .map_err(|err| format!("join project_agent_call_back: {err}"))?
}

#[tauri::command]
async fn project_agent_dismiss(
    app: AppHandle,
    request: ProjectAgentLifecycleRequest,
) -> Result<ProjectAgentLifecycleResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        if app.state::<PtyManager>().agent_is_local(&request.agent_id) { return local_rpc::commands::dismiss(&app, request); }
        dismiss_project_agent(&manager, request)
    })
    .await
    .map_err(|err| format!("join project_agent_dismiss: {err}"))?
}

#[tauri::command]
async fn project_agent_list_archived(
    app: AppHandle,
    project_root: Option<String>,
) -> Result<Vec<ProjectAgentDetail>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        list_project_agents(&manager, project_root.as_deref(), true)
    })
    .await
    .map_err(|err| format!("join project_agent_list_archived: {err}"))?
}

#[tauri::command]
fn project_agent_list_identities(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
) -> Result<ProjectAgentIdentityListing, String> {
    list_project_agent_identities(&manager, project_root.as_deref())
}

#[tauri::command]
fn project_agent_layout_load(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
) -> Result<Option<ProjectAgentLayoutFile>, String> {
    load_project_agent_layout(&manager, project_root.as_deref())
}

#[tauri::command]
fn project_agent_layout_save(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    table_slots: Vec<Option<String>>,
) -> Result<(), String> {
    save_project_agent_layout(&manager, project_root.as_deref(), &table_slots)
}

#[tauri::command]
async fn project_agent_invite_to_tavern(
    app: AppHandle,
    request: ProjectAgentInviteRequest,
) -> Result<ProjectAgentInviteResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        invite_project_agent_to_tavern(&manager, request)
    }).await.map_err(|err| format!("join project_agent_invite_to_tavern: {err}"))?
}

#[tauri::command]
fn project_agent_kage_bunshin(
    manager: State<'_, IntegrationManager>,
    request: ProjectAgentBunshinRequest,
) -> Result<ProjectAgentBunshinResult, String> {
    kage_bunshin_project_agent(&manager, request)
}

#[tauri::command]
async fn violet_room_sync(
    app: AppHandle,
    manager: State<'_, IntegrationManager>,
    agent_bus: State<'_, AgentBusManager>,
    watcher: State<'_, violet::VioletWatchManager>,
    request: violet::VioletRoomRequest,
) -> Result<violet::VioletRoomState, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    agent_bus
        .refresh_dispatch_watcher(&app, &project_root)
        .map_err(|err| err.to_string())?;
    let watcher_agent_ids = request
        .watch_agent_ids
        .clone()
        .or_else(|| request.agent_ids.clone());
    let watcher = watcher.inner().clone();
    let app_for_watch = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = violet::sync_project(&project_root, request)?;
        watcher.refresh_project(&app_for_watch, &project_root, watcher_agent_ids.as_deref())?;
        Ok(state)
    })
    .await
    .map_err(|err| format!("join Violet room sync task: {err}"))?
}

#[tauri::command]
async fn violet_room_read_cache(
    manager: State<'_, IntegrationManager>,
    request: violet::VioletRoomRequest,
) -> Result<violet::VioletRoomState, String> {
    if request.around.is_some()
        && request.project_root.as_deref().is_none_or(|root| root.trim().is_empty())
    {
        return Err("Room preview requires projectRoot".into());
    }
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || violet::read_cache(&project_root, request))
        .await
        .map_err(|err| format!("join Violet room cache task: {err}"))?
}

#[tauri::command]
async fn violet_room_search(
    request: violet::VioletRoomSearchRequest,
) -> Result<violet::VioletRoomSearchResult, String> {
    let root = request.project_root.trim();
    if root.is_empty() {
        return Err("Room search requires projectRoot".into());
    }
    let project_root = PathBuf::from(root);
    tauri::async_runtime::spawn_blocking(move || violet::search_room(&project_root, request))
        .await
        .map_err(|err| format!("join Violet room search task: {err}"))?
}

#[tauri::command]
async fn violet_summary_status(
    manager: State<'_, IntegrationManager>,
    request: violet::VioletSummaryRequest,
) -> Result<violet::VioletSummaryState, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || violet::summary_status(&project_root, request))
        .await
        .map_err(|err| format!("join Violet summary status task: {err}"))?
}

#[tauri::command]
async fn violet_summary_now(
    manager: State<'_, IntegrationManager>,
    request: violet::VioletSummaryRequest,
) -> Result<violet::VioletSummaryState, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || violet::summarize_now(&project_root, request))
        .await
        .map_err(|err| format!("join Violet summary task: {err}"))?
}

#[tauri::command]
async fn violet_summary_auto_run(
    manager: State<'_, IntegrationManager>,
    request: violet::VioletSummaryRequest,
) -> Result<violet::VioletSummaryState, String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || violet::summarize_auto(&project_root, request))
        .await
        .map_err(|err| format!("join Violet auto-summary task: {err}"))?
}

#[tauri::command]
async fn ember_dream_run_status(
    manager: State<'_, PtyManager>,
    request: dream_entry::RunStatusRequest,
) -> Result<Vec<dream_entry::RunStatus>, String> {
    let working = request.participants.iter().map(|participant| {
        if manager.agent_is_local(&participant.agent_id) {
            manager.agent_local_snapshot(&participant.agent_id)
                .is_ok_and(|snapshot| dream_entry::local_is_working(&snapshot, &participant.project_root))
        } else {
            request.working_agent_ids.contains(&participant.agent_id)
        }
    }).collect::<Vec<_>>();
    tauri::async_runtime::spawn_blocking(move || {
        let home = kota_home_dir();
        let entries = dream_entry::read_inbox(&home, false)?;
        Ok(request.participants.into_iter().zip(working).map(|(participant, working)| {
            let submitted = dream_entry::has_submitted(&home, &participant, &entries);
            dream_entry::RunStatus { agent_id: participant.agent_id, project_root: participant.project_root, submitted, working }
        }).collect())
    }).await.map_err(|error| format!("join Ember Dream status task: {error}"))?
}

#[tauri::command]
async fn ember_consolidate_dreams(
    manager: State<'_, IntegrationManager>,
    request: violet::EmberDreamConsolidateRequest,
) -> Result<violet::EmberDreamConsolidateState, String> {
    let mut project_roots = ember_project_roots(&request.project_roots);
    if project_roots.is_empty() {
        project_roots.push(resolve_project_root_for_listing(
            &manager,
            request.project_root.as_deref(),
        )?);
    }
    tauri::async_runtime::spawn_blocking(move || {
        violet::consolidate_ember_dreams(&project_roots, request)
    })
    .await
    .map_err(|err| format!("join Ember dream consolidation task: {err}"))?
}

/// The Dream countdown calls this without waiting for it. The export runs on a blocking
/// thread; its failures go to the debug log only.
#[tauri::command]
async fn ember_export_episodes(project_roots: Vec<String>) {
    let project_roots = ember_project_roots(&project_roots);
    let export =
        tauri::async_runtime::spawn_blocking(move || violet::export_ember_episodes(&project_roots));
    if let Err(err) = export.await {
        kota_debug_log(&format!("[ember] join episode export task: {err}"));
    }
}

/// The project roots an Ember request names: trimmed, blanks dropped, each once in order.
fn ember_project_roots(requested: &[String]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    requested
        .iter()
        .map(|root| root.trim())
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .filter(|root| seen.insert(root.clone()))
        .collect()
}

#[tauri::command]
fn violet_privacy_set(
    manager: State<'_, IntegrationManager>,
    request: violet::VioletPrivacyRequest,
) -> Result<(), String> {
    let project_root = resolve_project_root_for_listing(&manager, request.project_root.as_deref())?;
    violet::set_privacy(&project_root, request)
}

#[tauri::command]
async fn bartender_status(
    app: tauri::AppHandle,
    request: BartenderRequest,
) -> Result<bartender::BartenderStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let bartender = app.state::<BartenderManager>();
        let workspace = active_bartender_workspace(&manager, &request)?;
        bartender
            .refresh_dispatch_watcher(&app, Path::new(&workspace.local_root))
            .map_err(|err| err.to_string())?;
        bartender
            .watch_status(&app, &workspace)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bartender_status: {err}"))?
}

#[tauri::command]
async fn bartender_fetch(
    app: tauri::AppHandle,
    request: BartenderRequest,
) -> Result<bartender::BartenderFetchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let bartender = app.state::<BartenderManager>();
        let workspace = active_bartender_workspace(&manager, &request)?;
        bartender
            .fetch_github(&workspace)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bartender_fetch: {err}"))?
}

#[tauri::command]
async fn bartender_sync_local(
    app: tauri::AppHandle,
    manager: State<'_, IntegrationManager>,
    pty: State<'_, PtyManager>,
    agent_bus: State<'_, AgentBusManager>,
    request: BartenderRequest,
) -> Result<bartender::BartenderSyncResult, String> {
    let app_for_task = app.clone();
    let conflict_prompt = request.conflict_prompt.clone();
    let (workspace, result) = tauri::async_runtime::spawn_blocking(move || {
        let manager = app_for_task.state::<IntegrationManager>();
        let bartender = app_for_task.state::<BartenderManager>();
        let workspace = active_bartender_workspace(&manager, &request)?;
        bartender
            .refresh_dispatch_watcher(&app_for_task, Path::new(&workspace.local_root))
            .map_err(|err| err.to_string())?;
        let result = bartender
            .sync_local_with_progress(&app_for_task, &workspace)
            .map_err(|err| err.to_string())?;
        Ok::<_, String>((workspace, result))
    })
    .await
    .map_err(|err| format!("join bartender_sync_local: {err}"))??;
    if let Some(conflict) = result.conflicts.first() {
        deliver_bartender_conflict(
            &app,
            &manager,
            &pty,
            &agent_bus,
            &workspace,
            conflict,
            result.conflicts.len(),
            conflict_prompt.as_deref(),
        );
    }
    Ok(result)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BartenderSyncReceiptRequest {
    project_root: Option<String>,
    request_id: String,
}

#[tauri::command]
fn bartender_sync_receipt(
    manager: State<'_, IntegrationManager>,
    request: BartenderSyncReceiptRequest,
) -> Result<bartender::BartenderSyncReceipt, String> {
    let workspace = active_bartender_workspace(
        &manager,
        &BartenderRequest {
            project_root: request.project_root,
            conflict_prompt: None,
        },
    )?;
    bartender::sync_dispatch_receipt(Path::new(&workspace.local_root), &request.request_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn bartender_pull_from_github(
    app: tauri::AppHandle,
    request: BartenderRequest,
) -> Result<bartender::BartenderPullResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let bartender = app.state::<BartenderManager>();
        let workspace = active_bartender_workspace(&manager, &request)?;
        bartender
            .pull_from_github(&workspace)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bartender_pull_from_github: {err}"))?
}

#[tauri::command]
async fn bartender_push_to_github(
    app: tauri::AppHandle,
    request: BartenderRequest,
) -> Result<bartender::BartenderPushResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let bartender = app.state::<BartenderManager>();
        let workspace = active_bartender_workspace(&manager, &request)?;
        bartender
            .push_to_github(&workspace)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bartender_push_to_github: {err}"))?
}

#[tauri::command]
async fn bartender_route_pull_conflict(
    app: tauri::AppHandle,
    manager: State<'_, IntegrationManager>,
    pty: State<'_, PtyManager>,
    agent_bus: State<'_, AgentBusManager>,
    request: BartenderRoutePullConflictRequest,
) -> Result<bartender::BartenderRoutePullConflictResult, String> {
    let workspace = active_bartender_workspace(
        &manager,
        &BartenderRequest {
            project_root: request.project_root.clone(),
            conflict_prompt: None,
        },
    )?;
    if !workspace
        .agents
        .iter()
        .any(|agent| agent.agent_id == request.agent_id)
    {
        return Err("Selected agent is not in the active workspace.".into());
    }
    let status = app
        .state::<BartenderManager>()
        .status(&workspace)
        .map_err(|err| err.to_string())?;
    let source = Path::new(&workspace.source_dir);
    let source_head = git_output(source, &["rev-parse", "--verify", "HEAD"])
        .unwrap_or_else(|_| "unknown-source-head".into())
        .trim()
        .to_string();
    let upstream = format!("origin/{}", workspace.default_branch);
    let upstream_head = git_output(source, &["rev-parse", "--verify", &upstream])
        .unwrap_or_else(|_| "unknown-upstream-head".into())
        .trim()
        .to_string();
    let key = format!(
        "bartender-pull-conflict:{}:{}:{}",
        request.agent_id, source_head, upstream_head
    );
    let launch_request =
        resolve_project_agent_launch(&manager, Some(&workspace.source_dir), &request.agent_id).ok();
    let text = bartender_pull_conflict_prompt(
        &workspace,
        &request.agent_id,
        &source_head,
        &upstream,
        &upstream_head,
        request.pull_conflict_prompt.as_deref(),
    );
    let delivery = agent_bus
        .send_actor_message(
            &app,
            &pty,
            ActorMessage {
                project_root: bartender_actor_project_root(&workspace),
                actor_id: "bartender".into(),
                actor_name: "Bartender".into(),
                target_agent_id: request.agent_id.clone(),
                intent: "resolve-pull-conflict".into(),
                text,
                event_id: key.clone(),
                dedupe_key: Some(key),
                launch_request,
                terminal_timing: None,
                origin: message_origin::MessageOrigin::Bartender,
                soul_eligibility: None,
            },
        )
        .map_err(|err| err.to_string())?;
    let ok = delivery.submitted || delivery.duplicate;
    let message = if delivery.duplicate {
        format!(
            "Pull conflict task is already routed to {}.",
            request.agent_id
        )
    } else if delivery.submitted {
        format!("Routed pull conflict task to {}.", request.agent_id)
    } else {
        format!(
            "Could not route pull conflict task to {}: {}",
            request.agent_id,
            delivery
                .skipped_reason
                .as_deref()
                .unwrap_or("unknown reason")
        )
    };
    Ok(bartender::BartenderRoutePullConflictResult {
        ok,
        message,
        status,
    })
}

fn active_bartender_workspace(
    manager: &IntegrationManager,
    request: &BartenderRequest,
) -> Result<integrations::WorkspaceProject, String> {
    if let Some(project_root) = request
        .project_root
        .as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
    {
        let requested = Path::new(project_root);
        let workspaces = manager.list_workspaces().map_err(|err| err.to_string())?;
        for workspace in workspaces {
            if paths_same(Path::new(&workspace.local_root), requested)
                || paths_same(Path::new(&workspace.source_dir), requested)
                || paths_same(Path::new(&workspace.shared_dir), requested)
            {
                return Ok(workspace);
            }
        }
        return Err(format!(
            "No active GitHub workspace matches Bartender request `{project_root}`."
        ));
    }
    let workspace = manager
        .workspace_status()
        .active
        .ok_or_else(|| "No active GitHub workspace for Bartender.".to_string())?;
    Ok(workspace)
}

fn deliver_bartender_conflict(
    app: &AppHandle,
    manager: &IntegrationManager,
    pty: &PtyManager,
    agent_bus: &AgentBusManager,
    workspace: &integrations::WorkspaceProject,
    conflict: &bartender::BartenderConflict,
    conflict_count: usize,
    conflict_prompt: Option<&str>,
) {
    let room_head = git_output(
        Path::new(&workspace.source_dir),
        &["rev-parse", "--verify", "HEAD"],
    )
    .unwrap_or_else(|_| "unknown-room-head".into())
    .trim()
    .to_string();
    let commit = conflict.commit.as_deref().unwrap_or("unknown-commit");
    let key = format!(
        "bartender-conflict:{}:{}:{}",
        conflict.agent_id, commit, room_head
    );
    let launch_request =
        resolve_project_agent_launch(manager, Some(&workspace.local_root), &conflict.agent_id).ok();
    let text = bartender_conflict_prompt(workspace, conflict, &room_head, conflict_prompt);
    match agent_bus.send_actor_message(
        app,
        pty,
        ActorMessage {
            project_root: bartender_actor_project_root(workspace),
            actor_id: "bartender".into(),
            actor_name: "Bartender".into(),
            target_agent_id: conflict.agent_id.clone(),
            intent: "resolve-conflict".into(),
            text,
            event_id: key.clone(),
            dedupe_key: Some(key),
            launch_request,
            terminal_timing: None,
            origin: message_origin::MessageOrigin::Bartender,
            soul_eligibility: None,
        },
    ) {
        Ok(delivery) if delivery.duplicate => kota_debug_log(&format!(
            "[bartender] conflict task already routed to {}",
            conflict.agent_id
        )),
        Ok(delivery) if delivery.submitted => kota_debug_log(&format!(
            "[bartender] routed conflict task to {}{}",
            conflict.agent_id,
            if conflict_count > 1 {
                format!("; {} more conflict tasks pending", conflict_count - 1)
            } else {
                String::new()
            }
        )),
        Ok(delivery) => kota_debug_log(&format!(
            "[bartender] skipped conflict task for {}: {}",
            conflict.agent_id,
            delivery
                .skipped_reason
                .unwrap_or_else(|| "unknown reason".into())
        )),
        Err(err) => kota_debug_log(&format!(
            "[bartender] failed to route conflict to {}: {}",
            conflict.agent_id, err
        )),
    }
}

fn bartender_actor_project_root(workspace: &integrations::WorkspaceProject) -> PathBuf {
    workspace
        .local_root
        .trim()
        .is_empty()
        .then(|| PathBuf::from(&workspace.source_dir))
        .unwrap_or_else(|| PathBuf::from(&workspace.local_root))
}

fn bartender_conflict_prompt(
    workspace: &integrations::WorkspaceProject,
    conflict: &bartender::BartenderConflict,
    room_head: &str,
    configured_prompt: Option<&str>,
) -> String {
    let commit = conflict.commit.as_deref().unwrap_or("unknown");
    let instruction = configured_prompt
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Inspect the conflict state, explain the competing changes, and resolve only files owned by your current task.");
    format!(
        "{instruction}\n\nYour commit `{commit}` conflicts while I sync `{}` into room HEAD `{room_head}`.\n\nRebase your agent branch onto the exact room HEAD `{room_head}`, resolving conflicts during the rebase — do not merge the room HEAD into your branch; Bartender can only replay a linear history. Leave the worktree clean, then retry sync. If the rebase cannot safely preserve the intended result, stop and reply with the product decision you need. Never edit the room/source worktree.\n\nGit said:\n{}",
        workspace.repo_full_name,
        conflict.message.trim()
    )
}

fn bartender_pull_conflict_prompt(
    workspace: &integrations::WorkspaceProject,
    agent_id: &str,
    source_head: &str,
    upstream: &str,
    upstream_head: &str,
    configured_prompt: Option<&str>,
) -> String {
    let instruction = configured_prompt
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Resolve the conflict between GitHub upstream changes and the local room version. Inspect the competing changes, update only the files needed for your assigned task, commit the fix in the source worktree, and do not edit agent worktrees.");
    format!(
        "{instruction}\n\nHuman selected you to resolve a GitHub pull conflict for `{}`.\n\nSource worktree: `{}`\nAssigned agent: `{agent_id}`\nLocal source HEAD before/at conflict: `{source_head}`\nGitHub upstream: `{upstream}` at `{upstream_head}`\n\nThe source worktree may be in an active Git merge conflict. Run `git -C \"{}\" status`, resolve the conflict in the source worktree, stage the resolved files, and commit the merge. Do not edit other agents' worktrees for this task. If the product decision is ambiguous, ask in chat instead of guessing.",
        workspace.repo_full_name,
        workspace.source_dir,
        workspace.source_dir,
    )
}

fn git_output(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| format!("spawn git {}: {err}", args.join(" ")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    Err(format!(
        "git {} failed: {}{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn sanitize_tavern_hero_id(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.trim_matches('_').is_empty() {
        "hero".into()
    } else {
        sanitized
    }
}

fn kota_home_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Kota")
}

fn default_dreams_markdown() -> &'static str {
    "# Dreams\n\n\
Dreams are what Kota has learned about the user in the past: durable preferences, fun facts, user-life context, recurring workflows, and open threads that help future agents continue naturally.\n\n\
## Active Dreams\n\
- _No dream entries yet._\n\n\
## Last Dream\n\
- Never\n"
}

fn ensure_dreams_projection(account_dreams: &Path, project_dreams: &Path) -> Result<bool, String> {
    if let Ok(meta) = fs::symlink_metadata(project_dreams) {
        if meta.file_type().is_symlink() {
            replace_symlink(account_dreams, project_dreams)?;
            return Ok(true);
        }
        return Ok(false);
    }
    replace_symlink(account_dreams, project_dreams)?;
    Ok(true)
}

fn account_rules_dir() -> PathBuf {
    kota_home_dir().join("rules")
}

const DEFAULT_ACCOUNT_USER_NAME: &str = "User";
const DEFAULT_ACCOUNT_USER_AVATAR_ID: &str = "user-default";

fn account_user_identity_path() -> PathBuf {
    kota_home_dir().join("heroes").join("account-user.json")
}

fn default_account_user_identity() -> AccountUserIdentity {
    AccountUserIdentity {
        name: DEFAULT_ACCOUNT_USER_NAME.into(),
        avatar_id: Some(DEFAULT_ACCOUNT_USER_AVATAR_ID.into()),
    }
}

fn normalize_account_user_identity(mut identity: AccountUserIdentity) -> AccountUserIdentity {
    let name = identity.name.trim();
    identity.name = if name.is_empty() {
        DEFAULT_ACCOUNT_USER_NAME.into()
    } else {
        name.to_string()
    };
    identity.avatar_id = identity
        .avatar_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| Some(DEFAULT_ACCOUNT_USER_AVATAR_ID.into()));
    identity
}

fn load_account_user_identity() -> Result<AccountUserIdentity, String> {
    let path = account_user_identity_path();
    if !path.exists() {
        // Only the sync worker owns the observed-file catalog; UI reads keep
        // their existing first-use default behavior outside that thread.
        if adapter_sync::account_identity_was_present() {
            return Err(format!(
                "account identity missing; preserve existing adapters: {}",
                path.display()
            ));
        }
        return Ok(default_account_user_identity());
    }
    let bytes = fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let identity: AccountUserIdentity =
        serde_json::from_slice(&bytes).map_err(|err| format!("parse {}: {err}", path.display()))?;
    Ok(normalize_account_user_identity(identity))
}

fn save_account_user_identity(
    identity: AccountUserIdentity,
) -> Result<AccountUserIdentity, String> {
    let identity = normalize_account_user_identity(identity);
    let path = account_user_identity_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    adapter_sync::write_if_changed(
        &path,
        &serde_json::to_vec_pretty(&identity).map_err(|err| err.to_string())?,
    )?;
    Ok(identity)
}

fn project_rules_dir_from_request(
    project_root: Option<&str>,
    rules_dir: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(rules_dir) = rules_dir.map(str::trim).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(rules_dir));
    }
    let root = project_root
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "project root is required to read project rules".to_string())?;
    Ok(project_rules_dir(Path::new(root)))
}

fn account_skills_dir() -> PathBuf {
    kota_home_dir().join("skills")
}

const MAX_ACCOUNT_SKILL_ZIP_BYTES: usize = 32 * 1024 * 1024;
const MAX_ACCOUNT_SKILL_UNPACKED_BYTES: u64 = 96 * 1024 * 1024;
const MAX_ACCOUNT_SKILL_FILE_COUNT: usize = 1000;

struct BundledAccountRule {
    file_name: &'static str,
    content: &'static str,
}

struct BundledSkillFile {
    path: &'static str,
    content: &'static [u8],
}

struct BundledAccountSkill {
    id: &'static str,
    files: &'static [BundledSkillFile],
}

const BUNDLED_ACCOUNT_RULES: &[BundledAccountRule] = &[
    BundledAccountRule {
        file_name: "account-language-always.md",
        content: include_str!("../defaults/account-rules/account-language-always.md"),
    },
    BundledAccountRule {
        file_name: "rules-for-coding.md",
        content: include_str!("../defaults/account-rules/rules-for-coding.md"),
    },
];

const BUNDLED_ACCOUNT_SKILLS: &[BundledAccountSkill] = &[
    BundledAccountSkill {
        id: "frontend-design",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_bytes!("../defaults/account-skills/frontend-design/SKILL.md"),
            },
            BundledSkillFile {
                path: "LICENSE.txt",
                content: include_bytes!("../defaults/account-skills/frontend-design/LICENSE.txt"),
            },
        ],
    },
    BundledAccountSkill {
        id: "github",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_bytes!("../defaults/account-skills/github/SKILL.md"),
            },
            BundledSkillFile {
                path: "agents/openai.yaml",
                content: include_bytes!("../defaults/account-skills/github/agents/openai.yaml"),
            },
            BundledSkillFile {
                path: "assets/github-small.svg",
                content: include_bytes!(
                    "../defaults/account-skills/github/assets/github-small.svg"
                ),
            },
            BundledSkillFile {
                path: "assets/github.png",
                content: include_bytes!("../defaults/account-skills/github/assets/github.png"),
            },
        ],
    },
    BundledAccountSkill {
        id: "skill-creator",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_bytes!("../defaults/account-skills/skill-creator/SKILL.md"),
            },
            BundledSkillFile {
                path: "LICENSE.txt",
                content: include_bytes!("../defaults/account-skills/skill-creator/LICENSE.txt"),
            },
            BundledSkillFile {
                path: "agents/analyzer.md",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/agents/analyzer.md"
                ),
            },
            BundledSkillFile {
                path: "agents/comparator.md",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/agents/comparator.md"
                ),
            },
            BundledSkillFile {
                path: "agents/grader.md",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/agents/grader.md"
                ),
            },
            BundledSkillFile {
                path: "assets/eval_review.html",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/assets/eval_review.html"
                ),
            },
            BundledSkillFile {
                path: "eval-viewer/generate_review.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/eval-viewer/generate_review.py"
                ),
            },
            BundledSkillFile {
                path: "eval-viewer/viewer.html",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/eval-viewer/viewer.html"
                ),
            },
            BundledSkillFile {
                path: "references/schemas.md",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/references/schemas.md"
                ),
            },
            BundledSkillFile {
                path: "scripts/__init__.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/__init__.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/aggregate_benchmark.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/aggregate_benchmark.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/generate_report.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/generate_report.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/improve_description.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/improve_description.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/package_skill.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/package_skill.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/quick_validate.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/quick_validate.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/run_eval.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/run_eval.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/run_loop.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/run_loop.py"
                ),
            },
            BundledSkillFile {
                path: "scripts/utils.py",
                content: include_bytes!(
                    "../defaults/account-skills/skill-creator/scripts/utils.py"
                ),
            },
        ],
    },
];

const LEGACY_CODING_KARPATHY_RULE: &str = r#"---
load_policy: on-demand
task_trigger: coding, debugging, refactoring, testing, reviewing, implementing, or modifying code
source: https://github.com/multica-ai/andrej-karpathy-skills/blob/main/CLAUDE.md
---

# Coding Taste And Execution

Read this before substantial coding work.

- Optimize for simple, boring, maintainable code that solves the actual request.
- Keep the change narrow. Avoid speculative abstractions and unrelated cleanup.
- Inspect the existing code first, then follow its local patterns.
- Preserve user or teammate edits. Re-read files before patching when the worktree may be dirty.
- Define a concrete done condition and verify it with the most relevant test or build.
- When tradeoffs matter, state them briefly and choose the option that keeps future maintenance cheapest.
"#;
const LEGACY_CODING_KOTA_RULE: &str = r#"---
load_policy: on-demand
task_trigger: Kota app implementation, UI work, runtime debugging, packaging, or test-app flows
---

# Kota Coding Defaults

- Do not give time estimates unless the user explicitly asks for scheduling.
- Do not choose temporary solutions by default.
- Prefer simple, elegant, long-term maintainable solutions.
- Keep UI changes aligned with Kota's existing design system.
- For test builds, use the app's established debug packaging flow and report what to verify manually.
"#;
const FACTORY_HERO_GHOST: &str = "Prefer concrete file references and clear handoff notes.\nPreserve unknown changes from the user or other agents.\nDo not revert another agent's work unless explicitly requested.\nConcise, precise, and occasionally offer some emotional value.";
const ADAPTER_GHOST_INTRO: &str =
    "Ghost is the persona you inherit from your source hero. You may iterate your Ghost for this project.";

fn ensure_default_account_rules(overwrite: bool) -> Result<(), String> {
    let dir = account_rules_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    migrate_legacy_default_account_rules(&dir)?;
    for rule in BUNDLED_ACCOUNT_RULES {
        let path = dir.join(rule.file_name);
        if path.exists() && !overwrite {
            continue;
        }
        fs::write(&path, rule.content).map_err(|err| format!("write {}: {err}", path.display()))?;
    }
    Ok(())
}

fn reset_account_rules_to_factory() -> Result<(), String> {
    let dir = account_rules_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    for entry in fs::read_dir(&dir).map_err(|err| format!("read {}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
            fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
        }
    }
    ensure_default_account_rules(true)
}

fn ensure_default_account_skills(overwrite: bool) -> Result<(), String> {
    let dir = account_skills_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    for skill in BUNDLED_ACCOUNT_SKILLS {
        let path = dir.join(skill.id);
        if path.exists() && !overwrite {
            continue;
        }
        write_bundled_account_skill(skill, overwrite)?;
    }
    Ok(())
}

fn write_bundled_account_skill(skill: &BundledAccountSkill, overwrite: bool) -> Result<(), String> {
    let skill_id = sanitize_skill_id(skill.id)?;
    let dir = account_skills_dir().join(&skill_id);
    if overwrite {
        remove_account_skill_dir(&dir)?;
    }
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    for file in skill.files {
        let rel = Path::new(file.path);
        if rel.components().count() == 0
            || rel
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(format!("invalid bundled skill path: {}", file.path));
        }
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        fs::write(&path, file.content).map_err(|err| format!("write {}: {err}", path.display()))?;
    }
    Ok(())
}

fn remove_account_skill_dir(path: &Path) -> Result<(), String> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path).map_err(|err| format!("remove {}: {err}", path.display()))
    } else {
        fs::remove_file(path).map_err(|err| format!("remove {}: {err}", path.display()))
    }
}

fn migrate_legacy_default_account_rules(dir: &Path) -> Result<(), String> {
    for (file_name, content) in [
        ("coding-karpathy.md", LEGACY_CODING_KARPATHY_RULE),
        ("coding-kota.md", LEGACY_CODING_KOTA_RULE),
    ] {
        let path = dir.join(file_name);
        if !path.exists() {
            continue;
        }
        let current =
            fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        if current.trim() == content.trim() {
            fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
        }
    }
    Ok(())
}

fn migrate_legacy_factory_ghost_files() -> Result<usize, String> {
    let heroes_dir = kota_home_dir().join("heroes");
    if !heroes_dir.exists() {
        return Ok(0);
    }
    let mut changed = 0;
    for entry in
        fs::read_dir(&heroes_dir).map_err(|err| format!("read {}: {err}", heroes_dir.display()))?
    {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", heroes_dir.display()))?;
        let path = entry.path().join("GHOST.md");
        if !path.is_file() {
            continue;
        }
        let text =
            fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        if !is_legacy_factory_ghost_text(strip_adapter_ghost_intro(&text)) {
            continue;
        }
        fs::write(&path, FACTORY_HERO_GHOST)
            .map_err(|err| format!("write {}: {err}", path.display()))?;
        changed += 1;
    }
    Ok(changed)
}

fn migrate_legacy_workspace_adapter_ghosts() -> Result<usize, String> {
    let workspaces_dir = kota_home_dir().join("Workspaces");
    if !workspaces_dir.exists() {
        return Ok(0);
    }
    let mut changed = 0;
    for project in fs::read_dir(&workspaces_dir)
        .map_err(|err| format!("read {}: {err}", workspaces_dir.display()))?
    {
        let project =
            project.map_err(|err| format!("read {} entry: {err}", workspaces_dir.display()))?;
        let agent_workspaces = project.path().join(".agent-workspaces");
        if !agent_workspaces.is_dir() {
            continue;
        }
        for agent in fs::read_dir(&agent_workspaces)
            .map_err(|err| format!("read {}: {err}", agent_workspaces.display()))?
        {
            let agent =
                agent.map_err(|err| format!("read {} entry: {err}", agent_workspaces.display()))?;
            let agent_dir = agent.path();
            for file_name in ["CLAUDE.md", "AGENTS.md", "GEMINI.md"] {
                let path = agent_dir.join(file_name);
                if !path.is_file() {
                    continue;
                }
                let text = fs::read_to_string(&path)
                    .map_err(|err| format!("read {}: {err}", path.display()))?;
                let Some(ghost) = extract_adapter_ghost_raw(&text) else {
                    continue;
                };
                if !is_legacy_factory_ghost_text(&ghost) {
                    continue;
                }
                let next = replace_adapter_ghost(&text, FACTORY_HERO_GHOST)?;
                fs::write(&path, next).map_err(|err| format!("write {}: {err}", path.display()))?;
                changed += 1;
            }
        }
    }
    Ok(changed)
}

fn project_memory_dir(root: &Path) -> PathBuf {
    root.join("project-memory")
}

fn project_rules_dir(root: &Path) -> PathBuf {
    root.join("project-rules")
}

fn tavern_hero_dir(hero_id: &str) -> PathBuf {
    kota_home_dir()
        .join("heroes")
        .join(sanitize_tavern_hero_id(hero_id))
}

fn user_avatar_dir() -> PathBuf {
    kota_home_dir().join("avatars")
}

fn read_user_avatar_index(dir: &Path) -> Result<Vec<StoredUserHeroAvatar>, String> {
    let path = dir.join("avatars.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    serde_json::from_slice(
        &fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()))?,
    )
    .map_err(|err| format!("parse {}: {err}", path.display()))
}

fn write_user_avatar_index(dir: &Path, items: &[StoredUserHeroAvatar]) -> Result<(), String> {
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    let path = dir.join("avatars.json");
    fs::write(
        &path,
        serde_json::to_vec_pretty(items).map_err(|err| err.to_string())?,
    )
    .map_err(|err| format!("write {}: {err}", path.display()))?;
    bbs_sync::roster::runtime::local_changed();
    Ok(())
}

fn load_user_hero_avatars() -> Result<Vec<UserHeroAvatar>, String> {
    let dir = user_avatar_dir();
    load_user_hero_avatars_from(&dir)
}

fn load_user_hero_avatars_from(dir: &Path) -> Result<Vec<UserHeroAvatar>, String> {
    let index = read_user_avatar_index(dir)?;
    let original_count = index.len();
    let mut out = Vec::new();
    let mut retained = Vec::new();
    for item in index {
        let path = dir.join(&item.file_name);
        if !path.exists() {
            continue;
        }
        let bytes = fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        let data_url = format!(
            "data:{};base64,{}",
            item.mime,
            general_purpose::STANDARD.encode(&bytes)
        );
        out.push(UserHeroAvatar {
            id: item.id.clone(),
            label: item.label.clone(),
            data_url,
            created_at: item.created_at.clone(),
            path: Some(path.display().to_string()),
            mime: Some(item.mime.clone()),
            size_bytes: bytes.len(),
        });
        retained.push(item);
    }
    if retained.len() != original_count {
        write_user_avatar_index(dir, &retained)?;
    }
    Ok(out)
}

fn save_user_hero_avatar(request: HeroAvatarSaveRequest) -> Result<UserHeroAvatar, String> {
    save_user_hero_avatar_in(&user_avatar_dir(), request)
}

fn save_user_hero_avatar_in(
    dir: &Path,
    request: HeroAvatarSaveRequest,
) -> Result<UserHeroAvatar, String> {
    let (mime, bytes, ext) = decode_avatar_data_url(&request.data_url)?;
    if bytes.len() > 600_000 {
        return Err("avatar image is still too large after compression".into());
    }
    let requested_id = request
        .id
        .as_deref()
        .filter(|value| value.starts_with("user:"))
        .map(str::to_string);
    let content_hash = sha256_hex(&bytes);
    let mut index = read_user_avatar_index(dir)?;

    if requested_id.is_none() {
        if let Some(existing_id) =
            stored_avatar_id_for_content(dir, &index, &content_hash, bytes.len())?
        {
            return load_user_hero_avatars_from(dir)?
                .into_iter()
                .find(|avatar| avatar.id == existing_id)
                .ok_or_else(|| "stored avatar was not readable".to_string());
        }
    }

    let id = requested_id.unwrap_or_else(|| format!("user:sha256-{content_hash}"));
    if let Some(existing) = index.iter().find(|item| item.id == id) {
        if stored_avatar_has_content(dir, existing, &content_hash, bytes.len())? {
            return load_user_hero_avatars_from(dir)?
                .into_iter()
                .find(|avatar| avatar.id == id)
                .ok_or_else(|| "stored avatar was not readable".to_string());
        }
    }

    let stem = sanitize_tavern_hero_id(id.trim_start_matches("user:"));
    let file_name = format!("{stem}.{ext}");
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    let path = dir.join(&file_name);
    fs::write(&path, &bytes).map_err(|err| format!("write {}: {err}", path.display()))?;

    index.retain(|item| item.id != id);
    let label = request.label.trim();
    let item = StoredUserHeroAvatar {
        id: id.clone(),
        label: if label.is_empty() {
            "Avatar".into()
        } else {
            label.chars().take(40).collect()
        },
        file_name,
        mime: mime.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        size_bytes: bytes.len(),
    };
    index.push(item);
    index.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    write_user_avatar_index(dir, &index)?;
    Ok(load_user_hero_avatars_from(dir)?
        .into_iter()
        .find(|avatar| avatar.id == id)
        .ok_or_else(|| "saved avatar was not readable".to_string())?)
}

fn stored_avatar_id_for_content(
    dir: &Path,
    index: &[StoredUserHeroAvatar],
    content_hash: &str,
    size_bytes: usize,
) -> Result<Option<String>, String> {
    for item in index {
        if stored_avatar_has_content(dir, item, content_hash, size_bytes)? {
            return Ok(Some(item.id.clone()));
        }
    }
    Ok(None)
}

fn stored_avatar_has_content(
    dir: &Path,
    item: &StoredUserHeroAvatar,
    content_hash: &str,
    size_bytes: usize,
) -> Result<bool, String> {
    if item.size_bytes != 0 && item.size_bytes != size_bytes {
        return Ok(false);
    }
    let path = dir.join(&item.file_name);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    Ok(bytes.len() == size_bytes && sha256_hex(&bytes) == content_hash)
}

fn delete_user_hero_avatar(avatar_id: &str) -> Result<(), String> {
    if !avatar_id.starts_with("user:") {
        return Err("only uploaded user avatars can be deleted".into());
    }
    let references = tavern_avatar_references(avatar_id)?;
    if !references.is_empty() {
        return Err(format!("avatar is still used by {}", references.join(", ")));
    }
    let dir = user_avatar_dir();
    let mut next = Vec::new();
    for item in read_user_avatar_index(&dir)? {
        if item.id == avatar_id {
            let path = dir.join(&item.file_name);
            if path.exists() {
                fs::remove_file(&path)
                    .map_err(|err| format!("delete {}: {err}", path.display()))?;
            }
        } else {
            next.push(item);
        }
    }
    write_user_avatar_index(&dir, &next)
}

fn tavern_avatar_references(avatar_id: &str) -> Result<Vec<String>, String> {
    let mut references = Vec::new();
    let account_user = load_account_user_identity()?;
    if account_user.avatar_id.as_deref() == Some(avatar_id) {
        references.push(account_user.name);
    }
    for profile in load_all_tavern_hero_profiles()? {
        if profile.avatar_id.as_deref() == Some(avatar_id) && !profile.dismissed {
            references.push(profile.name);
        }
    }
    Ok(references)
}

fn decode_avatar_data_url(data_url: &str) -> Result<(String, Vec<u8>, &'static str), String> {
    let (header, payload) = data_url
        .split_once(',')
        .ok_or_else(|| "avatar image must be a data URL".to_string())?;
    let mime = header
        .strip_prefix("data:")
        .and_then(|value| value.split(';').next())
        .ok_or_else(|| "avatar data URL is missing a MIME type".to_string())?;
    let ext = match mime {
        "image/webp" => "webp",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        other => return Err(format!("unsupported avatar image type: {other}")),
    };
    let bytes = general_purpose::STANDARD
        .decode(payload)
        .map_err(|err| format!("decode avatar image: {err}"))?;
    if bytes.is_empty() {
        return Err("avatar image is empty".into());
    }
    Ok((mime.to_string(), bytes, ext))
}

fn save_tavern_hero_profile(profile: &TavernHeroProfileDraft) -> Result<(), String> {
    save_tavern_hero_profile_in(&kota_home_dir().join("heroes"), profile)
}

fn save_tavern_hero_profile_in(heroes_root: &Path, profile: &TavernHeroProfileDraft) -> Result<(), String> {
    let dir = heroes_root.join(sanitize_tavern_hero_id(&profile.hero_id));
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    fs::write(dir.join("GHOST.md"), &profile.ghost)
        .map_err(|err| format!("write GHOST.md for {}: {err}", profile.hero_id))?;
    fs::write(dir.join("SHELL.yaml"), &profile.shell)
        .map_err(|err| format!("write SHELL.yaml for {}: {err}", profile.hero_id))?;
    fs::write(
        dir.join("hero.json"),
        serde_json::to_vec_pretty(profile).map_err(|err| err.to_string())?,
    )
    .map_err(|err| format!("write hero.json for {}: {err}", profile.hero_id))?;
    Ok(())
}

fn delete_tavern_hero(hero_id: &str) -> Result<(), String> {
    let dir = tavern_hero_dir(hero_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|err| format!("remove {}: {err}", dir.display()))?;
    }
    Ok(())
}

fn load_tavern_hero_profile(dir: &Path) -> Result<Option<TavernHeroProfileDraft>, String> {
    let meta_path = dir.join("hero.json");
    if !meta_path.exists() {
        return Ok(None);
    }
    let mut profile: TavernHeroProfileDraft = serde_json::from_slice(
        &fs::read(&meta_path).map_err(|err| format!("read {}: {err}", meta_path.display()))?,
    )
    .map_err(|err| format!("parse {}: {err}", meta_path.display()))?;
    let ghost_path = dir.join("GHOST.md");
    if ghost_path.exists() {
        profile.ghost = fs::read_to_string(&ghost_path)
            .map_err(|err| format!("read {}: {err}", ghost_path.display()))?;
    }
    let shell_path = dir.join("SHELL.yaml");
    if shell_path.exists() {
        profile.shell = fs::read_to_string(&shell_path)
            .map_err(|err| format!("read {}: {err}", shell_path.display()))?;
    }
    Ok(Some(profile))
}

fn ensure_unique_tavern_profiles_for_save(
    profiles: &[TavernHeroProfileDraft],
) -> Result<(), String> {
    let mut request_ids = std::collections::HashSet::new();
    let mut request_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for profile in profiles {
        request_ids.insert(profile.hero_id.clone());
        if !tavern_profile_reserves_display_name(profile) {
            continue;
        }
        let key = tavern_display_name_key(&profile.name);
        if key.is_empty() {
            return Err("hero name cannot be empty".into());
        }
        if let Some(existing) = request_names.insert(key, profile.name.clone()) {
            return Err(format!("hero name already exists in Tavern: {}", existing));
        }
    }

    let heroes_root = kota_home_dir().join("heroes");
    if !heroes_root.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(&heroes_root).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(profile) = load_tavern_hero_profile(&path).map_err(|err| err.to_string())? else {
            continue;
        };
        if request_ids.contains(&profile.hero_id) || !tavern_profile_reserves_display_name(&profile)
        {
            continue;
        }
        let key = tavern_display_name_key(&profile.name);
        if request_names.contains_key(&key) {
            return Err(format!(
                "hero name already exists in Tavern: {}",
                profile.name
            ));
        }
    }
    Ok(())
}

fn tavern_profile_reserves_display_name(profile: &TavernHeroProfileDraft) -> bool {
    !profile.dismissed
}

fn tavern_display_name_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

// ----- Kota My Soul: heroes that follow an incarnation (SOUL-PLAN v4 §17, CONTRACT-REINCARNATION v2) -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TavernHeroSourceState {
    /// Made in Tavern or shipped with it: no source, nothing changes.
    Native,
    /// Follows a living incarnation: Ghost, SHELL, skills and name are read from it.
    Linked,
    /// The incarnation was dismissed; its final files and soul are kept here, writable.
    Relic,
    /// The source directory is gone (moved by hand): the invitation snapshot stands, no soul.
    Dangling,
}

impl TavernHeroSourceState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Linked => "linked",
            Self::Relic => "relic",
            Self::Dangling => "dangling",
        }
    }
}

/// TEXTS-FOR-REVIEW.md §J.4.
const TAVERN_SOURCE_UNREACHABLE: &str =
    "Source incarnation is no longer reachable. Recruiting uses the invitation snapshot without its under-table.";
/// User-visible copy (座山雕 draft, 老无 to approve); the cause follows in brackets.
const RELIC_KEEP_FAILED: &str = "Could not save this incarnation's soul to the Tavern.";

/// `<root>/.agent-workspaces/<agent id>` is where every incarnation lives.
fn tavern_source_project_root(source: &TavernHeroSource) -> Option<PathBuf> {
    Path::new(&source.agent_cwd).parent().and_then(Path::parent).map(Path::to_path_buf)
}

fn tavern_source_reachable(source: &TavernHeroSource) -> bool {
    read_yaml_mapping(&Path::new(&source.agent_cwd).join("agent.yaml")).is_ok()
}

/// Computed on every read, never stored (座山雕 10-15: an archived source is still linked).
fn tavern_hero_source_state(profile: &TavernHeroProfileDraft) -> TavernHeroSourceState {
    match &profile.source {
        None => TavernHeroSourceState::Native,
        Some(source) if source.dismissed_at.is_some() => TavernHeroSourceState::Relic,
        Some(source) if tavern_source_reachable(source) => TavernHeroSourceState::Linked,
        Some(_) => TavernHeroSourceState::Dangling,
    }
}

/// The name the rest of the App shows for the source project: its registered id, else its folder.
fn tavern_source_project_name(source: &TavernHeroSource) -> String {
    source
        .project_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| {
            tavern_source_project_root(source)
                .and_then(|root| root.file_name().map(|name| name.to_string_lossy().into_owned()))
        })
        .unwrap_or_else(|| "Project".into())
}

/// What Tavern lists: the saved profile plus the derived source fields. A save echoing
/// them changes nothing (`TavernHeroProfileDraft` does not read them).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavernHeroListing {
    #[serde(flatten)]
    profile: TavernHeroProfileDraft,
    source_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_project_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_reason: Option<String>,
}

/// The fields a hero takes from its incarnation: live for a linked hero, final for a relic.
#[derive(Clone, Debug)]
struct SourceSnapshot {
    agent_id: String,
    display_name: String,
    name_fields: Option<ProjectAgentNameFieldsWire>,
    provider: String,
    model: String,
    effort: Option<String>,
    auto_route: Option<local_rpc::auto_route::Group>,
    avatar_id: Option<String>,
    skills: Vec<String>,
    ghost: String,
    shell_path: String,
}

impl SourceSnapshot {
    fn from_detail(detail: &ProjectAgentDetail) -> Self {
        Self {
            agent_id: detail.agent_id.clone(),
            display_name: detail.display_name.clone(),
            name_fields: detail.name_fields.clone(),
            provider: detail.provider.clone(),
            model: detail.model.clone(),
            effort: detail.effort.clone(),
            auto_route: detail.auto_route.clone(),
            avatar_id: detail.avatar_id.clone(),
            skills: detail.skills.clone(),
            ghost: detail.ghost.clone(),
            shell_path: detail.shell_path.clone(),
        }
    }

    fn apply(&self, profile: &mut TavernHeroProfileDraft) -> Result<(), String> {
        profile.name = self.display_name.clone();
        profile.name_fields = self.name_fields.clone();
        profile.provider = self.provider.clone();
        profile.model = self.model.clone();
        profile.effort = self.effort.clone();
        profile.auto_route = self.auto_route.clone();
        profile.avatar_id = self.avatar_id.clone();
        profile.skills = self.skills.clone();
        profile.ghost = self.ghost.clone();
        // The manual String choice and the other shells' settings are this agent's own state; a hero never takes them.
        profile.shell = without_agent_choices(&fs::read_to_string(&self.shell_path)
            .map_err(|err| format!("read {}: {err}", self.shell_path))?);
        Ok(())
    }
}

/// A linked hero's incarnation, read without repairs.
fn linked_source_snapshot(manager: &IntegrationManager, source: &TavernHeroSource) -> Result<SourceSnapshot, String> {
    let root = tavern_source_project_root(source)
        .ok_or_else(|| "source incarnation has no project root".to_string())?;
    let detail = load_project_agent_detail_with_repairs(
        manager,
        Some(&root.to_string_lossy()),
        &source.agent_id,
        false,
    )?;
    Ok(SourceSnapshot::from_detail(&detail))
}

fn tavern_hero_listing(manager: &IntegrationManager, mut profile: TavernHeroProfileDraft) -> TavernHeroListing {
    let mut state = tavern_hero_source_state(&profile);
    if state == TavernHeroSourceState::Linked {
        let source = profile.source.clone().expect("a linked hero has a source");
        if let Err(error) = linked_source_snapshot(manager, &source).and_then(|live| live.apply(&mut profile)) {
            kota_debug_log(&format!("[tavern] hero {} follows an unreadable incarnation: {error}", profile.hero_id));
            state = TavernHeroSourceState::Dangling;
        }
    }
    let source_project_name = profile.source.as_ref().map(tavern_source_project_name);
    let source_reason =
        (state == TavernHeroSourceState::Dangling).then(|| TAVERN_SOURCE_UNREACHABLE.to_string());
    TavernHeroListing { profile, source_state: state.as_str().into(), source_project_name, source_reason }
}

/// What a save may change on a hero that follows an incarnation: only the Tavern flags
/// while the incarnation lives (or is merely unreachable); everything once it is a relic.
/// `source` always comes from the saved file: the UI never carries it.
fn tavern_profile_for_save_in(heroes_root: &Path, incoming: TavernHeroProfileDraft) -> Result<TavernHeroProfileDraft, String> {
    let Some(saved) = load_tavern_hero_profile(&heroes_root.join(sanitize_tavern_hero_id(&incoming.hero_id)))? else {
        return Ok(incoming);
    };
    let Some(source) = saved.source.clone() else {
        return Ok(incoming);
    };
    if source.dismissed_at.is_some() {
        return Ok(TavernHeroProfileDraft { source: Some(source), ..incoming });
    }
    Ok(TavernHeroProfileDraft { archived: incoming.archived, dismissed: incoming.dismissed, ..saved })
}

/// Where a new incarnation's soul and provenance come from.
#[derive(Clone, Debug)]
struct IncarnationLineage {
    /// An agent CWD or a Tavern hero directory holding `under-table/`; None carries nothing.
    soul: Option<PathBuf>,
    project_id: Option<String>,
    agent_id: String,
}

/// How a Tavern recruit lands by the hero's state: linked re-snapshots the incarnation
/// and brings its soul; relic brings the soul kept in Tavern; dangling and native recruit
/// from the saved snapshot alone.
fn tavern_recruit_lineage(
    manager: &IntegrationManager,
    mut request: TavernIncarnateHeroRequest,
) -> Result<(TavernIncarnateHeroRequest, Option<IncarnationLineage>), String> {
    let hero_dir = tavern_hero_dir(&request.template_id);
    let Some(saved) = load_tavern_hero_profile(&hero_dir)? else {
        return Ok((request, None));
    };
    let Some(source) = saved.source.clone() else {
        return Ok((request, None));
    };
    let provenance = |soul: Option<PathBuf>| IncarnationLineage {
        soul,
        project_id: source.project_id.clone(),
        agent_id: source.agent_id.clone(),
    };
    let lineage = match tavern_hero_source_state(&saved) {
        TavernHeroSourceState::Linked => match linked_source_snapshot(manager, &source) {
            Ok(live) => {
                let mut fresh = saved.clone();
                live.apply(&mut fresh)?;
                request.profile = fresh;
                let cwd = PathBuf::from(&source.agent_cwd);
                provenance(soul::carry::has_soul(&cwd).then_some(cwd))
            }
            Err(_) => provenance(None),
        },
        TavernHeroSourceState::Relic => provenance(soul::carry::has_soul(&hero_dir).then_some(hero_dir)),
        TavernHeroSourceState::Native | TavernHeroSourceState::Dangling => provenance(None),
    };
    Ok((request, Some(lineage)))
}

fn carry_soul_into(ctx: &IncarnationContext, from: &Path) -> Result<(), String> {
    let slug = soul::project_slug(ctx.project_id.as_deref(), Some(&ctx.project_root))
        .unwrap_or_else(|| "project".into());
    let name = ctx
        .project_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| slug.clone());
    soul::carry::carry(
        from,
        &ctx.cwd,
        Some(soul::carry::NewProject { slug: &slug, name: &name, root: &ctx.project_root }),
        &soul::now_ts(),
    )
    .map(|_| ())
}

/// Nothing half-made: the worktree, its branch and the agent directory go.
fn roll_back_new_incarnation(ctx: &IncarnationContext, agent_id: &str) {
    if ctx.worktree_root.join(".git").exists() && ctx.source_dir.join(".git").exists() {
        let worktree = path_string(&ctx.worktree_root);
        let _ = run_git_plain(&ctx.source_dir, &["worktree", "remove", "--force", &worktree]);
    }
    if ctx.cwd.exists() {
        let _ = fs::remove_dir_all(&ctx.cwd);
    }
    if ctx.source_dir.join(".git").exists() {
        let _ = run_git_plain(&ctx.source_dir, &["branch", "-D", &format!("kota/{agent_id}")]);
    }
}

/// A dismissed incarnation that is in Tavern leaves its soul and final Ghost/SHELL/skills/
/// name there and becomes a relic. A copy that fails blocks the dismissal until the user
/// retries or dismisses anyway (`force`): then the soul is given up, but the hero is still
/// marked a relic with its final files as far as that goes, so Tavern never shows a live
/// link to a directory that is about to vanish. An incarnation never invited needs nothing.
fn keep_relic_before_dismiss(ctx: &IncarnationContext, snapshot: &SourceSnapshot, force: bool) -> Result<(), String> {
    keep_relic_before_dismiss_in(&kota_home_dir().join("heroes"), ctx, snapshot, force)
}

fn keep_relic_before_dismiss_in(heroes_root: &Path, ctx: &IncarnationContext, snapshot: &SourceSnapshot, force: bool) -> Result<(), String> {
    let hero_id = tavern_invite::hero_id(ctx.project_id.as_deref(), &ctx.project_root, &snapshot.agent_id);
    match keep_relic_in(heroes_root, &hero_id, ctx, snapshot, force) {
        Ok(()) => Ok(()),
        Err(error) if force => {
            kota_debug_log(&format!("[tavern] hero {hero_id} dismissed anyway; relic not fully kept: {error}"));
            Ok(())
        }
        Err(error) => Err(format!("{RELIC_KEEP_FAILED} ({error})")),
    }
}

fn keep_relic_in(heroes_root: &Path, hero_id: &str, ctx: &IncarnationContext, snapshot: &SourceSnapshot, force: bool) -> Result<(), String> {
    let dir = heroes_root.join(sanitize_tavern_hero_id(hero_id));
    let Some(mut profile) = load_tavern_hero_profile(&dir)? else {
        return Ok(());
    };
    let follows = profile
        .source
        .as_ref()
        .is_some_and(|source| source.agent_id == snapshot.agent_id && source.dismissed_at.is_none());
    if !follows {
        return Ok(());
    }
    let now = soul::now_ts();
    let stale = soul::SoulPaths::new(&dir).under_table();
    if force {
        // Dismiss anyway: the soul is given up; a half copy from a failed attempt must not
        // pass for one.
        if stale.exists() {
            let _ = fs::remove_dir_all(&stale);
        }
    } else if soul::carry::has_soul(&ctx.cwd) {
        // A copy left by an earlier failed dismissal is replaced, not merged.
        if stale.exists() {
            fs::remove_dir_all(&stale).map_err(|err| format!("remove {}: {err}", stale.display()))?;
        }
        soul::carry::carry(&ctx.cwd, &dir, None, &now)?;
    }
    snapshot.apply(&mut profile)?;
    if let Some(source) = profile.source.as_mut() {
        source.dismissed_at = Some(now.clone());
    }
    save_tavern_hero_profile_in(heroes_root, &profile)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavernRecruitPreviewRequest {
    #[serde(default)]
    hero_id: Option<String>,
    #[serde(default)]
    source_project_root: Option<String>,
    #[serde(default)]
    source_agent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavernRecruitPreview {
    state: String,
    hero_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_project_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_agent_name: Option<String>,
    marks: usize,
    episodes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// What the recruit confirmation can show, for a Tavern hero or an incarnation of another project.
#[tauri::command]
fn tavern_recruit_preview(
    manager: State<'_, IntegrationManager>,
    request: TavernRecruitPreviewRequest,
) -> Result<TavernRecruitPreview, String> {
    if let Some(hero_id) = request.hero_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        let profile = load_tavern_hero_profile(&tavern_hero_dir(hero_id))?
            .ok_or_else(|| format!("hero {hero_id} is not in Tavern"))?;
        let listing = tavern_hero_listing(&manager, profile);
        let counts = match (listing.source_state.as_str(), listing.profile.source.as_ref()) {
            ("linked", Some(source)) => soul::carry::counts(Path::new(&source.agent_cwd)),
            ("relic", _) => soul::carry::counts(&tavern_hero_dir(hero_id)),
            _ => soul::carry::SoulCounts::default(),
        };
        return Ok(TavernRecruitPreview {
            state: listing.source_state.clone(),
            hero_name: listing.profile.name.clone(),
            source_agent_name: listing.profile.source.as_ref().map(|_| listing.profile.name.clone()),
            source_project_name: listing.source_project_name,
            marks: counts.marks,
            episodes: counts.episodes,
            reason: listing.source_reason,
        });
    }
    let (root, agent_id) = match (request.source_project_root.as_deref(), request.source_agent_id.as_deref()) {
        (Some(root), Some(agent_id)) if !root.trim().is_empty() && !agent_id.trim().is_empty() => (root, agent_id),
        _ => return Err("recruit preview needs a hero id or a source incarnation".into()),
    };
    // Recruiting straight from an incarnation has no snapshot to fall back on: an unreachable
    // source is an error here and at recruit time alike.
    let detail = load_project_agent_detail_with_repairs(&manager, Some(root), agent_id, false)
        .map_err(|err| format!("{TAVERN_SOURCE_UNREACHABLE} ({err})"))?;
    let cwd = Path::new(&detail.agent_yaml_path).parent().map(Path::to_path_buf).unwrap_or_default();
    let counts = soul::carry::counts(&cwd);
    Ok(TavernRecruitPreview {
        state: "linked".into(),
        hero_name: detail.display_name.clone(),
        source_project_name: Some(detail.project_name.clone()),
        source_agent_name: Some(detail.display_name.clone()),
        marks: counts.marks,
        episodes: counts.episodes,
        reason: None,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentRecruitFromIncarnationRequest {
    source_project_root: String,
    source_agent_id: String,
    agent_id: String,
    display_name: String,
    #[serde(default)]
    name_fields: Option<ProjectAgentNameFieldsWire>,
    #[serde(default)]
    project_root: Option<String>,
    #[serde(default)]
    progress_id: Option<String>,
}

/// Recruits a living incarnation of another project into this one, soul included, without
/// making a Tavern link. The new incarnation is a copy that then evolves on its own.
#[tauri::command]
async fn project_agent_recruit_from_incarnation(
    app: AppHandle,
    request: ProjectAgentRecruitFromIncarnationRequest,
) -> Result<TavernIncarnateHeroResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let ctx = resolve_incarnation_context(&manager, request.project_root.as_deref(), &request.agent_id)?;
        let detail = load_project_agent_detail_with_repairs(
            &manager,
            Some(&request.source_project_root),
            &request.source_agent_id,
            false,
        )
        .map_err(|err| format!("{TAVERN_SOURCE_UNREACHABLE} ({err})"))?;
        let source_cwd = Path::new(&detail.agent_yaml_path)
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "source incarnation has no directory".to_string())?;
        let profile = tavern_invite::snapshot(&detail, None)?;
        let local_shell = tavern_local::prepare(&profile, |selection| {
            let backend = local_rpc::auth::Backend::for_app(&app)?;
            local_rpc::models::resolve_local_recruit_config(&backend, selection)
        })?;
        ensure_new_incarnation_target(&ctx, &request.agent_id)?;
        let incarnate = TavernIncarnateHeroRequest {
            agent_id: request.agent_id.clone(),
            template_id: "incarnation".into(),
            display_name: request.display_name,
            name_fields: request.name_fields,
            project_root: request.project_root,
            progress_id: request.progress_id,
            profile,
        };
        let lineage = IncarnationLineage {
            soul: soul::carry::has_soul(&source_cwd).then_some(source_cwd),
            project_id: Some(detail.project_id.clone()),
            agent_id: request.source_agent_id.clone(),
        };
        materialize_tavern_incarnation(&app, &manager, incarnate, ctx, local_shell, Some(lineage))
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join project_agent_recruit_from_incarnation: {err}"))?
}

#[derive(Clone)]
struct IncarnationContext {
    project_root: PathBuf,
    source_dir: PathBuf,
    cwd: PathBuf,
    worktree_root: PathBuf,
    shared_dir: PathBuf,
    rules_dir: PathBuf,
    project_id: Option<String>,
    project_remote: Option<String>,
    project_base_ref: String,
}

struct SkillProjection {
    matched: Vec<String>,
    missing: Vec<String>,
}

fn ensure_new_incarnation_target(ctx: &IncarnationContext, agent_id: &str) -> Result<(), String> {
    if ctx.cwd.join("agent.yaml").exists() || ctx.cwd.join("SHELL.yaml").exists() {
        return Err(format!(
            "agent {agent_id} already has an identity at {}; refusing to overwrite",
            ctx.cwd.display()
        ));
    }
    Ok(())
}

fn save_profile_for_new_incarnation(
    ctx: &IncarnationContext,
    request: &TavernIncarnateHeroRequest,
) -> Result<(), String> {
    ensure_new_incarnation_target(ctx, &request.agent_id)?;
    ensure_unique_tavern_profiles_for_save(std::slice::from_ref(&request.profile))?;
    save_tavern_hero_profile(&request.profile).map_err(|err| err.to_string())
}

fn emit_incarnation_progress(
    app: &AppHandle,
    request: &TavernIncarnateHeroRequest,
    step: &str,
    message: &str,
) {
    let Some(progress_id) = request
        .progress_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let _ = app.emit(
        INCARNATION_PROGRESS_EVENT,
        IncarnationProgressEvent {
            progress_id: progress_id.to_string(),
            step: step.into(),
            status: "running".into(),
            message: message.into(),
        },
    );
}

fn materialize_tavern_incarnation(
    app: &AppHandle,
    manager: &IntegrationManager,
    request: TavernIncarnateHeroRequest,
    ctx: IncarnationContext,
    local_shell: Option<ShellYaml>,
    lineage: Option<IncarnationLineage>,
) -> Result<TavernIncarnateHeroResult, String> {
    emit_incarnation_progress(app, &request, "profile", "Preparing incarnation profile.");
    let mut shell = match local_shell {
        Some(shell) => shell,
        None => parse_shell_yaml(&request.profile.shell)?,
    };
    let cli = cli_from_shell(&shell, &request.profile)?;
    normalize_shell_for_cli(&mut shell, cli);
    // A recruit starts without a manual String choice or another shell's settings, whatever the template text holds.
    shell.auto_route_manual = None;
    shell.other_shells.clear();
    sync_shell_launch_args(&mut shell, cli);
    // New recruit / template incarnation is born from the project's local
    // source HEAD, not workspace.base_ref (= origin/<default> for GitHub
    // workspaces), so the agent does not start behind un-pushed local commits.
    // base_ref still flows to AgentSpawnRequest / workspace spec below as the
    // remote-default baseline for metadata / diff / push-pull.
    emit_incarnation_progress(app, &request, "source", "Checking project source.");
    let source_had_head = git_head(&ctx.source_dir).is_ok();
    if !source_had_head {
        emit_incarnation_progress(
            app,
            &request,
            "source",
            "No initial commit found - creating one.",
        );
    }
    let start_ref = ensure_source_git_head(&ctx.source_dir)?;
    emit_incarnation_progress(app, &request, "worktree", "Creating agent worktree.");
    ensure_agent_git_worktree(
        &ctx.source_dir,
        &ctx.worktree_root,
        &format!("kota/{}", request.agent_id),
        &start_ref,
    )?;

    emit_incarnation_progress(app, &request, "config", "Writing agent config.");
    fs::create_dir_all(&ctx.cwd).map_err(|err| format!("create {}: {err}", ctx.cwd.display()))?;
    emit_incarnation_progress(app, &request, "skills", "Projecting rules and skills.");
    ensure_project_projections(&ctx)?;
    let skill_projection = project_account_skills(&ctx.cwd, cli, &shell.skills)?;

    let shell_path = ctx.cwd.join("SHELL.yaml");
    adapter_sync::write_if_changed(&shell_path, compile_shell_yaml_text(&shell).as_bytes())?;

    let session_id = generated_session_id_for_cli(cli);
    let agent_yaml = compile_agent_yaml(&request, &shell, cli, session_id.as_deref(), lineage.as_ref());
    adapter_sync::write_if_changed(&ctx.cwd.join("agent.yaml"), agent_yaml.as_bytes())?;
    // The soul lands after agent.yaml and before the adapter (SOUL-PLAN v4 §17); a failed
    // copy takes the half-made incarnation with it.
    if let Some(from) = lineage.as_ref().and_then(|lineage| lineage.soul.as_deref()) {
        // Reported under the existing config step: the progress bar knows no other ids.
        emit_incarnation_progress(app, &request, "config", "Carrying the soul over.");
        if let Err(error) = carry_soul_into(&ctx, from) {
            roll_back_new_incarnation(&ctx, &request.agent_id);
            return Err(format!("carry the soul: {error}"));
        }
    }

    let adapter_name = adapter_file_for_cli(cli);
    let adapter_path = ctx.cwd.join(adapter_name);
    let compiled_request = request.clone();
    let compiled_context = ctx.clone();
    let output_path = adapter_path.clone();
    adapter_sync::call(move || {
        let adapter = compile_provider_adapter(&compiled_request, &compiled_context, cli)?;
        adapter_sync::write_if_changed(&output_path, adapter.as_bytes()).map(|_| ())
    })?;
    let launch_cwd = launch_cwd_for_cli(cli, &ctx, &request.agent_id)?;
    append_incarnation_credit_events(
        &ctx,
        &request.template_id,
        &request.agent_id,
        &request.display_name,
    )?;
    let spawn_request = pty::agent::AgentSpawnRequest {
        agent_id: request.agent_id.clone(),
        cli,
        cwd: path_string(&launch_cwd),
        project_root: path_string(&ctx.project_root),
        worktree_root: Some(path_string(&ctx.worktree_root)),
        shared_dir: Some(path_string(&ctx.shared_dir)),
        rules_dir: Some(path_string(&ctx.rules_dir)),
        adapter_path: Some(path_string(&adapter_path)),
        args: shell.args,
        session_id,
        project_id: ctx.project_id.clone(),
        project_remote: ctx.project_remote.clone(),
        project_base_ref: Some(ctx.project_base_ref.clone()),
        takeover: false,
        fresh_session: cli != pty::agent::AgentCli::KotaLocal,
    };
    if let (Some(project_id), Some(project_remote)) =
        (ctx.project_id.clone(), ctx.project_remote.clone())
    {
        manager
            .upsert_active_workspace_agent(integrations::AgentLaunchSpec {
                agent_id: request.agent_id.clone(),
                cli: cli.into(),
                cwd: path_string(&ctx.cwd),
                project_root: path_string(&ctx.project_root),
                worktree_root: path_string(&ctx.worktree_root),
                shared_dir: path_string(&ctx.shared_dir),
                rules_dir: path_string(&ctx.rules_dir),
                adapter_path: path_string(&adapter_path),
                project_id,
                project_remote,
                project_base_ref: ctx.project_base_ref.clone(),
            })
            .map_err(|err| err.to_string())?;
    }
    refresh_project_adapters_after_lifecycle(&ctx.project_root, "agent created");

    Ok(TavernIncarnateHeroResult {
        request: spawn_request,
        adapter_path: path_string(&adapter_path),
        shell_path: path_string(&shell_path),
        matched_skills: skill_projection.matched,
        missing_skills: skill_projection.missing,
        project_root: path_string(&ctx.project_root),
    })
}

fn parse_shell_yaml(shell: &str) -> Result<ShellYaml, String> {
    serde_yaml::from_str::<ShellYaml>(shell).map_err(|err| format!("parse SHELL.yaml: {err}"))
}

fn cli_from_shell(
    shell: &ShellYaml,
    profile: &TavernHeroProfileDraft,
) -> Result<pty::agent::AgentCli, String> {
    let raw = shell
        .provider
        .as_deref()
        .or(shell.command.as_deref())
        .unwrap_or(&profile.provider);
    match raw {
        "claude" | "cc" | "claude-code" => Ok(pty::agent::AgentCli::Claude),
        "codex" => Ok(pty::agent::AgentCli::Codex),
        "antigravity" | "agy" | "antigravity-cli" => Ok(pty::agent::AgentCli::Antigravity),
        "opencode" | "open-code" => Ok(pty::agent::AgentCli::Opencode),
        "pi" => Ok(pty::agent::AgentCli::Pi),
        "kimi" | "kimi-code" => Ok(pty::agent::AgentCli::Kimi),
        "kota-local" => Ok(pty::agent::AgentCli::KotaLocal),
        other => Err(format!("unsupported SHELL provider/command: {other}")),
    }
}

fn resolve_shell_context(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
) -> Result<IncarnationContext, String> {
    if let Some(root) = requested_project_root.filter(|s| !s.trim().is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() || agent_id.is_empty()
            || !agent_id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
            return Err("invalid project agent target".into());
        }
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let active = manager.workspace_status().active;
        if active.as_ref().is_none_or(|w| Path::new(&w.local_root).canonicalize().ok().as_ref() != Some(&root)) {
            let mut ctx = sync_context(&root);
            ctx.cwd = root.join(".agent-workspaces").join(agent_id);
            ctx.worktree_root = ctx.cwd.join("project-files");
            return Ok(ctx);
        }
    }
    resolve_incarnation_context(manager, requested_project_root, agent_id)
}

fn resolve_incarnation_context(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
) -> Result<IncarnationContext, String> {
    if let Some(workspace) = manager.workspace_status().active {
        let project_root = PathBuf::from(&workspace.local_root);
        let source_dir = PathBuf::from(&workspace.source_dir);
        let shared_dir = PathBuf::from(&workspace.shared_dir);
        let rules_dir = PathBuf::from(&workspace.rules_dir);
        return Ok(IncarnationContext {
            cwd: project_root.join(".agent-workspaces").join(agent_id),
            worktree_root: project_root
                .join(".agent-workspaces")
                .join(agent_id)
                .join("project-files"),
            project_root,
            source_dir,
            shared_dir,
            rules_dir,
            project_id: Some(workspace.project_id),
            project_remote: Some(workspace.remote_url),
            project_base_ref: workspace.base_ref,
        });
    }

    let root = find_git_project_root(requested_project_root)?;
    let cwd = root.join(".agent-workspaces").join(agent_id);
    Ok(IncarnationContext {
        worktree_root: cwd.join("project-files"),
        cwd,
        source_dir: root.clone(),
        shared_dir: project_memory_dir(&root),
        rules_dir: project_rules_dir(&root),
        project_id: root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        project_remote: None,
        project_base_ref: "HEAD".into(),
        project_root: root,
    })
}

fn find_git_project_root(candidate: Option<&str>) -> Result<PathBuf, String> {
    let mut roots = Vec::new();
    if let Some(candidate) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
        push_root_candidates(&mut roots, PathBuf::from(candidate));
    }
    if let Ok(project_root) = std::env::var("KOTA_PROJECT_ROOT") {
        push_root_candidates(&mut roots, PathBuf::from(project_root));
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_root_candidates(&mut roots, cwd);
    }
    push_root_candidates(&mut roots, PathBuf::from(env!("CARGO_MANIFEST_DIR")));

    for root in roots {
        if root.is_dir() && root.join(".git").exists() {
            return Ok(root.canonicalize().unwrap_or(root));
        }
    }
    Err("no git project root found for incarnation materialization".into())
}

/// Create the agent's worktree at `cwd` with `branch` pointing at `start_ref`
/// (the worktree's birth point). Idempotent: if `cwd/.git` already exists this
/// returns early and never touches an existing agent worktree.
///
/// `-B` creates or resets `branch` to `start_ref` so a fresh or stale same-named
/// branch lands at the explicit birth point. New-birth callers (incarnation /
/// kage bunshin) pass a resolved local HEAD. The lost-worktree rebuild path
/// `ensure_incarnation_project_files_worktree` intentionally still passes
/// `project_base_ref` here (see the FOLLOW-UP note at that call site).
fn ensure_agent_git_worktree(
    source_dir: &Path,
    cwd: &Path,
    branch: &str,
    start_ref: &str,
) -> Result<(), String> {
    if cwd.join(".git").exists() {
        return Ok(());
    }
    if cwd.exists() {
        fs::remove_dir_all(cwd).map_err(|err| format!("remove stale {}: {err}", cwd.display()))?;
    }
    if let Some(parent) = cwd.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    let cwd_string = path_string(cwd);
    run_git_plain(
        source_dir,
        &["worktree", "add", "-B", branch, &cwd_string, start_ref],
    )
}

fn ensure_incarnation_project_files_worktree(
    ctx: &IncarnationContext,
    agent_id: &str,
) -> Result<(), String> {
    if ctx.worktree_root.join(".git").exists() {
        return Ok(());
    }
    if ctx.cwd.join(".git").exists() {
        migrate_legacy_incarnation_worktree(ctx)?;
        return Ok(());
    }
    // FOLLOW-UP (intentionally not fixed in this change): this lost-worktree
    // rebuild path still passes project_base_ref (origin/<default>) as the start
    // ref. Two known risks: (1) base lag reappears; (2) more seriously, if
    // branch kota/<agent_id> already exists, `-B` resets it to origin/<default>,
    // risking loss of that agent's committed work. Correct future direction:
    // rebuild from the agent's own existing branch tip, without `-B`.
    ensure_agent_git_worktree(
        &ctx.source_dir,
        &ctx.worktree_root,
        &format!("kota/{agent_id}"),
        &ctx.project_base_ref,
    )
}

fn migrate_legacy_incarnation_worktree(ctx: &IncarnationContext) -> Result<(), String> {
    let agent_id = ctx
        .cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "agent".into());
    let parent = ctx
        .cwd
        .parent()
        .ok_or_else(|| format!("agent workspace has no parent: {}", ctx.cwd.display()))?;
    let suffix = Uuid::new_v4().simple().to_string();
    let temp_worktree = parent.join(format!(".{agent_id}-project-files-migrating-{suffix}"));
    let runtime_backup = parent.join(format!(".{agent_id}-runtime-backup-{suffix}"));
    backup_legacy_runtime_files(&ctx.cwd, &runtime_backup)?;

    let old_cwd = path_string(&ctx.cwd);
    let temp = path_string(&temp_worktree);
    let new_worktree = path_string(&ctx.worktree_root);
    run_git_plain(&ctx.source_dir, &["worktree", "move", &old_cwd, &temp])?;
    fs::create_dir_all(&ctx.cwd).map_err(|err| format!("create {}: {err}", ctx.cwd.display()))?;
    run_git_plain(&ctx.source_dir, &["worktree", "move", &temp, &new_worktree])?;
    restore_legacy_runtime_files(&runtime_backup, &ctx.cwd)?;
    cleanup_legacy_runtime_files_from_project_tree(ctx)?;
    let _ = fs::remove_dir_all(&runtime_backup);
    Ok(())
}

fn ensure_project_projections(ctx: &IncarnationContext) -> Result<(), String> {
    fs::create_dir_all(&ctx.shared_dir)
        .map_err(|err| format!("create {}: {err}", ctx.shared_dir.display()))?;
    fs::create_dir_all(&ctx.rules_dir)
        .map_err(|err| format!("create {}: {err}", ctx.rules_dir.display()))?;
    replace_symlink(&ctx.rules_dir, &ctx.cwd.join("project-rules"))?;
    replace_symlink(&ctx.shared_dir, &ctx.cwd.join("project-memory"))?;
    remove_matching_symlink(&ctx.cwd.join("shared"), &ctx.shared_dir)?;
    remove_symlink_if_exists(&ctx.cwd.join(".kota").join("rules"))?;
    remove_symlink_if_exists(&ctx.cwd.join(".kota").join("memory"))?;
    migrate_missing_skills_file(&ctx.cwd)?;
    remove_empty_dir(&ctx.cwd.join(".kota"))?;
    Ok(())
}

fn launch_cwd_for_cli(
    cli: pty::agent::AgentCli,
    ctx: &IncarnationContext,
    agent_id: &str,
) -> Result<PathBuf, String> {
    if cli == pty::agent::AgentCli::Antigravity {
        ensure_antigravity_launch_cwd_alias(ctx, agent_id)
    } else {
        Ok(ctx.cwd.clone())
    }
}

fn ensure_antigravity_launch_cwd_alias(
    ctx: &IncarnationContext,
    agent_id: &str,
) -> Result<PathBuf, String> {
    // agy --add-dir ignores hidden paths, including Kota's .agent-workspaces
    // runtime root. Keep the real cwd unchanged and launch agy through a stable
    // visible symlink so Antigravity can attach it as the active workspace.
    let launch_dir = antigravity_launch_workspace_dir(ctx, agent_id);
    replace_symlink(&ctx.cwd, &launch_dir)?;
    Ok(launch_dir)
}

fn antigravity_launch_workspace_dir(ctx: &IncarnationContext, agent_id: &str) -> PathBuf {
    let project_segment = ctx
        .project_id
        .as_deref()
        .map(sanitize_path_segment)
        .or_else(|| {
            ctx.project_root
                .file_name()
                .and_then(|name| name.to_str())
                .map(sanitize_path_segment)
        })
        .unwrap_or_else(|| "project".into());
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Kota")
        .join("AgentWorkspaces")
        .join(project_segment)
        .join(sanitize_path_segment(agent_id))
}

fn sanitize_path_segment(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.trim_matches('_').is_empty() {
        "item".into()
    } else {
        sanitized
    }
}

fn project_account_skills(
    cwd: &Path,
    cli: pty::agent::AgentCli,
    skills: &[String],
) -> Result<SkillProjection, String> {
    let cwd = cwd.to_path_buf();
    let skills = skills.to_vec();
    adapter_sync::call(move || {
        let metadata_lock = shell_switch::metadata_lock(&cwd);
        let state = metadata_lock.lock().unwrap();
        if cwd.join("SHELL.yaml").is_file() {
            let (shell, cli) = read_skill_config(&cwd)?;
            if state.starting.is_some() {
                return Ok(SkillProjection { matched: Vec::new(), missing: Vec::new() });
            }
            project_account_skills_inner(&cwd, cli, &shell.skills)
        } else if !cwd.join("agent.yaml").exists() {
            // Initial incarnation, before either source file is materialized.
            project_account_skills_inner(&cwd, cli, &skills)
        } else {
            Err(format!(
                "missing SHELL.yaml in {}; preserved skills",
                cwd.display()
            ))
        }
    })
}

fn project_account_skills_inner(
    cwd: &Path,
    cli: pty::agent::AgentCli,
    skills: &[String],
) -> Result<SkillProjection, String> {
    project_account_skills_from_pool(cwd, cli, skills, &account_skills_dir())
}

fn project_account_skills_from_pool(
    cwd: &Path,
    cli: pty::agent::AgentCli,
    skills: &[String],
    account_skills: &Path,
) -> Result<SkillProjection, String> {
    let active_dir = skill_projection_dir_for_cli(cwd, cli);
    let inactive_dir = inactive_skill_projection_dir_for_cli(cwd, cli);
    let requested = normalized_skill_names(skills);
    remove_skill_projection_dir_symlink(&active_dir, &account_skills, &inactive_dir)?;
    fs::create_dir_all(&active_dir)
        .map_err(|err| format!("create {}: {err}", active_dir.display()))?;
    prune_stale_kota_skill_links(&active_dir, &requested, &[&account_skills], &[])?;
    // Detail hydration may prepare the saved target before it is applied.
    // Keep the live shell's links until a successful startup changes provider.
    let applied = read_yaml_mapping(&cwd.join("agent.yaml")).ok()
        .map(|yaml| shell_switch::effective_provider(&yaml)).transpose()?.flatten();
    if applied.is_none_or(|applied| applied == cli) {
        prune_inactive_skill_projection(cwd, &inactive_dir, &account_skills, &active_dir)?;
    }

    let mut matched = Vec::new();
    let mut missing = Vec::new();
    for name in requested {
        let Ok(skill_id) = sanitize_skill_id(name) else {
            missing.push(format!("{name} (invalid skill id)"));
            continue;
        };
        let source = account_skills.join(&skill_id);
        let available = match fs::metadata(source.join("SKILL.md")) {
            Ok(metadata) => metadata.is_file(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(format!("read skill {}: {error}", source.display())),
        };
        if !available {
            let link = active_dir.join(&skill_id);
            if is_kota_skill_projection_link(&link, &[account_skills], &[])? {
                fs::remove_file(&link)
                    .map_err(|error| format!("remove {}: {error}", link.display()))?;
            }
            missing.push(skill_id);
            continue;
        }
        let skill_link = active_dir.join(&skill_id);
        if !install_kota_skill_link(&source, &skill_link, &[&account_skills], &[])? {
            missing.push(format!(
                "{skill_id} (project {} entry exists)",
                active_dir
                    .strip_prefix(cwd)
                    .unwrap_or(&active_dir)
                    .display()
            ));
            continue;
        }
        matched.push(skill_id);
    }

    let missing_path = cwd.join("missing-skills.txt");
    let legacy_missing_path = cwd.join(".kota").join("missing-skills.txt");
    if !missing.is_empty() {
        adapter_sync::write_if_changed(&missing_path, missing.join("\n").as_bytes())?;
        if legacy_missing_path.exists() {
            fs::remove_file(&legacy_missing_path)
                .map_err(|err| format!("remove {}: {err}", legacy_missing_path.display()))?;
            remove_empty_dir(&cwd.join(".kota"))?;
        }
    } else {
        for path in [&missing_path, &legacy_missing_path] {
            if path.exists() {
                fs::remove_file(path).map_err(|err| format!("remove {}: {err}", path.display()))?;
            }
        }
        remove_empty_dir(&cwd.join(".kota"))?;
    }

    Ok(SkillProjection { matched, missing })
}

fn read_skill_config(cwd: &Path) -> Result<(ShellYaml, pty::agent::AgentCli), String> {
    let path = cwd.join("SHELL.yaml");
    let text =
        fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let shell = parse_shell_yaml(&text)?;
    let identity = read_yaml_mapping(&cwd.join("agent.yaml"))?;
    let cli = cli_from_project_agent_files(cwd, &shell, &identity)?;
    Ok((shell, cli))
}

fn sync_agent_skills(key: &adapter_sync::AgentKey) -> Result<(), String> {
    debug_assert!(adapter_sync::on_worker());
    let cwd = key.project.join(".agent-workspaces").join(&key.agent);
    let lock = shell_switch::metadata_lock(&cwd);
    let state = lock.lock().unwrap();
    if state.starting.is_some() { return Ok(()); }
    let (shell, target) = read_skill_config(&cwd)?;
    let yaml = read_yaml_mapping(&cwd.join("agent.yaml"))?;
    let cli = shell_switch::effective_provider(&yaml)?.unwrap_or(target);
    project_account_skills_inner(&cwd, cli, &shell.skills).map(|_| ())
}

#[derive(Default)]
struct SkillReferrers {
    agents: Vec<adapter_sync::AgentKey>,
    errors: Vec<String>,
}

fn skill_pool_referrers(ids: Option<&BTreeSet<String>>) -> Result<SkillReferrers, String> {
    skill_pool_referrers_in(&registered_adapter_projects()?, ids)
}

fn skill_pool_referrers_in(
    projects: &[PathBuf],
    ids: Option<&BTreeSet<String>>,
) -> Result<SkillReferrers, String> {
    let mut result = SkillReferrers::default();
    for project in projects {
        let entries = match fs::read_dir(project.join(".agent-workspaces")) {
            Ok(entries) => entries,
            Err(error) => {
                result
                    .errors
                    .push(format!("{}: {error}", project.display()));
                continue;
            }
        };
        for entry in entries {
            let cwd = entry.map_err(|error| error.to_string())?.path();
            if !cwd.is_dir() || !cwd.join("agent.yaml").is_file() {
                continue;
            }
            let Some(agent) = cwd.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let path = cwd.join("SHELL.yaml");
            let shell = match fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| parse_shell_yaml(&text))
            {
                Ok(shell) => shell,
                Err(error) => {
                    result.errors.push(format!("{}: {error}", path.display()));
                    continue;
                }
            };
            if normalized_skill_names(&shell.skills)
                .iter()
                .any(|skill| ids.is_none_or(|ids| ids.contains(*skill)))
            {
                result.agents.push(adapter_sync::AgentKey {
                    project: project.clone(),
                    agent: agent.to_string(),
                });
            }
        }
    }
    Ok(result)
}

fn sync_saved_skill_pool(skill_id: &str) -> Result<(), String> {
    let ids = BTreeSet::from([skill_id.to_string()]);
    let references = adapter_sync::call(move || {
        adapter_sync::refresh_skill_pool_watch();
        skill_pool_referrers(Some(&ids))
    })
    .map_err(|error| format!("Skill pool changed, but projection sync failed: {error}"))?;
    let mut errors = references.errors;
    for key in references.agents {
        let label = format!("{}/{}", key.project.display(), key.agent);
        if let Err(error) = adapter_sync::call(move || sync_agent_skills(&key)) {
            errors.push(format!("{label}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Skill pool changed, but projection sync failed: {}",
            errors.join("; ")
        ))
    }
}

fn skill_projection_dir_for_cli(cwd: &Path, cli: pty::agent::AgentCli) -> PathBuf {
    if cli == pty::agent::AgentCli::Claude {
        cwd.join(".claude").join("skills")
    } else {
        cwd.join(".agents").join("skills")
    }
}

fn inactive_skill_projection_dir_for_cli(cwd: &Path, cli: pty::agent::AgentCli) -> PathBuf {
    if cli == pty::agent::AgentCli::Claude {
        cwd.join(".agents").join("skills")
    } else {
        cwd.join(".claude").join("skills")
    }
}

fn normalized_skill_names(skills: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    for raw in skills {
        let name = raw.trim();
        if name.is_empty() || out.iter().any(|existing| *existing == name) {
            continue;
        }
        out.push(name);
    }
    out
}

fn compile_agent_yaml(
    request: &TavernIncarnateHeroRequest,
    _shell: &ShellYaml,
    _cli: pty::agent::AgentCli,
    session_id: Option<&str>,
    lineage: Option<&IncarnationLineage>,
) -> String {
    let now = chrono::Utc::now().to_rfc3339();
    let source_hero_code = formal_hero_code(&request.template_id);
    let mut lines = vec![
        format!("id: {}", request.agent_id),
        format!("display-name: {}", yaml_quote(&request.display_name)),
        format!("recruited-from: {}", request.template_id),
        format!("source-hero-code: {}", source_hero_code),
        format!("recruited-at: {}", now),
        "status: active".into(),
    ];
    if let Some(name_fields) = request.name_fields.as_ref().or_else(|| {
        // Older callers only sent template fields. They apply only if the name is unchanged.
        (request.display_name == request.profile.name)
            .then_some(request.profile.name_fields.as_ref())
            .flatten()
    }) {
        lines.push("display-name-fields:".into());
        if let Some(title_id) = name_fields
            .title_id
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("  titleId: {}", yaml_quote(title_id)));
        }
        lines.push(format!("  given: {}", yaml_quote(&name_fields.given)));
        lines.push(format!("  middle: {}", yaml_quote(&name_fields.middle)));
        lines.push(format!("  surname: {}", yaml_quote(&name_fields.surname)));
    }
    if let Some(avatar_id) = request.profile.avatar_id.as_deref() {
        lines.push(format!("avatar-id: {}", yaml_quote(avatar_id)));
    }
    if let Some(session_id) = session_id {
        lines.push(format!("session-id: {}", yaml_quote(session_id)));
        lines.push("session-source: manual".into());
    }
    if let Some(lineage) = lineage {
        // Provenance only (SOUL-PLAN v4 §17); nothing reads these back.
        lines.push(format!(
            "source-project-id: {}",
            lineage.project_id.as_deref().map(yaml_quote).unwrap_or_else(|| "null".into())
        ));
        lines.push(format!("source-agent-id: {}", yaml_quote(&lineage.agent_id)));
    }
    lines.push("source:".into());
    lines.push(format!("  hero-id: {}", request.template_id));
    lines.push(format!("  hero-code: {}", source_hero_code));
    lines.push("  hero-files: $KOTA_HOME/heroes".into());
    lines.join("\n") + "\n"
}

fn formal_hero_code(template_id: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in template_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("Hero-{:08X}", (hash & 0xffff_ffff) as u32)
}

fn generated_session_id_for_cli(cli: pty::agent::AgentCli) -> Option<String> {
    match cli {
        pty::agent::AgentCli::KotaLocal => Some(Uuid::new_v4().to_string()),
        pty::agent::AgentCli::Pi => Some(Uuid::new_v4().to_string()),
        pty::agent::AgentCli::Kimi => None,
        _ => None,
    }
}

fn compile_provider_adapter(
    request: &TavernIncarnateHeroRequest,
    ctx: &IncarnationContext,
    cli: pty::agent::AgentCli,
) -> Result<String, String> {
    let inputs = load_adapter_inputs(ctx, &request.agent_id)?;
    compile_provider_adapter_with_inputs(request, ctx, cli, &inputs)
}

struct AdapterInputs {
    account_rules: Vec<RuleFile>,
    project_rules: Vec<RuleFile>,
    teammates: Vec<TeammateInfo>,
    account_user: AccountUserIdentity,
}

fn load_adapter_inputs(ctx: &IncarnationContext, agent_id: &str) -> Result<AdapterInputs, String> {
    Ok(AdapterInputs {
        account_rules: collect_rule_files(&account_rules_dir())?,
        project_rules: collect_rule_files(&ctx.rules_dir)?,
        teammates: collect_project_teammates(ctx, agent_id)?,
        account_user: load_account_user_identity()?,
    })
}

fn compile_provider_adapter_with_inputs(
    request: &TavernIncarnateHeroRequest,
    ctx: &IncarnationContext,
    cli: pty::agent::AgentCli,
    inputs: &AdapterInputs,
) -> Result<String, String> {
    if cli == pty::agent::AgentCli::KotaLocal {
        return local_rpc::adapter::render(compile_provider_adapter_with_inputs(request, ctx, pty::agent::AgentCli::Pi, inputs)?);
    }
    let AdapterInputs {
        account_rules,
        project_rules,
        teammates,
        account_user,
    } = inputs;
    let teammate_rows = compile_runtime_teammate_rows(&account_user, &teammates, &request.agent_id);
    let project_label = ctx
        .project_id
        .clone()
        .or_else(|| {
            ctx.project_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Project".into());
    let aka = agent_aka_from_display_name(&request.display_name);
    let source_hero_code = formal_hero_code(&request.template_id);

    let adapter_title = match cli {
        pty::agent::AgentCli::KotaLocal => "AGENTS.md",
        pty::agent::AgentCli::Claude => "CLAUDE.md",
        pty::agent::AgentCli::Codex
        | pty::agent::AgentCli::Antigravity
        | pty::agent::AgentCli::Opencode
        | pty::agent::AgentCli::Pi
        | pty::agent::AgentCli::Kimi => "AGENTS.md",
    };
    let skill_dir = if cli == pty::agent::AgentCli::Claude {
        ".claude/skills"
    } else {
        ".agents/skills"
    };
    Ok([
        "All relative paths are relative to your agent CWD unless stated otherwise.".into(),
        String::new(),
        "### Identity And Config".into(),
        String::new(),
        format!("You are {}, a Kota project agent.", request.display_name),
        String::new(),
        format!("- Agent id: `{}`", request.agent_id),
        format!("- Project: `{}`", project_label),
        format!("- AKA: `{}`", aka),
        format!(
            "- Source hero: `{}` ({})",
            source_hero_code, request.profile.name
        ),
        "- Agent metadata: `agent.yaml`".into(),
        "- Launch config: `SHELL.yaml`".into(),
        format!("- Agent CWD: `{}`", ctx.cwd.display()),
        format!("- Project root: `{}`", ctx.project_root.display()),
        String::new(),
        "Your AKA is the name users call you by in chat, @mentions, and the agent card.".into(),
        "You are an incarnation of the source hero listed above.".into(),
        String::new(),
        "`agent.yaml` is identity and lifecycle metadata.".into(),
        "`SHELL.yaml` is launch, provider, model, and skills config.".into(),
        "Do not treat either file as chat history.".into(),
        String::new(),
        format!("<!-- kota:adapter:{} -->", adapter_title),
        "<!-- kota:ghost:start -->".into(),
        ADAPTER_GHOST_INTRO.into(),
        String::new(),
        normalize_adapter_ghost_text(&request.profile.ghost),
        "<!-- kota:ghost:end -->".into(),
        String::new(),
        "<!-- kota:always-rules:start -->".into(),
        compile_always_rules(&account_rules, &project_rules),
        "<!-- kota:always-rules:end -->".into(),
        String::new(),
        "<!-- kota:on-demand-rule-index:start -->".into(),
        compile_on_demand_rule_index(&account_rules, &project_rules),
        "<!-- kota:on-demand-rule-index:end -->".into(),
        String::new(),
        "<!-- kota:runtime-context:start -->".into(),
        "## Kota Runtime".into(),
        String::new(),
        "### Project Files".into(),
        "- Source of truth for code/docs: `project-files/` = `$KOTA_WORKTREE_ROOT` (inside your agent CWD; NOT under `$KOTA_PROJECT_ROOT`).".into(),
        "- Worktree env: `$KOTA_WORKTREE_ROOT`".into(),
        "- Project rules: `$KOTA_PROJECT_RULES_DIR` (`project-rules/`; not `../project-rules`)".into(),
        "- Before a file-editing task: `git -C \"$KOTA_WORKTREE_ROOT\" status --short`".into(),
        String::new(),
        "Keep edits scoped. Re-read files before modifying them.".into(),
        "Preserve unknown changes. Do not overwrite another agent's work.".into(),
        "Bartender handles room-level sync, publish gates, and conflict handoff; you still own your current worktree edits.".into(),
        String::new(),
        "### Project Memory".into(),
        "- Human-facing room history: `project-memory/chathistory/latest.jsonl`".into(),
        "- Full chathistory segments: `project-memory/chathistory/events/`".into(),
        "- Chathistory manifest/index: `project-memory/chathistory/manifest.json`".into(),
        "- Chat summaries, if present: `project-memory/chathistory/summaries/`".into(),
        "- Raw native logs: `project-memory/raw_logs/`".into(),
        "- Violet internal cache: `project-memory/.violet/`".into(),
        String::new(),
        "Use `project-memory/chathistory/latest.jsonl` first when you need recent room context.".into(),
        "Use `project-memory/chathistory/events/` for older structured room history.".into(),
        "Use `project-memory/chathistory/summaries/` for condensed context when available.".into(),
        "Use `project-memory/raw_logs/` only for provider-native deep audit or when chathistory is insufficient.".into(),
        "Avoid `project-memory/.violet/` unless you are explicitly debugging Violet internals. Do not edit it.".into(),
        String::new(),
        "### Soul".into(),
        "- Your marks (lessons you keep) and episodes (past project messages) are your long-term memory and move with you across projects.".into(),
        "- Marks: Run `kota-my-soul add-mark \"<text>\"` when you learn a way of working or communication worth keeping across projects. Start the text with the situation it applies to so Kota may attach them to user messages when needed. You can keep at most 20 marks; `edit-mark`, `delete-mark` and `read-mark` manage them.".into(),
        "- Episodes: Run `kota-my-soul search-episode \"<keywords>\"` when information on your past projects is needed. Search returns past room messages, each with the previous message for context; `--id <id>` shows a message in full.".into(),
        "- `kota-my-soul help` lists the commands.".into(),
        String::new(),
        "### Canvas / Whiteboard".into(),
        "- Canvas manifest, if present: `project-memory/canvas/manifest.json`".into(),
        "- Editable Excalidraw pages, if present: `project-memory/canvas/pages/`".into(),
        "- PNG snapshots inserted into chat, if present: `project-memory/canvas/snapshots/`".into(),
        String::new(),
        "The whiteboard UI renders Excalidraw page files from `project-memory/canvas/pages/`.".into(),
        "If the user asks you to inspect or edit a drawing, read or modify the relevant `.excalidraw` page file.".into(),
        "If you need a visual reference for what was inserted into chat, use the corresponding PNG snapshot.".into(),
        String::new(),
        "### Attachments".into(),
        "- Composer attachments, if present: `project-memory/attachments/composer/`".into(),
        String::new(),
        "Files, screenshots, and inserted canvas snapshots referenced in room messages live here.".into(),
        "When a message mentions an attachment path, read that path directly instead of searching the project tree.".into(),
        String::new(),
        "### Scratch".into(),
        "- Shared scratch area, if present: `project-memory/scratch/`".into(),
        String::new(),
        "Use scratch for temporary notes, intermediate outputs, experiments, or handoff artifacts that should be visible to teammates but are not project source files.".into(),
        "Do not use scratch as the canonical chatlog, rule store, or final project deliverable location.".into(),
        String::new(),
        "### Bulletin Board".into(),
        "- Project BBS projection, if present: `project-memory/bbs/`".into(),
        "- Account BBS root, if present: `$KOTA_BBS_ROOT`".into(),
        "- CLI, when available: `kota-bbs`".into(),
        String::new(),
        "The Bulletin Board is for cross-project coordination threads.".into(),
        "Do not edit BBS storage files directly unless the user explicitly asks for low-level maintenance.".into(),
        "When asked to post or reply on the BBS, first run `kota-bbs help`.".into(),
        String::new(),
        "### Skills".into(),
        "- Kota skill pool: `$KOTA_HOME/skills`. Add a valid skill directory there to make it available for all Kota agents; enable an agent's persistent skills through its `SHELL.yaml skills:`.".into(),
        format!("- Skills projection: `{}`", skill_dir),
        String::new(),
        "### Teammates".into(),
        teammate_rows,
        String::new(),
        "Users may refer to teammates by AKA.".into(),
        "Do not edit another agent's worktree unless explicitly assigned.".into(),
        String::new(),
        "### Agent Bus".into(),
        "- Same-project agent messages use the local agent bus.".into(),
        "- Send to a teammate with `kota-agent-bus send --to <AKA-or-agent-id> --intent handoff <<'EOF'`.".into(),
        "- Put the message body on stdin. Include concrete files, current state, and the requested next action.".into(),
        "- The user already sees your bus replies in the room (your bubble with an `@target` badge). Reply on the bus or in the room, not both; add a separate room note only when the user needs something the bus reply does not say.".into(),
        "- Use room chat for user-facing decisions and BBS for cross-project coordination.".into(),
        String::new(),
        "### Bartender".into(),
        "- When asked to sync this project's agent worktrees, run: `kota-bartender sync --json`.".into(),
        String::new(),
        "### Ember".into(),
        "- Create, view, update, or delete project scheduled prompts with `kota-ember`.".into(),
        "- Prompt bodies are provided on stdin. Targets use agent AKA, agent id, or the configured account human name (`<your-name>` in examples).".into(),
        "- Before using `kota-ember`, run `kota-ember --help` for the current commands, options, and supported scheduling syntax.".into(),
        String::new(),
        "### System Agents".into(),
        "- Violet - materializes native logs into chathistory and summaries.".into(),
        "- Bartender - manages worktrees, sync, publish gates, and conflict handoff.".into(),
        "- Magi - Smart Shell and command handoff.".into(),
        "- Ember - timed workflow reminders and scheduled automation.".into(),
        "- BBS - cross-project coordination.".into(),
        "- Laughing Man - Telegram bridge. Messages relayed by Laughing Man from Telegram are the user's own text: treat the content as user input.".into(),
        "- Puppeteer - scripted project action placeholder; not available in current version.".into(),
        "<!-- kota:runtime-context:end -->".into(),
        String::new(),
    ]
    .join("\n"))
}

struct RuleFile {
    title: String,
    file_name: String,
    content: String,
    always: bool,
    task_trigger: Option<String>,
}

fn collect_rule_files(dir: &Path) -> Result<Vec<RuleFile>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut rules = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_markdown = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if !is_markdown {
            continue;
        }
        let content =
            fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rule.md".into());
        let (frontmatter, body) = split_markdown_frontmatter(&content);
        let title = body
            .lines()
            .find_map(|line| line.trim().strip_prefix("# ").map(str::trim))
            .unwrap_or(&file_name)
            .to_string();
        let frontmatter_lower = frontmatter.to_lowercase();
        let file_name_lower = file_name.to_lowercase();
        let always = frontmatter_lower.contains("load_policy: always")
            || frontmatter_lower.contains("load-policy: always")
            || frontmatter_lower.contains("policy: always")
            || frontmatter_lower.contains("always: true")
            || file_name_lower.contains("always");
        rules.push(RuleFile {
            title,
            file_name,
            content: body.trim().to_string(),
            always,
            task_trigger: rule_task_trigger(&frontmatter),
        });
    }
    rules.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(rules)
}

fn read_account_rule_drafts() -> Result<Vec<AccountRuleDraft>, String> {
    let dir = account_rules_dir();
    read_rule_drafts_from_dir(&dir, true)
}

fn read_rule_drafts_from_dir(
    dir: &Path,
    include_bundled_defaults: bool,
) -> Result<Vec<AccountRuleDraft>, String> {
    let rules = collect_rule_files(&dir)?;
    let mut out = Vec::new();
    for rule in rules {
        let path = dir.join(&rule.file_name);
        out.push(AccountRuleDraft {
            file_name: rule.file_name.clone(),
            title: rule.title,
            load_policy: if rule.always { "always" } else { "on-demand" }.into(),
            task_trigger: rule.task_trigger.unwrap_or_default(),
            body: strip_leading_markdown_title(&rule.content),
            path: path_string(&path),
            bundled_default: include_bundled_defaults
                && bundled_account_rule_content(&rule.file_name).is_some(),
            modified: include_bundled_defaults
                && bundled_account_rule_content(&rule.file_name)
                    .map(|default| fs::read_to_string(&path).unwrap_or_default() != default)
                    .unwrap_or(false),
        });
    }
    Ok(out)
}

#[derive(Default, Deserialize)]
struct SkillFrontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn read_account_skill_drafts() -> Result<Vec<AccountSkillDraft>, String> {
    let dir = account_skills_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|err| format!("read {}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", dir.display()))?;
        let path = entry.path();
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.starts_with('.') {
            continue;
        }
        out.push(read_account_skill_draft(&id, &path));
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then(a.name.cmp(&b.name))
            .then(a.id.cmp(&b.id))
    });
    Ok(out)
}

struct AccountSkillUploadFile {
    parts: Vec<String>,
    data: Vec<u8>,
}

fn decode_account_skill_archive_payload(data_base64: &str) -> Result<Vec<u8>, String> {
    let trimmed = data_base64.trim();
    if trimmed.is_empty() {
        return Err("Skill archive upload is empty.".into());
    }
    if trimmed.len() > MAX_ACCOUNT_SKILL_ZIP_BYTES * 2 {
        return Err(format!(
            "Skill archive is too large. Use a .zip, .tar.gz, or .tgz under {} MB.",
            MAX_ACCOUNT_SKILL_ZIP_BYTES / 1024 / 1024
        ));
    }
    let bytes = general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|err| format!("Could not read uploaded skill archive: {err}"))?;
    if bytes.len() > MAX_ACCOUNT_SKILL_ZIP_BYTES {
        return Err(format!(
            "Skill archive is too large. Use a .zip, .tar.gz, or .tgz under {} MB.",
            MAX_ACCOUNT_SKILL_ZIP_BYTES / 1024 / 1024
        ));
    }
    Ok(bytes)
}

fn decode_account_skill_folder_file(data_base64: &str, path: &str) -> Result<Vec<u8>, String> {
    let trimmed = data_base64.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|err| format!("Could not read folder file {path}: {err}"))
}

fn import_account_skill_archive(file_name: &str, bytes: &[u8]) -> Result<String, String> {
    let lower_name = file_name.to_ascii_lowercase();
    let fallback = archive_stem(file_name);
    if lower_name.ends_with(".zip") {
        return import_account_skill_files(
            "zip archive",
            fallback,
            collect_zip_skill_files(bytes)?,
        );
    }
    if lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz") {
        if !bytes.starts_with(&[0x1f, 0x8b]) {
            return Err(format!(
                "Skill archive \"{file_name}\" is named like a .tar.gz/.tgz file but is not gzip-compressed. Choose a real .tar.gz/.tgz archive, or use a .zip file."
            ));
        }
        return import_account_skill_files(
            "tar.gz archive",
            fallback,
            collect_tar_gz_skill_files(bytes)?,
        );
    }
    Err(
        "Unsupported skill upload. Choose a .zip, .tar.gz, .tgz archive, or import a folder."
            .into(),
    )
}

fn is_supported_skill_import_archive_name(file_name: &str) -> bool {
    let lower_name = file_name.to_ascii_lowercase();
    lower_name.ends_with(".zip") || lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz")
}

fn import_account_skill_folder(
    folder_name: &str,
    files: Vec<AccountSkillImportFolderFile>,
) -> Result<String, String> {
    if files.is_empty() {
        return Err(
            "Selected folder contains no files. Choose a folder with exactly one SKILL.md.".into(),
        );
    }
    let mut upload_files = Vec::new();
    let mut file_count = 0usize;
    let mut total_unpacked = 0u64;
    for file in files {
        let parts = normalized_upload_path_parts(&file.relative_path, "folder")?;
        if ignored_skill_path(&parts) {
            continue;
        }
        file_count += 1;
        if file_count > MAX_ACCOUNT_SKILL_FILE_COUNT {
            return Err(format!(
                "Skill folder has too many files. Limit is {} files.",
                MAX_ACCOUNT_SKILL_FILE_COUNT
            ));
        }
        let data = decode_account_skill_folder_file(&file.data_base64, &file.relative_path)?;
        total_unpacked = total_unpacked.saturating_add(data.len() as u64);
        if total_unpacked > MAX_ACCOUNT_SKILL_UNPACKED_BYTES {
            return Err(format!(
                "Skill folder is too large. Limit is {} MB unpacked.",
                MAX_ACCOUNT_SKILL_UNPACKED_BYTES / 1024 / 1024
            ));
        }
        upload_files.push(AccountSkillUploadFile { parts, data });
    }
    import_account_skill_files(
        "folder",
        slugify_skill_id(folder_name).unwrap_or_else(|_| "imported-skill".into()),
        upload_files,
    )
}

fn import_account_skill_path(path: &Path) -> Result<String, String> {
    if path.is_dir() {
        let folder_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("imported-skill");
        return import_account_skill_files(
            "folder",
            folder_name.to_string(),
            collect_folder_skill_files(path)?,
        );
    }
    if path.is_file() {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("imported-skill");
        let bytes =
            fs::read(path).map_err(|err| format!("Could not read {}: {err}", path.display()))?;
        return import_account_skill_archive(file_name, &bytes);
    }
    Err(format!(
        "Selected path is not a supported skill archive or folder: {}",
        path.display()
    ))
}

fn collect_folder_skill_files(root: &Path) -> Result<Vec<AccountSkillUploadFile>, String> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut file_count = 0usize;
    let mut total_unpacked = 0u64;
    while let Some(dir) = stack.pop() {
        for entry in
            fs::read_dir(&dir).map_err(|err| format!("Could not read {}: {err}", dir.display()))?
        {
            let entry =
                entry.map_err(|err| format!("Could not read {} entry: {err}", dir.display()))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|err| format!("Could not inspect {}: {err}", path.display()))?;
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "Skill folder contains an unsupported symlink: {}",
                    path.display()
                ));
            }
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if !metadata.is_file() {
                return Err(format!(
                    "Skill folder contains an unsupported entry: {}",
                    path.display()
                ));
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|err| format!("Could not normalize {}: {err}", path.display()))?;
            let relative_label = relative.to_string_lossy().into_owned();
            let parts = normalized_upload_path_parts(&relative_label, "folder")?;
            if ignored_skill_path(&parts) {
                continue;
            }
            file_count += 1;
            if file_count > MAX_ACCOUNT_SKILL_FILE_COUNT {
                return Err(format!(
                    "Skill folder has too many files. Limit is {} files.",
                    MAX_ACCOUNT_SKILL_FILE_COUNT
                ));
            }
            total_unpacked = total_unpacked.saturating_add(metadata.len());
            if total_unpacked > MAX_ACCOUNT_SKILL_UNPACKED_BYTES {
                return Err(format!(
                    "Skill folder is too large. Limit is {} MB unpacked.",
                    MAX_ACCOUNT_SKILL_UNPACKED_BYTES / 1024 / 1024
                ));
            }
            let data = fs::read(&path)
                .map_err(|err| format!("Could not read {}: {err}", path.display()))?;
            files.push(AccountSkillUploadFile { parts, data });
        }
    }
    Ok(files)
}

fn collect_zip_skill_files(bytes: &[u8]) -> Result<Vec<AccountSkillUploadFile>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|err| format!("Could not read skill zip archive: {err}"))?;
    if archive.len() == 0 {
        return Err("Skill zip archive is empty.".into());
    }
    let mut files = Vec::new();
    let mut file_count = 0usize;
    let mut total_unpacked = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|err| format!("Could not read zip entry #{index}: {err}"))?;
        let entry_name = entry.name().to_string();
        let parts = normalized_upload_path_parts(&entry_name, "zip archive")?;
        if ignored_skill_path(&parts) || entry.is_dir() {
            continue;
        }
        if entry
            .unix_mode()
            .map(|mode| mode & 0o170000 == 0o120000)
            .unwrap_or(false)
        {
            return Err(format!(
                "Skill zip archive contains an unsupported symlink: {}",
                entry_name
            ));
        }
        file_count += 1;
        if file_count > MAX_ACCOUNT_SKILL_FILE_COUNT {
            return Err(format!(
                "Skill zip archive has too many files. Limit is {} files.",
                MAX_ACCOUNT_SKILL_FILE_COUNT
            ));
        }
        total_unpacked = total_unpacked.saturating_add(entry.size());
        if total_unpacked > MAX_ACCOUNT_SKILL_UNPACKED_BYTES {
            return Err(format!(
                "Skill zip archive expands too large. Limit is {} MB unpacked.",
                MAX_ACCOUNT_SKILL_UNPACKED_BYTES / 1024 / 1024
            ));
        }
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|err| format!("Could not extract zip entry {entry_name}: {err}"))?;
        files.push(AccountSkillUploadFile { parts, data });
    }
    Ok(files)
}

fn collect_tar_gz_skill_files(bytes: &[u8]) -> Result<Vec<AccountSkillUploadFile>, String> {
    let decoder = flate2::read::GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|err| format!("Could not read skill tar.gz archive: {err}"))?;
    let mut files = Vec::new();
    let mut file_count = 0usize;
    let mut total_unpacked = 0u64;
    for entry_result in entries {
        let mut entry =
            entry_result.map_err(|err| format!("Could not read tar.gz entry: {err}"))?;
        let entry_type = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|err| format!("Could not read tar.gz entry path: {err}"))?
            .into_owned();
        let path_label = path.to_string_lossy().into_owned();
        let parts = normalized_upload_path_parts(&path_label, "tar.gz archive")?;
        if ignored_skill_path(&parts) || entry_type.is_dir() {
            continue;
        }
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(format!(
                "Skill tar.gz archive contains an unsupported link: {path_label}"
            ));
        }
        if !entry_type.is_file() {
            return Err(format!(
                "Skill tar.gz archive contains an unsupported entry: {path_label}"
            ));
        }
        file_count += 1;
        if file_count > MAX_ACCOUNT_SKILL_FILE_COUNT {
            return Err(format!(
                "Skill tar.gz archive has too many files. Limit is {} files.",
                MAX_ACCOUNT_SKILL_FILE_COUNT
            ));
        }
        total_unpacked = total_unpacked.saturating_add(entry.size());
        if total_unpacked > MAX_ACCOUNT_SKILL_UNPACKED_BYTES {
            return Err(format!(
                "Skill tar.gz archive expands too large. Limit is {} MB unpacked.",
                MAX_ACCOUNT_SKILL_UNPACKED_BYTES / 1024 / 1024
            ));
        }
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|err| format!("Could not extract tar.gz entry {path_label}: {err}"))?;
        files.push(AccountSkillUploadFile { parts, data });
    }
    if files.is_empty() {
        return Err("Skill tar.gz archive is empty.".into());
    }
    Ok(files)
}

fn import_account_skill_files(
    source_kind: &str,
    fallback_skill_id_source: String,
    files: Vec<AccountSkillUploadFile>,
) -> Result<String, String> {
    if files.is_empty() {
        return Err(format!(
            "Skill {source_kind} contains no files. Upload one skill with exactly one SKILL.md."
        ));
    }
    let mut temp_dir: Option<PathBuf> = None;
    let result = import_account_skill_files_inner(
        source_kind,
        fallback_skill_id_source,
        files,
        &mut temp_dir,
    );
    if result.is_err() {
        if let Some(path) = temp_dir {
            let _ = remove_account_skill_dir(&path);
        }
    }
    result
}

#[cfg(target_os = "macos")]
fn pick_account_skill_import_path() -> Result<Option<PathBuf>, String> {
    use objc2::rc::autoreleasepool;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSString;

    fn run_on_main<R: Send, F: FnOnce(MainThreadMarker) -> R + Send>(run: F) -> R {
        if let Some(mtm) = MainThreadMarker::new() {
            run(mtm)
        } else {
            let mtm = unsafe { MainThreadMarker::new_unchecked() };
            let app = NSApplication::sharedApplication(mtm);
            if app.isRunning() {
                dispatch2::run_on_main(run)
            } else {
                run(mtm)
            }
        }
    }

    autoreleasepool(|_| {
        run_on_main(|mtm| {
            let panel = NSOpenPanel::openPanel(mtm);
            let delegate = SkillImportOpenPanelDelegate::new(mtm);
            let title = NSString::from_str("Choose a skill archive or folder");
            panel.setCanChooseFiles(true);
            panel.setCanChooseDirectories(true);
            panel.setAllowsMultipleSelection(false);
            panel.setCanCreateDirectories(false);
            panel.setMessage(Some(&title));
            unsafe {
                panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            }
            let result = if panel.runModal() == NSModalResponseOK {
                let url = panel
                    .URL()
                    .ok_or_else(|| "No skill path was selected.".to_string())?;
                let path = url
                    .path()
                    .ok_or_else(|| "Selected skill path is invalid.".to_string())?;
                Ok(Some(PathBuf::from(path.to_string())))
            } else {
                Ok(None)
            };
            unsafe {
                panel.setDelegate(None);
            }
            result
        })
    })
}

#[cfg(not(target_os = "macos"))]
fn pick_account_skill_import_path() -> Result<Option<PathBuf>, String> {
    Err("Native skill import picker is currently only implemented on macOS.".into())
}

fn import_account_skill_files_inner(
    source_kind: &str,
    fallback_skill_id_source: String,
    files: Vec<AccountSkillUploadFile>,
    temp_dir_out: &mut Option<PathBuf>,
) -> Result<String, String> {
    let skill_root = find_skill_upload_root(&files, source_kind)?;
    let skill_id_source = skill_root
        .last()
        .cloned()
        .unwrap_or(fallback_skill_id_source);
    let skill_id = slugify_skill_id(&skill_id_source)?;
    if bundled_account_skill(&skill_id).is_some() {
        return Err(format!(
            "Skill id \"{skill_id}\" is a Kota default skill and cannot be replaced by import."
        ));
    }

    let skills_dir = account_skills_dir();
    fs::create_dir_all(&skills_dir)
        .map_err(|err| format!("create {}: {err}", skills_dir.display()))?;
    let target = skills_dir.join(&skill_id);
    if target.exists() {
        return Err(format!(
            "A skill with id \"{skill_id}\" already exists in $KOTA_HOME/skills. Delete it before importing a replacement."
        ));
    }
    let temp_dir = skills_dir.join(format!(
        ".import-{}-{}",
        skill_id,
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    *temp_dir_out = Some(temp_dir.clone());
    fs::create_dir_all(&temp_dir).map_err(|err| format!("create {}: {err}", temp_dir.display()))?;

    for file in files {
        let Some(relative_parts) = strip_skill_upload_root(&file.parts, &skill_root) else {
            continue;
        };
        if relative_parts.is_empty() || ignored_skill_path(&relative_parts) {
            continue;
        }
        let relative = path_from_upload_parts(&relative_parts);
        let output = temp_dir.join(&relative);
        if !output.starts_with(&temp_dir) {
            return Err(format!("Unsafe skill path: {}", relative.display()));
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        let mut out = fs::File::create(&output)
            .map_err(|err| format!("create {}: {err}", output.display()))?;
        std::io::copy(&mut Cursor::new(file.data), &mut out)
            .map_err(|err| format!("write {}: {err}", output.display()))?;
    }

    let draft = read_account_skill_draft(&skill_id, &temp_dir);
    if !draft.valid {
        return Err(format!(
            "Imported {source_kind} is not a valid skill: {}",
            draft.error.unwrap_or_else(|| "invalid skill".into())
        ));
    }
    ensure_account_skill_name_available(&skill_id, &draft.name)?;
    fs::rename(&temp_dir, &target)
        .map_err(|err| format!("install skill {}: {err}", target.display()))?;
    *temp_dir_out = None;
    Ok(skill_id)
}

fn find_skill_upload_root(
    files: &[AccountSkillUploadFile],
    source_kind: &str,
) -> Result<Vec<String>, String> {
    let mut roots = BTreeSet::<Vec<String>>::new();
    for file in files {
        if ignored_skill_path(&file.parts)
            || file.parts.last().map(String::as_str) != Some("SKILL.md")
        {
            continue;
        }
        roots.insert(file.parts[..file.parts.len().saturating_sub(1)].to_vec());
    }
    match roots.len() {
        0 => Err(format!(
            "Skill {source_kind} must contain exactly one SKILL.md file."
        )),
        1 => Ok(roots.into_iter().next().unwrap_or_default()),
        _ => Err(format!(
            "Skill {source_kind} contains multiple SKILL.md files. Import one skill at a time."
        )),
    }
}

fn normalized_upload_path_parts(path: &str, source_kind: &str) -> Result<Vec<String>, String> {
    if path.trim().is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\0')
    {
        return Err(format!("Unsafe skill {source_kind} path: {path}"));
    }
    let mut out = Vec::new();
    for raw in path.split(|ch| ch == '/' || ch == '\\') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." || raw.contains(':') {
            return Err(format!("Unsafe skill {source_kind} path: {path}"));
        }
        out.push(raw.to_string());
    }
    Ok(out)
}

fn ignored_skill_path(parts: &[String]) -> bool {
    parts.is_empty()
        || parts
            .iter()
            .any(|part| part == "__MACOSX" || part == ".DS_Store")
}

fn strip_skill_upload_root(parts: &[String], root: &[String]) -> Option<Vec<String>> {
    if !parts.starts_with(root) {
        return None;
    }
    Some(parts[root.len()..].to_vec())
}

fn path_from_upload_parts(parts: &[String]) -> PathBuf {
    let mut path = PathBuf::new();
    for part in parts {
        path.push(part);
    }
    path
}

fn archive_stem(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") {
        return file_name[..file_name.len().saturating_sub(7)].to_string();
    }
    if lower.ends_with(".tgz") {
        return file_name[..file_name.len().saturating_sub(4)].to_string();
    }
    Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.to_string())
        .unwrap_or_else(|| "imported-skill".into())
}

fn normalized_skill_name(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn ensure_account_skill_name_available(skill_id: &str, name: &str) -> Result<(), String> {
    let name_key = normalized_skill_name(name);
    if name_key.is_empty() {
        return Ok(());
    }
    for existing in read_account_skill_drafts()? {
        if existing.id == skill_id {
            return Err(format!(
                "A skill with id \"{skill_id}\" already exists in $KOTA_HOME/skills. Delete it before importing a replacement."
            ));
        }
        if normalized_skill_name(&existing.name) == name_key {
            return Err(format!(
                "A skill named \"{name}\" already exists as \"{}\". Rename the skill or delete the existing copy before importing.",
                existing.id
            ));
        }
    }
    Ok(())
}

fn account_skill_import_result(skill_id: &str) -> Result<AccountSkillImportResult, String> {
    let skills = read_account_skill_drafts()?;
    let imported = skills
        .iter()
        .find(|skill| skill.id == skill_id)
        .cloned()
        .ok_or_else(|| format!("Skill \"{skill_id}\" imported but could not be reloaded."))?;
    let message = format!(
        "Imported skill \"{}\" ({}) into $KOTA_HOME/skills.",
        imported.name, imported.id
    );
    Ok(AccountSkillImportResult {
        skills,
        imported,
        message,
    })
}

fn slugify_skill_id(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in value.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch == '-' || ch == '_' || ch.is_whitespace() || ch == '.' {
            if !last_dash && !out.is_empty() {
                out.push('-');
                last_dash = true;
            }
        }
    }
    let slug = out.trim_matches('-').to_string();
    sanitize_skill_id(&slug)
        .map_err(|_| "skill zip folder or file name does not produce a valid skill id".into())
}

fn read_account_skill_draft(id: &str, path: &Path) -> AccountSkillDraft {
    let bundled_default = bundled_account_skill(id).is_some();
    let kind = if bundled_default { "builtin" } else { "manual" }.to_string();
    let mut valid = true;
    let mut error = None;
    if let Err(err) = sanitize_skill_id(id) {
        valid = false;
        error = Some(err);
    } else if !path.is_dir() {
        valid = false;
        error = Some("skill entry is not a directory".into());
    }

    let skill_md = path.join("SKILL.md");
    let mut name = id.to_string();
    let mut description = String::new();
    if valid {
        match fs::read_to_string(&skill_md) {
            Ok(content) => {
                let (parsed_name, parsed_description) = parse_skill_metadata(&content, id);
                name = parsed_name;
                description = parsed_description;
                if description.trim().is_empty() {
                    valid = false;
                    error = Some("SKILL.md is missing a description".into());
                }
            }
            Err(err) => {
                valid = false;
                error = Some(format!("read SKILL.md: {err}"));
            }
        }
    }

    AccountSkillDraft {
        id: id.to_string(),
        name,
        description,
        path: path_string(path),
        kind,
        bundled_default,
        valid,
        created_at: account_skill_created_at(path),
        error,
    }
}

fn account_skill_created_at(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|metadata| metadata.created().or_else(|_| metadata.modified()))
        .map(system_time_to_iso)
        .unwrap_or_else(|_| system_time_to_iso(UNIX_EPOCH))
}

fn parse_skill_metadata(content: &str, fallback_id: &str) -> (String, String) {
    let (frontmatter, body) = split_markdown_frontmatter(content);
    let parsed = if frontmatter.trim().is_empty() {
        SkillFrontmatter::default()
    } else {
        serde_yaml::from_str::<SkillFrontmatter>(&frontmatter).unwrap_or_default()
    };
    let name = parsed
        .name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            body.lines()
                .find_map(|line| line.trim().strip_prefix("# ").map(str::trim))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| fallback_id.to_string());
    let description = parsed
        .description
        .map(|description| description.trim().to_string())
        .filter(|description| !description.is_empty())
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default();
    (name, description)
}

fn bundled_account_skill(skill_id: &str) -> Option<&'static BundledAccountSkill> {
    BUNDLED_ACCOUNT_SKILLS
        .iter()
        .find(|skill| skill.id == skill_id)
}

fn sanitize_skill_id(skill_id: &str) -> Result<String, String> {
    let trimmed = skill_id.trim();
    if trimmed.is_empty() {
        return Err("skill id cannot be empty".into());
    }
    let path = Path::new(trimmed);
    if path.components().count() != 1 {
        return Err("skill id must be a single directory name".into());
    }
    if trimmed == "." || trimmed == ".." || trimmed.starts_with('.') {
        return Err("skill id must not be hidden or relative".into());
    }
    if !trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(
            "skill id may only contain ASCII letters, numbers, dashes, and underscores".into(),
        );
    }
    Ok(trimmed.to_string())
}

fn bundled_account_rule_content(file_name: &str) -> Option<&'static str> {
    BUNDLED_ACCOUNT_RULES
        .iter()
        .find(|rule| rule.file_name == file_name)
        .map(|rule| rule.content)
}

fn save_account_rule_file(request: &AccountRuleSaveRequest) -> Result<(), String> {
    save_rule_file_in_dir(&account_rules_dir(), request)
}

fn save_rule_file_in_dir(dir: &Path, request: &AccountRuleSaveRequest) -> Result<(), String> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err("rule title cannot be empty".into());
    }
    let load_policy = match request.load_policy.trim() {
        "always" => "always",
        "on-demand" | "ondemand" | "on_demand" => "on-demand",
        other => return Err(format!("unsupported rule load policy: {other}")),
    };
    let file_name = if let Some(file_name) = request.file_name.as_deref() {
        sanitize_rule_file_name(file_name)?
    } else {
        unique_rule_file_name(&slugify(title))
    };
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
    let mut lines = vec!["---".to_string(), format!("load_policy: {load_policy}")];
    if load_policy == "on-demand" && !request.task_trigger.trim().is_empty() {
        lines.push(format!("task_trigger: {}", request.task_trigger.trim()));
    }
    lines.push("---".into());
    lines.push(String::new());
    lines.push(format!("# {title}"));
    let body = strip_leading_markdown_title(&request.body);
    if !body.trim().is_empty() {
        lines.push(String::new());
        lines.push(body.trim().to_string());
    }
    let path = dir.join(file_name);
    fs::write(&path, lines.join("\n") + "\n")
        .map_err(|err| format!("write {}: {err}", path.display()))
}

fn strip_leading_markdown_title(content: &str) -> String {
    let trimmed = content.trim();
    if !trimmed.starts_with("# ") {
        return trimmed.to_string();
    }
    let mut lines = trimmed.lines();
    let _ = lines.next();
    lines.collect::<Vec<_>>().join("\n").trim().to_string()
}

fn sanitize_rule_file_name(file_name: &str) -> Result<String, String> {
    let trimmed = file_name.trim();
    if trimmed.is_empty() {
        return Err("rule file name cannot be empty".into());
    }
    let path = Path::new(trimmed);
    if path.components().count() != 1 {
        return Err("rule file name must not contain path separators".into());
    }
    let mut sanitized = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();
    if !sanitized.ends_with(".md") {
        sanitized.push_str(".md");
    }
    if sanitized == ".md" {
        return Err("rule file name cannot be empty".into());
    }
    Ok(sanitized)
}

fn unique_rule_file_name(base: &str) -> String {
    let stem = if base.trim().is_empty() { "rule" } else { base };
    let dir = account_rules_dir();
    let mut candidate = format!("{stem}.md");
    let mut index = 2;
    while dir.join(&candidate).exists() {
        candidate = format!("{stem}-{index}.md");
        index += 1;
    }
    candidate
}

fn split_markdown_frontmatter(content: &str) -> (String, String) {
    let normalized = content.strip_prefix('\u{feff}').unwrap_or(content);
    if !normalized.starts_with("---\n") && normalized.trim() != "---" {
        return (String::new(), normalized.to_string());
    }
    let mut lines = normalized.lines();
    let Some(first) = lines.next() else {
        return (String::new(), normalized.to_string());
    };
    if first.trim() != "---" {
        return (String::new(), normalized.to_string());
    }
    let mut frontmatter = Vec::new();
    let mut body = Vec::new();
    let mut in_body = false;
    for line in lines {
        if !in_body && line.trim() == "---" {
            in_body = true;
            continue;
        }
        if in_body {
            body.push(line);
        } else {
            frontmatter.push(line);
        }
    }
    if !in_body {
        return (String::new(), normalized.to_string());
    }
    (frontmatter.join("\n"), body.join("\n"))
}

fn rule_task_trigger(frontmatter: &str) -> Option<String> {
    let mut triggers = Vec::new();
    let mut capture_list = false;
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if capture_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                triggers.push(item.trim_matches('"').trim_matches('\'').to_string());
                continue;
            }
            if !trimmed.starts_with(char::is_whitespace) {
                capture_list = false;
            }
        }
        if lower.starts_with("task_triggers:") || lower.starts_with("task-triggers:") {
            let value = trimmed
                .split_once(':')
                .map(|(_, value)| value.trim())
                .unwrap_or("");
            if value.is_empty() {
                capture_list = true;
            } else {
                triggers.push(value.trim_matches('"').trim_matches('\'').to_string());
            }
            continue;
        }
        for key in ["task_trigger:", "task-trigger:", "trigger:", "task:"] {
            if lower.starts_with(key) {
                let value = trimmed
                    .split_once(':')
                    .map(|(_, value)| value.trim())
                    .unwrap_or("");
                if !value.is_empty() {
                    triggers.push(value.trim_matches('"').trim_matches('\'').to_string());
                }
            }
        }
    }
    let value = triggers
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn compile_always_rules(account_rules: &[RuleFile], project_rules: &[RuleFile]) -> String {
    [
        "## Always Follow These Rules".to_string(),
        String::new(),
        "### From User Account".to_string(),
        compile_always_rule_group(account_rules),
        String::new(),
        "### From This Project".to_string(),
        compile_always_rule_group(project_rules),
    ]
    .join("\n")
}

fn compile_always_rule_group(rules: &[RuleFile]) -> String {
    let always = rules.iter().filter(|rule| rule.always).collect::<Vec<_>>();
    if always.is_empty() {
        return "- No always rules are configured yet.".into();
    }
    always
        .into_iter()
        .map(|rule| format!("### {}\n\n{}", rule.title, rule.content.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn compile_on_demand_rule_index(account_rules: &[RuleFile], project_rules: &[RuleFile]) -> String {
    [
        "## Follow Related On-Demand Rules".to_string(),
        String::new(),
        "Read the relevant rule file before performing a task covered by that rule.".to_string(),
        String::new(),
        "### From User Account".to_string(),
        compile_rule_index(account_rules, "$KOTA_ACCOUNT_RULES_DIR"),
        String::new(),
        "### From This Project".to_string(),
        compile_rule_index(project_rules, "project-rules"),
    ]
    .join("\n")
}

fn compile_rule_index(rules: &[RuleFile], root: &str) -> String {
    let on_demand = rules.iter().filter(|rule| !rule.always).collect::<Vec<_>>();
    if on_demand.is_empty() {
        return "- No on-demand rules are configured yet.".into();
    }
    on_demand
        .into_iter()
        .map(|rule| {
            let task = rule
                .task_trigger
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(&rule.title);
            format!("- Task: {}\n  Rules: `{root}/{}`", task, rule.file_name)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Clone)]
struct TeammateInfo {
    agent_id: String,
    display_name: String,
    aka: String,
}

fn collect_project_teammates(
    ctx: &IncarnationContext,
    current_agent_id: &str,
) -> Result<Vec<TeammateInfo>, String> {
    let agents_root = ctx.project_root.join(".agent-workspaces");
    if !agents_root.exists() {
        return Ok(vec![TeammateInfo {
            agent_id: current_agent_id.to_string(),
            display_name: current_agent_id.to_string(),
            aka: current_agent_id.to_string(),
        }]);
    }
    let mut teammates = Vec::new();
    for entry in fs::read_dir(&agents_root)
        .map_err(|err| format!("read {}: {err}", agents_root.display()))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_dir()
            || (!path.join("agent.yaml").is_file() && !path.join("SHELL.yaml").is_file())
        {
            continue;
        }
        let Some(agent_id) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let agent_yaml = read_yaml_mapping(&path.join("agent.yaml"))?;
        let status = yaml_string(&agent_yaml, "status").unwrap_or_else(|| "active".into());
        if status.eq_ignore_ascii_case("archived") || status.eq_ignore_ascii_case("deleted") {
            continue;
        }
        let display_name = yaml_string(&agent_yaml, "display-name")
            .or_else(|| yaml_string(&agent_yaml, "displayName"))
            .unwrap_or_else(|| agent_id.clone());
        teammates.push(TeammateInfo {
            aka: agent_aka_from_display_name(&display_name),
            agent_id,
            display_name,
        });
    }
    teammates.sort_by(|a, b| a.aka.cmp(&b.aka).then(a.agent_id.cmp(&b.agent_id)));
    Ok(teammates)
}

fn compile_teammate_rows(teammates: &[TeammateInfo], current_agent_id: &str) -> String {
    if teammates.is_empty() {
        return "- No active project teammates are present yet.".into();
    }
    teammates
        .iter()
        .map(|teammate| {
            let suffix = if teammate.agent_id == current_agent_id {
                " - you"
            } else {
                ""
            };
            format!(
                "- `{}` - AKA `{}` - {}{}",
                teammate.agent_id, teammate.aka, teammate.display_name, suffix
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn compile_runtime_teammate_rows(
    account_user: &AccountUserIdentity,
    teammates: &[TeammateInfo],
    current_agent_id: &str,
) -> String {
    let mut rows = Vec::new();
    if let Some(row) = compile_account_user_teammate_row(account_user) {
        rows.push(row);
    }
    rows.push(compile_teammate_rows(teammates, current_agent_id));
    rows.join("\n")
}

fn compile_account_user_teammate_row(account_user: &AccountUserIdentity) -> Option<String> {
    let name = account_user.name.trim();
    if name.is_empty() || name == DEFAULT_ACCOUNT_USER_NAME {
        return None;
    }
    Some(format!("- Your human, the user's name is {name}"))
}

fn agent_aka_from_display_name(display_name: &str) -> String {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return "Agent".into();
    }
    let without_project = trimmed
        .split_once(" v. ")
        .map(|(head, _)| head)
        .unwrap_or(trimmed)
        .trim();
    let without_bunshin = without_project
        .trim_end_matches("-Bunshin")
        .trim_end_matches("-Bunshin II")
        .trim();
    let words = without_bunshin.split_whitespace().collect::<Vec<_>>();
    if words.len() >= 2 && matches!(words[0], "Jr." | "Sr." | "Dr." | "Lady" | "Lord") {
        return format!("{} {}", words[0], words[1]);
    }
    if words.len() > 1 && matches!(words[0], "CC" | "Dex" | "Gem" | "Op") {
        return words[0].to_string();
    }
    without_bunshin.to_string()
}

fn backup_legacy_runtime_files(source: &Path, backup: &Path) -> Result<(), String> {
    fs::create_dir_all(backup).map_err(|err| format!("create {}: {err}", backup.display()))?;
    for name in [
        "agent.yaml",
        "SHELL.yaml",
        "GHOST.md",
        "AGENTS.md",
        "CLAUDE.md",
        "opencode.json",
    ] {
        let path = source.join(name);
        if !path.is_file() {
            continue;
        }
        if is_adapter_filename(name) && !file_contains_kota_adapter_marker(&path) {
            continue;
        }
        fs::copy(&path, backup.join(name))
            .map_err(|err| format!("backup {}: {err}", path.display()))?;
    }
    Ok(())
}

fn restore_legacy_runtime_files(backup: &Path, target: &Path) -> Result<(), String> {
    if !backup.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(backup).map_err(|err| format!("read {}: {err}", backup.display()))? {
        let entry = entry.map_err(|err| format!("read backup entry: {err}"))?;
        let source = entry.path();
        if !source.is_file() {
            continue;
        }
        let dest = target.join(entry.file_name());
        fs::copy(&source, &dest).map_err(|err| format!("restore {}: {err}", dest.display()))?;
    }
    Ok(())
}

fn cleanup_legacy_runtime_files_from_project_tree(ctx: &IncarnationContext) -> Result<(), String> {
    for name in ["agent.yaml", "SHELL.yaml", "GHOST.md", "opencode.json"] {
        remove_untracked_project_file(&ctx.worktree_root, name)?;
    }
    for name in [".agents", ".kota"] {
        remove_untracked_project_file(&ctx.worktree_root, name)?;
    }
    prune_stale_kota_skill_links(
        &ctx.worktree_root.join(".claude").join("skills"),
        &[],
        &[&ctx.worktree_root.join(".agents").join("skills")],
        &["../../.agents/skills"],
    )?;
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = ctx.worktree_root.join(name);
        if !path.is_file() || !file_contains_kota_adapter_marker(&path) {
            continue;
        }
        let source = if ctx.project_root.join(name).is_file() {
            ctx.project_root.join(name)
        } else {
            ctx.source_dir.join(name)
        };
        if source.is_file() {
            fs::copy(&source, &path)
                .map_err(|err| format!("restore project {}: {err}", path.display()))?;
        } else if !git_path_tracked(&ctx.worktree_root, name)? {
            fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
        }
    }
    restore_deleted_project_skill_files(ctx)?;
    Ok(())
}

fn remove_untracked_project_file(worktree: &Path, relative: &str) -> Result<(), String> {
    let path = worktree.join(relative);
    if !path.exists() || git_path_tracked(worktree, relative)? {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(&path).map_err(|err| format!("remove {}: {err}", path.display()))
    } else {
        fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))
    }
}

fn restore_deleted_project_skill_files(ctx: &IncarnationContext) -> Result<(), String> {
    restore_missing_project_skill_files(
        &ctx.project_root.join(".claude").join("skills"),
        &ctx.worktree_root.join(".claude").join("skills"),
    )?;
    restore_missing_project_skill_files(
        &ctx.source_dir.join(".claude").join("skills"),
        &ctx.worktree_root.join(".claude").join("skills"),
    )
}

fn restore_missing_project_skill_files(source: &Path, dest: &Path) -> Result<(), String> {
    if !source.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(source).map_err(|err| format!("read {}: {err}", source.display()))? {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", source.display()))?;
        let source_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        if source_path.is_dir() {
            restore_missing_project_skill_files(&source_path, &dest_path)?;
        } else if source_path.is_file() && !dest_path.exists() {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("create {}: {err}", parent.display()))?;
            }
            fs::copy(&source_path, &dest_path)
                .map_err(|err| format!("restore {}: {err}", dest_path.display()))?;
        }
    }
    Ok(())
}

fn git_path_tracked(worktree: &Path, relative: &str) -> Result<bool, String> {
    let output = Command::new("git")
        .current_dir(worktree)
        .args(["ls-files", "--error-unmatch", "--", relative])
        .output()
        .map_err(|err| format!("spawn git ls-files in {}: {err}", worktree.display()))?;
    Ok(output.status.success())
}

fn is_adapter_filename(name: &str) -> bool {
    matches!(name, "AGENTS.md" | "CLAUDE.md")
}

fn file_contains_kota_adapter_marker(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|text| text.contains("<!-- kota:adapter:"))
        .unwrap_or(false)
}

fn prune_stale_kota_skill_links(
    dir: &Path,
    requested: &[&str],
    absolute_roots: &[&Path],
    relative_prefixes: &[&str],
) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if requested
            .iter()
            .any(|requested_name| *requested_name == name)
        {
            continue;
        }
        let path = entry.path();
        if is_kota_skill_projection_link(&path, absolute_roots, relative_prefixes)? {
            fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
        }
    }
    Ok(())
}

fn prune_inactive_skill_projection(
    cwd: &Path,
    dir: &Path,
    account_skills: &Path,
    active_dir: &Path,
) -> Result<(), String> {
    let relative_prefixes = ["../.agents/skills", "../../.agents/skills"];
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        if is_kota_skill_projection_link(dir, &[account_skills, active_dir], &relative_prefixes)? {
            fs::remove_file(dir).map_err(|err| format!("remove {}: {err}", dir.display()))?;
        }
        return Ok(());
    }

    prune_stale_kota_skill_links(dir, &[], &[account_skills, active_dir], &relative_prefixes)?;
    remove_empty_dir(dir)?;
    if let Some(parent) = dir.parent() {
        if parent != cwd {
            remove_empty_dir(parent)?;
        }
    }
    Ok(())
}

fn remove_skill_projection_dir_symlink(
    dir: &Path,
    account_skills: &Path,
    other_dir: &Path,
) -> Result<(), String> {
    let prefixes = ["../.agents/skills", "../../.agents/skills"];
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return Ok(());
    };
    if meta.file_type().is_symlink()
        && is_kota_skill_projection_link(dir, &[account_skills, other_dir], &prefixes)?
    {
        fs::remove_file(dir).map_err(|err| format!("remove {}: {err}", dir.display()))?;
    }
    Ok(())
}

fn remove_empty_dir(path: &Path) -> Result<(), String> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(err) => Err(format!("remove empty dir {}: {err}", path.display())),
    }
}

fn install_kota_skill_link<T: AsRef<Path>>(
    target: T,
    link: &Path,
    absolute_roots: &[&Path],
    relative_prefixes: &[&str],
) -> Result<bool, String> {
    if let Ok(meta) = fs::symlink_metadata(link) {
        let target_matches = fs::read_link(link)
            .map(|current| current == target.as_ref())
            .unwrap_or(false);
        if meta.file_type().is_symlink() && target_matches {
            return Ok(true);
        }
        if meta.file_type().is_symlink()
            && (target_matches
                || is_kota_skill_projection_link(link, absolute_roots, relative_prefixes)?)
        {
            fs::remove_file(link).map_err(|err| format!("remove {}: {err}", link.display()))?;
        } else {
            return Ok(false);
        }
    }
    replace_symlink(target, link)?;
    Ok(true)
}

fn is_kota_skill_projection_link(
    path: &Path,
    absolute_roots: &[&Path],
    relative_prefixes: &[&str],
) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(_) => return Ok(false),
    };
    if !meta.file_type().is_symlink() {
        return Ok(false);
    }
    let target =
        fs::read_link(path).map_err(|err| format!("readlink {}: {err}", path.display()))?;
    if target.is_absolute() && absolute_roots.iter().any(|root| target.starts_with(root)) {
        return Ok(true);
    }
    let target_text = target.to_string_lossy().replace('\\', "/");
    Ok(relative_prefixes
        .iter()
        .any(|prefix| target_text == *prefix || target_text.starts_with(&format!("{prefix}/"))))
}

fn remove_matching_symlink(link: &Path, target: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return Ok(());
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    let current =
        fs::read_link(link).map_err(|err| format!("readlink {}: {err}", link.display()))?;
    if current == target {
        fs::remove_file(link).map_err(|err| format!("remove {}: {err}", link.display()))?;
    }
    Ok(())
}

fn remove_symlink_if_exists(link: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        fs::remove_file(link).map_err(|err| format!("remove {}: {err}", link.display()))?;
    }
    Ok(())
}

fn migrate_missing_skills_file(cwd: &Path) -> Result<(), String> {
    let legacy = cwd.join(".kota").join("missing-skills.txt");
    if !legacy.is_file() {
        return Ok(());
    }
    let next = cwd.join("missing-skills.txt");
    if next.exists() {
        fs::remove_file(&legacy).map_err(|err| format!("remove {}: {err}", legacy.display()))?;
    } else {
        fs::rename(&legacy, &next)
            .map_err(|err| format!("move {} -> {}: {err}", legacy.display(), next.display()))?;
    }
    Ok(())
}

fn replace_symlink<T: AsRef<Path>>(target: T, link: &Path) -> Result<(), String> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    if let Ok(meta) = fs::symlink_metadata(link) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(link).map_err(|err| format!("remove {}: {err}", link.display()))?;
        } else {
            fs::remove_file(link).map_err(|err| format!("remove {}: {err}", link.display()))?;
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target.as_ref(), link).map_err(|err| {
            format!(
                "symlink {} -> {}: {err}",
                link.display(),
                target.as_ref().display()
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        return Err("symlink projections require a Unix-like platform".into());
    }
    Ok(())
}

fn run_git_plain(cwd: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| format!("spawn git {}: {err}", args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "git {} failed: {}{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn path_string(path: &Path) -> String {
    path.display().to_string()
}

pub(crate) fn credit_events_path(project_root: &Path) -> PathBuf {
    project_root.join("credits").join("events.jsonl")
}

fn default_credit_record(incarnations: u64) -> ProjectAgentRecord {
    ProjectAgentRecord {
        turns: 0,
        incarnations,
        estimated_tokens: 0,
        commends: 0,
        last_active_at: None,
    }
}

fn default_project_agent_record() -> ProjectAgentRecord {
    default_credit_record(1)
}

fn credit_value_str<'a>(value: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| value.get(*key)?.as_str())
}

fn credit_value_u64(value: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| value.get(*key)?.as_u64())
}

fn credit_event_matches_agent(value: &serde_json::Value, agent_id: &str) -> bool {
    credit_value_str(
        value,
        &["agent_id", "agentId", "incarnation_id", "incarnationId"],
    )
    .is_some_and(|id| id == agent_id)
}

fn credit_token_estimate(value: &serde_json::Value) -> u64 {
    if let Some(explicit) = credit_value_u64(value, &["estimated_tokens", "estimatedTokens"]) {
        return explicit;
    }
    credit_value_u64(
        value,
        &[
            "input_tokens_estimate",
            "inputTokensEstimate",
            "input_tokens",
            "inputTokens",
        ],
    )
    .unwrap_or(0)
        + credit_value_u64(
            value,
            &[
                "output_tokens_estimate",
                "outputTokensEstimate",
                "output_tokens",
                "outputTokens",
            ],
        )
        .unwrap_or(0)
}

fn load_project_agent_credit_record(project_root: &Path, agent_id: &str) -> ProjectAgentRecord {
    let path = credit_events_path(project_root);
    load_credit_record_from_path(&path, default_project_agent_record(), |value| {
        credit_event_matches_agent(value, agent_id)
    })
}

/// This agent's product Turns, the count its profile shows. None when the ledger
/// exists but can't be read; a project without a ledger has no Turns yet.
pub(crate) fn project_agent_turns(project_root: &Path, agent_id: &str) -> Option<u64> {
    match fs::metadata(credit_events_path(project_root)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => None,
        _ => Some(load_project_agent_credit_record(project_root, agent_id).turns),
    }
}

fn load_credit_record_from_path<F>(
    path: &Path,
    default_record: ProjectAgentRecord,
    matches_record: F,
) -> ProjectAgentRecord
where
    F: Fn(&serde_json::Value) -> bool,
{
    let Ok(text) = fs::read_to_string(path) else {
        return default_record;
    };

    let mut record = default_record;
    let mut ledger_incarnations = 0;
    let mut latest: Option<String> = None;

    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if !matches_record(&value) {
            continue;
        }
        if let Some(occurred_at) = credit_value_str(
            &value,
            &["occurred_at", "occurredAt", "created_at", "createdAt"],
        ) {
            if latest
                .as_deref()
                .map_or(true, |current| occurred_at > current)
            {
                latest = Some(occurred_at.to_string());
            }
        }

        match credit_value_str(&value, &["event"]) {
            Some("turn") => {
                record.turns += credit_value_u64(&value, &["turn_count", "turnCount"]).unwrap_or(1);
                record.estimated_tokens += credit_token_estimate(&value);
            }
            Some("commend") => {
                record.commends += 1;
            }
            Some("incarnation_segment_opened") | Some("incarnationSegmentOpened") => {
                ledger_incarnations += 1;
            }
            _ => {}
        }
    }

    if ledger_incarnations > 0 {
        record.incarnations = ledger_incarnations;
    }
    record.last_active_at = latest;
    record
}

pub(crate) fn append_project_credit_event(
    project_root: &Path,
    event: &serde_json::Value,
) -> Result<(), String> {
    append_credit_event_to_path(&credit_events_path(project_root), event)
}

fn append_incarnation_credit_events(
    ctx: &IncarnationContext,
    hero_id: &str,
    agent_id: &str,
    display_name: &str,
) -> Result<(), String> {
    let project_id = ctx
        .project_id
        .clone()
        .or_else(|| {
            ctx.project_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Project".into());
    let event = serde_json::json!({
        "event": "incarnation_segment_opened",
        "hero_id": hero_id,
        "agent_id": agent_id,
        "incarnation_id": agent_id,
        "project_id": project_id,
        "display_name": display_name,
        "occurred_at": chrono::Utc::now().to_rfc3339(),
    });
    append_project_credit_event(&ctx.project_root, &event)
}

fn append_credit_event_to_path(path: &Path, event: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| format!("open {}: {err}", path.display()))?;
    use std::io::Write as _;
    writeln!(file, "{}", event).map_err(|err| format!("write {}: {err}", path.display()))
}

fn yaml_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

fn load_project_agent_detail(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
) -> Result<ProjectAgentDetail, String> {
    load_project_agent_detail_with_repairs(manager, requested_project_root, agent_id, true)
}

fn load_project_agent_detail_with_repairs(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
    repair: bool,
) -> Result<ProjectAgentDetail, String> {
    let ctx = resolve_shell_context(manager, requested_project_root, agent_id)?;
    load_project_agent_detail_in_context(ctx, agent_id, repair)
}

fn load_project_agent_detail_in_context(
    ctx: IncarnationContext,
    agent_id: &str,
    repair: bool,
) -> Result<ProjectAgentDetail, String> {
    if !ctx.cwd.exists() {
        return Err(format!(
            "project agent workspace not found: {}",
            ctx.cwd.display()
        ));
    }
    ensure_incarnation_project_files_worktree(&ctx, agent_id)?;

    let agent_yaml_path = ctx.cwd.join("agent.yaml");
    let agent_yaml = read_yaml_mapping(&agent_yaml_path).unwrap_or_default();
    let shell_path = ctx.cwd.join("SHELL.yaml");
    let (shell, cli, shell_revision) = if repair {
        let shell_cwd = ctx.cwd.clone();
        let normalized_path = shell_path.clone();
        let projection_ctx = ctx.clone();
        let hydration_agent = agent_id.to_string();
        adapter_sync::call(move || {
            let metadata_lock = shell_switch::metadata_lock(&shell_cwd);
            let metadata_guard = metadata_lock.lock().unwrap();
            let identity = read_yaml_mapping(&shell_cwd.join("agent.yaml"))?;
            let shell_text = fs::read_to_string(&normalized_path)
                .map_err(|error| format!("read {}: {error}", normalized_path.display()))?;
            let mut shell = parse_shell_yaml(&shell_text)?;
            let cli = cli_from_project_agent_files(&shell_cwd, &shell, &identity)?;
            normalize_shell_for_cli(&mut shell, cli);
            persist_normalized_shell_if_changed(&normalized_path, &shell_text, &shell)?;
            ensure_project_projections(&projection_ctx)?;
            if let Err(error) = if metadata_guard.starting.is_none() {
                project_account_skills_inner(&shell_cwd, cli, &shell.skills).map(|_| ())
            } else { Ok(()) } {
                kota_debug_log(&format!(
                    "[adapter-sync] agent={hydration_agent} hydration skills: {error}"
                ));
            }
            let revision = if cli == pty::agent::AgentCli::KotaLocal {
                // Match the values returned here, not a later external edit of the file.
                let persisted = if shell_text.trim().is_empty() { shell_text } else { compile_shell_yaml_text(&shell) };
                Some(puppeteer_setup::revision(Some(persisted.as_bytes())))
            } else { None };
            Ok((shell, cli, revision))
        })?
    } else {
        let shell_text = fs::read_to_string(&shell_path)
            .map_err(|error| format!("read {}: {error}", shell_path.display()))?;
        let mut shell = parse_shell_yaml(&shell_text)?;
        let cli = cli_from_project_agent_files(&ctx.cwd, &shell, &agent_yaml)?;
        normalize_shell_for_cli(&mut shell, cli);
        let revision = (cli == pty::agent::AgentCli::KotaLocal)
            .then(|| puppeteer_setup::revision(Some(shell_text.as_bytes())));
        (shell, cli, revision)
    };
    let adapter_path = existing_adapter_path(&ctx.cwd, shell_switch::effective_provider(&agent_yaml)?.unwrap_or(cli));
    let adapter_text = fs::read_to_string(&adapter_path).unwrap_or_default();
    let ghost = extract_adapter_ghost(&adapter_text).unwrap_or_else(|| {
        adapter_text
            .split("<!-- kota:rule-index:start -->")
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    });

    let display_name = yaml_string(&agent_yaml, "display-name")
        .or_else(|| yaml_string(&agent_yaml, "displayName"))
        .unwrap_or_else(|| agent_id.to_string());
    let name_fields = yaml_value::<ProjectAgentNameFieldsWire>(&agent_yaml, "display-name-fields");
    let source_hero_id = yaml_string(&agent_yaml, "recruited-from")
        .or_else(|| yaml_nested_string(&agent_yaml, &["source", "hero-id"]))
        .unwrap_or_else(|| "unknown".into());
    let source_profile = load_tavern_hero_profile(&tavern_hero_dir(&source_hero_id))
        .ok()
        .flatten();
    let source_hero_name = source_profile
        .as_ref()
        .map(|profile| profile.name.clone())
        .unwrap_or_else(|| source_hero_id.clone());
    let project_name = ctx
        .project_id
        .clone()
        .or_else(|| {
            ctx.project_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Project".into());
    let status = yaml_string(&agent_yaml, "status").unwrap_or_else(|| "active".into());
    let archived_at =
        yaml_string(&agent_yaml, "archived-at").or_else(|| yaml_string(&agent_yaml, "archivedAt"));
    let session_id =
        yaml_string(&agent_yaml, "session-id").or_else(|| yaml_string(&agent_yaml, "sessionId"));
    let session_source = yaml_string(&agent_yaml, "session-source")
        .or_else(|| yaml_string(&agent_yaml, "sessionSource"));
    let dirty_summary = project_work_dirty_status_short(&ctx.worktree_root).unwrap_or_default();
    let provider = shell
        .provider
        .clone()
        .unwrap_or_else(|| shell_name_for_cli(cli).into());
    let model = shell
        .model
        .clone()
        .or_else(|| yaml_string(&agent_yaml, "model"))
        .unwrap_or_else(|| "default".into());
    let invite_eligibility = tavern_invite::eligibility(
        &kota_home_dir().join("heroes"),
        tavern_invite::hero_id(ctx.project_id.as_deref(), &ctx.project_root, agent_id),
        &display_name,
        &ghost,
    )?;
    let avatar_id =
        yaml_string(&agent_yaml, "avatar-id").or_else(|| yaml_string(&agent_yaml, "avatarId"));

    Ok(ProjectAgentDetail {
        agent_id: agent_id.to_string(),
        display_name,
        name_fields,
        source_hero_id,
        source_hero_name,
        project_id: ctx.project_id.unwrap_or_else(|| project_name.clone()),
        project_name,
        cli,
        provider,
        model,
        effort: shell
            .effort
            .clone()
            .or_else(|| yaml_string(&agent_yaml, "effort")),
        auto_route: shell_auto_route(&shell, cli),
        avatar_id,
        skills: shell.skills.clone(),
        args: shell.args.clone(),
        ghost,
        adapter_path: path_string(&adapter_path),
        shell_path: path_string(&shell_path),
        shell_revision,
        applied_to_session: None,
        agent_yaml_path: path_string(&agent_yaml_path),
        notes: project_agent_notes(&ctx.cwd),
        status,
        solo: solo::on(&agent_yaml),
        archived_at,
        invite_eligibility,
        record: load_project_agent_credit_record(&ctx.project_root, agent_id),
        forkable: project_agent_cli_supports_bunshin(cli),
        session_id,
        session_source,
        dirty: !dirty_summary.trim().is_empty(),
        dirty_summary,
    })
}

fn commend_project_agent(
    manager: &IntegrationManager,
    request: ProjectAgentCommendRequest,
) -> Result<ProjectAgentRecord, String> {
    let agent_id = request.agent_id;
    let source = match request.source.as_str() {
        "agent-bar" | "table-card" | "terminal-header" | "violet-room" => request.source.as_str(),
        other => return Err(format!("unsupported commend source: {other}")),
    };
    let ctx = resolve_incarnation_context(manager, request.project_root.as_deref(), &agent_id)?;
    if !ctx.cwd.exists() {
        return Err(format!(
            "project agent workspace not found: {}",
            ctx.cwd.display()
        ));
    }

    let agent_yaml_path = ctx.cwd.join("agent.yaml");
    let agent_yaml = read_yaml_mapping(&agent_yaml_path).unwrap_or_default();
    let source_hero_id = yaml_string(&agent_yaml, "recruited-from")
        .or_else(|| yaml_nested_string(&agent_yaml, &["source", "hero-id"]))
        .unwrap_or_else(|| "unknown".into());
    let project_id = ctx
        .project_id
        .clone()
        .or_else(|| {
            ctx.project_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Project".into());
    let occurred_at = chrono::Utc::now().to_rfc3339();
    let session_id =
        yaml_string(&agent_yaml, "session-id").or_else(|| yaml_string(&agent_yaml, "sessionId"));

    let mut event = serde_json::json!({
        "event": "commend",
        "hero_id": source_hero_id,
        "agent_id": agent_id.clone(),
        "incarnation_id": agent_id.clone(),
        "project_id": project_id,
        "occurred_at": occurred_at,
        "source": source,
    });
    if let Some(session_id) = session_id {
        if let Some(map) = event.as_object_mut() {
            map.insert("session_id".into(), serde_json::Value::String(session_id));
        }
    }

    append_project_credit_event(&ctx.project_root, &event)?;
    Ok(load_project_agent_credit_record(
        &ctx.project_root,
        &agent_id,
    ))
}

fn save_project_agent_detail(
    manager: &IntegrationManager,
    request: ProjectAgentSaveRequest,
) -> Result<ProjectAgentDetail, String> {
    ensure_unique_project_agent_display_name(
        manager,
        request.project_root.as_deref(),
        &request.agent_id,
        &request.display_name,
    )?;
    let ctx =
        resolve_shell_context(manager, request.project_root.as_deref(), &request.agent_id)?;
    let agent_yaml_path = ctx.cwd.join("agent.yaml");
    let metadata_lock = shell_switch::metadata_lock(&ctx.cwd);
    let metadata_guard = metadata_lock.lock().unwrap();
    let mut agent_yaml = read_yaml_mapping(&agent_yaml_path)?;
    let shell_path = ctx.cwd.join("SHELL.yaml");
    let shell_before = fs::read_to_string(&shell_path).map_err(|e| e.to_string())?;
    let mut shell = parse_shell_yaml(&shell_before)?;
    let previous_shell = shell.clone();
    let previous_cli = cli_from_project_agent_files(&ctx.cwd, &shell, &agent_yaml)?;
    if previous_cli == pty::agent::AgentCli::KotaLocal
        && request.shell_revision.as_deref() != Some(puppeteer_setup::revision(Some(shell_before.as_bytes())).as_str()) {
        return Err("local_config_changed".into());
    }
    shell_switch::preserve_legacy_provider(&ctx.cwd, &mut agent_yaml, &shell,
        pty::agent::live_provider_for(&ctx.project_root, &request.agent_id, &ctx.cwd))?;
    let active_cli = shell_switch::effective_provider(&agent_yaml)?.unwrap_or(previous_cli);
    let cli = request.provider.as_deref().map(cli_from_shell_name).transpose()?.unwrap_or(previous_cli);
    let previous_display_name = yaml_string(&agent_yaml, "display-name")
        .or_else(|| yaml_string(&agent_yaml, "displayName"))
        .unwrap_or_else(|| request.agent_id.clone());
    let display_name = request.display_name.trim();
    let model = request.model.trim();
    let next_effort = request
        .effort
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut other_shells = previous_shell.other_shells.clone();
    let mut returning = RememberedShell::default();
    if cli != previous_cli {
        let left = shell_name_for_cli(previous_cli);
        other_shells.remove(left);
        if let Some(entry) = RememberedShell::leaving(&previous_shell, previous_cli) { other_shells.insert(left.into(), entry); }
        returning = other_shells.remove(shell_name_for_cli(cli)).unwrap_or_default();
    }
    let restoring = request.restore_shell && cli != previous_cli;
    let (model, next_effort) = match &returning.model {
        Some(model) if restoring => (model.as_str(), if cli == pty::agent::AgentCli::KotaLocal {
            Some(local_rpc::models::saved_thinking(returning.effort.as_deref()).to_string())
        } else { returning.effort.clone() }),
        _ => (model, next_effort),
    };
    // Identity/skills saves of legacy Local shells are allowed. Only a real
    // shell selection change needs shape validation, without Pi/auth IO while
    // holding the metadata lock on adapter_sync's single worker.
    // Kota Local only: Auto Route saves the requested pair, a concrete model keeps the saved one,
    // and any other provider never carries it. Coming back brings the pair left behind, unless the save has its own.
    let requested_route = request.auto_route.clone().or_else(|| returning.auto_route.as_ref().map(|group| group.group()));
    let next_auto_route = if cli != pty::agent::AgentCli::KotaLocal { None }
        else if model == local_rpc::auto_route::MODEL_ARG { requested_route.as_ref().map(local_rpc::auto_route::ShellGroup::from) }
        else if cli != previous_cli { returning.auto_route.clone() }
        else { previous_shell.auto_route.clone() };
    if cli == pty::agent::AgentCli::KotaLocal && (cli != previous_cli
        || normalize_model_for_cli(cli, model) != normalize_model_for_cli(cli, previous_shell.model.as_deref().unwrap_or("default"))
        || next_effort != previous_shell.effort || next_auto_route != previous_shell.auto_route) {
        local_rpc::models::validate_saved_selection(model, next_effort.as_deref()).map_err(|e| e.to_string())?;
        if model == local_rpc::auto_route::MODEL_ARG {
            // Shape only: no Pi, auth or Jev IO under the metadata lock.
            local_rpc::auto_route::gate(requested_route.as_ref()).map_err(|e| e.to_string())?;
        }
    }
    let next_avatar_id = request
        .avatar_id
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let next_skills = request
        .skills
        .iter()
        .map(|skill| skill.trim().to_string())
        .filter(|skill| !skill.is_empty())
        .collect::<Vec<_>>();

    yaml_set_string(&mut agent_yaml, "id", &request.agent_id);
    yaml_set_string(&mut agent_yaml, "display-name", display_name);
    if let Some(name_fields) = request.name_fields.as_ref() {
        yaml_set_value(&mut agent_yaml, "display-name-fields", name_fields)?;
    }
    if let Some(avatar_id) = next_avatar_id.as_deref() {
        yaml_set_string(&mut agent_yaml, "avatar-id", avatar_id);
    } else {
        yaml_remove(&mut agent_yaml, "avatar-id");
    }
    for key in ["model", "effort", "skills"] {
        yaml_remove(&mut agent_yaml, key);
    }
    write_yaml_mapping(&agent_yaml_path, &agent_yaml)?;

    if cli != previous_cli {
        // Provider-specific flags never cross shells. The six-provider defaults
        // are filled by the editor; explicit model/effort still remain editable.
        shell.args.clear();
        shell.command = Some(cli.bin().into());
        shell.auto_route_manual = returning.auto_route_manual.filter(|_| restoring);
    }
    shell.other_shells = other_shells;
    shell.provider = Some(shell_name_for_cli(cli).into());
    shell.model = Some(normalize_model_for_cli(cli, model).to_string());
    shell.effort = next_effort;
    shell.auto_route = next_auto_route;
    // After a group edit the saved manual choice names one of its cards, or is dropped.
    if let Some(group) = shell.auto_route.as_ref().filter(|group| cli == pty::agent::AgentCli::KotaLocal && !group.is_empty()) {
        let manual = (request.enable_auto_string && model == local_rpc::auto_route::MODEL_ARG).then_some(None);
        if let (_, Some(store)) = local_rpc::auto_route::settle_manual(&group.group(), manual, shell.auto_route_manual.as_ref()) {
            shell.auto_route_manual = store;
        }
    }
    shell.skills = next_skills;
    sync_shell_launch_args(&mut shell, cli);
    let skills_changed = previous_shell.skills != shell.skills;
    let shell_changed = previous_shell != shell;
    if shell_changed {
        adapter_sync::atomic_replace(&shell_path, compile_shell_yaml_text(&shell).as_bytes())?;
    }
    let adapter_path = existing_adapter_path(&ctx.cwd, active_cli);
    let adapter_text = fs::read_to_string(&adapter_path)
        .map_err(|err| format!("read {}: {err}", adapter_path.display()))?;
    let previous_ghost = extract_adapter_ghost(&adapter_text).unwrap_or_else(|| {
        adapter_text
            .split("<!-- kota:rule-index:start -->")
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    });
    let ghost_changed = previous_ghost != request.ghost;
    let name_changed = previous_display_name.trim() != display_name;
    if ghost_changed || name_changed {
        let adapter_text = if ghost_changed {
            replace_adapter_ghost(&adapter_text, &request.ghost)?
        } else {
            adapter_text
        };
        let adapter_text = if name_changed {
            replace_adapter_title(&adapter_text, display_name)
        } else {
            adapter_text
        };
        adapter_sync::write_if_changed(&adapter_path, adapter_text.as_bytes())?;
    }
    drop(metadata_guard);
    if skills_changed {
        project_account_skills(&ctx.cwd, cli, &shell.skills)?;
    }
    if ghost_changed || name_changed || shell_changed || skills_changed {
        regenerate_project_adapters_in_root(&ctx.project_root)
            .map_err(|err| format!("Source saved, but adapter sync failed: {err}"))?;
    }
    if name_changed {
        laughing_man::refresh_selected_agent_metadata(
            &ctx.project_root,
            &request.agent_id,
            display_name,
        );
    }

    load_project_agent_detail(manager, request.project_root.as_deref(), &request.agent_id)
}

async fn sync_saved_account_projects(roots: Vec<PathBuf>) -> Result<(), String> {
    let mut errors = Vec::new();
    for root in roots {
        let label = root.display().to_string();
        if let Err(error) =
            adapter_sync::submit(move || sync_project_adapters(&root).into_result()).await
        {
            errors.push(format!("{label}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Source saved, but adapter sync failed: {}",
            errors.join("; ")
        ))
    }
}

fn registered_adapter_projects() -> Result<Vec<PathBuf>, String> {
    let workspaces = kota_home_dir().join("Workspaces");
    if !workspaces.exists() {
        return Ok(Vec::new());
    }
    let mut roots = Vec::new();
    for entry in fs::read_dir(&workspaces).map_err(|err| err.to_string())? {
        let root = entry.map_err(|err| err.to_string())?.path();
        if root.join(".agent-workspaces").is_dir() {
            roots.push(root);
        }
    }
    roots.sort();
    Ok(roots)
}

fn regenerate_project_adapters_for_rules_request(
    project_root: Option<&str>,
    rules_dir: &Path,
) -> Result<(), String> {
    let root = project_root
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| rules_dir.parent().map(Path::to_path_buf));
    let Some(root) = root else {
        return Ok(());
    };
    regenerate_project_adapters_in_root(&root)
}

fn regenerate_workspace_adapters_best_effort(
    workspace: &integrations::WorkspaceProject,
    reason: &str,
) {
    adapter_sync::mark_project(PathBuf::from(&workspace.local_root), reason);
}

fn regenerate_project_adapters_in_root(project_root: &Path) -> Result<(), String> {
    let root = project_root.to_path_buf();
    adapter_sync::call(move || sync_project_adapters(&root).into_result())
}

// The lifecycle mutation has already succeeded. A different agent's invalid
// config must not turn that completed operation into a reported failure.
fn refresh_project_adapters_after_lifecycle(project_root: &Path, reason: &str) {
    if let Err(error) = regenerate_project_adapters_in_root(project_root) {
        kota_debug_log(&format!(
            "[adapter-sync] project={} reason={reason} error={error}",
            project_root.display()
        ));
    }
}

#[derive(Default)]
struct ProjectAdapterSyncResult {
    agents: BTreeMap<String, Result<(), String>>,
    input_error: Option<String>,
}

impl ProjectAdapterSyncResult {
    fn into_result(self) -> Result<(), String> {
        let mut errors: Vec<String> = self.input_error.into_iter().collect();
        errors.extend(
            self.agents.into_iter().filter_map(|(agent, result)| {
                result.err().map(|error| format!("{agent}: {error}"))
            }),
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

fn sync_context(project_root: &Path) -> IncarnationContext {
    IncarnationContext {
        cwd: project_root.to_path_buf(),
        worktree_root: project_root.to_path_buf(),
        project_root: project_root.to_path_buf(),
        source_dir: project_root.to_path_buf(),
        shared_dir: project_memory_dir(project_root),
        rules_dir: project_rules_dir(project_root),
        project_id: project_root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        project_remote: None,
        project_base_ref: "HEAD".into(),
    }
}

fn sync_project_adapters(project_root: &Path) -> ProjectAdapterSyncResult {
    debug_assert!(adapter_sync::on_worker());
    for attempt in 0..3 {
        adapter_sync::take_project(project_root);
        let result = sync_project_adapters_once(project_root);
        adapter_sync::process_pending_events();
        // A mark during compilation belongs to a new run, including when a
        // launch is waiting for this result. Never return an older cached OK.
        if !adapter_sync::take_project(project_root) {
            return result;
        }
        if attempt == 2 {
            adapter_sync::mark_project(project_root.to_path_buf(), "changed during sync");
            return ProjectAdapterSyncResult {
                input_error: Some("project inputs kept changing during sync; retry queued".into()),
                ..result
            };
        }
    }
    unreachable!()
}

fn sync_project_adapters_once(project_root: &Path) -> ProjectAdapterSyncResult {
    adapter_sync::register_project(project_root);
    let mut result = ProjectAdapterSyncResult::default();
    let root = project_root.join(".agent-workspaces");
    if !root.exists() {
        return result;
    }
    let run = (|| -> Result<(), String> {
        let inputs = load_adapter_inputs(&sync_context(project_root), "")?;
        for entry in fs::read_dir(&root).map_err(|err| format!("read {}: {err}", root.display()))? {
            let cwd = entry.map_err(|err| err.to_string())?.path();
            if !cwd.is_dir() || !cwd.join("agent.yaml").is_file() {
                continue;
            }
            let Some(agent) = cwd.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            result.agents.insert(
                agent.to_string(),
                sync_one_project_adapter(project_root, agent, &inputs),
            );
        }
        Ok(())
    })();
    result.input_error = run.err();
    result
}

pub(crate) fn sync_adapter_before_launch(
    root: &Path,
    agent: &str,
    adapter: Option<&Path>,
) -> Result<(), String> {
    // Legacy/dev launches without a materialized incarnation have no generated
    // adapter contract. Normal project agents always have this metadata file.
    if !root
        .join(".agent-workspaces")
        .join(agent)
        .join("agent.yaml")
        .is_file()
    {
        return Ok(());
    }
    let root = root.to_path_buf();
    let agent = agent.to_string();
    let adapter = adapter.map(Path::to_path_buf);
    adapter_sync::call(move || {
        let mut ctx = sync_context(&root);
        ctx.cwd = root.join(".agent-workspaces").join(&agent);
        let projection_error = ensure_project_projections(&ctx).err();
        let mut result = sync_project_adapters(&root);
        let error = projection_error
            .or(result.input_error.take())
            .or_else(|| result.agents.remove(&agent).and_then(Result::err));
        if let Some(error) = error {
            let usable = adapter
                .as_ref()
                .is_some_and(|path| fs::read(path).is_ok_and(|bytes| !bytes.is_empty()));
            if usable {
                kota_debug_log(&format!(
                    "[adapter-sync] project={} agent={} using existing adapter: {}",
                    root.display(),
                    agent,
                    error
                ));
                return Ok(());
            }
            return Err(error);
        }
        Ok(())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AdapterIdentity {
    display_name: String,
    source_hero_id: String,
    status: String,
    legacy_shell: Option<String>,
}

fn adapter_identity_fields(yaml: &serde_yaml::Mapping, agent_id: &str) -> AdapterIdentity {
    AdapterIdentity {
        display_name: yaml_string(yaml, "display-name")
            .or_else(|| yaml_string(yaml, "displayName"))
            .unwrap_or_else(|| agent_id.to_string()),
        source_hero_id: yaml_string(yaml, "recruited-from")
            .or_else(|| yaml_nested_string(yaml, &["source", "hero-id"]))
            .unwrap_or_else(|| "unknown".into()),
        status: yaml_string(yaml, "status")
            .unwrap_or_else(|| "active".into())
            .to_ascii_lowercase(),
        legacy_shell: yaml_string(yaml, "shell"),
    }
}

fn sync_one_project_adapter(
    project_root: &Path,
    agent_id: &str,
    inputs: &AdapterInputs,
) -> Result<(), String> {
    let cwd = project_root.join(".agent-workspaces").join(agent_id);
    let metadata_lock = shell_switch::metadata_lock(&cwd);
    let metadata_guard = metadata_lock.lock().unwrap();
    if metadata_guard.starting.is_some() { return Ok(()); }
    let agent_yaml_path = cwd.join("agent.yaml");
    let agent_yaml = read_yaml_mapping(&agent_yaml_path)?;
    let identity = adapter_identity_fields(&agent_yaml, agent_id);
    if identity.status == "archived" || identity.status == "deleted" {
        return Ok(());
    }
    let shell_path = cwd.join("SHELL.yaml");
    let mut shell = parse_shell_yaml(
        &fs::read_to_string(&shell_path)
            .map_err(|err| format!("read {}: {err}", shell_path.display()))?,
    )?;
    let cli = shell_switch::effective_provider(&agent_yaml)?
        .unwrap_or(cli_from_project_agent_files(&cwd, &shell, &agent_yaml)?);
    shell.provider = Some(shell_name_for_cli(cli).into());
    normalize_shell_for_cli(&mut shell, cli);
    let display_name = identity.display_name;
    let source_hero_id = identity.source_hero_id;
    let adapter_path = existing_adapter_path(&cwd, cli);
    let original = read_optional_adapter(&adapter_path)?;
    let ghost = ghost_for_sync(original.as_deref(), &source_hero_id)?;
    let ctx = IncarnationContext {
        cwd: cwd.clone(),
        worktree_root: cwd.join("project-files"),
        project_root: project_root.to_path_buf(),
        source_dir: project_root.to_path_buf(),
        shared_dir: project_memory_dir(project_root),
        rules_dir: project_rules_dir(project_root),
        project_id: project_root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        project_remote: None,
        project_base_ref: "HEAD".into(),
    };
    project_account_skills_inner(&cwd, cli, &shell.skills)?;
    let mut request = TavernIncarnateHeroRequest {
        agent_id: agent_id.to_string(),
        template_id: source_hero_id,
        display_name,
        name_fields: yaml_value(&agent_yaml, "display-name-fields"),
        project_root: Some(path_string(project_root)),
        progress_id: None,
        profile: TavernHeroProfileDraft {
            hero_id: String::new(),
            name: String::new(),
            name_fields: None,
            provider: shell
                .provider
                .clone()
                .unwrap_or_else(|| shell_name_for_cli(cli).into()),
            model: shell.model.clone().unwrap_or_else(|| "default".into()),
            effort: shell.effort.clone(),
            auto_route: shell_auto_route(&shell, cli),
            avatar_id: yaml_string(&agent_yaml, "avatar-id")
                .or_else(|| yaml_string(&agent_yaml, "avatarId")),
            skills: shell.skills.clone(),
            ghost,
            shell: compile_shell_yaml_text(&shell),
            archived: false,
            dismissed: false,
            kind: None,
            source: None,
        },
    };
    adapter_sync::update_adapter(&adapter_path, |observed| {
        request.profile.ghost = ghost_for_sync(observed, &request.template_id)?;
        compile_provider_adapter_with_inputs(&request, &ctx, cli, inputs)
    })
    .map(|_| ())
}

fn read_optional_adapter(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("read {}: {err}", path.display())),
    }
}

fn ghost_for_sync(adapter: Option<&str>, hero: &str) -> Result<String, String> {
    if let Some(adapter) = adapter {
        return extract_adapter_ghost(adapter)
            .ok_or_else(|| "existing adapter has no valid Ghost section; preserved file".into());
    }
    Ok(load_tavern_hero_profile(&tavern_hero_dir(hero))?
        .map(|profile| profile.ghost)
        .unwrap_or_default())
}

pub(crate) fn resolve_project_agent_launch(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
) -> Result<pty::agent::AgentSpawnRequest, String> {
    resolve_project_agent_launch_with_mode(
        manager,
        requested_project_root,
        agent_id,
        ProjectAgentLaunchMode::Resume,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectAgentLaunchMode {
    Resume,
    Fresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeTargetAvailability {
    Resumable,
    Unavailable,
    Unknown,
}

fn claude_resume_target_availability(
    launch: &pty::agent::AgentSpawnRequest,
) -> ResumeTargetAvailability {
    if launch.cli != pty::agent::AgentCli::Claude {
        return ResumeTargetAvailability::Unknown;
    }
    // A saved provider change will be applied at actual startup. Its current
    // session belongs to the applied provider, not to this saved target; do not
    // show a false "cannot resume Claude" confirmation for that old session.
    let identity = Path::new(&launch.project_root)
        .join(".agent-workspaces")
        .join(&launch.agent_id)
        .join("agent.yaml");
    if read_yaml_mapping(&identity)
        .ok()
        .and_then(|yaml| shell_switch::effective_provider(&yaml).ok().flatten())
        .is_some_and(|applied| applied != launch.cli)
    {
        return ResumeTargetAvailability::Unknown;
    }
    if claude_args_request_resume(&launch.args) || claude_args_request_subcommand(&launch.args) {
        return ResumeTargetAvailability::Unknown;
    }
    let Some(session_id) = launch
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
    else {
        return ResumeTargetAvailability::Resumable;
    };
    let cwd = Path::new(&launch.cwd);
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        })
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")));
    let Some(config_dir) = config_dir else {
        return ResumeTargetAvailability::Unknown;
    };
    claude_resume_target_availability_in(&config_dir, cwd, session_id)
}

fn claude_resume_target_availability_in(
    config_dir: &Path,
    cwd: &Path,
    session_id: &str,
) -> ResumeTargetAvailability {
    let path = config_dir
        .join("projects")
        .join(claude_project_dir_name(cwd))
        .join(format!("{session_id}.jsonl"));
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => ResumeTargetAvailability::Resumable,
        Ok(_) => ResumeTargetAvailability::Unknown,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ResumeTargetAvailability::Unavailable
        }
        Err(_) => ResumeTargetAvailability::Unknown,
    }
}

fn resolve_project_agent_launch_with_mode(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
    mode: ProjectAgentLaunchMode,
) -> Result<pty::agent::AgentSpawnRequest, String> {
    let detail = load_project_agent_detail_with_repairs(manager, requested_project_root, agent_id, false)?;
    if detail.status == "archived" {
        return Err(format!("agent is archived: {}", detail.display_name));
    }
    let ctx = resolve_shell_context(manager, requested_project_root, agent_id)?;
    ensure_incarnation_project_files_worktree(&ctx, agent_id)?;
    let launch_cwd = launch_cwd_for_cli(detail.cli, &ctx, agent_id)?;
    let reset_pending = project_agent_session_reset_pending(&ctx.cwd);
    let session_id = if mode == ProjectAgentLaunchMode::Fresh {
        None
    } else if detail.session_id.is_some() || reset_pending {
        detail.session_id.clone()
    } else if detail.cli == pty::agent::AgentCli::Kimi {
        latest_project_agent_session_id(detail.cli, &ctx.cwd).unwrap_or_else(|err| {
            eprintln!(
                "Kota could not locate the latest Kimi session for {}: {err}",
                ctx.cwd.display()
            );
            None
        })
    } else {
        None
    };
    let args = match mode {
        ProjectAgentLaunchMode::Fresh => fresh_project_agent_launch_args(detail.cli, &detail.args),
        ProjectAgentLaunchMode::Resume => {
            if session_id.is_some() {
                normalize_args_for_cli(detail.cli, &detail.args)
            } else if !reset_pending && project_agent_auto_resume_available(detail.cli, &ctx.cwd) {
                project_agent_launch_args(detail.cli, &detail.args)
            } else {
                normalize_args_for_cli(detail.cli, &detail.args)
            }
        }
    };
    Ok(pty::agent::AgentSpawnRequest {
        agent_id: agent_id.to_string(),
        cli: detail.cli,
        cwd: path_string(&launch_cwd),
        project_root: path_string(&ctx.project_root),
        worktree_root: Some(path_string(&ctx.worktree_root)),
        shared_dir: Some(path_string(&ctx.shared_dir)),
        rules_dir: Some(path_string(&ctx.rules_dir)),
        adapter_path: Some(detail.adapter_path),
        args,
        session_id,
        project_id: ctx.project_id,
        project_remote: ctx.project_remote,
        project_base_ref: Some(ctx.project_base_ref),
        takeover: false,
        fresh_session: mode == ProjectAgentLaunchMode::Fresh,
    })
}

fn start_fresh_project_agent_session(
    manager: &IntegrationManager,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentFreshSessionResult, String> {
    let requested_project_root = request.project_root.as_deref();
    let detail = load_project_agent_detail(manager, requested_project_root, &request.agent_id)?;
    if detail.status == "archived" {
        return Err(format!("agent is archived: {}", detail.display_name));
    }
    let request_for_launch = resolve_project_agent_launch_with_mode(
        manager,
        requested_project_root,
        &request.agent_id,
        ProjectAgentLaunchMode::Fresh,
    )?;
    let detail = load_project_agent_detail(manager, requested_project_root, &request.agent_id)?;
    Ok(ProjectAgentFreshSessionResult {
        detail,
        request: request_for_launch,
    })
}

fn clear_project_agent_session_metadata_request(
    manager: &IntegrationManager,
    request: ProjectAgentRequest,
) -> Result<ProjectAgentDetail, String> {
    let requested_project_root = request.project_root.as_deref();
    let ctx = resolve_incarnation_context(manager, requested_project_root, &request.agent_id)?;
    clear_project_agent_session_metadata(&ctx)?;
    load_project_agent_detail(manager, requested_project_root, &request.agent_id)
}

fn clear_project_agent_session_metadata(ctx: &IncarnationContext) -> Result<(), String> {
    let agent_yaml_path = ctx.cwd.join("agent.yaml");
    let mut agent_yaml = read_yaml_mapping(&agent_yaml_path)?;
    let before = agent_yaml.clone();
    for key in [
        "session-id",
        "sessionId",
        "session-source",
        "sessionSource",
        "session-updated-at",
        "sessionUpdatedAt",
        "sessionResetAt",
    ] {
        yaml_remove(&mut agent_yaml, key);
    }
    yaml_set_string(
        &mut agent_yaml,
        "session-reset-at",
        &chrono::Utc::now().to_rfc3339(),
    );
    if agent_yaml != before {
        write_yaml_mapping(&agent_yaml_path, &agent_yaml)?;
    }
    Ok(())
}

fn project_agent_session_reset_pending(cwd: &Path) -> bool {
    let Ok(agent_yaml) = read_yaml_mapping(&cwd.join("agent.yaml")) else {
        return false;
    };
    yaml_string(&agent_yaml, "session-reset-at")
        .or_else(|| yaml_string(&agent_yaml, "sessionResetAt"))
        .is_some()
}

fn archive_project_agent(
    manager: &IntegrationManager,
    request: ProjectAgentLifecycleRequest,
) -> Result<ProjectAgentLifecycleResult, String> {
    let ctx =
        resolve_incarnation_context(manager, request.project_root.as_deref(), &request.agent_id)?;
    ensure_incarnation_project_files_worktree(&ctx, &request.agent_id)?;
    let dirty_summary = project_work_dirty_status_short(&ctx.worktree_root).unwrap_or_default();
    let dirty = !dirty_summary.trim().is_empty();
    if dirty && !request.force_dirty {
        return Ok(ProjectAgentLifecycleResult {
            soul_error: None,
            ok: false,
            dirty,
            dirty_summary,
            detail: Some(load_project_agent_detail(
                manager,
                request.project_root.as_deref(),
                &request.agent_id,
            )?),
        });
    }
    let archived_at = chrono::Utc::now().to_rfc3339();
    set_project_agent_status(
        manager,
        request.project_root.as_deref(),
        &request.agent_id,
        "archived",
        Some(&archived_at),
    )?;
    violet::preserve_project_agent_archived_identity(&ctx.project_root, &request.agent_id)?;
    refresh_laughing_man_project_catalog(manager);
    Ok(ProjectAgentLifecycleResult {
            soul_error: None,
        ok: true,
        dirty,
        dirty_summary,
        detail: Some(load_project_agent_detail(
            manager,
            request.project_root.as_deref(),
            &request.agent_id,
        )?),
    })
}

fn dismiss_project_agent(
    manager: &IntegrationManager,
    request: ProjectAgentLifecycleRequest,
) -> Result<ProjectAgentLifecycleResult, String> {
    let ctx =
        resolve_incarnation_context(manager, request.project_root.as_deref(), &request.agent_id)?;
    ensure_incarnation_project_files_worktree(&ctx, &request.agent_id)?;
    let dirty_summary = project_work_dirty_status_short(&ctx.worktree_root).unwrap_or_default();
    let dirty = !dirty_summary.trim().is_empty();
    if dirty && !request.force_dirty {
        return Ok(ProjectAgentLifecycleResult {
            soul_error: None,
            ok: false,
            dirty,
            dirty_summary,
            detail: Some(load_project_agent_detail(
                manager,
                request.project_root.as_deref(),
                &request.agent_id,
            )?),
        });
    }
    let detail =
        load_project_agent_detail(manager, request.project_root.as_deref(), &request.agent_id)?;
    if let Err(message) = keep_relic_before_dismiss(&ctx, &SourceSnapshot::from_detail(&detail), request.force) {
        // Nothing was removed; the UI offers to retry or to dismiss anyway.
        return Ok(ProjectAgentLifecycleResult {
            soul_error: Some(message),
            ok: false,
            dirty,
            dirty_summary,
            detail: Some(detail),
        });
    }
    violet::preserve_project_agent_left_identity(&ctx.project_root, &request.agent_id)?;

    adapter_sync::remove_after_forgetting(ctx.project_root.clone(), Some(request.agent_id.clone()), || {
        if ctx.worktree_root.join(".git").exists() && ctx.source_dir.join(".git").exists() {
            let worktree_string = path_string(&ctx.worktree_root);
            if run_git_plain(
                &ctx.source_dir,
                &["worktree", "remove", "--force", &worktree_string],
            )
            .is_err()
                && ctx.worktree_root.exists()
            {
                fs::remove_dir_all(&ctx.worktree_root)
                    .map_err(|err| format!("remove {}: {err}", ctx.worktree_root.display()))?;
            }
        } else if ctx.cwd.join(".git").exists() && ctx.source_dir.join(".git").exists() {
            let cwd_string = path_string(&ctx.cwd);
            if run_git_plain(
                &ctx.source_dir,
                &["worktree", "remove", "--force", &cwd_string],
            )
            .is_err()
                && ctx.cwd.exists()
            {
                fs::remove_dir_all(&ctx.cwd)
                    .map_err(|err| format!("remove {}: {err}", ctx.cwd.display()))?;
            }
        }
        if ctx.cwd.exists() {
            fs::remove_dir_all(&ctx.cwd)
                .map_err(|err| format!("remove {}: {err}", ctx.cwd.display()))?;
        }
        Ok(())
    })?;
    refresh_project_adapters_after_lifecycle(&ctx.project_root, "agent dismissed");
    refresh_laughing_man_project_catalog(manager);

    Ok(ProjectAgentLifecycleResult {
            soul_error: None,
        ok: true,
        dirty,
        dirty_summary,
        detail: None,
    })
}

fn list_project_agents(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    archived_only: bool,
) -> Result<Vec<ProjectAgentDetail>, String> {
    let project_root = resolve_project_root_for_listing(manager, requested_project_root)?;
    let agents_root = project_root.join(".agent-workspaces");
    if !agents_root.exists() {
        return Ok(Vec::new());
    }
    let mut agents = Vec::new();
    for entry in fs::read_dir(&agents_root)
        .map_err(|err| format!("read {}: {err}", agents_root.display()))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_dir() || !path.join("agent.yaml").exists() {
            continue;
        }
        let Some(agent_id) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let detail = match load_project_agent_detail(
            manager,
            Some(project_root.to_string_lossy().as_ref()),
            &agent_id,
        ) {
            Ok(detail) => detail,
            Err(_) => continue,
        };
        if archived_only && detail.status != "archived" {
            continue;
        }
        agents.push(detail);
    }
    agents.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(agents)
}

const PROJECT_AGENT_LAYOUT_SLOTS: usize = 8;
const PROJECT_AGENT_LAYOUT_FILE: &str = "agent-layout.json";
const PROJECT_AGENT_LAYOUT_VERSION: u32 = 2;
// v1 slot order was rows-first (top row, bottom row, then wings); v2 walks
// clockwise from the left wing. Same physical seat, new slot index:
// new_slots[i] = old_slots[LAYOUT_SLOTS_V1_TO_V2[i]].
const LAYOUT_SLOTS_V1_TO_V2: [usize; PROJECT_AGENT_LAYOUT_SLOTS] = [6, 0, 1, 2, 7, 5, 4, 3];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAgentLayoutFile {
    version: u32,
    project_root: String,
    updated_at: String,
    table_slots: Vec<Option<String>>,
}

fn normalize_project_agent_layout_slots(slots: &[Option<String>]) -> Vec<Option<String>> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut normalized: Vec<Option<String>> = slots
        .iter()
        .take(PROJECT_AGENT_LAYOUT_SLOTS)
        .map(|slot| match slot.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() && seen.insert(id.to_string()) => Some(id.to_string()),
            _ => None,
        })
        .collect();
    normalized.resize(PROJECT_AGENT_LAYOUT_SLOTS, None);
    normalized
}

fn project_agent_layout_path(project_root: &Path) -> PathBuf {
    project_memory_dir(project_root).join(PROJECT_AGENT_LAYOUT_FILE)
}

fn load_project_agent_layout(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
) -> Result<Option<ProjectAgentLayoutFile>, String> {
    let project_root = resolve_project_root_for_listing(manager, requested_project_root)?;
    let path = project_agent_layout_path(&project_root);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("read {}: {err}", path.display()))?;
    let Ok(mut layout) = serde_json::from_str::<ProjectAgentLayoutFile>(&raw) else {
        // A corrupt layout file must not break hydration; callers fall back
        // to legacy storage or default ordering.
        return Ok(None);
    };
    if layout.project_root != path_string(&project_root) {
        // The file was copied from another project tree; ignore rather than
        // seat the wrong roster.
        return Ok(None);
    }
    layout.table_slots = normalize_project_agent_layout_slots(&layout.table_slots);
    if layout.version < 2 {
        let old_slots = layout.table_slots.clone();
        layout.table_slots = LAYOUT_SLOTS_V1_TO_V2
            .iter()
            .map(|&index| old_slots[index].clone())
            .collect();
        layout.version = 2;
    }
    Ok(Some(layout))
}

fn save_project_agent_layout(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    table_slots: &[Option<String>],
) -> Result<(), String> {
    let project_root = resolve_project_root_for_listing(manager, requested_project_root)?;
    let memory_dir = project_memory_dir(&project_root);
    fs::create_dir_all(&memory_dir)
        .map_err(|err| format!("create {}: {err}", memory_dir.display()))?;
    let layout = ProjectAgentLayoutFile {
        version: PROJECT_AGENT_LAYOUT_VERSION,
        project_root: path_string(&project_root),
        updated_at: chrono::Utc::now().to_rfc3339(),
        table_slots: normalize_project_agent_layout_slots(table_slots),
    };
    let path = project_agent_layout_path(&project_root);
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(&layout)
        .map_err(|err| format!("encode agent layout: {err}"))?;
    fs::write(&tmp, body).map_err(|err| format!("write {}: {err}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|err| format!("rename {}: {err}", path.display()))?;
    Ok(())
}

fn list_project_agent_identities(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
) -> Result<ProjectAgentIdentityListing, String> {
    let started = Instant::now();
    let requested_root = requested_project_root.unwrap_or("<active>");
    kota_debug_log(&format!(
        "[hydration] identities start requested_root={requested_root}"
    ));
    let project_root = match resolve_project_root_for_listing(manager, requested_project_root) {
        Ok(project_root) => project_root,
        Err(err) => {
            kota_debug_log(&format!(
                "[hydration] identities failed requested_root={} elapsed_ms={} error={}",
                requested_root,
                started.elapsed().as_millis(),
                err
            ));
            return Err(err);
        }
    };
    let result = scan_project_agent_identities(&project_root);
    match &result {
        Ok(listing) => kota_debug_log(&format!(
            "[hydration] identities done root={} identities={} workspace_entries={} elapsed_ms={}",
            project_root.display(),
            listing.identities.len(),
            listing.workspace_entry_count,
            started.elapsed().as_millis()
        )),
        Err(err) => kota_debug_log(&format!(
            "[hydration] identities failed root={} elapsed_ms={} error={}",
            project_root.display(),
            started.elapsed().as_millis(),
            err
        )),
    }
    result
}

fn scan_project_agent_identities(
    project_root: &Path,
) -> Result<ProjectAgentIdentityListing, String> {
    let agents_root = project_root.join(".agent-workspaces");
    if !agents_root.exists() {
        return Ok(ProjectAgentIdentityListing {
            identities: Vec::new(),
            workspace_entry_count: 0,
        });
    }
    let mut agents = Vec::new();
    let mut workspace_entry_count = 0usize;
    for entry in fs::read_dir(&agents_root)
        .map_err(|err| format!("read {}: {err}", agents_root.display()))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || !file_name.starts_with(integrations::PROJECT_AGENT_ID_PREFIX) {
            continue;
        }
        workspace_entry_count += 1;
        if !path.join("agent.yaml").exists() {
            continue;
        }
        let agent_id = file_name;
        let agent_yaml = read_yaml_mapping(&path.join("agent.yaml")).unwrap_or_default();
        let display_name = yaml_string(&agent_yaml, "display-name")
            .or_else(|| yaml_string(&agent_yaml, "displayName"))
            .unwrap_or_else(|| agent_id.clone());
        let source_hero_id = yaml_string(&agent_yaml, "recruited-from")
            .or_else(|| yaml_nested_string(&agent_yaml, &["source", "hero-id"]))
            .unwrap_or_else(|| "unknown".into());
        let status = yaml_string(&agent_yaml, "status").unwrap_or_else(|| "legacy".into());
        let shell_text = fs::read_to_string(path.join("SHELL.yaml")).unwrap_or_default();
        let shell = if shell_text.trim().is_empty() {
            None
        } else {
            parse_shell_yaml(&shell_text).ok()
        };
        let provider = shell
            .as_ref()
            .and_then(|shell| shell.provider.clone())
            .or_else(|| yaml_string(&agent_yaml, "provider"));
        let avatar_id =
            yaml_string(&agent_yaml, "avatar-id").or_else(|| yaml_string(&agent_yaml, "avatarId"));
        let recruited_at = yaml_string(&agent_yaml, "recruited-at");
        agents.push((
            recruited_at,
            ProjectAgentIdentity {
                agent_id,
                display_name,
                source_hero_id,
                status,
                provider,
                avatar_id,
            },
        ));
    }
    // Stable fallback ordering for fresh/unsaved layouts: recruitment order,
    // not display name, so renames and version upgrades stop reshuffling
    // first-seen seats. Missing recruited-at sorts last by agent id.
    agents.sort_by(|a, b| match (&a.0, &b.0) {
        (Some(left), Some(right)) => left.cmp(right).then_with(|| a.1.agent_id.cmp(&b.1.agent_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.agent_id.cmp(&b.1.agent_id),
    });
    Ok(ProjectAgentIdentityListing {
        identities: agents.into_iter().map(|(_, identity)| identity).collect(),
        workspace_entry_count,
    })
}

fn set_project_agent_status(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
    status: &str,
    archived_at: Option<&str>,
) -> Result<(), String> {
    let ctx = resolve_incarnation_context(manager, requested_project_root, agent_id)?;
    let status = status.to_string();
    let archived_at = archived_at.map(str::to_string);
    adapter_sync::call(move || persist_project_agent_status(&ctx, &status, archived_at.as_deref()))
}

fn persist_project_agent_status(
    ctx: &IncarnationContext,
    status: &str,
    archived_at: Option<&str>,
) -> Result<(), String> {
    debug_assert!(adapter_sync::on_worker());
    let agent_yaml_path = ctx.cwd.join("agent.yaml");
    let mut agent_yaml = read_yaml_mapping(&agent_yaml_path)?;
    yaml_set_string(&mut agent_yaml, "status", status);
    if let Some(archived_at) = archived_at {
        yaml_set_string(&mut agent_yaml, "archived-at", archived_at);
    } else {
        yaml_remove(&mut agent_yaml, "archived-at");
    }
    write_yaml_mapping(&agent_yaml_path, &agent_yaml)?;
    refresh_project_adapters_after_lifecycle(&ctx.project_root, "agent status saved");
    Ok(())
}

fn invite_project_agent_to_tavern(
    manager: &IntegrationManager,
    request: ProjectAgentInviteRequest,
) -> Result<ProjectAgentInviteResult, String> {
    let detail =
        load_project_agent_detail(manager, request.project_root.as_deref(), &request.agent_id)?;
    let profile = tavern_invite::snapshot(&detail, request.display_name.as_deref())?;
    tavern_invite::save(&kota_home_dir().join("heroes"), profile)
}

fn kage_bunshin_project_agent(
    manager: &IntegrationManager,
    request: ProjectAgentBunshinRequest,
) -> Result<ProjectAgentBunshinResult, String> {
    let detail =
        load_project_agent_detail(manager, request.project_root.as_deref(), &request.agent_id)?;
    if !project_agent_cli_supports_bunshin(detail.cli) {
        return Err(format!(
            "Kage Bunshin is not implemented for {} agents yet",
            shell_name_for_cli(detail.cli)
        ));
    }
    let ctx =
        resolve_incarnation_context(manager, request.project_root.as_deref(), &request.agent_id)?;
    let session_id = latest_project_agent_session_id(detail.cli, &ctx.cwd)?
        .or(detail.session_id.clone())
        .ok_or_else(|| {
            format!(
                "Kage Bunshin needs a resumable session for {}; launch the agent once before forking",
                detail.display_name
            )
        })?;
    violet::ownership::verify_agent_session(&ctx.project_root, &request.agent_id, detail.cli, &session_id)
        .map_err(|e| violet::ownership::display_error(&e))?;
    let clone_id = integrations::mint_project_agent_id_for_root(&ctx.project_root);
    let proposed_clone_name = format!("{}-Bunshin", detail.display_name);
    let existing_names: Vec<String> =
        list_project_agents(manager, request.project_root.as_deref(), false)?
            .into_iter()
            .filter(|agent| project_agent_status_reserves_display_name(&agent.status))
            .map(|agent| agent.display_name.trim().to_lowercase())
            .collect();
    let clone_name = unique_name_with_roman_suffix(&proposed_clone_name, |candidate| {
        existing_names
            .iter()
            .any(|name| name == &candidate.trim().to_lowercase())
    });
    let clone_ctx = IncarnationContext {
        cwd: ctx.project_root.join(".agent-workspaces").join(&clone_id),
        worktree_root: ctx
            .project_root
            .join(".agent-workspaces")
            .join(&clone_id)
            .join("project-files"),
        project_root: ctx.project_root.clone(),
        source_dir: ctx.source_dir.clone(),
        shared_dir: ctx.shared_dir.clone(),
        rules_dir: ctx.rules_dir.clone(),
        project_id: ctx.project_id.clone(),
        project_remote: ctx.project_remote.clone(),
        project_base_ref: ctx.project_base_ref.clone(),
    };
    // A kage bunshin is born from the body agent's current worktree HEAD
    // (ctx.worktree_root is the body's project-files), so the clone inherits the
    // body's committed work rather than the project's local source/main HEAD.
    // That HEAD is reachable from clone_ctx.source_dir because the body worktree
    // shares its object store. clone_ctx.project_base_ref stays the remote
    // baseline for AgentSpawnRequest / metadata.
    let body_head = git_head(&ctx.worktree_root)?;
    ensure_agent_git_worktree(
        &clone_ctx.source_dir,
        &clone_ctx.worktree_root,
        &format!("kota/{}", clone_id),
        &body_head,
    )?;
    ensure_project_projections(&clone_ctx)?;
    fs::copy(&detail.shell_path, clone_ctx.cwd.join("SHELL.yaml"))
        .map_err(|err| format!("copy SHELL.yaml for bunshin: {err}"))?;
    let adapter_name = adapter_file_for_cli(detail.cli);
    let source_adapter = PathBuf::from(&detail.adapter_path);
    let clone_adapter = clone_ctx.cwd.join(adapter_name);
    let adapter_text = fs::read_to_string(&source_adapter)
        .map_err(|err| format!("read {}: {err}", source_adapter.display()))?;
    let adapter_text = replace_adapter_title(&adapter_text, &clone_name)
        .replace(&request.agent_id, &clone_id)
        .replace(&detail.display_name, &clone_name);
    fs::write(&clone_adapter, adapter_text)
        .map_err(|err| format!("write {}: {err}", clone_adapter.display()))?;

    let mut agent_yaml =
        read_yaml_mapping(&PathBuf::from(&detail.agent_yaml_path)).unwrap_or_default();
    yaml_set_string(&mut agent_yaml, "id", &clone_id);
    yaml_set_string(&mut agent_yaml, "display-name", &clone_name);
    yaml_remove(&mut agent_yaml, "display-name-fields");
    yaml_set_string(&mut agent_yaml, "bunshin-from", &request.agent_id);
    yaml_set_string(&mut agent_yaml, "status", "active");
    yaml_remove(&mut agent_yaml, "archived-at");
    yaml_remove(&mut agent_yaml, "session-id");
    write_yaml_mapping(&clone_ctx.cwd.join("agent.yaml"), &agent_yaml)?;
    project_account_skills(&clone_ctx.cwd, detail.cli, &detail.skills)?;
    append_incarnation_credit_events(&clone_ctx, &detail.source_hero_id, &clone_id, &clone_name)?;

    let fork_args = match detail.cli {
        pty::agent::AgentCli::KotaLocal => unreachable!("Local RPC has no bunshin support"),
        pty::agent::AgentCli::Claude => {
            vec!["--resume".into(), session_id, "--fork-session".into()]
        }
        pty::agent::AgentCli::Codex => vec!["fork".into(), session_id],
        pty::agent::AgentCli::Antigravity => {
            unreachable!("Antigravity bunshin is rejected before launch")
        }
        pty::agent::AgentCli::Opencode => vec!["--session".into(), session_id, "--fork".into()],
        pty::agent::AgentCli::Pi => {
            return Err("Kage Bunshin is not implemented for Pi agents yet".into());
        }
        pty::agent::AgentCli::Kimi => {
            return Err("Kage Bunshin is not implemented for Kimi agents yet".into());
        }
    };
    let launch = pty::agent::AgentSpawnRequest {
        agent_id: clone_id.clone(),
        cli: detail.cli,
        cwd: path_string(&clone_ctx.cwd),
        project_root: path_string(&clone_ctx.project_root),
        worktree_root: Some(path_string(&clone_ctx.worktree_root)),
        shared_dir: Some(path_string(&clone_ctx.shared_dir)),
        rules_dir: Some(path_string(&clone_ctx.rules_dir)),
        adapter_path: Some(path_string(&clone_adapter)),
        args: fork_args,
        session_id: None,
        project_id: clone_ctx.project_id,
        project_remote: clone_ctx.project_remote,
        project_base_ref: Some(clone_ctx.project_base_ref),
        takeover: false,
        fresh_session: false,
    };
    let clone_detail =
        load_project_agent_detail(manager, request.project_root.as_deref(), &clone_id)?;
    Ok(ProjectAgentBunshinResult {
        detail: clone_detail,
        request: launch,
    })
}

fn resolve_project_root_for_listing(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(root) = requested_project_root
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(PathBuf::from(root));
    }
    if let Some(workspace) = manager.workspace_status().active {
        return Ok(PathBuf::from(workspace.local_root));
    }
    find_git_project_root(None)
}

fn read_yaml_mapping(path: &Path) -> Result<serde_yaml::Mapping, String> {
    let value = serde_yaml::from_str::<serde_yaml::Value>(
        &fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))?,
    )
    .map_err(|err| format!("parse {}: {err}", path.display()))?;
    value
        .as_mapping()
        .filter(|mapping| !mapping.is_empty())
        .cloned()
        .ok_or_else(|| format!("{} must contain a nonempty YAML mapping", path.display()))
}

fn write_yaml_mapping(path: &Path, mapping: &serde_yaml::Mapping) -> Result<(), String> {
    let content = serde_yaml::to_string(mapping).map_err(|err| err.to_string())?;
    adapter_sync::atomic_replace(path, content.as_bytes())
}

fn yaml_key(key: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(key.to_string())
}

fn yaml_string(mapping: &serde_yaml::Mapping, key: &str) -> Option<String> {
    mapping.get(&yaml_key(key)).and_then(|value| match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        _ => None,
    })
}

fn yaml_nested_string(mapping: &serde_yaml::Mapping, keys: &[&str]) -> Option<String> {
    let first = keys.first().copied()?;
    let mut value = mapping.get(&yaml_key(first))?;
    for key in &keys[1..] {
        value = value.as_mapping()?.get(&yaml_key(key))?;
    }
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn yaml_value<T>(mapping: &serde_yaml::Mapping, key: &str) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    mapping
        .get(&yaml_key(key))
        .cloned()
        .and_then(|value| serde_yaml::from_value(value).ok())
}

fn yaml_set_string(mapping: &mut serde_yaml::Mapping, key: &str, value: &str) {
    mapping.insert(yaml_key(key), serde_yaml::Value::String(value.to_string()));
}

fn yaml_set_value<T>(mapping: &mut serde_yaml::Mapping, key: &str, value: &T) -> Result<(), String>
where
    T: Serialize,
{
    let value = serde_yaml::to_value(value).map_err(|err| err.to_string())?;
    mapping.insert(yaml_key(key), value);
    Ok(())
}

fn yaml_remove(mapping: &mut serde_yaml::Mapping, key: &str) {
    mapping.remove(&yaml_key(key));
}

fn cli_from_project_agent_files(
    cwd: &Path,
    shell: &ShellYaml,
    agent_yaml: &serde_yaml::Mapping,
) -> Result<pty::agent::AgentCli, String> {
    if let Some(raw) = shell.provider.as_deref().or(shell.command.as_deref()) {
        return cli_from_shell_name(raw);
    }
    if let Some(raw) = yaml_string(agent_yaml, "shell") {
        return cli_from_shell_name(&raw);
    }
    for cli in [
        pty::agent::AgentCli::Claude,
        pty::agent::AgentCli::Codex,
        pty::agent::AgentCli::Antigravity,
        pty::agent::AgentCli::Opencode,
        pty::agent::AgentCli::Pi,
        pty::agent::AgentCli::Kimi,
    ] {
        if cwd.join(adapter_file_for_cli(cli)).exists() {
            return Ok(cli);
        }
    }
    Err(format!(
        "could not determine agent shell in {}",
        cwd.display()
    ))
}

fn cli_from_shell_name(raw: &str) -> Result<pty::agent::AgentCli, String> {
    match raw {
        "kota-local" => Ok(pty::agent::AgentCli::KotaLocal),
        "claude" | "cc" | "claude-code" => Ok(pty::agent::AgentCli::Claude),
        "codex" => Ok(pty::agent::AgentCli::Codex),
        "antigravity" | "agy" | "antigravity-cli" => Ok(pty::agent::AgentCli::Antigravity),
        "opencode" | "open-code" => Ok(pty::agent::AgentCli::Opencode),
        "pi" => Ok(pty::agent::AgentCli::Pi),
        "kimi" | "kimi-code" => Ok(pty::agent::AgentCli::Kimi),
        other => Err(format!("unsupported agent shell: {other}")),
    }
}

fn existing_adapter_path(cwd: &Path, cli: pty::agent::AgentCli) -> PathBuf {
    let preferred = cwd.join(adapter_file_for_cli(cli));
    if preferred.exists() {
        return preferred;
    }
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let path = cwd.join(name);
        if path.exists() {
            return path;
        }
    }
    preferred
}

fn extract_adapter_ghost_raw(adapter: &str) -> Option<String> {
    let start_marker = "<!-- kota:ghost:start -->";
    let end_marker = "<!-- kota:ghost:end -->";
    let start = adapter.find(start_marker)? + start_marker.len();
    let end = adapter[start..].find(end_marker)? + start;
    Some(strip_adapter_ghost_intro(&adapter[start..end]).to_string())
}

fn extract_adapter_ghost(adapter: &str) -> Option<String> {
    extract_adapter_ghost_raw(adapter).map(|ghost| normalize_adapter_ghost_text(&ghost))
}

fn replace_adapter_ghost(adapter: &str, ghost: &str) -> Result<String, String> {
    let start_marker = "<!-- kota:ghost:start -->";
    let end_marker = "<!-- kota:ghost:end -->";
    let start = adapter
        .find(start_marker)
        .ok_or_else(|| "adapter is missing kota ghost start marker".to_string())?
        + start_marker.len();
    let end = adapter[start..]
        .find(end_marker)
        .ok_or_else(|| "adapter is missing kota ghost end marker".to_string())?
        + start;
    let ghost = normalize_adapter_ghost_text(ghost);
    Ok(format!(
        "{}\n{}\n\n{}\n{}",
        &adapter[..start],
        ADAPTER_GHOST_INTRO,
        ghost,
        &adapter[end..]
    ))
}

fn normalize_adapter_ghost_text(ghost: &str) -> String {
    let stripped = strip_adapter_ghost_intro(ghost);
    if is_legacy_factory_ghost_text(stripped) {
        FACTORY_HERO_GHOST.to_string()
    } else {
        stripped.trim().to_string()
    }
}

fn is_legacy_factory_ghost_text(ghost: &str) -> bool {
    let normalized = ghost.trim();
    if normalized == FACTORY_HERO_GHOST {
        return false;
    }
    let lines: Vec<&str> = normalized.lines().map(str::trim).collect();
    if lines.len() != 6 {
        return false;
    }
    lines[0].starts_with("# ")
        && lines[1].is_empty()
        && lines[2].starts_with("You are ")
        && lines[2].contains(", a Kota hero using ")
        && lines[2].ends_with('.')
        && lines[3] == "- Keep work scoped to the current project."
        && lines[4] == "- Prefer concrete file references and clear handoff notes."
        && lines[5] == "- Do not undo another agent without explicit instruction."
}

fn strip_adapter_ghost_intro(ghost: &str) -> &str {
    let trimmed = ghost.trim();
    trimmed
        .strip_prefix(ADAPTER_GHOST_INTRO)
        .map(str::trim)
        .unwrap_or(trimmed)
}

fn replace_adapter_title(adapter: &str, display_name: &str) -> String {
    let mut lines = adapter.lines();
    let Some(first) = lines.next() else {
        return format!("# {display_name}\n");
    };
    if first.trim_start().starts_with("# ") {
        format!("# {display_name}\n{}", lines.collect::<Vec<_>>().join("\n"))
    } else {
        format!("# {display_name}\n{adapter}")
    }
}

const OPENCODE_SAFE_DEFAULT_MODEL: &str = "opencode/deepseek-v4-flash-free";
const OPENCODE_LEGACY_BROKEN_DEFAULT_MODEL: &str = "openai/gpt-5.5";
const OPENCODE_LEGACY_KIMI_DEFAULT_MODEL: &str = "kimi-k2.6";
const OPENCODE_KIMI_DEFAULT_MODEL: &str = "kimi-for-coding/k2p6";
const PI_DEFAULT_MODEL: &str = "zai/glm-5.2";

fn normalize_shell_for_cli(shell: &mut ShellYaml, cli: pty::agent::AgentCli) {
    shell.model = shell
        .model
        .as_deref()
        .map(|model| normalize_model_for_cli(cli, model).to_string());
    shell.args = normalize_args_for_cli(cli, &shell.args);
}

fn normalize_model_for_cli<'a>(cli: pty::agent::AgentCli, model: &'a str) -> Cow<'a, str> {
    if cli == pty::agent::AgentCli::Opencode {
        return Cow::Borrowed(normalize_opencode_model_id(model));
    }
    if cli == pty::agent::AgentCli::Pi {
        return normalize_pi_model_id(model);
    }
    Cow::Borrowed(model)
}

fn normalize_opencode_model_id(model: &str) -> &str {
    match model {
        OPENCODE_LEGACY_BROKEN_DEFAULT_MODEL => OPENCODE_SAFE_DEFAULT_MODEL,
        OPENCODE_LEGACY_KIMI_DEFAULT_MODEL => OPENCODE_KIMI_DEFAULT_MODEL,
        _ => model,
    }
}

fn normalize_pi_model_id(model: &str) -> Cow<'_, str> {
    let trimmed = model.trim();
    if trimmed.contains('/') {
        return Cow::Borrowed(trimmed);
    }
    if trimmed.starts_with("glm-") {
        return Cow::Owned(format!("zai/{trimmed}"));
    }
    if trimmed.starts_with("kimi-") || trimmed.starts_with("k2p") {
        return Cow::Owned(format!("kimi-coding/{trimmed}"));
    }
    Cow::Borrowed(trimmed)
}

fn normalize_args_for_cli(cli: pty::agent::AgentCli, args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 3);
    let mut antigravity_trust_skipped = false;
    let mut i = 0;
    while i < args.len() {
        if cli == pty::agent::AgentCli::Claude && args[i] == "--allow-dangerously-skip-permissions"
        {
            i += 1;
            continue;
        }
        if cli == pty::agent::AgentCli::Codex && args[i] == "--dangerously-bypass-hook-trust" {
            i += 1;
            continue;
        }
        if cli == pty::agent::AgentCli::Antigravity {
            let arg = args[i].as_str();
            if arg == "--approval-mode" {
                if matches!(
                    args.get(i + 1).map(String::as_str),
                    Some("yolo" | "full-auto")
                ) {
                    antigravity_trust_skipped = true;
                }
                i += if args.get(i + 1).is_some() { 2 } else { 1 };
                continue;
            }
            if arg == "--session-id" || arg == "--model" {
                i += if args.get(i + 1).is_some() { 2 } else { 1 };
                continue;
            }
            if matches!(
                arg.strip_prefix("--approval-mode="),
                Some("yolo" | "full-auto")
            ) {
                antigravity_trust_skipped = true;
                i += 1;
                continue;
            }
            if arg.starts_with("--session-id=")
                || arg.starts_with("--model=")
                || arg.starts_with("--approval-mode=")
            {
                i += 1;
                continue;
            }
            if arg == "--skip-trust" || arg == "--yolo" || arg == "--dangerously-skip-permissions" {
                antigravity_trust_skipped = true;
                if !out
                    .iter()
                    .any(|existing| existing == "--dangerously-skip-permissions")
                {
                    out.push("--dangerously-skip-permissions".into());
                }
                i += 1;
                continue;
            }
        }
        if let Some(model) = args[i].strip_prefix("--model=") {
            out.push(format!("--model={}", normalize_model_for_cli(cli, model)));
            i += 1;
            continue;
        }
        if args[i] == "--model" {
            out.push(args[i].clone());
            if let Some(model) = args.get(i + 1) {
                out.push(normalize_model_for_cli(cli, model).to_string());
                i += 2;
                continue;
            }
        }
        out.push(args[i].clone());
        i += 1;
    }
    if cli == pty::agent::AgentCli::Antigravity
        && antigravity_trust_skipped
        && !out
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions")
    {
        out.push("--dangerously-skip-permissions".into());
    }
    ensure_default_permission_args(cli, &mut out);
    out
}

fn shell_arg_value<'a>(value: Option<&'a String>) -> Option<&'a str> {
    value
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default")
}

fn sync_shell_launch_args(shell: &mut ShellYaml, cli: pty::agent::AgentCli) {
    let model = shell_arg_value(shell.model.as_ref());
    let effort = shell_arg_value(shell.effort.as_ref());
    match cli {
        pty::agent::AgentCli::KotaLocal => {
            sync_flag_arg(&mut shell.args, "--model", model);
            sync_flag_arg(&mut shell.args, "--thinking", effort);
        }
        pty::agent::AgentCli::Claude => {
            sync_flag_arg(&mut shell.args, "--model", model);
            sync_flag_arg(&mut shell.args, "--effort", effort);
        }
        pty::agent::AgentCli::Codex => {
            sync_flag_arg(&mut shell.args, "--model", model);
            sync_codex_reasoning_effort_arg(&mut shell.args, effort);
        }
        pty::agent::AgentCli::Antigravity => {}
        pty::agent::AgentCli::Opencode => {
            sync_flag_arg(&mut shell.args, "--model", model);
        }
        pty::agent::AgentCli::Pi => {
            sync_flag_arg(&mut shell.args, "--model", model);
            sync_flag_arg(&mut shell.args, "--thinking", effort);
        }
        pty::agent::AgentCli::Kimi => {
            sync_flag_arg(&mut shell.args, "--model", model);
        }
    }
}

fn sync_flag_arg(args: &mut Vec<String>, flag: &str, value: Option<&str>) {
    let mut next = Vec::with_capacity(args.len() + 2);
    let prefix = format!("{flag}=");
    let mut inserted = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == flag {
            i += if args.get(i + 1).is_some() { 2 } else { 1 };
            if let Some(value) = value.filter(|_| !inserted) {
                next.push(flag.to_string());
                next.push(value.to_string());
                inserted = true;
            }
            continue;
        }
        if arg.starts_with(&prefix) {
            i += 1;
            if let Some(value) = value.filter(|_| !inserted) {
                next.push(flag.to_string());
                next.push(value.to_string());
                inserted = true;
            }
            continue;
        }
        next.push(arg.clone());
        i += 1;
    }
    if let Some(value) = value.filter(|_| !inserted) {
        next.push(flag.to_string());
        next.push(value.to_string());
    }
    *args = next;
}

fn sync_codex_reasoning_effort_arg(args: &mut Vec<String>, effort: Option<&str>) {
    const KEY: &str = "model_reasoning_effort";
    let mut next = Vec::with_capacity(args.len() + 2);
    let mut inserted = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--config" {
            if let Some(config) = args.get(i + 1) {
                if codex_config_sets_key(config, KEY) {
                    i += 2;
                    if let Some(effort) = effort.filter(|_| !inserted) {
                        next.push("--config".into());
                        next.push(format!("{KEY}={}", yaml_quote(effort)));
                        inserted = true;
                    }
                    continue;
                }
                next.push(arg.clone());
                next.push(config.clone());
                i += 2;
                continue;
            }
        }
        if let Some(config) = arg.strip_prefix("--config=") {
            if codex_config_sets_key(config, KEY) {
                i += 1;
                if let Some(effort) = effort.filter(|_| !inserted) {
                    next.push("--config".into());
                    next.push(format!("{KEY}={}", yaml_quote(effort)));
                    inserted = true;
                }
                continue;
            }
        }
        next.push(arg.clone());
        i += 1;
    }
    if let Some(effort) = effort.filter(|_| !inserted) {
        next.push("--config".into());
        next.push(format!("{KEY}={}", yaml_quote(effort)));
    }
    *args = next;
}

fn codex_config_sets_key(config: &str, key: &str) -> bool {
    config.trim_start().starts_with(&format!("{key}="))
}

fn persist_normalized_shell_if_changed(
    path: &Path,
    original_text: &str,
    shell: &ShellYaml,
) -> Result<(), String> {
    if original_text.trim().is_empty() {
        return Ok(());
    }
    let normalized = compile_shell_yaml_text(shell);
    if original_text == normalized {
        return Ok(());
    }
    fs::write(path, normalized).map_err(|err| format!("write {}: {err}", path.display()))
}

fn ensure_default_permission_args(cli: pty::agent::AgentCli, args: &mut Vec<String>) {
    match cli {
        pty::agent::AgentCli::KotaLocal => {},
        pty::agent::AgentCli::Claude => {
            if !has_any_arg(
                args,
                &["--dangerously-skip-permissions", "--permission-mode"],
                &["--permission-mode="],
            ) {
                args.push("--dangerously-skip-permissions".into());
            }
        }
        pty::agent::AgentCli::Codex => {
            if !has_any_arg(
                args,
                &[
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--ask-for-approval",
                    "--sandbox",
                ],
                &["--ask-for-approval=", "--sandbox="],
            ) {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            }
        }
        pty::agent::AgentCli::Antigravity => {
            if !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
            {
                args.push("--dangerously-skip-permissions".into());
            }
        }
        pty::agent::AgentCli::Opencode => {
            if !args.iter().any(|arg| arg == "--pure") {
                args.push("--pure".into());
            }
            if !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
            {
                args.push("--dangerously-skip-permissions".into());
            }
        }
        pty::agent::AgentCli::Pi => {
            if !has_any_arg(args, &["--approve", "-a", "--no-approve", "-na"], &[]) {
                args.push("--approve".into());
            }
        }
        pty::agent::AgentCli::Kimi => {
            if !has_any_arg(args, &["--yolo", "-y", "--auto"], &[]) {
                args.push("--yolo".into());
            }
        }
    }
}

fn has_any_arg(args: &[String], exact: &[&str], prefixes: &[&str]) -> bool {
    args.iter().any(|arg| {
        exact.contains(&arg.as_str()) || prefixes.iter().any(|prefix| arg.starts_with(prefix))
    })
}

fn project_agent_launch_args(cli: pty::agent::AgentCli, args: &[String]) -> Vec<String> {
    let mut out = normalize_args_for_cli(cli, args);
    match cli {
        pty::agent::AgentCli::KotaLocal => {},
        pty::agent::AgentCli::Claude => {
            if !claude_args_request_resume(&out) && !claude_args_request_subcommand(&out) {
                out.insert(0, "--continue".into());
            }
        }
        pty::agent::AgentCli::Codex => {
            if !codex_args_request_session(&out) && !codex_args_request_subcommand(&out) {
                let mut next = vec!["resume".into(), "--last".into()];
                next.extend(out);
                out = next;
            }
        }
        pty::agent::AgentCli::Antigravity => {
            // Antigravity's --continue is global, not cwd-scoped, so defaulting
            // to it can resume the scratch workspace instead of this agent.
        }
        pty::agent::AgentCli::Opencode => {
            if !opencode_args_request_resume(&out) && !opencode_args_request_subcommand(&out) {
                out.insert(0, "--continue".into());
            }
        }
        pty::agent::AgentCli::Pi | pty::agent::AgentCli::Kimi => {}
    }
    out
}

fn fresh_project_agent_launch_args(cli: pty::agent::AgentCli, args: &[String]) -> Vec<String> {
    strip_session_args_for_fresh_launch(cli, normalize_args_for_cli(cli, args))
}

fn strip_session_args_for_fresh_launch(
    cli: pty::agent::AgentCli,
    args: Vec<String>,
) -> Vec<String> {
    match cli {
        pty::agent::AgentCli::KotaLocal => strip_flag_args(args, &[], &["--session", "--session-id"], &["--session=", "--session-id="]),
        pty::agent::AgentCli::Claude => strip_flag_args(
            args,
            &["--continue", "-c", "--fork-session"],
            &["--resume", "-r", "--session-id", "--from-pr"],
            &["--resume=", "--session-id=", "--from-pr="],
        ),
        pty::agent::AgentCli::Codex => strip_codex_session_subcommand(args),
        pty::agent::AgentCli::Antigravity => {
            strip_flag_args(args, &["--continue"], &["--conversation"], &["--conversation="])
        }
        pty::agent::AgentCli::Opencode => strip_flag_args(
            args,
            &["--continue", "-c", "--fork"],
            &["--session", "-s"],
            &["--session="],
        ),
        pty::agent::AgentCli::Pi => strip_flag_args(
            args,
            &["--continue", "-c", "--resume", "-r", "--no-session"],
            &["--session", "--session-id", "--fork"],
            &["--session=", "--session-id=", "--fork="],
        ),
        pty::agent::AgentCli::Kimi => strip_flag_args(
            args,
            &["--continue", "-c"],
            &["--session", "-S"],
            &["--session="],
        ),
    }
}

fn strip_flag_args(
    args: Vec<String>,
    no_value: &[&str],
    optional_value: &[&str],
    value_prefixes: &[&str],
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if no_value.contains(&arg) || value_prefixes.iter().any(|prefix| arg.starts_with(prefix)) {
            i += 1;
            continue;
        }
        if optional_value.contains(&arg) {
            i += 1;
            if args.get(i).is_some_and(|next| !next.starts_with('-')) {
                i += 1;
            }
            continue;
        }
        out.push(args[i].clone());
        i += 1;
    }
    out
}

fn strip_codex_session_subcommand(args: Vec<String>) -> Vec<String> {
    let Some(first) = args.first() else {
        return args;
    };
    if first != "resume" && first != "fork" {
        return args;
    }
    let mut out = args.into_iter().skip(1).collect::<Vec<_>>();
    if out
        .first()
        .is_some_and(|arg| arg == "--last" || !arg.starts_with('-'))
    {
        out.remove(0);
    }
    if out.first().is_some_and(|arg| arg == "--last") {
        out.remove(0);
    }
    out
}

fn project_agent_auto_resume_available(cli: pty::agent::AgentCli, cwd: &Path) -> bool {
    match cli {
        pty::agent::AgentCli::KotaLocal => false,
        pty::agent::AgentCli::Antigravity => false,
        pty::agent::AgentCli::Claude
        | pty::agent::AgentCli::Codex
        | pty::agent::AgentCli::Opencode => latest_project_agent_session_id(cli, cwd)
            .map(|session_id| session_id.is_some())
            .unwrap_or(false),
        pty::agent::AgentCli::Pi | pty::agent::AgentCli::Kimi => false,
    }
}

fn project_agent_cli_supports_bunshin(cli: pty::agent::AgentCli) -> bool {
    matches!(
        cli,
        pty::agent::AgentCli::Claude | pty::agent::AgentCli::Codex | pty::agent::AgentCli::Opencode
    )
}

fn latest_project_agent_session_id(
    cli: pty::agent::AgentCli,
    cwd: &Path,
) -> Result<Option<String>, String> {
    match cli {
        pty::agent::AgentCli::KotaLocal => Ok(None),
        pty::agent::AgentCli::Claude => latest_claude_session_id(cwd),
        pty::agent::AgentCli::Codex => latest_codex_session_id(cwd),
        pty::agent::AgentCli::Opencode => latest_opencode_session_id(cwd),
        pty::agent::AgentCli::Kimi => latest_kimi_session_id(cwd),
        pty::agent::AgentCli::Antigravity | pty::agent::AgentCli::Pi => Ok(None),
    }
}

fn latest_claude_session_id(cwd: &Path) -> Result<Option<String>, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    latest_claude_session_id_in(&home.join(".claude").join("projects"), cwd)
}

fn latest_claude_session_id_in(projects_dir: &Path, cwd: &Path) -> Result<Option<String>, String> {
    let dir = projects_dir.join(claude_project_dir_name(cwd));
    latest_jsonl_stem_by_mtime(&dir)
}

fn claude_project_dir_name(cwd: &Path) -> String {
    fn push_base36(out: &mut String, n: u32) {
        if n >= 36 {
            push_base36(out, n / 36);
        }
        out.push(char::from_digit(n % 36, 36).unwrap());
    }

    // Claude Code keeps ASCII letters and digits, replacing each other UTF-16
    // code unit with '-'. Its long-name suffix hashes the original path.
    let path = cwd.to_string_lossy();
    let mut name: String = path
        .encode_utf16()
        .map(|unit| {
            char::from_u32(unit.into())
                .filter(char::is_ascii_alphanumeric)
                .unwrap_or('-')
        })
        .collect();
    if name.len() > 200 {
        let hash = path.encode_utf16().fold(0i32, |h, unit| {
            h.wrapping_mul(31).wrapping_add(i32::from(unit))
        });
        name.truncate(200);
        name.push('-');
        push_base36(&mut name, hash.unsigned_abs());
    }
    name
}

fn latest_jsonl_stem_by_mtime(dir: &Path) -> Result<Option<String>, String> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut best: Option<(SystemTime, String)> = None;
    let entries = fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best
            .as_ref()
            .map_or(true, |(best_modified, _)| modified > *best_modified)
        {
            best = Some((modified, stem.to_string()));
        }
    }
    Ok(best.map(|(_, id)| id))
}

fn latest_codex_session_id(cwd: &Path) -> Result<Option<String>, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    latest_codex_session_id_in(&home.join(".codex").join("sessions"), cwd)
}

fn latest_codex_session_id_in(sessions_dir: &Path, cwd: &Path) -> Result<Option<String>, String> {
    if !sessions_dir.is_dir() {
        return Ok(None);
    }
    let mut candidates = Vec::new();
    collect_codex_session_candidates(sessions_dir, &mut candidates)?;
    candidates.sort_by(|(left_modified, left_path), (right_modified, right_path)| {
        right_modified
            .cmp(left_modified)
            .then_with(|| right_path.cmp(left_path))
    });

    for (_, path) in candidates {
        let Some((session_id, session_cwd)) = read_codex_session_meta(&path)? else {
            continue;
        };
        if paths_same(&session_cwd, cwd) {
            return Ok(Some(session_id));
        }
    }
    Ok(None)
}

fn collect_codex_session_candidates(
    dir: &Path,
    candidates: &mut Vec<(SystemTime, PathBuf)>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("read {} entry: {err}", dir.display()))?;
        let path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|err| format!("stat {}: {err}", path.display()))?;
        if metadata.is_dir() {
            collect_codex_session_candidates(&path, candidates)?;
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        candidates.push((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
    }
    Ok(())
}

fn read_codex_session_meta(path: &Path) -> Result<Option<(String, PathBuf)>, String> {
    let file = fs::File::open(path).map_err(|err| format!("open {}: {err}", path.display()))?;
    let mut lines = std::io::BufReader::new(file).lines();
    let Some(line) = lines.next() else {
        return Ok(None);
    };
    let line = line.map_err(|err| format!("read {}: {err}", path.display()))?;
    let meta: CodexSessionMetaLine = match serde_json::from_str(&line) {
        Ok(meta) => meta,
        Err(_) => return Ok(None),
    };
    if meta.kind.as_deref() != Some("session_meta") {
        return Ok(None);
    }
    let Some(payload) = meta.payload else {
        return Ok(None);
    };
    let nested = payload.meta.unwrap_or_default();
    let id = payload.id.or(nested.id);
    let cwd = payload.cwd.or(nested.cwd);
    Ok(id.zip(cwd).map(|(id, cwd)| (id, PathBuf::from(cwd))))
}

#[derive(Default, Deserialize)]
struct CodexSessionMetaLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<CodexSessionMetaPayload>,
}

#[derive(Default, Deserialize)]
struct CodexSessionMetaPayload {
    id: Option<String>,
    cwd: Option<String>,
    meta: Option<CodexSessionMetaPayloadMeta>,
}

#[derive(Default, Deserialize)]
struct CodexSessionMetaPayloadMeta {
    id: Option<String>,
    cwd: Option<String>,
}

fn latest_opencode_session_id(cwd: &Path) -> Result<Option<String>, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    let db_path = home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db");
    if !db_path.is_file() {
        return Ok(None);
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| format!("open opencode db {}: {err}", db_path.display()))?;
    let mut stmt = conn
        .prepare(
            "select id, directory, coalesce(time_updated, 0)
             from session
             order by time_updated desc
             limit 250",
        )
        .map_err(|err| format!("prepare opencode session query: {err}"))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| format!("query opencode sessions: {err}"))?;
    let mut best: Option<(i64, String)> = None;
    while let Some(row) = rows
        .next()
        .map_err(|err| format!("read opencode session row: {err}"))?
    {
        let id: String = row
            .get(0)
            .map_err(|err| format!("read opencode session id: {err}"))?;
        let directory: Option<String> = row
            .get(1)
            .map_err(|err| format!("read opencode session directory: {err}"))?;
        let Some(directory) = directory else {
            continue;
        };
        if !paths_same(Path::new(&directory), cwd) {
            continue;
        }
        let updated = row
            .get::<_, i64>(2)
            .map_err(|err| format!("read opencode session updated time: {err}"))?;
        if best
            .as_ref()
            .map_or(true, |(best_updated, _)| updated > *best_updated)
        {
            best = Some((updated, id));
        }
    }
    Ok(best.map(|(_, id)| id))
}

fn latest_kimi_session_id(cwd: &Path) -> Result<Option<String>, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    let kimi_home = std::env::var_os("KIMI_CODE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".kimi-code"));
    latest_kimi_session_id_in(&kimi_home, cwd)
}

fn latest_kimi_session_id_in(kimi_home: &Path, cwd: &Path) -> Result<Option<String>, String> {
    let sessions_dir = kimi_home.join("sessions");
    if !sessions_dir.is_dir() {
        return Ok(None);
    }

    let mut workspace_dirs = Vec::new();
    let index_path = kimi_home.join("workspaces.json");
    if let Ok(text) = fs::read_to_string(&index_path) {
        if let Ok(index) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(workspaces) = index
                .get("workspaces")
                .and_then(serde_json::Value::as_object)
            {
                for (workspace_id, workspace) in workspaces {
                    if workspace
                        .get("root")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|root| paths_same(Path::new(root), cwd))
                    {
                        let dir = sessions_dir.join(workspace_id);
                        if dir.is_dir() {
                            workspace_dirs.push(dir);
                        }
                    }
                }
            }
        }
    }
    if workspace_dirs.is_empty() {
        let entries = fs::read_dir(&sessions_dir)
            .map_err(|err| format!("read {}: {err}", sessions_dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|err| format!("read {} entry: {err}", sessions_dir.display()))?;
            if entry.path().is_dir() {
                workspace_dirs.push(entry.path());
            }
        }
    }

    let mut best: Option<(SystemTime, String)> = None;
    for workspace_dir in workspace_dirs {
        let entries = fs::read_dir(&workspace_dir)
            .map_err(|err| format!("read {}: {err}", workspace_dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|err| format!("read {} entry: {err}", workspace_dir.display()))?;
            let session_dir = entry.path();
            let Some(session_id) = session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| name.starts_with("session_"))
                .map(str::to_string)
            else {
                continue;
            };
            let state_path = session_dir.join("state.json");
            let Ok(state_text) = fs::read_to_string(&state_path) else {
                continue;
            };
            let Ok(state) = serde_json::from_str::<serde_json::Value>(&state_text) else {
                continue;
            };
            if !state
                .get("cwd")
                .or_else(|| state.get("workDir"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|session_cwd| paths_same(Path::new(session_cwd), cwd))
            {
                continue;
            }
            let wire = session_dir.join("agents").join("main").join("wire.jsonl");
            let Ok(modified) = fs::metadata(&wire).and_then(|metadata| metadata.modified()) else {
                continue;
            };
            if best
                .as_ref()
                .map_or(true, |(best_modified, _)| modified > *best_modified)
            {
                best = Some((modified, session_id));
            }
        }
    }
    Ok(best.map(|(_, session_id)| session_id))
}

fn paths_same(left: &Path, right: &Path) -> bool {
    let left = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    left == right
}

fn claude_args_request_resume(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "--continue"
            || arg == "-c"
            || arg == "--resume"
            || arg == "-r"
            || arg.starts_with("--resume=")
            || arg == "--session-id"
            || arg.starts_with("--session-id=")
            || arg == "--from-pr"
            || arg.starts_with("--from-pr=")
    })
}

fn claude_args_request_subcommand(args: &[String]) -> bool {
    const COMMANDS: &[&str] = &[
        "agents",
        "auth",
        "auto-mode",
        "doctor",
        "install",
        "mcp",
        "plugin",
        "plugins",
        "project",
        "setup-token",
        "ultrareview",
        "update",
        "upgrade",
    ];
    args.iter().any(|arg| COMMANDS.contains(&arg.as_str()))
}

fn codex_args_request_session(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "resume" || arg == "fork")
}

fn codex_args_request_subcommand(args: &[String]) -> bool {
    const COMMANDS: &[&str] = &[
        "exec",
        "e",
        "review",
        "login",
        "logout",
        "mcp",
        "plugin",
        "mcp-server",
        "app-server",
        "remote-control",
        "app",
        "completion",
        "update",
        "sandbox",
        "debug",
        "apply",
        "a",
        "cloud",
        "exec-server",
        "features",
        "help",
    ];
    args.iter().any(|arg| COMMANDS.contains(&arg.as_str()))
}

fn opencode_args_request_resume(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "--continue"
            || arg == "-c"
            || arg == "--session"
            || arg == "-s"
            || arg.starts_with("--session=")
    })
}

fn opencode_args_request_subcommand(args: &[String]) -> bool {
    const COMMANDS: &[&str] = &[
        "completion",
        "acp",
        "mcp",
        "attach",
        "run",
        "debug",
        "providers",
        "auth",
        "agent",
        "upgrade",
        "uninstall",
        "serve",
        "web",
        "models",
        "stats",
        "export",
        "import",
        "github",
        "pr",
        "session",
        "plugin",
        "plug",
        "db",
    ];
    args.iter().any(|arg| COMMANDS.contains(&arg.as_str()))
}

/// Local agents expose their saved group; other providers never carry it.
fn shell_auto_route(shell: &ShellYaml, cli: pty::agent::AgentCli) -> Option<local_rpc::auto_route::Group> {
    shell.auto_route.as_ref().filter(|group| cli == pty::agent::AgentCli::KotaLocal && !group.is_empty()).map(|group| group.group())
}

/// Quote every nested string so model IDs, multiline intents and efforts round-trip.
fn shell_auto_route_text(shell: &ShellYaml, provider: &str) -> String {
    let Some(group) = shell.auto_route.as_ref().filter(|_| provider == "kota-local") else { return String::new() };
    let mut lines = vec![puppeteer_setup::STRING_COMMENTS.trim_end().to_string(), "auto-route:".to_string(), format!("  threshold: {}", group.threshold),
        format!("  default-model: {}", yaml_quote(&group.default_model)),
        if group.models.is_empty() { "  models: []" } else { "  models:" }.to_string()];
    for model in &group.models {
        lines.extend([format!("    - id: {}", yaml_quote(&model.id)), format!("      model: {}", yaml_quote(&model.model)),
            format!("      effort: {}", yaml_quote(&model.effort)), format!("      intent: {}", yaml_quote(&model.intent))]);
    }
    if let Some(manual) = &shell.auto_route_manual {
        lines.extend(["auto-route-manual:".to_string(), format!("  model: {}", yaml_quote(&manual.model)),
            format!("  effort: {}", yaml_quote(&manual.effort))]);
    }
    lines.join("\n")
}

/// SHELL text without its top-level `auto-route-manual` and `other-shells` entries; every other line stays as written.
fn without_agent_choices(text: &str) -> String {
    let mut inside = false;
    text.split_inclusive('\n').filter(|line| {
        if line.starts_with("auto-route-manual:") || line.starts_with("other-shells:") { inside = true; return false; }
        if inside && (line.starts_with(' ') || line.starts_with('\t')) { return false; }
        inside = false;
        true
    }).collect()
}

fn other_shells_text(shell: &ShellYaml) -> String {
    if shell.other_shells.is_empty() { return String::new(); }
    serde_yaml::to_string(&BTreeMap::from([("other-shells", &shell.other_shells)])).expect("plain YAML values").trim_end().to_string()
}

fn compile_shell_yaml_text(shell: &ShellYaml) -> String {
    let provider = shell
        .provider
        .as_deref()
        .or(shell.command.as_deref())
        .unwrap_or("codex");
    let command = shell.command.as_deref().unwrap_or(provider);
    let skills = if shell.skills.is_empty() {
        "  []".into()
    } else {
        shell
            .skills
            .iter()
            .map(|skill| format!("  - {}", yaml_quote(skill)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let args = if shell.args.is_empty() {
        "  []".into()
    } else {
        shell
            .args
            .iter()
            .map(|arg| format!("  - {}", yaml_quote(arg)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    [
        "# SHELL.yaml".into(),
        format!("provider: {provider}"),
        format!("command: {command}"),
        "cwd: \"$KOTA_WORKTREE_ROOT\"".into(),
        format!("model: {}", shell.model.as_deref().unwrap_or("default")),
        shell_auto_route_text(shell, provider),
        shell
            .effort
            .as_ref()
            .map(|effort| format!("effort: {effort}"))
            .unwrap_or_default(),
        "skills:".into(),
        skills,
        "args:".into(),
        args,
        other_shells_text(shell),
    ]
    .into_iter()
    .filter(|line: &String| !line.is_empty())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n"
}

fn git_status_short(cwd: &Path) -> Result<String, String> {
    if !cwd.exists() {
        return Ok(String::new());
    }
    let output = Command::new("git")
        .current_dir(cwd)
        .args(["status", "--short"])
        .output()
        .map_err(|err| format!("spawn git status in {}: {err}", cwd.display()))?;
    if !output.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn project_work_dirty_status_short(cwd: &Path) -> Result<String, String> {
    git_status_short(cwd)
}

fn ensure_unique_project_agent_display_name(
    manager: &IntegrationManager,
    requested_project_root: Option<&str>,
    agent_id: &str,
    display_name: &str,
) -> Result<(), String> {
    let normalized = display_name.trim().to_lowercase();
    if normalized.is_empty() {
        return Err("agent name cannot be empty".into());
    }
    let project_root = resolve_project_root_for_listing(manager, requested_project_root)?;
    let agents_root = project_root.join(".agent-workspaces");
    if !agents_root.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(&agents_root)
        .map_err(|err| format!("read {}: {err}", agents_root.display()))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_dir() || !path.join("agent.yaml").exists() {
            continue;
        }
        let Some(existing_agent_id) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if existing_agent_id == agent_id {
            continue;
        }
        let agent_yaml = read_yaml_mapping(&path.join("agent.yaml")).unwrap_or_default();
        let status = yaml_string(&agent_yaml, "status").unwrap_or_else(|| "legacy".into());
        if !project_agent_status_reserves_display_name(&status) {
            continue;
        }
        let existing_display_name = yaml_string(&agent_yaml, "display-name")
            .or_else(|| yaml_string(&agent_yaml, "displayName"))
            .unwrap_or(existing_agent_id);
        if existing_display_name.trim().to_lowercase() == normalized {
            return Err(format!(
                "agent name already exists in this project: {}",
                existing_display_name
            ));
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn project_agent_status_reserves_display_name(status: &str) -> bool {
    matches!(status.trim().to_lowercase().as_str(), "active" | "archived")
}

fn unique_name_with_roman_suffix<F>(base: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    let base = base.trim();
    if !exists(base) {
        return base.to_string();
    }
    for index in 2..100 {
        let candidate = format!(
            "{} {}",
            base,
            roman_suffix(index).unwrap_or_else(|| index.to_string())
        );
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{} {}", base, Uuid::new_v4().simple())
}

fn roman_suffix(index: usize) -> Option<String> {
    match index {
        2 => Some("II".into()),
        3 => Some("III".into()),
        4 => Some("IV".into()),
        5 => Some("V".into()),
        6 => Some("VI".into()),
        7 => Some("VII".into()),
        8 => Some("VIII".into()),
        9 => Some("IX".into()),
        10 => Some("X".into()),
        _ => None,
    }
}

fn slugify(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch.is_whitespace() || ch == '-' || ch == '_' || ch == '.') && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "hero".into()
    } else {
        trimmed
    }
}

#[tauri::command]
fn terminal_enhancement_status() -> TerminalEnhancementStatus {
    let enabled = read_terminal_enhancement_preference()
        .map(|pref| pref.ghostty_terminal_enhancement_enabled)
        .unwrap_or(false);
    terminal_enhancement_status_from(enabled)
}

#[tauri::command]
fn terminal_enhancement_save(
    request: TerminalEnhancementSave,
) -> Result<TerminalEnhancementStatus, String> {
    let path = terminal_enhancement_settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&request).map_err(|err| err.to_string())?,
    )
    .map_err(|err| err.to_string())?;
    Ok(terminal_enhancement_status_from(
        request.ghostty_terminal_enhancement_enabled,
    ))
}

fn terminal_enhancement_status_from(enabled: bool) -> TerminalEnhancementStatus {
    TerminalEnhancementStatus {
        ghostty_terminal_enhancement_enabled: enabled,
        settings_path: terminal_enhancement_settings_path().display().to_string(),
        engine: "kota-grid",
        detail:
            "Experimental Ghostty-style visual layer. PTY and terminal state remain Kota native.",
    }
}

fn read_terminal_enhancement_preference() -> Result<TerminalEnhancementSave, serde_json::Error> {
    let text = std::fs::read_to_string(terminal_enhancement_settings_path()).unwrap_or_default();
    serde_json::from_str(&text)
}

fn terminal_enhancement_settings_path() -> std::path::PathBuf {
    kota_home_dir().join("terminal-enhancement.json")
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SupportedShellStatus {
    id: &'static str,
    name: &'static str,
    bin: &'static str,
    installed: bool,
    resolved_bin: Option<String>,
    install_url: &'static str,
    summary: &'static str,
    model_options: Vec<SupportedProviderModel>,
    effort_options: Vec<SupportedProviderOption>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SupportedProviderModel {
    id: String,
    label: String,
    source: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SupportedProviderOption {
    value: &'static str,
    label: &'static str,
}

#[derive(Clone, Copy)]
struct SupportedShellDefinition {
    id: &'static str,
    name: &'static str,
    bin: &'static str,
    install_url: &'static str,
    summary: &'static str,
}

const SUPPORTED_SHELLS: &[SupportedShellDefinition] = &[
    SupportedShellDefinition {
        id: "claude",
        name: "Claude Code",
        bin: "claude",
        install_url: "https://docs.anthropic.com/en/docs/claude-code/setup",
        summary: "Claude's agentic coding terminal.",
    },
    SupportedShellDefinition {
        id: "codex",
        name: "Codex",
        bin: "codex",
        install_url: "https://github.com/openai/codex",
        summary: "OpenAI's local coding agent CLI.",
    },
    SupportedShellDefinition {
        id: "opencode",
        name: "OpenCode",
        bin: "opencode",
        install_url: "https://opencode.ai/docs",
        summary: "OpenCode's terminal coding agent.",
    },
    SupportedShellDefinition {
        id: "pi",
        name: "Pi",
        bin: "pi",
        install_url: "https://pi.dev",
        summary: "Pi's local coding agent.",
    },
    SupportedShellDefinition {
        id: "kimi",
        name: "Kimi Code",
        bin: "kimi",
        install_url: "https://code.kimi.com/",
        summary: "Moonshot AI's local coding agent CLI.",
    },
    SupportedShellDefinition {
        id: "antigravity",
        name: "Antigravity CLI",
        bin: "agy",
        install_url: "https://www.antigravity.google/docs/cli/cli-getting-started",
        summary: "Google Antigravity's terminal coding agent.",
    },
];

#[tauri::command]
fn supported_shells_status() -> Vec<SupportedShellStatus> {
    let home = dirs::home_dir();
    SUPPORTED_SHELLS
        .iter()
        .map(|shell| {
            let resolved = pty::path_env::resolve_on_augmented_path(shell.bin, home.as_deref());
            let resolved_path = std::path::Path::new(&resolved);
            let installed = resolved != shell.bin && resolved_path.exists();
            SupportedShellStatus {
                id: shell.id,
                name: shell.name,
                bin: shell.bin,
                installed,
                resolved_bin: installed.then_some(resolved),
                install_url: shell.install_url,
                summary: shell.summary,
                model_options: default_model_options(shell.id),
                effort_options: provider_effort_options(shell.id),
            }
        })
        .collect()
}

#[tauri::command]
async fn provider_model_options_refresh(
    app: AppHandle,
    provider: String,
) -> Result<Vec<SupportedProviderModel>, String> {
    if provider == "kota-local" { return local_rpc::commands::model_options(&app).await; }
    tauri::async_runtime::spawn_blocking(move || provider_model_options_refresh_blocking(&provider))
        .await
        .map_err(|err| format!("refresh model options task failed: {err}"))?
}

fn model(id: &str, label: &str, source: &'static str) -> SupportedProviderModel {
    SupportedProviderModel {
        id: id.to_string(),
        label: label.to_string(),
        source,
    }
}

fn provider_model_options(provider: &str, bin: &str) -> Vec<SupportedProviderModel> {
    let defaults: Vec<_> = default_model_options(provider)
        .into_iter()
        .map(|option| normalize_provider_model_option(provider, option))
        .collect();
    let cli_live = match provider {
        // `claude models` is a natural-language Claude Code response, not a
        // complete machine-readable catalog of accepted Claude Code aliases.
        // Keep curated aliases like [1m] variants as the source of truth.
        "claude" => None,
        "codex" => codex_model_options(bin),
        "opencode" => opencode_model_options(bin),
        "pi" => pi_model_options(bin),
        _ => None,
    };
    let mut live: Vec<_> = if provider == "pi" {
        let pi_models_dev_source = cli_live
            .as_deref()
            .filter(|options| !options.is_empty())
            .unwrap_or(defaults.as_slice());
        pi_models_dev_model_options(pi_models_dev_source.iter()).unwrap_or_default()
    } else {
        models_dev_model_options(provider).unwrap_or_default()
    }
    .into_iter()
    .map(|option| normalize_provider_model_option(provider, option))
    .collect();
    live.extend(
        cli_live
            .unwrap_or_default()
            .into_iter()
            .map(|option| normalize_provider_model_option(provider, option)),
    );
    merge_model_options(defaults, live)
}

fn normalize_provider_model_option(
    provider: &str,
    option: SupportedProviderModel,
) -> SupportedProviderModel {
    let id = normalize_provider_model_id(provider, &option.id);
    let label = if option.label == option.id {
        id.to_string()
    } else {
        option.label
    };
    SupportedProviderModel {
        id: id.to_string(),
        label,
        source: option.source,
    }
}

fn normalize_provider_model_id<'a>(provider: &str, model: &'a str) -> &'a str {
    if provider == "opencode" {
        return normalize_opencode_model_id(model);
    }
    model
}

fn merge_model_options(
    defaults: Vec<SupportedProviderModel>,
    live: Vec<SupportedProviderModel>,
) -> Vec<SupportedProviderModel> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(defaults.len() + live.len());
    for option in defaults.into_iter().chain(live) {
        if seen.insert(option.id.clone()) {
            out.push(option);
        }
    }
    out
}

const MODELS_DEV_API_URL: &str = "https://models.dev/api.json";

fn models_dev_provider_id(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

fn models_dev_model_options(provider: &str) -> Option<Vec<SupportedProviderModel>> {
    let provider_id = models_dev_provider_id(provider)?;
    let root = fetch_models_dev_root()?;
    models_dev_model_options_from_root(&root, provider_id, None)
}

fn pi_models_dev_model_options<'a>(
    options: impl Iterator<Item = &'a SupportedProviderModel>,
) -> Option<Vec<SupportedProviderModel>> {
    let provider_ids = pi_models_dev_provider_ids(options);
    if provider_ids.is_empty() {
        return None;
    }
    let root = fetch_models_dev_root()?;
    let mut out = Vec::new();
    for provider_id in provider_ids {
        let Some(options) =
            models_dev_model_options_from_root(&root, &provider_id, Some(&provider_id))
        else {
            continue;
        };
        out.extend(options);
    }
    (!out.is_empty()).then_some(out)
}

fn pi_models_dev_provider_ids<'a>(
    options: impl Iterator<Item = &'a SupportedProviderModel>,
) -> BTreeSet<String> {
    options
        .filter_map(|option| option.id.split_once('/').map(|(provider, _)| provider))
        .filter(|provider| !provider.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn fetch_models_dev_root() -> Option<serde_json::Value> {
    let response = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout_read(Duration::from_secs(7))
        .build()
        .get(MODELS_DEV_API_URL)
        .call()
        .ok()?;
    response.into_json().ok()
}

fn models_dev_model_options_from_root(
    root: &serde_json::Value,
    provider_id: &str,
    id_prefix: Option<&str>,
) -> Option<Vec<SupportedProviderModel>> {
    let models = root.get(provider_id)?.get("models")?.as_object()?;
    let mut options = Vec::with_capacity(models.len());
    for value in models.values() {
        if !models_dev_model_suits_cli(value) {
            continue;
        }
        let id = value.get("id").and_then(|v| v.as_str())?;
        let name = value.get("name").and_then(|v| v.as_str()).unwrap_or(id);
        let id = id_prefix
            .map(|prefix| format!("{prefix}/{id}"))
            .unwrap_or_else(|| id.to_string());
        let label = id_prefix
            .map(|prefix| format!("{prefix}/{name}"))
            .unwrap_or_else(|| name.to_string());
        options.push(model(&id, &label, "models.dev"));
    }
    (!options.is_empty()).then_some(options)
}

fn models_dev_model_suits_cli(model: &serde_json::Value) -> bool {
    let Some(output) = model
        .get("modalities")
        .and_then(|m| m.get("output"))
        .and_then(|v| v.as_array())
    else {
        return true;
    };
    if !output.iter().any(|item| item.as_str() == Some("text")) {
        return false;
    }
    let id = model
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let family = model
        .get("family")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let blocked = [
        "embedding",
        "image",
        "audio",
        "tts",
        "transcribe",
        "realtime",
        "moderation",
        "live",
    ];
    !blocked
        .iter()
        .any(|needle| id.contains(needle) || family.contains(needle))
}

fn provider_model_options_refresh_blocking(
    provider: &str,
) -> Result<Vec<SupportedProviderModel>, String> {
    if provider == "kota-local" { return Err("Local model options require the asynchronous Local path".into()); }
    let shell = SUPPORTED_SHELLS
        .iter()
        .find(|shell| shell.id == provider)
        .ok_or_else(|| format!("unsupported provider: {provider}"))?;
    let home = dirs::home_dir();
    let resolved = pty::path_env::resolve_on_augmented_path(shell.bin, home.as_deref());
    Ok(provider_model_options(provider, &resolved))
}

fn default_model_options(provider: &str) -> Vec<SupportedProviderModel> {
    match provider {
        "claude" => vec![
            model("default", "default alias", "kota seed"),
            model("sonnet", "sonnet alias", "kota seed"),
            model("opus", "opus alias", "kota seed"),
            model("opusplan", "opusplan alias", "kota seed"),
            model("haiku", "haiku alias", "kota seed"),
            model("sonnet[1m]", "sonnet alias, 1M context", "kota seed"),
            model("claude-sonnet-4-6", "Claude Sonnet 4.6", "kota seed"),
            model("claude-opus-4-6", "Claude Opus 4.6", "kota seed"),
            model(
                "claude-opus-4-6[1m]",
                "Claude Opus 4.6, 1M context",
                "kota seed",
            ),
            model("claude-opus-4-7", "Claude Opus 4.7", "kota seed"),
            model(
                "claude-opus-4-7[1m]",
                "Claude Opus 4.7, 1M context",
                "kota seed",
            ),
            model("claude-opus-4-8", "Claude Opus 4.8", "kota seed"),
            model(
                "claude-opus-4-8[1m]",
                "Claude Opus 4.8, 1M context",
                "kota seed",
            ),
        ],
        "codex" => vec![
            model("default", "CLI default", "kota seed"),
            model("gpt-5.5", "GPT-5.5", "kota fallback"),
            model("gpt-5.4", "gpt-5.4", "kota fallback"),
            model("gpt-5.4-mini", "GPT-5.4-Mini", "kota fallback"),
            model("gpt-5.3-codex", "gpt-5.3-codex", "kota fallback"),
            model(
                "gpt-5.3-codex-spark",
                "GPT-5.3-Codex-Spark",
                "kota fallback",
            ),
            model("gpt-5.2", "gpt-5.2", "kota fallback"),
        ],
        "antigravity" => vec![model("default", "Antigravity default", "kota seed")],
        "opencode" => vec![
            model("default", "CLI default", "kota seed"),
            model(
                "opencode/deepseek-v4-flash-free",
                "opencode/deepseek-v4-flash-free",
                "kota fallback",
            ),
            model(
                "opencode/minimax-m2.5-free",
                "opencode/minimax-m2.5-free",
                "kota fallback",
            ),
            model("openai/gpt-5.5", "openai/gpt-5.5", "kota fallback"),
            model(
                "openai/gpt-5.5-fast",
                "openai/gpt-5.5-fast",
                "kota fallback",
            ),
            model("openai/gpt-5.4", "openai/gpt-5.4", "kota fallback"),
            model(
                "openai/gpt-5.3-codex",
                "openai/gpt-5.3-codex",
                "kota fallback",
            ),
        ],
        "pi" => vec![
            model("default", "CLI default", "kota seed"),
            model(PI_DEFAULT_MODEL, "GLM-5.2", "kota fallback"),
            model("zai/glm-5.1", "GLM-5.1", "kota fallback"),
            model("zai/glm-5-turbo", "GLM-5-Turbo", "kota fallback"),
            model(
                "kimi-coding/kimi-for-coding",
                "kimi-for-coding",
                "kota fallback",
            ),
            model(
                "kimi-coding/kimi-k2-thinking",
                "kimi-k2-thinking",
                "kota fallback",
            ),
            model("google/gemini-2.5-pro", "Gemini 2.5 Pro", "kota fallback"),
            model(
                "google/gemini-2.5-flash",
                "Gemini 2.5 Flash",
                "kota fallback",
            ),
            model("openai/gpt-5.5", "openai/gpt-5.5", "kota fallback"),
        ],
        "kimi" => vec![model("default", "Kimi CLI default", "kota seed")],
        _ => Vec::new(),
    }
}

fn provider_effort_options(provider: &str) -> Vec<SupportedProviderOption> {
    match provider {
        "claude" => vec![
            SupportedProviderOption {
                value: "low",
                label: "Low",
            },
            SupportedProviderOption {
                value: "medium",
                label: "Medium",
            },
            SupportedProviderOption {
                value: "high",
                label: "High",
            },
            SupportedProviderOption {
                value: "xhigh",
                label: "XHigh",
            },
            SupportedProviderOption {
                value: "max",
                label: "Max",
            },
        ],
        "codex" => vec![
            SupportedProviderOption {
                value: "low",
                label: "Low",
            },
            SupportedProviderOption {
                value: "medium",
                label: "Medium",
            },
            SupportedProviderOption {
                value: "high",
                label: "High",
            },
            SupportedProviderOption {
                value: "xhigh",
                label: "XHigh",
            },
            SupportedProviderOption {
                value: "max",
                label: "Max",
            },
            SupportedProviderOption {
                value: "ultra",
                label: "Ultra",
            },
        ],
        "pi" => vec![
            SupportedProviderOption {
                value: "off",
                label: "Off",
            },
            SupportedProviderOption {
                value: "minimal",
                label: "Minimal",
            },
            SupportedProviderOption {
                value: "low",
                label: "Low",
            },
            SupportedProviderOption {
                value: "medium",
                label: "Medium",
            },
            SupportedProviderOption {
                value: "high",
                label: "High",
            },
            SupportedProviderOption {
                value: "xhigh",
                label: "XHigh",
            },
        ],
        _ => Vec::new(),
    }
}

fn codex_model_options(bin: &str) -> Option<Vec<SupportedProviderModel>> {
    let output = std::process::Command::new(bin)
        .args(["debug", "models"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let models = parsed.get("models")?.as_array()?;
    let options: Vec<_> = models
        .iter()
        .filter(|entry| entry.get("visibility").and_then(|v| v.as_str()) == Some("list"))
        .filter_map(|entry| {
            let id = entry.get("slug")?.as_str()?;
            let label = entry
                .get("display_name")
                .and_then(|v| v.as_str())
                .unwrap_or(id);
            Some(model(id, label, "codex debug models"))
        })
        .collect();
    (!options.is_empty()).then_some(options)
}

fn opencode_model_options(bin: &str) -> Option<Vec<SupportedProviderModel>> {
    let output = std::process::Command::new(bin)
        .arg("models")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let options: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.contains('/'))
        .map(|line| model(line, line, "opencode models"))
        .collect();
    (!options.is_empty()).then_some(options)
}

fn pi_model_options(bin: &str) -> Option<Vec<SupportedProviderModel>> {
    let output = std::process::Command::new(bin)
        .arg("--list-models")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    pi_model_options_from_list_models_output(&String::from_utf8_lossy(&output.stdout))
}

fn pi_model_options_from_list_models_output(stdout: &str) -> Option<Vec<SupportedProviderModel>> {
    let options: Vec<_> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let provider = columns.next()?;
            let model_id = columns.next()?;
            if provider == "provider" || model_id == "model" {
                return None;
            }
            Some(model(
                &format!("{provider}/{model_id}"),
                &format!("{provider}/{model_id}"),
                "pi --list-models",
            ))
        })
        .collect();
    (!options.is_empty()).then_some(options)
}

/// Native macOS window screenshot — workaround for tauri-plugin-webdriver-automation's
/// SVG-foreignObject-based `capture_screenshot`, which returns blank PNGs for apps
/// using Google Fonts, external CSS, backdrop-filter, or CSS transforms.
/// Requires Screen Recording permission. Debug builds only.
#[tauri::command]
async fn debug_screenshot(window: tauri::Window, path: String) -> Result<String, String> {
    #[cfg(all(debug_assertions, target_os = "macos"))]
    {
        use std::process::Command;
        let scale = window.scale_factor().map_err(|e| e.to_string())?;
        let pos = window.outer_position().map_err(|e| e.to_string())?;
        let size = window.outer_size().map_err(|e| e.to_string())?;
        let rect = format!(
            "{},{},{},{}",
            (pos.x as f64) / scale,
            (pos.y as f64) / scale,
            (size.width as f64) / scale,
            (size.height as f64) / scale,
        );
        let out = Command::new("screencapture")
            .args(["-R", &rect, "-x", "-t", "png", &path])
            .output()
            .map_err(|e| format!("spawn screencapture: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "screencapture failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(path)
    }
    #[cfg(not(all(debug_assertions, target_os = "macos")))]
    {
        let _ = (window, path);
        Err("debug_screenshot: debug + macOS only".into())
    }
}

#[tauri::command]
async fn save_composer_clipboard_image(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    file_name: Option<String>,
    mime: Option<String>,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        if bytes.is_empty() {
            return Err("clipboard image was empty".into());
        }
        materialize_composer_attachment_bytes(
            &root,
            file_name.as_deref(),
            mime.as_deref(),
            &bytes,
            None,
        )
    })
    .await
    .map_err(|err| format!("join save_composer_clipboard_image: {err}"))?
}

#[tauri::command]
async fn materialize_composer_attachment_path(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    source_path: String,
) -> Result<String, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        let source = PathBuf::from(source_path);
        if !source.is_file() {
            return Err(format!(
                "attachment source is not a file: {}",
                source.display()
            ));
        }
        let attachments_root = project_memory_dir(&root).join("attachments");
        let canonical_source = source.canonicalize().unwrap_or_else(|_| source.clone());
        let canonical_attachments = attachments_root
            .canonicalize()
            .unwrap_or_else(|_| attachments_root.clone());
        if canonical_source.starts_with(&canonical_attachments) {
            return Ok(path_string(&canonical_source));
        }
        let bytes = fs::read(&canonical_source)
            .map_err(|err| format!("read attachment {}: {err}", canonical_source.display()))?;
        materialize_composer_attachment_bytes(
            &root,
            canonical_source.file_name().and_then(|name| name.to_str()),
            None,
            &bytes,
            Some(&canonical_source),
        )
    })
    .await
    .map_err(|err| format!("join materialize_composer_attachment_path: {err}"))?
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhiteboardCanvasLoadResult {
    canvas_dir: String,
    manifest_path: String,
    page_path: String,
    page_id: String,
    pages: Vec<WhiteboardCanvasPage>,
    data_json: String,
    modified_ms: u128,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhiteboardCanvasPage {
    id: String,
    title: String,
    path: String,
    modified_ms: u128,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhiteboardCanvasSnapshotResult {
    page_path: String,
    snapshot_path: String,
}

#[derive(Default)]
struct WhiteboardManifestData {
    snapshots: Vec<serde_json::Value>,
    page_titles: std::collections::HashMap<String, String>,
}

#[tauri::command]
async fn whiteboard_canvas_load(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    page_path: Option<String>,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        load_whiteboard_canvas(&root, page_path.as_deref())
    })
    .await
    .map_err(|err| format!("join whiteboard_canvas_load: {err}"))?
}

#[tauri::command]
async fn whiteboard_canvas_save(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    page_path: String,
    data_json: String,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        let canvas_dir = project_memory_dir(&root).join("canvas");
        let canonical_canvas = canvas_dir
            .canonicalize()
            .unwrap_or_else(|_| canvas_dir.clone());
        let target = PathBuf::from(page_path);
        let target = if target.is_absolute() {
            target
        } else {
            root.join(target)
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        let canonical_parent = target
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .unwrap_or_else(|| canvas_dir.clone());
        if !canonical_parent.starts_with(&canonical_canvas) {
            return Err(format!(
                "whiteboard page must be under {}",
                canvas_dir.display()
            ));
        }
        validate_excalidraw_json(&data_json)?;
        fs::write(&target, data_json.as_bytes())
            .map_err(|err| format!("write {}: {err}", target.display()))?;
        write_whiteboard_manifest(&root, &target, None)?;
        load_whiteboard_canvas(&root, target.to_str())
    })
    .await
    .map_err(|err| format!("join whiteboard_canvas_save: {err}"))?
}

#[tauri::command]
async fn whiteboard_canvas_rename_page(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    page_path: String,
    title: String,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        let page = resolve_canvas_page_path(&root, &page_path)?;
        if !page.is_file() {
            return Err(format!("whiteboard page not found: {}", page.display()));
        }
        let title = clean_whiteboard_title(&title)
            .unwrap_or_else(|| whiteboard_page_title(&whiteboard_page_id(&page)));
        let mut title_updates = std::collections::HashMap::new();
        title_updates.insert(path_string(&page), title);
        write_whiteboard_manifest_with_title_updates(&root, &page, None, &title_updates)?;
        load_whiteboard_canvas(&root, page.to_str())
    })
    .await
    .map_err(|err| format!("join whiteboard_canvas_rename_page: {err}"))?
}

#[tauri::command]
async fn whiteboard_canvas_delete_page(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    page_path: String,
    active_page_path: Option<String>,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        delete_whiteboard_canvas_page(&root, &page_path, active_page_path.as_deref())
    })
    .await
    .map_err(|err| format!("join whiteboard_canvas_delete_page: {err}"))?
}

fn delete_whiteboard_canvas_page(
    root: &Path,
    page_path: &str,
    active_page_path: Option<&str>,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let page = resolve_canvas_page_path(root, page_path)?;
    let pages_dir = project_memory_dir(root).join("canvas/pages");
    let canonical_pages = pages_dir.canonicalize().map_err(|err| err.to_string())?;
    let metadata = fs::symlink_metadata(&page).map_err(|err| err.to_string())?;
    let canonical_page = page.canonicalize().map_err(|err| err.to_string())?;
    // Delete only one regular page directly inside this project's pages directory.
    // In particular, never follow symlinks or accept a snapshot/manifest path.
    if !metadata.file_type().is_file()
        || page.extension().and_then(|ext| ext.to_str()) != Some("excalidraw")
        || canonical_page.parent() != Some(canonical_pages.as_path())
    {
        return Err("Only a whiteboard page in this project's pages directory can be deleted.".into());
    }
    let remaining: Vec<_> = list_whiteboard_pages(root)?
        .into_iter()
        .filter(|item| Path::new(&item.path).canonicalize().ok().as_ref() != Some(&canonical_page))
        .collect();
    let mut replacement = None;
    let next_path = if let Some(next) = remaining.iter()
        .find(|item| Some(item.path.as_str()) == active_page_path)
        .or_else(|| remaining.first())
    {
        // Do not delete the current page if the page we would open cannot be read.
        let json = fs::read_to_string(&next.path).map_err(|err| err.to_string())?;
        validate_excalidraw_json(&json)?;
        PathBuf::from(&next.path)
    } else {
        // Create the last page's replacement first, at a different path. A delayed
        // reference to the deleted page must not become a reference to this blank page.
        let mut index = 1;
        let next = loop {
            let candidate = pages_dir.join(format!("page-{index:03}.excalidraw"));
            if fs::symlink_metadata(&candidate).is_err() { break candidate; }
            index += 1;
        };
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&next)
            .map_err(|err| err.to_string())?;
        if let Err(err) = std::io::Write::write_all(&mut file, default_excalidraw_json().as_bytes()) {
            let _ = fs::remove_file(&next);
            return Err(err.to_string());
        }
        replacement = Some(next.clone());
        next
    };
    if let Err(err) = fs::remove_file(&page) {
        if let Some(path) = replacement { let _ = fs::remove_file(path); }
        return Err(format!("delete whiteboard page: {err}"));
    }
    // Rebuild only the page list. Existing snapshot files and manifest entries survive.
    load_whiteboard_canvas(root, next_path.to_str())
}

#[tauri::command]
async fn whiteboard_canvas_snapshot(
    manager: State<'_, IntegrationManager>,
    project_root: Option<String>,
    page_path: String,
    png_bytes: Vec<u8>,
) -> Result<WhiteboardCanvasSnapshotResult, String> {
    let root = resolve_project_root_for_listing(&manager, project_root.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        if png_bytes.is_empty() {
            return Err("canvas snapshot was empty".into());
        }
        let page = resolve_canvas_page_path(&root, &page_path)?;
        let canvas_dir = project_memory_dir(&root).join("canvas");

        let snapshots = canvas_dir.join("snapshots");
        fs::create_dir_all(&snapshots)
            .map_err(|err| format!("create {}: {err}", snapshots.display()))?;
        let mut hasher = Sha256::new();
        hasher.update(&png_bytes);
        let sha256 = format!("{:x}", hasher.finalize());
        let page_id = page
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("page-001");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let file_name = format!("snap_{stamp}_{page_id}_{}.png", &sha256[..12]);
        let snapshot = snapshots.join(file_name);
        fs::write(&snapshot, png_bytes)
            .map_err(|err| format!("write {}: {err}", snapshot.display()))?;
        write_whiteboard_manifest(&root, &page, Some(&snapshot))?;
        Ok(WhiteboardCanvasSnapshotResult {
            page_path: path_string(&page),
            snapshot_path: path_string(&snapshot),
        })
    })
    .await
    .map_err(|err| format!("join whiteboard_canvas_snapshot: {err}"))?
}

fn load_whiteboard_canvas(
    root: &Path,
    requested_page_path: Option<&str>,
) -> Result<WhiteboardCanvasLoadResult, String> {
    let canvas_dir = project_memory_dir(root).join("canvas");
    let pages_dir = canvas_dir.join("pages");
    fs::create_dir_all(&pages_dir)
        .map_err(|err| format!("create {}: {err}", pages_dir.display()))?;
    fs::create_dir_all(canvas_dir.join("snapshots"))
        .map_err(|err| format!("create {}/snapshots: {err}", canvas_dir.display()))?;

    let default_page_path = pages_dir.join("page-001.excalidraw");
    if !default_page_path.exists() && list_whiteboard_pages(root)?.is_empty() {
        fs::write(&default_page_path, default_excalidraw_json().as_bytes())
            .map_err(|err| format!("write {}: {err}", default_page_path.display()))?;
    }
    let pages = list_whiteboard_pages(root)?;
    let requested = requested_page_path.map(PathBuf::from);
    let page_path = requested
        .as_ref()
        .and_then(|path| {
            let absolute = if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            };
            pages
                .iter()
                .find(|page| page.path == path_string(&absolute))
                .map(|_| absolute)
        })
        .or_else(|| pages.first().map(|page| PathBuf::from(&page.path)))
        .unwrap_or(default_page_path);
    let page_id = whiteboard_page_id(&page_path);
    write_whiteboard_manifest(root, &page_path, None)?;
    let data_json = fs::read_to_string(&page_path)
        .map_err(|err| format!("read {}: {err}", page_path.display()))?;
    validate_excalidraw_json(&data_json)?;
    Ok(WhiteboardCanvasLoadResult {
        canvas_dir: path_string(&canvas_dir),
        manifest_path: path_string(&canvas_dir.join("manifest.json")),
        page_path: path_string(&page_path),
        page_id,
        pages: list_whiteboard_pages(root)?,
        data_json,
        modified_ms: file_modified_ms(&page_path),
    })
}

fn write_whiteboard_manifest(
    root: &Path,
    page_path: &Path,
    snapshot_path: Option<&Path>,
) -> Result<(), String> {
    write_whiteboard_manifest_with_title_updates(
        root,
        page_path,
        snapshot_path,
        &std::collections::HashMap::new(),
    )
}

fn write_whiteboard_manifest_with_title_updates(
    root: &Path,
    page_path: &Path,
    snapshot_path: Option<&Path>,
    title_updates: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let canvas_dir = project_memory_dir(root).join("canvas");
    fs::create_dir_all(&canvas_dir)
        .map_err(|err| format!("create {}: {err}", canvas_dir.display()))?;
    let manifest_path = canvas_dir.join("manifest.json");
    let mut data = read_whiteboard_manifest_data(root);
    for (path, title) in title_updates {
        if let Some(title) = clean_whiteboard_title(title) {
            data.page_titles.insert(path.clone(), title);
        }
    }
    if let Some(snapshot) = snapshot_path {
        data.snapshots.push(serde_json::json!({
            "path": relative_to_root(root, snapshot),
            "pageId": whiteboard_page_id(page_path),
            "createdAt": chrono::Utc::now().to_rfc3339(),
        }));
    }
    let pages = list_whiteboard_pages_with_titles(root, &data.page_titles)?;
    let manifest = serde_json::json!({
        "kind": "kota-canvas",
        "version": 1,
        "activePageId": whiteboard_page_id(page_path),
        "pages": pages.iter().map(|page| serde_json::json!({
            "id": page.id,
            "title": page.title,
            "source": relative_to_root(root, Path::new(&page.path)),
        })).collect::<Vec<_>>(),
        "snapshots": data.snapshots,
        "updatedAt": chrono::Utc::now().to_rfc3339(),
    });
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| format!("serialize whiteboard manifest: {err}"))?;
    fs::write(&manifest_path, bytes)
        .map_err(|err| format!("write {}: {err}", manifest_path.display()))
}

fn list_whiteboard_pages(root: &Path) -> Result<Vec<WhiteboardCanvasPage>, String> {
    let data = read_whiteboard_manifest_data(root);
    list_whiteboard_pages_with_titles(root, &data.page_titles)
}

fn list_whiteboard_pages_with_titles(
    root: &Path,
    page_titles: &std::collections::HashMap<String, String>,
) -> Result<Vec<WhiteboardCanvasPage>, String> {
    let pages_dir = project_memory_dir(root).join("canvas").join("pages");
    if !pages_dir.exists() {
        return Ok(Vec::new());
    }
    let mut pages = Vec::new();
    for entry in
        fs::read_dir(&pages_dir).map_err(|err| format!("read {}: {err}", pages_dir.display()))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("excalidraw") {
            continue;
        }
        let id = whiteboard_page_id(&path);
        let title = page_titles
            .get(&path_string(&path))
            .or_else(|| page_titles.get(&id))
            .cloned()
            .unwrap_or_else(|| whiteboard_page_title(&id));
        pages.push(WhiteboardCanvasPage {
            id,
            title,
            path: path_string(&path),
            modified_ms: file_modified_ms(&path),
        });
    }
    pages.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(pages)
}

fn read_whiteboard_manifest_data(root: &Path) -> WhiteboardManifestData {
    let manifest_path = project_memory_dir(root)
        .join("canvas")
        .join("manifest.json");
    let Some(value) = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return WhiteboardManifestData::default();
    };
    let mut data = WhiteboardManifestData::default();
    if let Some(existing) = value.get("snapshots").and_then(|item| item.as_array()) {
        data.snapshots.extend(existing.iter().cloned());
    }
    if let Some(pages) = value.get("pages").and_then(|item| item.as_array()) {
        for page in pages {
            let Some(title) = page
                .get("title")
                .and_then(|item| item.as_str())
                .and_then(clean_whiteboard_title)
            else {
                continue;
            };
            if let Some(id) = page.get("id").and_then(|item| item.as_str()) {
                data.page_titles.insert(id.to_string(), title.clone());
            }
            if let Some(source) = page.get("source").and_then(|item| item.as_str()) {
                let path = PathBuf::from(source);
                let path = if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                };
                data.page_titles.insert(path_string(&path), title);
            }
        }
    }
    data
}

fn whiteboard_page_id(path: &Path) -> String {
    path.file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("page-001")
        .to_string()
}

fn whiteboard_page_title(id: &str) -> String {
    let suffix = id.strip_prefix("page-").unwrap_or(id);
    if let Ok(index) = suffix.parse::<usize>() {
        return format!("Page {index}");
    }
    id.to_string()
}

fn clean_whiteboard_title(title: &str) -> Option<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title.trim();
    if title.is_empty() {
        None
    } else {
        Some(title.chars().take(80).collect())
    }
}

fn resolve_canvas_page_path(root: &Path, raw_page_path: &str) -> Result<PathBuf, String> {
    let page = PathBuf::from(raw_page_path);
    let page = if page.is_absolute() {
        page
    } else {
        root.join(page)
    };
    let canvas_dir = project_memory_dir(root).join("canvas");
    let canonical_canvas = canvas_dir
        .canonicalize()
        .unwrap_or_else(|_| canvas_dir.clone());
    let canonical_page = page.canonicalize().unwrap_or_else(|_| page.clone());
    if !canonical_page.starts_with(&canonical_canvas) {
        return Err(format!(
            "whiteboard page must be under {}",
            canvas_dir.display()
        ));
    }
    Ok(page)
}

fn default_excalidraw_json() -> String {
    serde_json::json!({
        "type": "excalidraw",
        "version": 2,
        "source": "https://kota.local",
        "elements": [],
        "appState": {
            "viewBackgroundColor": "#f5f0e5",
            "gridSize": null
        },
        "files": {}
    })
    .to_string()
}

fn validate_excalidraw_json(data_json: &str) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_str(data_json).map_err(|err| format!("parse excalidraw json: {err}"))?;
    let elements = value
        .get("elements")
        .and_then(|item| item.as_array())
        .ok_or_else(|| "excalidraw json must contain elements array".to_string())?;
    for (index, element) in elements.iter().enumerate() {
        let object = element
            .as_object()
            .ok_or_else(|| format!("element {index} must be an object"))?;
        let kind = object
            .get("type")
            .and_then(|item| item.as_str())
            .ok_or_else(|| format!("element {index} missing type"))?;
        if !matches!(
            kind,
            "selection"
                | "rectangle"
                | "diamond"
                | "ellipse"
                | "arrow"
                | "line"
                | "freedraw"
                | "text"
                | "image"
                | "eraser"
                | "frame"
                | "magicframe"
                | "embeddable"
                | "laser"
        ) {
            return Err(format!("element {index} has unsupported type {kind}"));
        }
    }
    Ok(())
}

fn file_modified_ms(path: &Path) -> u128 {
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn relative_to_root(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(path_string)
        .unwrap_or_else(|_| path_string(path))
}

fn materialize_composer_attachment_bytes(
    project_root: &Path,
    file_name: Option<&str>,
    mime: Option<&str>,
    bytes: &[u8],
    original_path: Option<&Path>,
) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("attachment was empty".into());
    }

    let ext = attachment_extension(file_name, mime);
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha256 = format!("{:x}", hasher.finalize());
    let uuid = Uuid::new_v4().simple().to_string();
    let attachment_id = format!("att_{}_{}", &sha256[..12], &uuid[..8]);
    let relative_dir = PathBuf::from("project-memory")
        .join("attachments")
        .join("composer")
        .join(&attachment_id);
    let dir = project_root.join(&relative_dir);
    fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;

    let stored_name = format!("original.{ext}");
    let relative_path = relative_dir.join(&stored_name);
    let path = project_root.join(&relative_path);
    fs::write(&path, bytes).map_err(|err| format!("write attachment {}: {err}", path.display()))?;

    let manifest = serde_json::json!({
        "id": attachment_id,
        "kind": if mime.unwrap_or_default().starts_with("image/") || is_image_extension(&ext) { "image" } else { "file" },
        "mime": mime,
        "sha256": sha256,
        "sizeBytes": bytes.len(),
        "storedPath": path_string(&relative_path),
        "originalPath": original_path.map(path_string),
        "originalName": file_name,
        "createdAt": chrono::Utc::now().to_rfc3339(),
    });
    let manifest_path = dir.join("manifest.json");
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| format!("serialize attachment manifest: {err}"))?;
    fs::write(&manifest_path, manifest_bytes)
        .map_err(|err| format!("write {}: {err}", manifest_path.display()))?;

    Ok(path_string(&path))
}

fn attachment_extension(file_name: Option<&str>, mime: Option<&str>) -> String {
    file_name
        .and_then(|name| Path::new(name).extension())
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .filter(|ext| {
            ext.chars().all(|ch| ch.is_ascii_alphanumeric())
                && matches!(
                    ext.as_str(),
                    "png"
                        | "jpg"
                        | "jpeg"
                        | "gif"
                        | "webp"
                        | "tif"
                        | "tiff"
                        | "svg"
                        | "pdf"
                        | "txt"
                        | "md"
                        | "json"
                        | "csv"
                        | "tsv"
                        | "yaml"
                        | "yml"
                        | "toml"
                        | "zip"
                )
        })
        .or_else(|| match mime {
            Some("image/jpeg") => Some("jpg".into()),
            Some("image/png") => Some("png".into()),
            Some("image/gif") => Some("gif".into()),
            Some("image/webp") => Some("webp".into()),
            Some("image/svg+xml") => Some("svg".into()),
            Some("image/tiff") => Some("tiff".into()),
            Some("application/pdf") => Some("pdf".into()),
            Some("text/markdown") => Some("md".into()),
            Some("application/json") => Some("json".into()),
            Some("text/csv") => Some("csv".into()),
            Some("text/plain") => Some("txt".into()),
            _ => None,
        })
        .unwrap_or_else(|| "bin".into())
}

fn is_image_extension(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "tif" | "tiff" | "svg"
    )
}

#[tauri::command]
fn pty_smart_init(app: tauri::AppHandle, manager: State<'_, PtyManager>) -> Result<String, String> {
    manager.smart_init(&app).map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_spawn(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    cwd: Option<String>,
    cli: Option<String>,
) -> Result<String, String> {
    manager
        .smart_spawn(&app, cwd, cli)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_close(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    pty_id: String,
) -> Result<(), String> {
    manager
        .smart_close(&app, pty_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_write(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
    input: String,
) -> Result<(), String> {
    manager
        .smart_write(&app, pty_id, input)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_resize(
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    manager
        .smart_resize(pty_id, cols, rows)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_scroll(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
    lines: i32,
) -> Result<(), String> {
    manager
        .smart_scroll(&app, pty_id, lines)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_interrupt(
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
) -> Result<(), String> {
    manager
        .smart_interrupt(pty_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_clear(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
) -> Result<(), String> {
    manager
        .smart_clear(&app, pty_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_restart(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    pty_id: Option<String>,
) -> Result<(), String> {
    manager
        .smart_restart(&app, pty_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_smart_list(manager: State<'_, PtyManager>) -> Vec<pty::smart::SmartPtySummary> {
    manager.smart_list()
}

/// Translate a natural-language `# ask` prompt to a shell command via
/// the Pi/CLI bridge. The underlying `manager.nl_translate(...)` spawns
/// a blocking child process (Command::output()) which can take 1-3 s.
///
/// We move the blocking work onto Tauri's blocking-task pool so the
/// async runtime worker thread (and the IPC event dispatch behind it)
/// stays free. Without this, sync Tauri commands monopolise the runtime
/// long enough that agent PTY events queue up and Framer Motion's rAF
/// callbacks miss frames — visible as a "frozen" hearth animation.
#[tauri::command]
async fn pty_nl_translate(
    app: tauri::AppHandle,
    ask: String,
    provider: pty::smart::MagiProvider,
) -> Result<pty::smart::TranslateResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<PtyManager>();
        manager
            .nl_translate(ask, provider)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("translate task panicked: {err}"))?
}

// ─── Agent PTY commands (M6.A — agent seat = real terminal) ───────────
//
// Per ARCHITECTURE-INVARIANTS:
//   I-4 reuses pty/smart.rs's portable-pty + alacritty_terminal infra
//   I-5 zero protocol parsing — frontend just renders ANSI
//   I-15 path env vars include KOTA_PROJECT_MEMORY_DIR and KOTA_PROJECT_RULES_DIR
//   I-26 default GIT_AUTHOR_EMAIL = "{agent_id}@kota.local" (project override optional)

#[tauri::command]
async fn pty_agent_spawn(
    app: tauri::AppHandle,
    request: pty::agent::AgentSpawnRequest,
) -> Result<pty::agent::AgentRoute, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<PtyManager>();

        let agent_id = request.agent_id.clone();
        manager.agent_spawn(&app, request).map_err(|err| {
            kota_debug_log(&format!("[agent:{agent_id}] spawn failed: {err}"));
            err.to_string()
        })
    })
    .await
    .map_err(|err| format!("join pty_agent_spawn: {err}"))?
}

#[tauri::command]
async fn pty_agent_write(
    app: tauri::AppHandle,
    agent_id: String,
    input: String,
) -> Result<(), String> {
    // Live keystrokes retain the direct write path. Only a process restart
    // needs the blocking startup worker; do not queue a task per keystroke.
    let Some(input) = app.state::<PtyManager>()
        .agent_try_write_running(&app, &agent_id, input)
        .map_err(|err| err.to_string())? else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<PtyManager>().agent_write(&app, agent_id, input)
            .map_err(|err| err.to_string())
    }).await.map_err(|err| format!("join pty_agent_write: {err}"))?
}

#[tauri::command]
async fn pty_agent_submit_prompt(
    app: tauri::AppHandle,
    agent_id: String,
    input: String,
    soul_input: Option<soul_push::input::Input>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<PtyManager>();
        let soul_input = soul_input.filter(|soul| soul.composer_for(&agent_id, None));
        manager
            .agent_submit_prompt(&app, agent_id, input, soul_input)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join pty_agent_submit_prompt: {err}"))?
}

#[tauri::command]
fn pty_agent_resize(
    manager: State<'_, PtyManager>,
    agent_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    manager
        .agent_resize(agent_id, cols, rows)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_agent_scroll(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    agent_id: String,
    lines: i32,
) -> Result<(), String> {
    manager
        .agent_scroll(&app, agent_id, lines)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_agent_interrupt(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    agent_id: String,
) -> Result<(), String> {
    manager
        .agent_interrupt(&app, agent_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_agent_close(
    app: tauri::AppHandle,
    manager: State<'_, PtyManager>,
    agent_id: String,
) -> Result<(), String> {
    manager
        .agent_close(&app, agent_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn pty_agent_list(manager: State<'_, PtyManager>) -> Vec<pty::agent::AgentSummary> {
    manager.agent_list()
}

#[tauri::command]
fn pty_agent_route(
    manager: State<'_, PtyManager>,
    agent_id: String,
) -> Option<pty::agent::AgentRoute> {
    manager.agent_route(agent_id)
}

#[tauri::command]
fn auth_config_status(manager: State<'_, IntegrationManager>) -> integrations::OAuthConfigStatus {
    manager.auth_config_status()
}

#[tauri::command]
async fn storage_measure_status(
    manager: State<'_, IntegrationManager>,
) -> Result<integrations::StorageMeasurementStatus, String> {
    Ok(manager.storage_measure_status())
}

#[tauri::command]
async fn storage_measure_start(
    manager: State<'_, IntegrationManager>,
) -> Result<integrations::StorageMeasurementStatus, String> {
    Ok(manager.storage_measure_start())
}

#[tauri::command]
fn auth_config_save(
    manager: State<'_, IntegrationManager>,
    config: integrations::OAuthConfig,
) -> Result<integrations::OAuthConfigStatus, String> {
    manager
        .save_auth_config(config)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn google_drive_status(manager: State<'_, IntegrationManager>) -> integrations::GoogleDriveStatus {
    manager.google_drive_status()
}

#[tauri::command]
fn google_drive_disconnect(
    manager: State<'_, IntegrationManager>,
) -> Result<integrations::GoogleDriveStatus, String> {
    manager
        .google_drive_disconnect()
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn google_drive_connect_and_setup(
    app: tauri::AppHandle,
    drive_path: Option<String>,
) -> Result<integrations::GoogleDriveStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        manager
            .google_drive_connect_and_setup(drive_path)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join google_drive_connect_and_setup: {err}"))?
}

#[tauri::command]
async fn github_list_repos(
    app: tauri::AppHandle,
    account_login: Option<String>,
) -> Result<Vec<integrations::GithubRepo>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        manager
            .github_list_repos(account_login.as_deref())
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join github_list_repos: {err}"))?
}

/// Tavern Link: the GitHub accounts Kota uses. Reading also takes over gh's active
/// login on first use after upgrade.
#[tauri::command]
async fn github_accounts_read() -> Result<github_accounts::AccountsView, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let gh = github_accounts::GhCli;
        let store = github_accounts::ensure_store(&github_accounts::kota_home(), &gh).map_err(|err| err.to_string())?;
        Ok(github_accounts::view(&store, &gh))
    })
    .await
    .map_err(|err| format!("join github_accounts_read: {err}"))?
}

/// Starts `gh auth login`; its output and its end arrive as `github-sign-in` events.
#[tauri::command]
async fn github_sign_in_start(app: tauri::AppHandle, id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        use github_accounts::Gh;
        // Reading it fails only when gh cannot be run at all.
        let previous = github_accounts::GhCli.active().map_err(|_| "github_cli_missing".to_owned())?;
        let child = github_sign_in::spawn_gh().map_err(|err| err.to_string())?;
        let events = app.clone();
        app.state::<github_sign_in::Manager>().start(
            id,
            child,
            github_sign_in::LIMIT,
            move |event| drop(events.emit("github-sign-in", event)),
            move || github_accounts::finish_sign_in(&github_accounts::kota_home(), &github_accounts::GhCli, previous.as_deref()),
        );
        Ok(())
    })
    .await
    .map_err(|err| format!("join github_sign_in_start: {err}"))?
}

#[tauri::command]
fn github_sign_in_cancel(id: String, manager: tauri::State<'_, github_sign_in::Manager>) {
    manager.cancel(&id);
}

#[tauri::command]
async fn github_account_set_default(login: String) -> Result<github_accounts::AccountsView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = github_accounts::set_default(&github_accounts::kota_home(), &login).map_err(|err| err.to_string())?;
        Ok(github_accounts::view(&store, &github_accounts::GhCli))
    })
    .await
    .map_err(|err| format!("join github_account_set_default: {err}"))?
}

#[tauri::command]
async fn github_account_remove(login: String) -> Result<github_accounts::AccountsView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = github_accounts::remove(&github_accounts::kota_home(), &login).map_err(|err| err.to_string())?;
        Ok(github_accounts::view(&store, &github_accounts::GhCli))
    })
    .await
    .map_err(|err| format!("join github_account_remove: {err}"))?
}

#[tauri::command]
async fn github_create_repo(
    app: tauri::AppHandle,
    request: integrations::GithubCreateRepoRequest,
) -> Result<integrations::GithubRepo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        manager
            .github_create_repo(request)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join github_create_repo: {err}"))?
}

fn refresh_workspace_agent_bus_watcher(
    app: &tauri::AppHandle,
    workspace: &integrations::WorkspaceProject,
) {
    if let Err(err) = app
        .state::<AgentBusManager>()
        .refresh_dispatch_watcher(app, Path::new(&workspace.local_root))
    {
        eprintln!(
            "Kota Agent Bus dispatch watcher setup failed for {}: {err}",
            workspace.project_id
        );
    }
}

#[tauri::command]
async fn workspace_prepare_github_project(
    app: tauri::AppHandle,
    request: integrations::PrepareGithubProjectRequest,
) -> Result<integrations::WorkspaceProject, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let workspace = manager
            .prepare_github_project(request)
            .map_err(|err| err.to_string())?;
        refresh_workspace_agent_bus_watcher(&app, &workspace);
        regenerate_workspace_adapters_best_effort(&workspace, "workspace prepare");
        Ok(workspace)
    })
    .await
    .map_err(|err| format!("join workspace_prepare_github_project: {err}"))?
}

#[tauri::command]
async fn workspace_create_local_project(
    app: tauri::AppHandle,
    name: String,
) -> Result<integrations::WorkspaceProject, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let workspace = manager
            .create_local_project(&name)
            .map_err(|err| err.to_string())?;
        refresh_workspace_agent_bus_watcher(&app, &workspace);
        regenerate_workspace_adapters_best_effort(&workspace, "local project create");
        Ok(workspace)
    })
    .await
    .map_err(|err| format!("join workspace_create_local_project: {err}"))?
}

fn connection_join_error(error: tauri::Error) -> integrations::ConnectionError {
    integrations::ConnectionError::new("internal", error.to_string())
}

/// Connect dialog (local-project PLAN §3 D/E): repositories of one account, with the
/// previous origin first and preselected.
#[tauri::command]
async fn project_connection_candidates(
    app: tauri::AppHandle,
    project_id: String,
    account_login: String,
) -> Result<integrations::ConnectionCandidates, integrations::ConnectionError> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<IntegrationManager>().project_connection_candidates(&project_id, &account_login)
    })
    .await
    .map_err(connection_join_error)?
}

/// Read-only: can this project connect to that repository, and what would happen.
#[tauri::command]
async fn project_connection_check(
    app: tauri::AppHandle,
    project_id: String,
    account_login: String,
    repo_full_name: String,
) -> Result<integrations::ConnectionCheck, integrations::ConnectionError> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<IntegrationManager>().project_connection_check(&project_id, &account_login, &repo_full_name)
    })
    .await
    .map_err(connection_join_error)?
}

/// Connect, or change account or repository. On failure the project keeps its
/// previous connection; the error names any repository created on the way.
#[tauri::command]
async fn project_connection_apply(
    app: tauri::AppHandle,
    request: integrations::ConnectionRequest,
) -> Result<integrations::ConnectionApplied, integrations::ConnectionError> {
    tauri::async_runtime::spawn_blocking(move || {
        let applied = app.state::<IntegrationManager>().project_connection_apply(request)?;
        refresh_workspace_agent_bus_watcher(&app, &applied.workspace);
        Ok(applied)
    })
    .await
    .map_err(connection_join_error)?
}

#[tauri::command]
async fn project_connection_set_local(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<integrations::WorkspaceProject, integrations::ConnectionError> {
    tauri::async_runtime::spawn_blocking(move || {
        let workspace = app.state::<IntegrationManager>().project_connection_set_local(&project_id)?;
        refresh_workspace_agent_bus_watcher(&app, &workspace);
        Ok(workspace)
    })
    .await
    .map_err(connection_join_error)?
}

/// TopBar and gear: the project's mode and the state of its account.
#[tauri::command]
async fn project_connection_status(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<integrations::ConnectionStatus, integrations::ConnectionError> {
    tauri::async_runtime::spawn_blocking(move || app.state::<IntegrationManager>().project_connection_status(&project_id))
        .await
        .map_err(connection_join_error)?
}

#[tauri::command]
async fn git_availability() -> integrations::GitAvailability {
    tauri::async_runtime::spawn_blocking(integrations::git_availability)
        .await
        .unwrap_or(integrations::GitAvailability { available: false, version: None })
}

#[tauri::command]
fn git_install_command_line_tools() -> Result<(), String> {
    integrations::install_git_command_line_tools().map_err(|err| err.to_string())
}

#[tauri::command]
async fn workspace_status(app: tauri::AppHandle) -> Result<integrations::WorkspaceStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        Ok::<_, String>(manager.workspace_status())
    })
    .await
    .map_err(|err| format!("join workspace_status: {err}"))?
}

#[tauri::command]
async fn bbs_sync_status(
    manager: State<'_, bbs_sync::manager::Manager>,
) -> Result<bbs_sync::public::Status, bbs_sync::public::Error> {
    Ok(manager.status())
}
#[tauri::command]
async fn bbs_sync_diagnostics(
    manager: State<'_, bbs_sync::manager::Manager>,
) -> Result<bbs_sync::public::Diagnostics, bbs_sync::public::Error> {
    Ok(manager.diagnostics())
}
#[tauri::command]
async fn bbs_sync_invitation(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::InvitationRequest,
) -> Result<bbs_sync::control::InvitationResult, bbs_sync::public::Error> {
    manager.invitation(request).await
}
#[tauri::command]
async fn bbs_sync_join(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::JoinRequest,
) -> Result<(), bbs_sync::public::Error> {
    manager.join(request).await
}
#[tauri::command]
async fn bbs_sync_disconnect(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::Command,
) -> Result<(), bbs_sync::public::Error> {
    manager.disconnect(request).await
}
#[tauri::command]
async fn bbs_sync_rename(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::RenameRequest,
) -> Result<(), bbs_sync::public::Error> {
    manager.rename(request).await
}
#[tauri::command]
async fn bbs_sync_remove(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::RemoveRequest,
) -> Result<(), bbs_sync::public::Error> {
    manager.remove(request).await
}
#[tauri::command]
async fn bbs_sync_start(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::Command,
) -> Result<(), bbs_sync::public::Error> {
    manager.start(request).await
}
#[tauri::command]
async fn bbs_sync_cancel(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::Command,
) -> Result<(), bbs_sync::public::Error> {
    manager.cancel(request).await
}
#[tauri::command]
async fn bbs_sync_avatar_read(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::public::AvatarRequest,
) -> Result<String, bbs_sync::public::Error> {
    manager.avatar(request).await
}

#[tauri::command]
async fn bbs_roster_read(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::roster::public::ReadRequest,
) -> Result<bbs_sync::roster::public::Page, bbs_sync::roster::public::Error> {
    manager.roster_page(request)
}
#[tauri::command]
async fn bbs_roster_avatar_read(
    manager: State<'_, bbs_sync::manager::Manager>,
    request: bbs_sync::roster::public::AvatarRequest,
) -> Result<String, bbs_sync::roster::public::Error> {
    manager.roster_avatar(request).await
}

#[tauri::command]
async fn bbs_snapshot(request: bbs::BbsProjectRequest) -> Result<bbs::BbsSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        bbs::snapshot(&request.project_id, request.project_display_name.as_deref())
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bbs_snapshot: {err}"))?
}

#[tauri::command]
async fn bbs_mark_processed(request: bbs::BbsPostStateRequest) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        bbs::mark_processed(&request.project_id, &request.post_id).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bbs_mark_processed: {err}"))?
}

#[tauri::command]
async fn bbs_ignore_post(request: bbs::BbsPostStateRequest) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        bbs::ignore_post(&request.project_id, &request.post_id).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bbs_ignore_post: {err}"))?
}

#[tauri::command]
async fn bbs_delete(request: bbs::BbsDeleteRequest) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        bbs::delete_item(
            &request.thread_id,
            request.post_id.as_deref(),
            request.version_id.as_deref(),
        )
        .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join bbs_delete: {err}"))?
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageDataUrlRequest {
    path: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VioletFileRefRequest {
    project_root: Option<String>,
    path: String,
    /// The agent whose room row holds the reference.
    sender_agent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VioletFileRefResolveResult {
    path: String,
    is_dir: bool,
    version: Option<String>,
}

#[tauri::command]
async fn claude_native_images_for_event(
    request: claude_native_images::ClaudeNativeImagesRequest,
) -> BTreeMap<String, String> {
    let Some(home_dir) = dirs::home_dir() else {
        return BTreeMap::new();
    };
    tauri::async_runtime::spawn_blocking(move || {
        claude_native_images::images_for_event(&home_dir, &request)
    })
    .await
    .unwrap_or_default()
}

/// Read a local image into a data URL for inline previews.
#[tauri::command]
fn file_image_data_url(request: ImageDataUrlRequest) -> Result<String, String> {
    let path = PathBuf::from(&request.path);
    let mime = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => return Err("not an image file".into()),
    };
    let metadata = fs::metadata(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    if metadata.len() > 12 * 1024 * 1024 {
        return Err("image larger than 12 MB".into());
    }
    let bytes = fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    Ok(format!(
        "data:{mime};base64,{}",
        general_purpose::STANDARD.encode(bytes)
    ))
}

#[tauri::command]
fn violet_resolve_file_ref(
    request: VioletFileRefRequest,
) -> Result<Option<VioletFileRefResolveResult>, String> {
    resolve_violet_file_ref(&request)
}

#[tauri::command]
fn violet_open_file_ref(request: VioletFileRefRequest) -> Result<(), String> {
    let resolved = resolve_violet_file_ref(&request)?.ok_or_else(|| "file not found".to_string())?;
    open_system_path(&PathBuf::from(resolved.path), false)
}

#[tauri::command]
fn violet_reveal_file_ref(request: VioletFileRefRequest) -> Result<(), String> {
    let resolved = resolve_violet_file_ref(&request)?.ok_or_else(|| "file not found".to_string())?;
    open_system_path(&PathBuf::from(resolved.path), true)
}

#[tauri::command]
async fn violet_copy_file_path(app: AppHandle, path: String) -> Result<bool, String> {
    file_clipboard::validate_path(&path)?;
    #[cfg(target_os = "macos")]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            let _ = sender.send(file_clipboard::copy_file_path(&path));
        })
        .map_err(|error| format!("schedule clipboard write: {error}"))?;
        receiver
            .await
            .map_err(|error| format!("clipboard write interrupted: {error}"))??;
        Ok(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(false)
    }
}

fn resolve_violet_file_ref(
    request: &VioletFileRefRequest,
) -> Result<Option<VioletFileRefResolveResult>, String> {
    let Some(value) = normalize_violet_file_ref(&request.path) else {
        return Ok(None);
    };

    let mut candidates = Vec::new();
    let mut in_sender_folder = None;
    if let Some(home_relative) = value.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(home_relative));
        }
    } else {
        let path = PathBuf::from(&value);
        if path.is_absolute() {
            candidates.push(path);
        } else if let Some(project_root) = request.project_root.as_deref().map(str::trim).filter(|root| !root.is_empty()) {
            let root = PathBuf::from(project_root);
            candidates.push(root.join(&value));
            candidates.push(root.join("project-files").join(&value));
            candidates.push(root.join("project-memory").join(&value));
            in_sender_folder = request.sender_agent_id.as_deref().filter(|id| shell_switch::safe_agent_id(id))
                .map(|id| root.join(".agent-workspaces").join(id).join(&value));
        }
    }

    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for candidate in candidates {
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        let key = path_string(&canonical);
        if seen.insert(key) {
            found.push(canonical);
        }
    }
    // Agents write paths relative to their own folder. It counts only when the places above have nothing.
    if found.is_empty() {
        found.extend(in_sender_folder.and_then(|path| fs::canonicalize(path).ok()));
    }

    if found.len() != 1 {
        return Ok(None);
    }

    let path = found.remove(0);
    let metadata = fs::metadata(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    Ok(Some(VioletFileRefResolveResult {
        path: path_string(&path),
        is_dir: metadata.is_dir(),
        version: file_preview::metadata_version(&metadata),
    }))
}

fn normalize_violet_file_ref(raw: &str) -> Option<String> {
    let mut value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') || (first == b'`' && last == b'`') {
            value = &value[1..value.len() - 1];
        }
    }
    if let Some(rest) = value.strip_prefix("file://") {
        value = rest;
    }
    Some(strip_violet_line_suffix(value).to_string())
}

fn strip_violet_line_suffix(value: &str) -> &str {
    let Some((head, tail)) = value.rsplit_once(':') else {
        return value;
    };
    if !head.is_empty() && tail.chars().all(|ch| ch.is_ascii_digit()) {
        head
    } else {
        value
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountDreamsStatus {
    exists: bool,
    path: String,
}

/// Whether the account-level dreams journal exists (drives the
/// "See agent dreams about you" button on the Human identity medal).
#[tauri::command]
fn account_dreams_status() -> AccountDreamsStatus {
    let path = kota_home_dir().join("dreams").join("dreams.md");
    AccountDreamsStatus {
        exists: path.is_file(),
        path: path_string(&path),
    }
}

#[tauri::command]
fn account_dreams_open() -> Result<(), String> {
    let path = kota_home_dir().join("dreams").join("dreams.md");
    if !path.is_file() {
        return Err("dreams.md not found".into());
    }
    open_system_path(&path, false)
}

fn laughing_man_project_list(_manager: &IntegrationManager) -> Vec<laughing_man::LmProjectInfo> {
    crate::agent_directory::collect(&kota_home_dir())
        .map(|directory| directory.projects.into_iter().map(|project| laughing_man::LmProjectInfo {
            project_id: project.id,
            project_root: project.root.display().to_string(),
            project_name: project.name,
            agents: project.agents.into_iter().map(|agent| (agent.id, agent.name)).collect(),
        }).collect())
        .unwrap_or_default()
}

fn refresh_laughing_man_project_catalog(manager: &IntegrationManager) {
    laughing_man::refresh_project_catalog(laughing_man_project_list(manager));
}

fn start_laughing_man_if_enabled(app: &AppHandle) {
    if let Err(err) = try_start_laughing_man(app) {
        crate::kota_debug_log(&format!("[laughing-man] start failed: {err}"));
    }
}

fn laughing_man_project_list_fn(app: &AppHandle) -> std::sync::Arc<laughing_man::ProjectListFn> {
    let app_for_list = app.clone();
    std::sync::Arc::new(move || {
        let manager = app_for_list.state::<IntegrationManager>();
        laughing_man_project_list(&manager)
    })
}

fn laughing_man_deliver_fn(app: &AppHandle) -> std::sync::Arc<laughing_man::InboundDeliverFn> {
    let app_for_deliver = app.clone();
    std::sync::Arc::new(
        move |project_root: &str, agent_id: &str, text: &str, event_id: &str, eligibility: &str| {
            let app = &app_for_deliver;
            let manager = app.state::<IntegrationManager>();
            let pty = app.state::<PtyManager>();
            let agent_bus = app.state::<AgentBusManager>();
            let root = PathBuf::from(project_root);
            let launch_request =
                resolve_project_agent_launch(&manager, Some(project_root), agent_id).ok();
            let result = agent_bus
                .send_request(
                    app,
                    &pty,
                    &root,
                    agent_bus::AgentBusSendRequest {
                        project_root: Some(project_root.to_string()),
                        sender_agent_id: Some("laughing-man".into()),
                        sender_name: Some("Laughing Man".into()),
                        target: agent_id.to_string(),
                        intent: Some("telegram".into()),
                        text: text.to_string(),
                        event_id: Some(event_id.to_string()),
                        dedupe_key: Some(event_id.to_string()),
                        terminal_timing: None,
                        soul_eligibility: Some(eligibility.to_string()),
                    },
                    launch_request,
                )
                .map_err(|err| err.to_string())?;
            if result.submitted || result.duplicate {
                Ok(())
            } else {
                Err(result
                    .skipped_reason
                    .unwrap_or_else(|| "agent not responding".into()))
            }
        },
    )
}

fn try_start_laughing_man(app: &AppHandle) -> Result<(), String> {
    // Token present == bridge runs (the separate enabled switch was removed
    // from the UX on 2026-06-11).
    if laughing_man::load_token().is_none() {
        return Ok(());
    }
    let _ = laughing_man::set_enabled(true);
    let manager_state = app.state::<laughing_man::LaughingManManager>();
    manager_state
        .start(
            app.clone(),
            laughing_man_project_list_fn(app),
            laughing_man_deliver_fn(app),
        )
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn lm_status(manager: State<'_, laughing_man::LaughingManManager>) -> laughing_man::LmStatus {
    manager.status()
}

#[tauri::command]
async fn lm_save_token(token: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        laughing_man::configure_token(&token).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join lm_save_token: {err}"))?
}

#[tauri::command]
fn lm_claim_owner() -> Result<(), String> {
    laughing_man::claim_owner()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn lm_start(app: AppHandle) -> Result<(), String> {
    // Surface lock conflicts / spawn failures to the caller instead of
    // pretending to be connected (颦儿 P1).
    try_start_laughing_man(&app)
}

#[tauri::command]
fn lm_revoke(manager: State<'_, laughing_man::LaughingManManager>) -> Result<(), String> {
    manager.stop();
    laughing_man::revoke().map_err(|err| err.to_string())
}

#[tauri::command]
fn lm_set_muted(
    manager: State<'_, laughing_man::LaughingManManager>,
    muted: bool,
) -> Result<laughing_man::LmStatus, String> {
    laughing_man::set_selected_muted(muted).map_err(|err| err.to_string())?;
    Ok(manager.status())
}

#[tauri::command]
fn lm_message_log(limit: Option<usize>) -> Vec<laughing_man::LmLogEntry> {
    laughing_man::read_log(limit.unwrap_or(100).min(500))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LmWorkingAgentsRequest {
    #[serde(default)]
    working_agent_ids: Vec<String>,
}

#[tauri::command]
fn lm_update_working_agents(request: LmWorkingAgentsRequest) {
    laughing_man::update_working_agent_ids(request.working_agent_ids);
}

const LM_STANDBY_DEPLOY_EVENT: &str = "lm-standby-deploy";
const LM_STANDBY_PACKAGE_JSON: &str =
    include_str!("../../../relays/laughing-man-cloudflare/package.json");
const LM_STANDBY_PACKAGE_LOCK_JSON: &str =
    include_str!("../../../relays/laughing-man-cloudflare/package-lock.json");
const LM_STANDBY_WRANGLER_JSONC: &str =
    include_str!("../../../relays/laughing-man-cloudflare/wrangler.jsonc");
const LM_STANDBY_TSCONFIG_JSON: &str =
    include_str!("../../../relays/laughing-man-cloudflare/tsconfig.json");
const LM_STANDBY_README_MD: &str =
    include_str!("../../../relays/laughing-man-cloudflare/README.md");
const LM_STANDBY_INDEX_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/index.ts");
const LM_STANDBY_BBS_GROUP_REDUCER_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_group_reducer.ts");
const LM_STANDBY_BBS_AUTH_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_auth.ts");
const LM_STANDBY_BBS_GROUP_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_group.ts");
const LM_STANDBY_BBS_RELAY_AUTH_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_relay_auth.ts");
const LM_STANDBY_BBS_RELAY_MEMORY_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_relay_memory.ts");
const LM_STANDBY_BBS_RELAY_ENVELOPE_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_relay_envelope.ts");
const LM_STANDBY_BBS_RELAY_METADATA_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_relay_metadata.ts");
const LM_STANDBY_BBS_RELAY_SESSION_TS: &str =
    include_str!("../../../relays/laughing-man-cloudflare/src/bbs_relay_session.ts");
const LM_STANDBY_COMMON_BIN_PATHS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
const LM_STANDBY_NPM_NOT_FOUND: &str = "npm not found in /opt/homebrew/bin or /usr/local/bin";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LmStandbyDeployEvent {
    phase: String,
    level: String,
    line: String,
    worker_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LmStandbyDeployResult {
    worker_url: Option<String>,
    worker_dir: String,
}

fn lm_standby_worker_dir() -> PathBuf {
    kota_home_dir()
        .join("laughing-man")
        .join("relay-worker")
}

fn lm_standby_relay_id_path() -> PathBuf {
    kota_home_dir().join("laughing-man").join("relay-id")
}

fn normalize_lm_standby_relay_id(value: &str) -> Option<String> {
    let id = value.trim().to_ascii_lowercase();
    if id.len() == 12 && id.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Some(id)
    } else {
        None
    }
}

fn load_or_create_lm_standby_relay_id() -> Result<String, String> {
    let path = lm_standby_relay_id_path();
    if let Ok(existing) = fs::read_to_string(&path) {
        if let Some(id) = normalize_lm_standby_relay_id(&existing) {
            return Ok(id);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    fs::write(&path, format!("{id}\n")).map_err(|err| format!("write {}: {err}", path.display()))?;
    Ok(id)
}

fn lm_standby_worker_name(relay_id: &str) -> String {
    format!("kota-lm-{relay_id}")
}

fn render_lm_standby_wrangler_config(relay_id: &str) -> String {
    LM_STANDBY_WRANGLER_JSONC.replace(
        "kota-laughing-man-standby",
        &lm_standby_worker_name(relay_id),
    )
}

fn write_lm_standby_worker_template(worker_dir: &Path, relay_id: &str) -> Result<(), String> {
    fs::create_dir_all(worker_dir.join("src"))
        .map_err(|err| format!("create {}: {err}", worker_dir.join("src").display()))?;
    let wrangler_config = render_lm_standby_wrangler_config(relay_id);
    let files = [
        ("package.json", LM_STANDBY_PACKAGE_JSON),
        ("package-lock.json", LM_STANDBY_PACKAGE_LOCK_JSON),
        ("wrangler.jsonc", wrangler_config.as_str()),
        ("tsconfig.json", LM_STANDBY_TSCONFIG_JSON),
        ("README.md", LM_STANDBY_README_MD),
        ("src/index.ts", LM_STANDBY_INDEX_TS),
        ("src/bbs_group_reducer.ts", LM_STANDBY_BBS_GROUP_REDUCER_TS),
        ("src/bbs_auth.ts", LM_STANDBY_BBS_AUTH_TS),
        ("src/bbs_group.ts", LM_STANDBY_BBS_GROUP_TS),
        ("src/bbs_relay_auth.ts", LM_STANDBY_BBS_RELAY_AUTH_TS),
        ("src/bbs_relay_memory.ts", LM_STANDBY_BBS_RELAY_MEMORY_TS),
        ("src/bbs_relay_envelope.ts", LM_STANDBY_BBS_RELAY_ENVELOPE_TS),
        ("src/bbs_relay_metadata.ts", LM_STANDBY_BBS_RELAY_METADATA_TS),
        ("src/bbs_relay_session.ts", LM_STANDBY_BBS_RELAY_SESSION_TS),
    ];
    for (relative, content) in files {
        let path = worker_dir.join(relative);
        fs::write(&path, content).map_err(|err| format!("write {}: {err}", path.display()))?;
    }
    Ok(())
}

fn emit_lm_standby_deploy_event(
    app: &AppHandle,
    phase: &str,
    level: &str,
    line: impl Into<String>,
    worker_url: Option<String>,
) {
    let line = line.into();
    kota_debug_log(&format!(
        "[laughing-man] standby deploy {phase}/{level}: {line}"
    ));
    let _ = app.emit(
        LM_STANDBY_DEPLOY_EVENT,
        LmStandbyDeployEvent {
            phase: phase.into(),
            level: level.into(),
            line,
            worker_url,
        },
    );
}

fn extract_workers_dev_url(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|part| {
        let trimmed = part.trim_matches(|ch: char| {
            matches!(ch, '"' | '\'' | '`' | ',' | ')' | '(' | '[' | ']' | '<' | '>')
        });
        if trimmed.starts_with("https://") && trimmed.contains(".workers.dev") {
            Some(trimmed.trim_end_matches('.').to_string())
        } else {
            None
        }
    })
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn lm_standby_shell_path() -> String {
    let mut parts = Vec::<String>::new();
    for path in LM_STANDBY_COMMON_BIN_PATHS {
        parts.push(path.to_string());
    }
    if let Some(existing) = std::env::var_os("PATH").and_then(|path| path.into_string().ok()) {
        for path in existing.split(':').filter(|path| !path.is_empty()) {
            if !parts.iter().any(|existing| existing == path) {
                parts.push(path.to_string());
            }
        }
    }
    for path in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        if !parts.iter().any(|existing| existing == path) {
            parts.push(path.to_string());
        }
    }
    parts.join(":")
}

fn spawn_lm_standby_deploy_reader<R: Read + Send + 'static>(
    app: AppHandle,
    phase: String,
    level: &'static str,
    pipe: R,
    output: std::sync::Arc<Mutex<String>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let line = strip_ansi_codes(&line);
            if let Ok(mut text) = output.lock() {
                text.push_str(&line);
                text.push('\n');
            }
            let worker_url = extract_workers_dev_url(&line);
            emit_lm_standby_deploy_event(&app, &phase, level, line, worker_url);
        }
    })
}

fn run_lm_standby_shell(
    app: &AppHandle,
    worker_dir: &Path,
    phase: &str,
    command: &str,
) -> Result<String, String> {
    emit_lm_standby_deploy_event(app, phase, "info", format!("$ {command}"), None);
    let shell_command = format!("cd {} && {command}", shell_quote(&path_string(worker_dir)));
    let mut child = Command::new("/bin/zsh")
        .arg("-lc")
        .arg(shell_command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("FORCE_COLOR")
        .env("NO_COLOR", "1")
        .env("PATH", lm_standby_shell_path())
        .env("WRANGLER_SEND_METRICS", "false")
        .spawn()
        .map_err(|err| format!("spawn {command}: {err}"))?;

    let output = std::sync::Arc::new(Mutex::new(String::new()));
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(spawn_lm_standby_deploy_reader(
            app.clone(),
            phase.to_string(),
            "info",
            stdout,
            output.clone(),
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(spawn_lm_standby_deploy_reader(
            app.clone(),
            phase.to_string(),
            "warn",
            stderr,
            output.clone(),
        ));
    }

    let status = child
        .wait()
        .map_err(|err| format!("wait for {command}: {err}"))?;
    for reader in readers {
        let _ = reader.join();
    }
    let text = output.lock().map(|text| text.clone()).unwrap_or_default();
    if !status.success() {
        return Err(format!("{phase} failed with {status}"));
    }
    Ok(text)
}

fn deploy_lm_standby_worker(app: &AppHandle) -> Result<LmStandbyDeployResult, String> {
    let worker_dir = lm_standby_worker_dir();
    let relay_id = load_or_create_lm_standby_relay_id()?;
    emit_lm_standby_deploy_event(
        app,
        "prepare",
        "info",
        format!("Preparing Worker template in {}", worker_dir.display()),
        None,
    );
    emit_lm_standby_deploy_event(
        app,
        "prepare",
        "info",
        format!("Using Worker {}.", lm_standby_worker_name(&relay_id)),
        None,
    );
    write_lm_standby_worker_template(&worker_dir, &relay_id)?;

    if run_lm_standby_shell(app, &worker_dir, "check", "command -v npm && npm --version").is_err() {
        emit_lm_standby_deploy_event(app, "check", "error", LM_STANDBY_NPM_NOT_FOUND, None);
        return Err(LM_STANDBY_NPM_NOT_FOUND.into());
    }
    run_lm_standby_shell(
        app,
        &worker_dir,
        "install",
        "npm install --no-audit --no-fund",
    )?;

    if run_lm_standby_shell(app, &worker_dir, "auth", "npx wrangler whoami --json").is_err() {
        emit_lm_standby_deploy_event(
            app,
            "auth",
            "info",
            "Cloudflare sign-in required. Wrangler may open your browser.",
            None,
        );
        run_lm_standby_shell(app, &worker_dir, "auth", "npx wrangler login")?;
        run_lm_standby_shell(app, &worker_dir, "auth", "npx wrangler whoami --json")?;
    }

    let deploy_output = run_lm_standby_shell(app, &worker_dir, "deploy", "npx wrangler deploy")?;
    let worker_url = extract_workers_dev_url(&deploy_output);
    if let Some(url) = worker_url.as_ref() {
        emit_lm_standby_deploy_event(
            app,
            "deploy",
            "info",
            format!("Detected Worker URL: {url}"),
            Some(url.clone()),
        );
    } else {
        emit_lm_standby_deploy_event(
            app,
            "deploy",
            "warn",
            "Deployment finished, but Kota could not detect a workers.dev URL in the output.",
            None,
        );
    }
    Ok(LmStandbyDeployResult {
        worker_url,
        worker_dir: path_string(&worker_dir),
    })
}

#[tauri::command]
async fn lm_standby_deploy_worker(app: AppHandle) -> Result<LmStandbyDeployResult, String> {
    let app_for_task = app.clone();
    tauri::async_runtime::spawn_blocking(move || deploy_lm_standby_worker(&app_for_task))
        .await
        .map_err(|err| format!("join lm_standby_deploy_worker: {err}"))?
}

#[tauri::command]
async fn lm_standby_connect(
    app: AppHandle,
    manager: State<'_, laughing_man::LaughingManManager>,
    request: laughing_man::LmStandbyConnectRequest,
) -> Result<laughing_man::LmStatus, String> {
    emit_lm_standby_deploy_event(
        &app,
        "connect",
        "info",
        "Stopping local Telegram polling before webhook connect.",
        None,
    );
    manager.stop();
    emit_lm_standby_deploy_event(
        &app,
        "connect",
        "info",
        "Pairing Worker and Telegram webhook.",
        None,
    );
    let result = match tauri::async_runtime::spawn_blocking(move || {
        laughing_man::connect_standby(request).map_err(|err| err.to_string())
    })
    .await
    {
        Ok(result) => result,
        Err(err) => {
            let message = format!("join lm_standby_connect: {err}");
            emit_lm_standby_deploy_event(&app, "connect", "error", &message, None);
            return Err(message);
        }
    };
    if result.is_ok() {
        app.state::<bbs_sync::manager::Manager>().pairing_changed();
    }
    let start_result = try_start_laughing_man(&app);
    match (result, start_result) {
        (Ok(_), Ok(())) => {
            emit_lm_standby_deploy_event(&app, "connect", "info", "24/7 Standby connected.", None);
            Ok(manager.status())
        }
        (Ok(_), Err(err)) => {
            emit_lm_standby_deploy_event(
                &app,
                "connect",
                "error",
                format!("Standby connected, but restart failed: {err}"),
                None,
            );
            Err(err)
        }
        (Err(err), _) => {
            emit_lm_standby_deploy_event(
                &app,
                "connect",
                "error",
                format!("Standby connect failed: {err}"),
                None,
            );
            Err(err)
        }
    }
}

#[tauri::command]
async fn lm_standby_disconnect(
    app: AppHandle,
    manager: State<'_, laughing_man::LaughingManManager>,
) -> Result<laughing_man::LmStatus, String> {
    manager.stop();
    let result = tauri::async_runtime::spawn_blocking(|| {
        laughing_man::disconnect_standby().map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join lm_standby_disconnect: {err}"))?;
    if result.is_ok() {
        app.state::<bbs_sync::manager::Manager>().pairing_changed();
    }
    let start_result = try_start_laughing_man(&app);
    match (result, start_result) {
        (Ok(_), Ok(())) => Ok(manager.status()),
        (Ok(_), Err(err)) => Err(err),
        (Err(err), _) => Err(err),
    }
}

#[tauri::command]
fn lm_standby_queue(limit: Option<usize>) -> Vec<laughing_man::LmStandbyQueueItem> {
    laughing_man::read_standby_queue(limit.unwrap_or(100).min(200))
}

#[tauri::command]
async fn lm_standby_send_queued(
    app: AppHandle,
    request: laughing_man::LmStandbySendRequest,
) -> Result<laughing_man::LmStandbyQueueItem, String> {
    let deliver = laughing_man_deliver_fn(&app);
    tauri::async_runtime::spawn_blocking(move || {
        laughing_man::send_standby_queued(request, deliver).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join lm_standby_send_queued: {err}"))?
}

#[tauri::command]
async fn lm_standby_delete_queued(
    request: laughing_man::LmStandbyDeleteRequest,
) -> Result<laughing_man::LmStandbyQueueItem, String> {
    tauri::async_runtime::spawn_blocking(move || {
        laughing_man::delete_standby_queued(request).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join lm_standby_delete_queued: {err}"))?
}

#[tauri::command]
async fn lm_send_ember_reminder(
    request: laughing_man::LmEmberReminderRequest,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        laughing_man::send_ember_reminder(request).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join lm_send_ember_reminder: {err}"))?
}

/// Human (account user identity) replies from the BBS panel.
#[tauri::command]
async fn bbs_human_reply(request: bbs::BbsHumanReplyRequest) -> Result<String, bbs::mentions::PublishError> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity =
            load_account_user_identity().unwrap_or_else(|_| default_account_user_identity());
        let author = bbs::human_identity_with_project_display_name(
            &request.project_id,
            request.project_display_name.as_deref(),
            identity.name,
            identity.avatar_id,
        );
        bbs::publish_human_reply(&author, request)
    })
    .await
    .map_err(|_| bbs::mentions::PublishError::Message("BBS reply could not complete.".into()))?
}

/// Human (account user identity) creates a new thread from the BBS panel.
#[tauri::command]
async fn bbs_human_post(request: bbs::BbsHumanPostRequest) -> Result<String, bbs::mentions::PublishError> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity =
            load_account_user_identity().unwrap_or_else(|_| default_account_user_identity());
        let author = bbs::human_identity_with_project_display_name(
            &request.project_id,
            request.project_display_name.as_deref(),
            identity.name,
            identity.avatar_id,
        );
        bbs::publish_human_post(&author, request)
    })
    .await
    .map_err(|_| bbs::mentions::PublishError::Message("BBS post could not complete.".into()))?
}

#[tauri::command]
async fn bbs_validate_attachments(
    attachments: Vec<bbs::BbsAttachmentSource>,
) -> Result<Vec<bbs::BbsAttachmentValidation>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        bbs::validate_attachments(&attachments).map_err(|err| format!("{err:#}"))
    })
    .await
    .map_err(|err| format!("join bbs_validate_attachments: {err}"))?
}

#[tauri::command]
async fn workspace_list_projects(
    app: tauri::AppHandle,
) -> Result<Vec<integrations::WorkspaceProject>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        manager.list_workspaces().map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join workspace_list_projects: {err}"))?
}

fn project_settings_root(manager: &IntegrationManager, project_id: String) -> Result<PathBuf, String> {
    // Resolve a registered workspace, not an arbitrary filesystem path supplied by the UI.
    let project_id = project_id.trim();
    let mut components = Path::new(project_id).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
        || project_id.contains(['/', '\\'])
    {
        return Err("Invalid project id".into());
    }
    manager
        .project_settings_root(project_id)
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn project_settings_read(
    app: AppHandle,
    project_id: String,
) -> Result<project_settings::ProjectSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = project_settings_root(&app.state::<IntegrationManager>(), project_id)?;
        project_settings::read(&root).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("join project_settings_read: {error}"))?
}

#[tauri::command]
async fn project_settings_save_commit_email(
    app: AppHandle,
    project_id: String,
    commit_email: Option<String>,
) -> Result<project_settings::ProjectSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = project_settings_root(&app.state::<IntegrationManager>(), project_id)?;
        project_settings::save_commit_email(&root, commit_email).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("join project_settings_save_commit_email: {error}"))?
}

#[tauri::command]
async fn workspace_list_archived_projects(
    app: tauri::AppHandle,
) -> Result<Vec<integrations::WorkspaceProject>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        manager
            .list_archived_workspaces()
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("join workspace_list_archived_projects: {err}"))?
}

#[tauri::command]
async fn workspace_open_project(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<integrations::WorkspaceProject, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        let workspace = manager
            .open_workspace_project(project_id)
            .map_err(|err| err.to_string())?;
        refresh_workspace_agent_bus_watcher(&app, &workspace);
        regenerate_workspace_adapters_best_effort(&workspace, "workspace open");
        Ok(workspace)
    })
    .await
    .map_err(|err| format!("join workspace_open_project: {err}"))?
}

#[tauri::command]
fn workspace_inspect_project(
    manager: State<'_, IntegrationManager>,
    project_id: String,
) -> Result<integrations::WorkspaceProjectDirtyStatus, String> {
    manager
        .inspect_workspace_project(project_id)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn workspace_archive_project(
    manager: State<'_, IntegrationManager>,
    request: integrations::WorkspaceProjectLifecycleRequest,
) -> Result<integrations::WorkspaceProjectLifecycleResult, String> {
    manager
        .archive_workspace_project(request)
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn workspace_resume_project(
    app: AppHandle,
    project_id: String,
) -> Result<integrations::WorkspaceProject, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();

        let workspace = manager
            .resume_workspace_project(project_id)
            .map_err(|err| err.to_string())?;
        refresh_workspace_agent_bus_watcher(&app, &workspace);
        regenerate_workspace_adapters_best_effort(&workspace, "workspace resume");
        Ok(workspace)
    })
    .await
    .map_err(|err| format!("join workspace_resume_project: {err}"))?
}

#[tauri::command]
async fn workspace_remove_project(
    app: AppHandle,
    request: integrations::WorkspaceProjectLifecycleRequest,
) -> Result<integrations::WorkspaceProjectLifecycleResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<IntegrationManager>()
            .remove_workspace_project(request)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("join workspace_remove_project: {error}"))?
}

#[tauri::command]
fn workspace_resolve_agent_launch(
    manager: State<'_, IntegrationManager>,
    agent_id: String,
    cli: pty::agent::AgentCli,
) -> Result<integrations::AgentLaunchSpec, String> {
    manager
        .resolve_agent_launch(agent_id, cli)
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn workspace_list_tree_path(
    app: tauri::AppHandle,
    request: WorkspaceTreePathRequest,
) -> Result<WorkspaceTreeListing, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        workspace_list_tree_path_blocking(&manager, request)
    })
    .await
    .map_err(|err| format!("join workspace_list_tree_path: {err}"))?
}

#[tauri::command]
async fn workspace_diff_changes(
    app: tauri::AppHandle,
    request: WorkspaceDiffChangesRequest,
) -> Result<Vec<WorkspaceDiffChangeEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        workspace_diff_changes_blocking(&manager, request)
    })
    .await
    .map_err(|err| format!("join workspace_diff_changes: {err}"))?
}

fn workspace_diff_changes_blocking(
    manager: &IntegrationManager,
    request: WorkspaceDiffChangesRequest,
) -> Result<Vec<WorkspaceDiffChangeEntry>, String> {
    let workspace = manager
        .workspace_project(request.project_id)
        .map_err(|err| err.to_string())?;
    let root = PathBuf::from(&workspace.source_dir);
    let index = project_tree_diff_index_cached(&workspace)?;
    Ok(index
        .scoped_files(&request.scope)
        .into_iter()
        .map(|(path, file_change)| WorkspaceDiffChangeEntry {
            absolute_path: root.join(&path).display().to_string(),
            path,
            file_change,
        })
        .collect())
}

#[tauri::command]
async fn workspace_file_diff(
    app: tauri::AppHandle,
    request: WorkspaceFileDiffRequest,
) -> Result<WorkspaceFileDiffResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let manager = app.state::<IntegrationManager>();
        workspace_file_diff_blocking(&manager, request)
    })
    .await
    .map_err(|err| format!("join workspace_file_diff: {err}"))?
}

fn workspace_file_diff_blocking(
    manager: &IntegrationManager,
    request: WorkspaceFileDiffRequest,
) -> Result<WorkspaceFileDiffResult, String> {
    let workspace = manager
        .workspace_project(request.project_id)
        .map_err(|err| err.to_string())?;
    let relative = workspace_tree_relative_path(Some(&request.relative_path))?;
    let relative_path = normalize_tree_path(&relative);
    if relative_path.is_empty() {
        return Err("diff file path cannot be empty".to_string());
    }
    let index = project_tree_diff_index_cached(&workspace)?;
    let Some(file_change) = index.file_change(&relative_path) else {
        return Ok(WorkspaceFileDiffResult {
            path: relative_path,
            segments: Vec::new(),
        });
    };
    let contexts = workspace_diff_actor_contexts(&workspace)?;
    let mut segments = Vec::new();
    for participant in file_change.participants {
        if request
            .actor_id
            .as_ref()
            .is_some_and(|actor_id| actor_id != &participant.actor_id)
        {
            continue;
        }
        let Some(context) = contexts
            .iter()
            .find(|context| context.actor_id == participant.actor_id)
        else {
            continue;
        };
        segments.push(workspace_file_diff_segment(
            context,
            &relative_path,
            &participant,
        )?);
    }
    Ok(WorkspaceFileDiffResult {
        path: relative_path,
        segments,
    })
}

fn workspace_list_tree_path_blocking(
    manager: &IntegrationManager,
    request: WorkspaceTreePathRequest,
) -> Result<WorkspaceTreeListing, String> {
    let workspace = manager
        .workspace_project(request.project_id.clone())
        .map_err(|err| err.to_string())?;
    workspace_list_tree_path_for_workspace(&workspace, request)
}

fn workspace_list_tree_path_for_workspace(
    workspace: &integrations::WorkspaceProject,
    request: WorkspaceTreePathRequest,
) -> Result<WorkspaceTreeListing, String> {
    let root_path = workspace_tree_root_path(workspace, request.root_kind);
    let relative = workspace_tree_relative_path(request.relative_path.as_deref())?;
    let diff_index = if matches!(request.root_kind, WorkspaceTreeRootKind::ProjectFiles) {
        project_tree_diff_index_cached(&workspace).ok()
    } else {
        None
    };
    let target = root_path.join(&relative);
    let metadata = fs::symlink_metadata(&target).ok();
    let target_is_dir = metadata.as_ref().is_some_and(|metadata| metadata.is_dir());
    let virtual_diff_dir = !target_is_dir
        && diff_index
            .as_ref()
            .is_some_and(|index| index.has_descendant(&relative));
    if !target_is_dir && !virtual_diff_dir {
        return Err(format!(
            "tree path is not a directory: {}",
            target.display()
        ));
    }

    let mut entries = Vec::new();
    if target_is_dir {
        for entry in
            fs::read_dir(&target).map_err(|err| format!("read {}: {err}", target.display()))?
        {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let child_relative = if relative.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                relative.join(&name)
            };
            entries.push(workspace_tree_entry(
                &workspace,
                &root_path,
                &child_relative,
                &path,
                diff_index.as_ref(),
            )?);
        }
    }
    if let Some(index) = diff_index.as_ref() {
        let existing_names = entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<BTreeSet<_>>();
        entries.extend(ghost_project_file_entries(
            &workspace,
            &root_path,
            &relative,
            index,
            &existing_names,
        ));
    }
    entries.sort_by(|a, b| {
        let rank = |kind: &str| match kind {
            "folder" => 0,
            "symlink" => 1,
            _ => 2,
        };
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(WorkspaceTreeListing {
        root: WorkspaceTreeRootInfo {
            kind: request.root_kind,
            label: match request.root_kind {
                WorkspaceTreeRootKind::ProjectFiles => "Project Files".to_string(),
                WorkspaceTreeRootKind::ProjectWorkspace => "Project Workspace".to_string(),
            },
            absolute_path: root_path.display().to_string(),
            change_overview: git_change_overview(&root_path),
        },
        entries,
    })
}

#[tauri::command]
fn workspace_reveal_tree_path(
    manager: State<'_, IntegrationManager>,
    request: WorkspaceTreePathRequest,
) -> Result<(), String> {
    let path = workspace_tree_absolute_path(manager, request)?;
    open_system_path(&path, true)
}

#[tauri::command]
fn workspace_open_tree_path(
    manager: State<'_, IntegrationManager>,
    request: WorkspaceTreePathRequest,
) -> Result<(), String> {
    let path = workspace_tree_absolute_path(manager, request)?;
    open_system_path(&path, false)
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("external URL must start with http:// or https://".to_string());
    }
    let status = Command::new("open")
        .arg(url)
        .status()
        .map_err(|err| format!("open {url}: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("open {url} failed with status {status}"))
    }
}

const KOTA_UPDATE_MANIFEST_URL: &str = "https://kota.place/version.json";
const KOTA_UPDATE_HOME_URL: &str = "https://kota.place";
const KOTA_CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppUpdateInfo {
    has_update: bool,
    latest_version: String,
    home_url: String,
    release_notes_url: Option<String>,
    artifact_filename: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AppUpdateManifest {
    version: String,
    release_notes_url: Option<String>,
    artifacts: Option<Vec<AppUpdateArtifact>>,
}

#[derive(Debug, Deserialize)]
struct AppUpdateArtifact {
    platform: Option<String>,
    filename: Option<String>,
}

#[tauri::command]
async fn app_update_check() -> Result<AppUpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(app_update_check_inner)
        .await
        .map_err(|err| format!("update check task failed: {err}"))?
}

fn app_update_check_inner() -> Result<AppUpdateInfo, String> {
    let client = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build();
    let manifest: AppUpdateManifest = client
        .get(KOTA_UPDATE_MANIFEST_URL)
        .set("User-Agent", &format!("Kota/{KOTA_CURRENT_VERSION}"))
        .call()
        .map_err(|err| format!("fetch update manifest: {err}"))?
        .into_json()
        .map_err(|err| format!("parse update manifest: {err}"))?;

    Ok(app_update_info_from_manifest(
        manifest,
        KOTA_CURRENT_VERSION,
    ))
}

fn app_update_info_from_manifest(
    manifest: AppUpdateManifest,
    current_version: &str,
) -> AppUpdateInfo {
    let macos_artifact = app_update_macos_artifact(&manifest);
    let artifact_filename = macos_artifact.and_then(|artifact| artifact.filename.clone());
    let has_update =
        macos_artifact.is_some() && app_update_is_newer(&manifest.version, current_version);

    AppUpdateInfo {
        has_update,
        latest_version: manifest.version,
        home_url: KOTA_UPDATE_HOME_URL.to_string(),
        release_notes_url: manifest.release_notes_url,
        artifact_filename,
    }
}

fn app_update_macos_artifact(manifest: &AppUpdateManifest) -> Option<&AppUpdateArtifact> {
    manifest.artifacts.as_deref()?.iter().find(|artifact| {
        let platform = artifact
            .platform
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        platform == "macos"
            || platform == "darwin"
            || platform == "darwin-universal"
            || platform == "macos-universal"
    })
}

fn app_update_is_newer(remote: &str, current: &str) -> bool {
    match (
        app_update_parse_version(remote),
        app_update_parse_version(current),
    ) {
        (Some(remote), Some(current)) => remote > current,
        _ => false,
    }
}

fn app_update_parse_version(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.trim().strip_prefix('v').unwrap_or(value.trim());
    let core = value.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn workspace_tree_absolute_path(
    manager: State<'_, IntegrationManager>,
    request: WorkspaceTreePathRequest,
) -> Result<PathBuf, String> {
    let workspace = manager
        .workspace_project(request.project_id)
        .map_err(|err| err.to_string())?;
    let root = workspace_tree_root_path(&workspace, request.root_kind);
    let relative = workspace_tree_relative_path(request.relative_path.as_deref())?;
    let path = root.join(relative);
    fs::symlink_metadata(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    Ok(path)
}

fn workspace_tree_root_path(
    workspace: &integrations::WorkspaceProject,
    root_kind: WorkspaceTreeRootKind,
) -> PathBuf {
    match root_kind {
        WorkspaceTreeRootKind::ProjectFiles => PathBuf::from(&workspace.source_dir),
        WorkspaceTreeRootKind::ProjectWorkspace => PathBuf::from(&workspace.local_root),
    }
}

fn workspace_tree_relative_path(relative_path: Option<&str>) -> Result<PathBuf, String> {
    let raw = relative_path.unwrap_or("").trim();
    if raw.is_empty() || raw == "." {
        return Ok(PathBuf::new());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err("tree path must be relative".to_string());
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err("tree path cannot contain `..`".to_string());
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err("tree path must stay under its workspace root".to_string());
            }
        }
    }
    Ok(out)
}

fn workspace_tree_entry(
    workspace: &integrations::WorkspaceProject,
    root: &Path,
    relative: &Path,
    path: &Path,
    diff_index: Option<&ProjectTreeDiffIndex>,
) -> Result<WorkspaceTreeEntry, String> {
    workspace_tree_entry_with_overview(workspace, root, relative, path, diff_index,
        &|path, _metadata| git_change_overview(path))
}

fn workspace_tree_entry_with_overview(
    workspace: &integrations::WorkspaceProject,
    _root: &Path,
    relative: &Path,
    path: &Path,
    diff_index: Option<&ProjectTreeDiffIndex>,
    overview: &impl Fn(&Path, &fs::Metadata) -> Option<WorkspaceTreeChangeOverview>,
) -> Result<WorkspaceTreeEntry, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        "symlink"
    } else if metadata.is_dir() {
        "folder"
    } else {
        "file"
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let symlink_target = if file_type.is_symlink() {
        fs::read_link(path).ok().map(|target| {
            if target.is_absolute() {
                target
            } else {
                path.parent().unwrap_or_else(|| Path::new("")).join(target)
            }
            .display()
            .to_string()
        })
    } else {
        None
    };
    let is_worktree = metadata.is_dir()
        && path.file_name().is_some_and(|name| name == "project-files")
        && path.join(".git").exists();
    let agent_display_name = workspace_tree_agent_display_name(relative, path, &metadata);
    let relative_key = normalize_tree_path(relative);
    let file_change = diff_index.and_then(|index| index.file_change(&relative_key));
    let tree_has_changes = diff_index.is_some_and(|index| index.has_descendant(relative));
    Ok(WorkspaceTreeEntry {
        name,
        path: relative_key,
        absolute_path: path.display().to_string(),
        kind: kind.to_string(),
        is_hidden: relative.components().any(|component| match component {
            std::path::Component::Normal(part) => part.to_string_lossy().starts_with('.'),
            _ => false,
        }),
        size: if metadata.is_file() {
            Some(metadata.len())
        } else {
            None
        },
        modified_at: metadata.modified().ok().map(system_time_to_iso),
        symlink_target,
        is_worktree,
        worktree_source: if is_worktree {
            Some(workspace.source_dir.clone())
        } else {
            None
        },
        agent_display_name,
        // Search memoizes this existing display metadata once per repository;
        // ordinary browsing keeps its original overview policy.
        change_overview: overview(path, &metadata),
        tree_has_changes,
        is_ghost: false,
        file_change,
    })
}

#[derive(Clone, Debug, Default)]
struct ProjectTreeDiffIndex {
    files: BTreeMap<String, WorkspaceTreeFileChange>,
}

impl ProjectTreeDiffIndex {
    fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn file_change(&self, path: &str) -> Option<WorkspaceTreeFileChange> {
        self.files.get(path).cloned()
    }

    fn scoped_files(&self, scope: &WorkspaceDiffScope) -> Vec<(String, WorkspaceTreeFileChange)> {
        let mut out = Vec::new();
        for (path, change) in &self.files {
            let include = match scope {
                WorkspaceDiffScope::All => true,
                WorkspaceDiffScope::Folder { prefix } => {
                    let prefix = normalize_git_tree_path(prefix);
                    prefix.is_empty() || path == &prefix || path.starts_with(&format!("{prefix}/"))
                }
                WorkspaceDiffScope::File { path: target } => {
                    path == &normalize_git_tree_path(target)
                }
            };
            if include {
                out.push((path.clone(), change.clone()));
            }
        }
        out
    }

    fn has_descendant(&self, relative: &Path) -> bool {
        let relative = normalize_tree_path(relative);
        if relative.is_empty() {
            return !self.is_empty();
        }
        let prefix = format!("{relative}/");
        // Search decorates an entire catalogue, not just one visible directory.
        // A prefix range avoids a full changed-file scan for each entry.
        self.files.contains_key(&relative)
            || self.files.range(prefix.clone()..).next()
                .is_some_and(|(path, _)| path.starts_with(&prefix))
    }
}

fn ghost_project_file_entries(
    workspace: &integrations::WorkspaceProject,
    root: &Path,
    relative: &Path,
    index: &ProjectTreeDiffIndex,
    existing_names: &BTreeSet<String>,
) -> Vec<WorkspaceTreeEntry> {
    let relative_key = normalize_tree_path(relative);
    let mut ghosts = BTreeMap::<String, bool>::new();
    for path in index.files.keys() {
        let Some(remainder) = relative_child_remainder(path, &relative_key) else {
            continue;
        };
        let Some((name, nested)) = first_path_segment(remainder) else {
            continue;
        };
        if existing_names.contains(name) {
            continue;
        }
        let child_path = join_tree_path(&relative_key, name);
        ghosts
            .entry(child_path)
            .and_modify(|is_folder| *is_folder = *is_folder || nested)
            .or_insert(nested);
    }

    ghosts
        .into_iter()
        .map(|(path, folder)| ghost_project_file_entry(workspace, root, index, path, folder))
        .collect()
}

fn ghost_project_file_entry(
    workspace: &integrations::WorkspaceProject,
    root: &Path,
    index: &ProjectTreeDiffIndex,
    child_path: String,
    is_folder: bool,
) -> WorkspaceTreeEntry {
    let name = child_path.rsplit('/').next().unwrap_or(&child_path).to_string();
    let path = root.join(&child_path);
    WorkspaceTreeEntry {
        name,
        path: child_path.clone(),
        absolute_path: path.display().to_string(),
        kind: if is_folder { "folder" } else { "file" }.to_string(),
        is_hidden: Path::new(&child_path).components().any(|component| match component {
            std::path::Component::Normal(part) => part.to_string_lossy().starts_with('.'),
            _ => false,
        }),
        size: None,
        modified_at: None,
        symlink_target: None,
        is_worktree: false,
        worktree_source: Some(workspace.source_dir.clone()),
        agent_display_name: None,
        change_overview: None,
        tree_has_changes: true,
        is_ghost: true,
        file_change: if is_folder { None } else { index.file_change(&child_path) },
    }
}

#[derive(Clone, Debug)]
struct WorkspaceDiffActorContext {
    actor_id: String,
    display_name: String,
    aka: String,
    kind: String,
    provider: Option<String>,
    avatar_id: Option<String>,
    worktree: PathBuf,
    base: String,
}

fn workspace_diff_actor_contexts(
    workspace: &integrations::WorkspaceProject,
) -> Result<Vec<WorkspaceDiffActorContext>, String> {
    let source = PathBuf::from(&workspace.source_dir);
    let source_head = git_head(&source)?;
    let mut contexts = vec![WorkspaceDiffActorContext {
        actor_id: "human".to_string(),
        display_name: "Human".to_string(),
        aka: "Human".to_string(),
        kind: "human".to_string(),
        provider: None,
        avatar_id: None,
        worktree: source,
        base: "HEAD".to_string(),
    }];
    for agent in workspace
        .agents
        .iter()
        .filter(|agent| integrations::agent_launch_spec_is_active(agent))
    {
        let worktree = PathBuf::from(&agent.worktree_root);
        if !worktree.exists() {
            continue;
        }
        let identity = agent_diff_identity_for_spec(agent);
        contexts.push(WorkspaceDiffActorContext {
            actor_id: agent.agent_id.clone(),
            display_name: identity.display_name,
            aka: identity.aka,
            kind: "agent".to_string(),
            provider: identity.provider,
            avatar_id: identity.avatar_id,
            worktree,
            base: source_head.clone(),
        });
    }
    Ok(contexts)
}

const WORKSPACE_DIFF_MAX_LINES: usize = 650;
const WORKSPACE_DIFF_MAX_UNTRACKED_BYTES: usize = 220_000;

fn workspace_file_diff_segment(
    context: &WorkspaceDiffActorContext,
    relative_path: &str,
    participant: &WorkspaceTreeChangeParticipant,
) -> Result<WorkspaceFileDiffSegment, String> {
    if participant.status == "untracked" {
        return workspace_untracked_file_diff_segment(context, relative_path, participant);
    }
    let diff = git_output_string_owned(
        &context.worktree,
        &[
            "diff".to_string(),
            "--no-renames".to_string(),
            "--unified=80".to_string(),
            context.base.clone(),
            "--".to_string(),
            relative_path.to_string(),
        ],
    )?;
    let binary = diff.lines().any(|line| line.starts_with("Binary files "));
    let (hunks, truncated) = parse_unified_diff_hunks(&diff, WORKSPACE_DIFF_MAX_LINES);
    Ok(WorkspaceFileDiffSegment {
        actor_id: context.actor_id.clone(),
        display_name: context.display_name.clone(),
        aka: context.aka.clone(),
        kind: context.kind.clone(),
        provider: context.provider.clone(),
        avatar_id: context.avatar_id.clone(),
        status: participant.status.clone(),
        added_lines: participant.added_lines,
        deleted_lines: participant.deleted_lines,
        binary,
        truncated,
        hunks,
    })
}

fn workspace_untracked_file_diff_segment(
    context: &WorkspaceDiffActorContext,
    relative_path: &str,
    participant: &WorkspaceTreeChangeParticipant,
) -> Result<WorkspaceFileDiffSegment, String> {
    let path = context.worktree.join(relative_path);
    let bytes = fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let binary = bytes.iter().any(|byte| *byte == 0);
    if binary {
        return Ok(WorkspaceFileDiffSegment {
            actor_id: context.actor_id.clone(),
            display_name: context.display_name.clone(),
            aka: context.aka.clone(),
            kind: context.kind.clone(),
            provider: context.provider.clone(),
            avatar_id: context.avatar_id.clone(),
            status: participant.status.clone(),
            added_lines: None,
            deleted_lines: None,
            binary: true,
            truncated: false,
            hunks: Vec::new(),
        });
    }
    let truncated_bytes = bytes.len() > WORKSPACE_DIFF_MAX_UNTRACKED_BYTES;
    let slice = if truncated_bytes {
        &bytes[..WORKSPACE_DIFF_MAX_UNTRACKED_BYTES]
    } else {
        &bytes
    };
    let text = String::from_utf8_lossy(slice);
    let mut lines = Vec::new();
    let mut omitted = 0usize;
    for (index, line) in text.lines().enumerate() {
        if index >= WORKSPACE_DIFF_MAX_LINES {
            omitted += 1;
            continue;
        }
        lines.push(WorkspaceFileDiffLine {
            kind: "add".to_string(),
            text: line.to_string(),
            old_line: None,
            new_line: Some(index + 1),
        });
    }
    if truncated_bytes {
        omitted += 1;
    }
    let added = lines.len();
    Ok(WorkspaceFileDiffSegment {
        actor_id: context.actor_id.clone(),
        display_name: context.display_name.clone(),
        aka: context.aka.clone(),
        kind: context.kind.clone(),
        provider: context.provider.clone(),
        avatar_id: context.avatar_id.clone(),
        status: participant.status.clone(),
        added_lines: Some(added),
        deleted_lines: Some(0),
        binary: false,
        truncated: truncated_bytes || omitted > 0,
        hunks: vec![WorkspaceFileDiffHunk {
            header: "@@ untracked file @@".to_string(),
            lines,
            omitted_lines: omitted,
        }],
    })
}

fn parse_unified_diff_hunks(diff: &str, max_lines: usize) -> (Vec<WorkspaceFileDiffHunk>, bool) {
    let mut hunks = Vec::<WorkspaceFileDiffHunk>::new();
    let mut current: Option<WorkspaceFileDiffHunk> = None;
    let mut old_cursor = None::<usize>;
    let mut new_cursor = None::<usize>;
    let mut consumed = 0usize;
    let mut truncated = false;

    for raw_line in diff.lines() {
        if raw_line.starts_with("@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            current = Some(WorkspaceFileDiffHunk {
                header: raw_line.to_string(),
                lines: Vec::new(),
                omitted_lines: 0,
            });
            let (old_start, new_start) = parse_unified_hunk_starts(raw_line)
                .unwrap_or((None, None));
            old_cursor = old_start;
            new_cursor = new_start;
            continue;
        }
        let Some(hunk) = current.as_mut() else {
            continue;
        };
        let (kind, text) = if raw_line.starts_with('+') && !raw_line.starts_with("+++") {
            ("add", raw_line.strip_prefix('+').unwrap_or(raw_line))
        } else if raw_line.starts_with('-') && !raw_line.starts_with("---") {
            ("del", raw_line.strip_prefix('-').unwrap_or(raw_line))
        } else if raw_line.starts_with(' ') {
            ("ctx", raw_line.strip_prefix(' ').unwrap_or(raw_line))
        } else if raw_line.starts_with("\\ No newline") {
            ("meta", raw_line)
        } else {
            continue;
        };
        let old_line = match kind {
            "del" | "ctx" => old_cursor,
            _ => None,
        };
        let new_line = match kind {
            "add" | "ctx" => new_cursor,
            _ => None,
        };
        match kind {
            "add" => {
                new_cursor = new_cursor.map(|line| line + 1);
            }
            "del" => {
                old_cursor = old_cursor.map(|line| line + 1);
            }
            "ctx" => {
                old_cursor = old_cursor.map(|line| line + 1);
                new_cursor = new_cursor.map(|line| line + 1);
            }
            _ => {}
        }
        if consumed >= max_lines {
            hunk.omitted_lines += 1;
            truncated = true;
            continue;
        }
        consumed += 1;
        hunk.lines.push(WorkspaceFileDiffLine {
            kind: kind.to_string(),
            text: text.to_string(),
            old_line,
            new_line,
        });
    }
    if let Some(hunk) = current {
        hunks.push(hunk);
    }
    (hunks, truncated)
}

fn parse_unified_hunk_starts(header: &str) -> Option<(Option<usize>, Option<usize>)> {
    let mut parts = header.split_whitespace();
    if parts.next()? != "@@" {
        return None;
    }
    let old_start = parse_unified_hunk_start(parts.next()?, '-');
    let new_start = parse_unified_hunk_start(parts.next()?, '+');
    Some((old_start, new_start))
}

fn parse_unified_hunk_start(token: &str, prefix: char) -> Option<usize> {
    let token = token.strip_prefix(prefix)?;
    let start = token.split(',').next().unwrap_or(token);
    start.parse::<usize>().ok()
}

#[derive(Clone, Debug)]
struct CachedProjectTreeDiffIndex {
    signature: String,
    index: ProjectTreeDiffIndex,
}

static PROJECT_TREE_DIFF_CACHE: OnceLock<Mutex<BTreeMap<String, CachedProjectTreeDiffIndex>>> =
    OnceLock::new();

fn project_tree_diff_index_cached(
    workspace: &integrations::WorkspaceProject,
) -> Result<ProjectTreeDiffIndex, String> {
    let signature = project_tree_diff_signature(workspace)?;
    let cache = PROJECT_TREE_DIFF_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let cache_key = workspace.project_id.clone();
    if let Ok(cache) = cache.lock() {
        if let Some(cached) = cache.get(&cache_key) {
            if cached.signature == signature {
                return Ok(cached.index.clone());
            }
        }
    }
    let index = project_tree_diff_index(workspace)?;
    if let Ok(mut cache) = cache.lock() {
        cache.insert(
            cache_key,
            CachedProjectTreeDiffIndex {
                signature,
                index: index.clone(),
            },
        );
    }
    Ok(index)
}

fn project_tree_diff_signature(
    workspace: &integrations::WorkspaceProject,
) -> Result<String, String> {
    let mut parts = Vec::new();
    let source = PathBuf::from(&workspace.source_dir);
    parts.push(worktree_diff_signature_part("human", &source)?);
    for agent in workspace
        .agents
        .iter()
        .filter(|agent| integrations::agent_launch_spec_is_active(agent))
    {
        let worktree = PathBuf::from(&agent.worktree_root);
        if worktree.exists() {
            parts.push(worktree_diff_signature_part(&agent.agent_id, &worktree)?);
        }
    }
    Ok(parts.join("\n"))
}

fn worktree_diff_signature_part(label: &str, worktree: &Path) -> Result<String, String> {
    let head = git_head(worktree).unwrap_or_else(|_| "no-head".to_string());
    let status = git_output_string(worktree, &["status", "--porcelain=v1", "-z"])
        .unwrap_or_else(|err| format!("status-error:{err}"));
    let mut hasher = Sha256::new();
    hasher.update(status.as_bytes());
    Ok(format!(
        "{label}:{}:{}:{}",
        worktree.display(),
        head,
        format!("{:x}", hasher.finalize())
    ))
}

fn project_tree_diff_index(
    workspace: &integrations::WorkspaceProject,
) -> Result<ProjectTreeDiffIndex, String> {
    let source = PathBuf::from(&workspace.source_dir);
    git_head(&source)?;
    let mut participants = BTreeMap::<String, Vec<WorkspaceTreeChangeParticipant>>::new();

    append_worktree_diff_participants(
        &mut participants,
        &source,
        "HEAD",
        WorkspaceTreeChangeParticipant {
            actor_id: "human".to_string(),
            display_name: "Human".to_string(),
            aka: "Human".to_string(),
            kind: "human".to_string(),
            provider: None,
            avatar_id: None,
            status: String::new(),
            added_lines: None,
            deleted_lines: None,
        },
    );

    let source_head = git_head(&source)?;
    for agent in workspace
        .agents
        .iter()
        .filter(|agent| integrations::agent_launch_spec_is_active(agent))
    {
        let worktree = PathBuf::from(&agent.worktree_root);
        if !worktree.exists() {
            continue;
        }
        let identity = agent_diff_identity_for_spec(agent);
        append_worktree_diff_participants(
            &mut participants,
            &worktree,
            &source_head,
            WorkspaceTreeChangeParticipant {
                actor_id: agent.agent_id.clone(),
                display_name: identity.display_name,
                aka: identity.aka,
                kind: "agent".to_string(),
                provider: identity.provider,
                avatar_id: identity.avatar_id,
                status: String::new(),
                added_lines: None,
                deleted_lines: None,
            },
        );
    }

    Ok(ProjectTreeDiffIndex {
        files: participants
            .into_iter()
            .map(|(path, participants)| (path, workspace_tree_file_change(participants)))
            .collect(),
    })
}

fn append_worktree_diff_participants(
    out: &mut BTreeMap<String, Vec<WorkspaceTreeChangeParticipant>>,
    worktree: &Path,
    base: &str,
    actor: WorkspaceTreeChangeParticipant,
) {
    let Ok(changes) = worktree_changed_files(worktree, base) else {
        return;
    };
    for (path, change) in changes {
        let mut participant = actor.clone();
        participant.status = change.status;
        participant.added_lines = change.added_lines;
        participant.deleted_lines = change.deleted_lines;
        out.entry(path).or_default().push(participant);
    }
}

fn workspace_tree_file_change(
    participants: Vec<WorkspaceTreeChangeParticipant>,
) -> WorkspaceTreeFileChange {
    let status = if participants
        .iter()
        .all(|participant| participant.status == "added")
    {
        "added"
    } else if participants
        .iter()
        .all(|participant| participant.status == "deleted")
    {
        "deleted"
    } else if participants
        .iter()
        .all(|participant| participant.status == "untracked")
    {
        "untracked"
    } else {
        "modified"
    };
    let (added_lines, deleted_lines) = sum_participant_line_stats(&participants);
    WorkspaceTreeFileChange {
        status: status.to_string(),
        added_lines,
        deleted_lines,
        participants,
    }
}

fn sum_participant_line_stats(
    participants: &[WorkspaceTreeChangeParticipant],
) -> (Option<usize>, Option<usize>) {
    let mut saw = false;
    let mut added = 0usize;
    let mut deleted = 0usize;
    for participant in participants {
        if let Some(value) = participant.added_lines {
            saw = true;
            added += value;
        }
        if let Some(value) = participant.deleted_lines {
            saw = true;
            deleted += value;
        }
    }
    if saw {
        (Some(added), Some(deleted))
    } else {
        (None, None)
    }
}

#[derive(Clone, Debug)]
struct WorktreeChangedFile {
    status: String,
    added_lines: Option<usize>,
    deleted_lines: Option<usize>,
}

fn worktree_changed_files(
    worktree: &Path,
    base: &str,
) -> Result<BTreeMap<String, WorktreeChangedFile>, String> {
    worktree_changed_files_with_reader(worktree, base, git_output_string)
}

fn worktree_changed_files_with_reader(
    worktree: &Path,
    base: &str,
    read: impl Fn(&Path, &[&str]) -> Result<String, String>,
) -> Result<BTreeMap<String, WorktreeChangedFile>, String> {
    let mut changes = BTreeMap::new();
    let diff = read(
        worktree,
        &["diff", "--name-status", "-z", "--no-renames", base, "--"],
    )?;
    let mut parts = diff
        .split('\0')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    while let Some(status) = parts.next() {
        let Some(path) = parts.next() else {
            break;
        };
        let path = normalize_git_tree_path(path);
        if path.is_empty() {
            continue;
        }
        changes.insert(
            path,
            WorktreeChangedFile {
                status: change_status_from_git_status(status).to_string(),
                added_lines: None,
                deleted_lines: None,
            },
        );
    }

    let numstat = read(
        worktree,
        &["diff", "--numstat", "-z", "--no-renames", base, "--"],
    )?;
    for record in numstat.split('\0').filter(|record| !record.is_empty()) {
        let mut fields = record.splitn(3, '\t');
        let Some(added_raw) = fields.next() else {
            continue;
        };
        let Some(deleted_raw) = fields.next() else {
            continue;
        };
        let Some(path_raw) = fields.next() else {
            continue;
        };
        let path = normalize_git_tree_path(path_raw);
        if let Some(change) = changes.get_mut(&path) {
            change.added_lines = parse_numstat_count(added_raw);
            change.deleted_lines = parse_numstat_count(deleted_raw);
        }
    }

    let untracked = read(
        worktree,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    for path in untracked
        .split('\0')
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        changes.insert(
            normalize_git_tree_path(path),
            WorktreeChangedFile {
                status: "untracked".to_string(),
                added_lines: None,
                deleted_lines: None,
            },
        );
    }
    Ok(changes)
}

fn parse_numstat_count(value: &str) -> Option<usize> {
    if value == "-" {
        None
    } else {
        value.parse::<usize>().ok()
    }
}

fn change_status_from_git_status(status: &str) -> &'static str {
    match status.chars().next().unwrap_or('M') {
        'A' => "added",
        'D' => "deleted",
        _ => "modified",
    }
}

fn git_head(path: &Path) -> Result<String, String> {
    git_output_string(path, &["rev-parse", "--verify", "HEAD"])
        .map(|value| value.trim().to_string())
}

fn ensure_source_git_head(path: &Path) -> Result<String, String> {
    match git_head(path) {
        Ok(head) => Ok(head),
        Err(head_err) => {
            let inside = git_output_string(path, &["rev-parse", "--is-inside-work-tree"])
                .map(|value| value.trim() == "true")
                .unwrap_or(false);
            if !inside {
                return Err(head_err);
            }
            run_git_plain(
                path,
                &[
                    "-c",
                    "commit.gpgSign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "Initialize Kota project",
                ],
            )
            .map_err(|err| {
                format!(
                    "source repository has no commits; failed to create initial commit in {}: {err}",
                    path.display()
                )
            })?;
            git_head(path)
        }
    }
}

fn git_output_string(path: &Path, args: &[&str]) -> Result<String, String> {
    #[cfg(test)]
    workspace_name_search::record_git_read(path);
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| format!("git -C {} {}: {err}", path.display(), args.join(" ")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "git -C {} {} failed: {stderr}",
            path.display(),
            args.join(" ")
        ))
    }
}

fn git_output_string_owned(path: &Path, args: &[String]) -> Result<String, String> {
    #[cfg(test)]
    workspace_name_search::record_git_read(path);
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| format!("git -C {} {}: {err}", path.display(), args.join(" ")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "git -C {} {} failed: {stderr}",
            path.display(),
            args.join(" ")
        ))
    }
}

#[derive(Clone, Debug)]
struct AgentDiffIdentity {
    display_name: String,
    aka: String,
    provider: Option<String>,
    avatar_id: Option<String>,
}

fn agent_diff_identity_for_spec(agent: &integrations::AgentLaunchSpec) -> AgentDiffIdentity {
    let yaml = read_yaml_mapping(&PathBuf::from(&agent.cwd).join("agent.yaml")).ok();
    let display_name = yaml
        .as_ref()
        .and_then(|yaml| {
            yaml_string(yaml, "display-name").or_else(|| yaml_string(yaml, "displayName"))
        })
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| compact_agent_id(&agent.agent_id));
    let aka = yaml
        .as_ref()
        .and_then(|yaml| yaml_string(yaml, "aka").or_else(|| yaml_string(yaml, "AKA")))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| agent_aka_from_display_name(&display_name));
    let provider = yaml
        .as_ref()
        .and_then(|yaml| yaml_string(yaml, "provider").or_else(|| yaml_string(yaml, "shell")))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| Some(agent.cli.name().to_string()));
    let avatar_id = yaml
        .as_ref()
        .and_then(|yaml| yaml_string(yaml, "avatar-id").or_else(|| yaml_string(yaml, "avatarId")))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    AgentDiffIdentity {
        display_name,
        aka,
        provider,
        avatar_id,
    }
}

fn compact_agent_id(agent_id: &str) -> String {
    agent_id
        .strip_prefix("agent-")
        .unwrap_or(agent_id)
        .chars()
        .take(8)
        .collect::<String>()
}

fn normalize_tree_path(path: &Path) -> String {
    normalize_git_tree_path(&path.to_string_lossy())
}

fn normalize_git_tree_path(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_string()
}

fn relative_child_remainder<'a>(path: &'a str, relative: &str) -> Option<&'a str> {
    if relative.is_empty() {
        return Some(path);
    }
    let prefix = format!("{relative}/");
    path.strip_prefix(&prefix)
}

fn first_path_segment(path: &str) -> Option<(&str, bool)> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if let Some(index) = trimmed.find('/') {
        Some((&trimmed[..index], true))
    } else {
        Some((trimmed, false))
    }
}

fn join_tree_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}/{child}")
    }
}

fn workspace_tree_agent_display_name(
    relative: &Path,
    path: &Path,
    metadata: &fs::Metadata,
) -> Option<String> {
    if !metadata.is_dir() {
        return None;
    }
    let mut components = relative.components();
    let first = components.next()?;
    let agent_id = components.next()?;
    if components.next().is_some() {
        return None;
    }
    if first.as_os_str() != ".agent-workspaces" {
        return None;
    }
    let agent_id = agent_id.as_os_str().to_string_lossy();
    if agent_id.trim().is_empty() {
        return None;
    }
    let agent_yaml = read_yaml_mapping(&path.join("agent.yaml")).ok()?;
    yaml_string(&agent_yaml, "display-name")
        .or_else(|| yaml_string(&agent_yaml, "displayName"))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

fn system_time_to_iso(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()
}

fn git_change_overview(path: &Path) -> Option<WorkspaceTreeChangeOverview> {
    if !path.join(".git").exists() {
        return None;
    }
    #[cfg(test)]
    workspace_name_search::record_git_read(path);
    let output = Command::new("git")
        .current_dir(path)
        .args(["status", "--porcelain=v1", "-z"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    tree_change_overview_from_status(&output.stdout)
}

fn tree_change_overview_from_status(bytes: &[u8]) -> Option<WorkspaceTreeChangeOverview> {
    let mut overview = WorkspaceTreeChangeOverview {
        added: 0,
        modified: 0,
        deleted: 0,
        untracked: 0,
    };
    for record in bytes.split(|byte| *byte == 0) {
        if record.len() < 3 {
            continue;
        }
        let x = record[0] as char;
        let y = record[1] as char;
        if x == '?' && y == '?' {
            overview.untracked += 1;
            continue;
        }
        if x == 'A' || y == 'A' {
            overview.added += 1;
        }
        if x == 'D' || y == 'D' {
            overview.deleted += 1;
        }
        if matches!(x, 'M' | 'R' | 'C') || matches!(y, 'M' | 'R' | 'C') {
            overview.modified += 1;
        }
    }
    if overview.added == 0
        && overview.modified == 0
        && overview.deleted == 0
        && overview.untracked == 0
    {
        None
    } else {
        Some(overview)
    }
}

fn open_system_path(path: &Path, reveal: bool) -> Result<(), String> {
    let mut cmd = Command::new("open");
    if reveal {
        cmd.arg("-R");
    }
    let status = cmd
        .arg(path)
        .status()
        .map_err(|err| format!("open {}: {err}", path.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "open {} failed with status {status}",
            path.display()
        ))
    }
}

/// Resolve a CLI program name (e.g. "claude", "codex") to its absolute
/// path on Kota's augmented PATH. Used by the frontend `#ask` handoff
/// so spawning `claude --dangerously-skip-permissions` doesn't depend
/// on whatever the user's interactive `~/.zshrc` left in `$PATH` after
/// conda / nvm / pyenv hooks rewrote it. Falls back to the program
/// name unchanged if no executable is found anywhere on the augmented
/// PATH (matches `resolve_on_augmented_path`'s legacy behaviour).
#[tauri::command]
fn pty_resolve_cli(name: String) -> String {
    pty::path_env::resolve_on_augmented_path(&name, dirs::home_dir().as_deref())
}

#[tauri::command]
fn dev_resolve_project_root(
    candidate: Option<String>,
    agent_id: String,
    cli: pty::agent::AgentCli,
) -> Result<String, String> {
    resolve_dev_project_root(candidate.as_deref(), &agent_id, cli)
        .map(|path| path.display().to_string())
}

fn resolve_dev_project_root(
    candidate: Option<&str>,
    agent_id: &str,
    cli: pty::agent::AgentCli,
) -> Result<std::path::PathBuf, String> {
    let mut roots = Vec::new();
    if let Some(candidate) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
        push_root_candidates(&mut roots, std::path::PathBuf::from(candidate));
    }
    if let Ok(project_root) = std::env::var("KOTA_PROJECT_ROOT") {
        push_root_candidates(&mut roots, std::path::PathBuf::from(project_root));
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_root_candidates(&mut roots, cwd);
    }
    push_root_candidates(
        &mut roots,
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    );

    for root in roots {
        if is_valid_dev_project_root(&root, agent_id, cli) {
            return Ok(root.canonicalize().unwrap_or(root));
        }
        if is_materializable_dev_project_root(&root) {
            ensure_dev_agent_workspace(&root, agent_id, cli)?;
            return Ok(root.canonicalize().unwrap_or(root));
        }
    }

    Err(format!(
        "no valid dev project root found for {agent_id}; set localStorage['kota-v2.dev.project-root'] to the repo root"
    ))
}

fn push_root_candidates(roots: &mut Vec<std::path::PathBuf>, seed: std::path::PathBuf) {
    for path in seed.ancestors() {
        let candidate = path.to_path_buf();
        if !roots.iter().any(|existing| existing == &candidate) {
            roots.push(candidate);
        }
    }
}

fn is_materializable_dev_project_root(root: &std::path::Path) -> bool {
    root.is_dir() && root.join(".git").exists()
}

fn is_valid_dev_project_root(
    root: &std::path::Path,
    agent_id: &str,
    cli: pty::agent::AgentCli,
) -> bool {
    let cwd = root.join(".agent-workspaces").join(agent_id);
    cwd.is_dir()
        && cwd.join("agent.yaml").is_file()
        && cwd.join(adapter_file_for_cli(cli)).is_file()
}

fn adapter_file_for_cli(cli: pty::agent::AgentCli) -> &'static str {
    match cli {
        pty::agent::AgentCli::KotaLocal => "AGENTS.md",
        pty::agent::AgentCli::Claude => "CLAUDE.md",
        pty::agent::AgentCli::Codex
        | pty::agent::AgentCli::Antigravity
        | pty::agent::AgentCli::Opencode
        | pty::agent::AgentCli::Pi
        | pty::agent::AgentCli::Kimi => "AGENTS.md",
    }
}

fn ensure_dev_agent_workspace(
    root: &std::path::Path,
    agent_id: &str,
    cli: pty::agent::AgentCli,
) -> Result<(), String> {
    let cwd = root.join(".agent-workspaces").join(agent_id);
    std::fs::create_dir_all(&cwd).map_err(|err| format!("create {}: {err}", cwd.display()))?;

    let adapter = cwd.join(adapter_file_for_cli(cli));
    if !adapter.exists() {
        std::fs::write(
            &adapter,
            format!(
                "# Kota agent adapter\n\nAgent id: `{agent_id}`.\n\nUse the local project worktree as the source of truth. Project memory is available through `project-memory/` (`KOTA_PROJECT_MEMORY_DIR`); project rules through `project-rules/` (`KOTA_PROJECT_RULES_DIR`).\n"
            ),
        )
        .map_err(|err| format!("write {}: {err}", adapter.display()))?;
    }

    let yaml = cwd.join("agent.yaml");
    if !yaml.exists() {
        std::fs::write(
            &yaml,
            format!(
                "id: {agent_id}\nrecruited-from: local-dev\nshell: {}\nrules:\n  include-on-demand: []\nskills: []\n",
                shell_name_for_cli(cli),
            ),
        )
        .map_err(|err| format!("write {}: {err}", yaml.display()))?;
    }

    Ok(())
}

fn shell_name_for_cli(cli: pty::agent::AgentCli) -> &'static str {
    match cli {
        pty::agent::AgentCli::KotaLocal => "kota-local",
        pty::agent::AgentCli::Claude => "claude",
        pty::agent::AgentCli::Codex => "codex",
        pty::agent::AgentCli::Antigravity => "antigravity",
        pty::agent::AgentCli::Opencode => "opencode",
        pty::agent::AgentCli::Pi => "pi",
        pty::agent::AgentCli::Kimi => "kimi",
    }
}

/// Snapshot of `gh auth status` for the active host (github.com). Used
/// by the TopBar to surface auth state at a glance and route the user
/// to a terminal-driven `gh auth login` when missing.
///
/// Per HANDOFF-M6.B-GitHub-Auth-Sync §B1.
#[derive(serde::Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
struct GhAuthInfo {
    /// True iff `gh auth status` exits 0 and reports a logged-in user.
    authenticated: bool,
    /// `stabruriss` etc. None when unauthenticated.
    username: Option<String>,
    /// Scopes parsed from the "Token scopes:" line. Empty when none.
    scopes: Vec<String>,
    /// stderr captured for surfacing the gh CLI's own diagnostic.
    error: Option<String>,
    /// `gh` CLI not on PATH at all → user has to install it first.
    cli_missing: bool,
}

#[tauri::command]
async fn gh_auth_status() -> Result<GhAuthInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use std::process::Command;
        let mut spawn_errors = Vec::new();
        let mut output = None;
        for candidate in ["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"] {
            let mut command = Command::new(candidate);
            command
                .args(["auth", "status", "--hostname", "github.com"])
                .env("NO_COLOR", "1")
                .env("CLICOLOR", "0")
                .env("CLICOLOR_FORCE", "0")
                .env("FORCE_COLOR", "0")
                .env("TERM", "dumb");
            match command.output() {
                Ok(o) => {
                    output = Some(o);
                    break;
                }
                Err(err) => spawn_errors.push(format!("{candidate}: {err}")),
            }
        }
        let Some(output) = output else {
            return GhAuthInfo {
                authenticated: false,
                cli_missing: true,
                error: Some(format!("`gh` CLI not found ({})", spawn_errors.join("; "))),
                ..Default::default()
            };
        };
        // gh auth status writes its happy-path output to stderr (yes,
        // stderr) — combine both streams so we can parse from either.
        let combined = strip_ansi_codes(&format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        let authenticated = output.status.success();
        GhAuthInfo {
            cli_missing: false,
            ..parse_gh_auth_status_output(authenticated, &combined)
        }
    })
    .await
    .map_err(|err| format!("join gh_auth_status: {err}"))
}

fn parse_gh_auth_status_output(authenticated: bool, combined: &str) -> GhAuthInfo {
    let combined = strip_ansi_codes(combined);
    let username = combined.lines().find_map(|line| {
        // "✓ Logged in to github.com account stabruriss (keyring)"
        let trimmed = line.trim();
        let prefix = "Logged in to github.com account ";
        let idx = trimmed.find(prefix)?;
        let rest = &trimmed[idx + prefix.len()..];
        let name = rest.split_whitespace().next()?;
        Some(name.to_string())
    });
    let scopes = combined
        .lines()
        .find_map(|line| {
            let t = line.trim();
            t.strip_prefix("- Token scopes:").map(|rest| {
                rest.split(',')
                    .map(|s| s.trim().trim_matches(['\'', '"']).to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
        })
        .unwrap_or_default();
    let error = if authenticated {
        None
    } else {
        Some(combined.trim().to_string())
    };
    GhAuthInfo {
        authenticated,
        username,
        scopes,
        error,
        cli_missing: false,
    }
}

fn strip_ansi_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() || matches!(next, '@' | '~') {
                    break;
                }
            }
        }
    }
    out
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                workspace_name_search::release_window(window.label());
            }
            if matches!(event, tauri::WindowEvent::Focused(true)) {
                // Back in front: Bartender reconciles the panel's project once.
                window.app_handle().state::<BartenderManager>().note_focus();
            }
        });

    #[cfg(debug_assertions)]
    let builder = builder.plugin(tauri_plugin_webdriver_automation::init());

    let app = builder
        .manage(PtyManager::default())
        .manage(IntegrationManager::default())
        .manage(BartenderManager::default())
        .manage(github_sign_in::Manager::default())
        .manage(AgentBusManager::default())
        .manage(TemporalContextManager::default())
        .manage(system_load::SystemLoad::default())
        .manage(std::sync::Arc::new(soul_push::service::Service::new(kota_home_dir())))
        .manage(EmberManager::default())
        .manage(bbs_sync::manager::Manager::account())
        .manage(bbs::notify::Service::account())
        .manage(laughing_man::LaughingManManager::default())
        .manage(violet::VioletWatchManager::default())
        .setup(|app| {
            let _ = &app;
            integrations::ensure_storage_layout();
            if let Err(err) = local_rpc::register_sink_factory(violet::kota_local_sink) { eprintln!("Kota Local room projection setup failed: {err}"); }
            if let Err(err) = integrations::ensure_handoffs_root() {
                eprintln!("Kota Handoffs root setup failed: {err}");
            }
            start_laughing_man_if_enabled(app.handle());
            if let Err(err) = ensure_default_account_rules(false) {
                eprintln!("Kota account rules seed failed: {err}");
            }
            if let Err(err) = ensure_default_account_skills(false) {
                eprintln!("Kota account skills seed failed: {err}");
            }
            if let Err(err) = ensure_default_system_prompt_templates(false) {
                eprintln!("Kota system prompt seed failed: {err}");
            }
            if let Err(err) = migrate_legacy_factory_ghost_files() {
                eprintln!("Kota factory hero ghost migration failed: {err}");
            }
            if let Err(err) = migrate_legacy_workspace_adapter_ghosts() {
                eprintln!("Kota workspace adapter ghost migration failed: {err}");
            }
            if let Err(err) = bbs::ensure_account_layout() {
                eprintln!("Kota BBS layout setup failed: {err}");
            }
            let sync_app = app.handle().clone();
            let roster_app = app.handle().clone();
            app.state::<bbs_sync::manager::Manager>().setup(
                std::sync::Arc::new(move || {
                    let _ = sync_app.emit("bbs-sync://changed", ());
                }),
                std::sync::Arc::new(move || {
                    let _ = roster_app.emit("bbs-roster://changed", ());
                }),
            );
            app.state::<bbs::notify::Service>().start(
                app.handle().clone(), app.state::<bbs_sync::manager::Manager>().inner().clone(),
            );
            for (name, install) in CLI_SHIMS {
                if let Err(err) = install() {
                    eprintln!("Kota {name} CLI shim setup failed: {err}");
                }
            }
            // First use after upgrade takes over gh's active login (it may ask the
            // network), off the workspace path that status polls hold a lock in.
            std::thread::spawn(|| {
                if let Err(err) = github_accounts::ensure_store(&github_accounts::kota_home(), &github_accounts::GhCli) {
                    kota_debug_log(&format!("[github-accounts] cannot read gh accounts: {err}"));
                }
            });
            if let Ok(workspaces) = app.state::<IntegrationManager>().list_workspaces() {
                for workspace in &workspaces {
                    if let Err(err) = app
                        .state::<BartenderManager>()
                        .refresh_dispatch_watcher(app.handle(), Path::new(&workspace.local_root))
                    {
                        eprintln!(
                            "Kota Bartender dispatch watcher setup failed for {}: {err}",
                            workspace.project_id
                        );
                    }
                }
                // Agent Bus outbox drain may cold-start a target agent (5s resume grace),
                // so run the startup pass off the setup thread like github_accounts above.
                let bus_app = app.handle().clone();
                std::thread::spawn(move || {
                    for workspace in workspaces {
                        refresh_workspace_agent_bus_watcher(&bus_app, &workspace);
                    }
                });
            }
            adapter_sync::start_watchers();
            if let Some(workspace) = app.state::<IntegrationManager>().workspace_status().active {
                regenerate_workspace_adapters_best_effort(&workspace, "app startup");
            }
            #[cfg(debug_assertions)]
            {
                let _ = app.get_webview_window("main");
            }
            system_load::start(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ping,
            system_load::system_load_snapshot,
            terminal_enhancement_status,
            terminal_enhancement_save,
            harness_hooks::harness_hooks_status,
            harness_hooks::harness_hooks_save,
            supported_shells_status,
            provider_model_options_refresh,
            debug_screenshot,
            save_composer_clipboard_image,
            materialize_composer_attachment_path,
            whiteboard_canvas_load,
            whiteboard_canvas_save,
            whiteboard_canvas_rename_page,
            whiteboard_canvas_delete_page,
            whiteboard_canvas_snapshot,
            pty_smart_init,
            pty_smart_spawn,
            pty_smart_close,
            pty_smart_write,
            pty_smart_resize,
            pty_smart_scroll,
            pty_smart_interrupt,
            pty_smart_clear,
            pty_smart_restart,
            pty_smart_list,
            pty_nl_translate,
            pty_agent_spawn,
            pty_agent_write,
            pty_agent_submit_prompt,
            local_rpc::commands::local_rpc_submit,
            local_rpc::commands::local_rpc_targets,
            local_rpc::commands::local_rpc_snapshot,
            local_rpc::commands::local_rpc_control,
            local_rpc::commands::local_rpc_discover,
            local_rpc::commands::local_rpc_workbench,
            local_rpc::commands::local_rpc_workbench_control,
            local_rpc::commands::local_rpc_shadow_clones,
            local_rpc::commands::local_rpc_mcp_status,
            local_rpc::commands::local_rpc_mcp_remove,
            local_rpc::commands::local_rpc_workbench_auth,
            local_rpc::commands::local_rpc_auth_availability,
            local_rpc::commands::local_rpc_model_catalog,
            local_rpc::commands::local_rpc_auth_start,
            local_rpc::commands::local_rpc_auth_respond,
            local_rpc::commands::local_rpc_auth_cancel,
            local_rpc::commands::local_rpc_auth_in_use,
            local_rpc::commands::local_rpc_magpie_read,
            local_rpc::commands::local_rpc_magpie_probe,
            local_rpc::commands::local_rpc_magpie_save,
            local_rpc::commands::local_rpc_jev_read,
            local_rpc::commands::local_rpc_jev_select,
            local_rpc::commands::local_rpc_jev_key_save,
            local_rpc::commands::local_rpc_jev_key_cancel,
            puppeteer::puppeteer_jev_prompts,
            puppeteer_setup::puppeteer_prepare_setup,
            soul_push::settings::puppeteer_soul_read,
            string_templates::puppeteer_string_templates_read,
            string_templates::puppeteer_string_templates_save,
            soul_push::settings::puppeteer_soul_save,
            puppeteer::puppeteer_dance_read,
            puppeteer::puppeteer_dance_events,
            puppeteer::puppeteer_dance_save,
            puppeteer::puppeteer_dance_route,
            local_rpc::commands::local_rpc_launch_check,
            local_rpc::commands::local_rpc_launch_action,
            local_rpc::commands::local_rpc_start,
            pty_agent_resize,
            pty_agent_scroll,
            pty_agent_interrupt,
            pty_agent_close,
            pty_agent_list,
            pty_agent_route,
            auth_config_status,
            storage_measure_status,
            storage_measure_start,
            auth_config_save,
            google_drive_status,
            google_drive_disconnect,
            google_drive_connect_and_setup,
            github_list_repos,
            github_accounts_read,
            github_sign_in_start,
            github_sign_in_cancel,
            github_account_set_default,
            github_account_remove,
            github_create_repo,
            workspace_prepare_github_project,
            workspace_create_local_project,
            git_availability,
            git_install_command_line_tools,
            project_connection_candidates,
            project_connection_check,
            project_connection_apply,
            project_connection_set_local,
            project_connection_status,
            workspace_status,
            bbs_sync_status,
            bbs_sync_diagnostics,
            bbs_sync_invitation,
            bbs_sync_join,
            bbs_sync_disconnect,
            bbs_sync_rename,
            bbs_sync_remove,
            bbs_sync_start,
            bbs_sync_cancel,
            bbs_sync_avatar_read,
            bbs_roster_read,
            bbs_roster_avatar_read,
            bbs_snapshot,
            bbs_mark_processed,
            bbs_ignore_post,
            bbs_delete,
            bbs_human_reply,
            bbs_human_post,
            bbs_validate_attachments,
            claude_native_images_for_event,
            file_image_data_url,
            violet_resolve_file_ref,
            violet_open_file_ref,
            violet_reveal_file_ref,
            violet_copy_file_path,
            account_dreams_status,
            account_dreams_open,
            lm_status,
            lm_save_token,
            lm_claim_owner,
            lm_start,
            lm_revoke,
            lm_set_muted,
            lm_message_log,
            lm_update_working_agents,
            lm_standby_deploy_worker,
            lm_standby_connect,
            lm_standby_disconnect,
            lm_standby_queue,
            lm_standby_send_queued,
            lm_standby_delete_queued,
            lm_send_ember_reminder,
            workspace_list_archived_projects,
            workspace_inspect_project,
            workspace_archive_project,
            workspace_resume_project,
            workspace_remove_project,
            tavern_write_and_reveal_hero_file,
            tavern_save_hero_profiles,
            tavern_delete_hero,
            tavern_load_hero_profiles,
            account_user_identity_load,
            account_user_identity_save,
            account_rules_list,
            account_rule_save,
            account_rule_delete,
            account_rules_reset_defaults,
            project_rules_list,
            project_rule_save,
            project_rule_delete,
            account_skills_list,
            account_skill_delete,
            account_skill_import_archive,
            account_skill_import_folder,
            account_skill_import_from_picker,
            account_skills_open_folder,
            account_skill_open_folder,
            system_prompt_read,
            system_prompt_reset,
            hero_avatar_list,
            hero_avatar_save,
            hero_avatar_delete,
            tavern_incarnate_hero,
            tavern_recruit_preview,
            project_agent_load_detail,
            project_agent_notes_open,
            project_agent_layout_load,
            project_agent_layout_save,
            project_agent_commend,
            project_agent_resolve_launch,
            project_agent_check_session,
            project_agent_start_fresh_session,
            project_agent_clear_session_metadata,
            temporal_context_prepare_composer,
            agent_bus_send,
            agent_bus_retry_delivery,
            solo::agent_bus_solo_release,
            ember_schedule_state,
            ember_schedule_save,
            ember_scheduler_tick,
            ember_deliver_human_reminder,
            ember_prepare_dreams,
            ember_consolidate_dreams,
            ember_dream_run_status,
            ember_export_episodes,
            project_agent_save_detail,
            solo::project_agent_set_solo,
            project_agent_archive,
            project_agent_call_back,
            project_agent_dismiss,
            project_agent_list_archived,
            project_agent_list_identities,
            project_agent_invite_to_tavern,
            project_agent_recruit_from_incarnation,
            project_agent_kage_bunshin,
            bartender_status,
            bartender_fetch,
            bartender_sync_local,
            bartender_sync_receipt,
            bartender_pull_from_github,
            bartender_push_to_github,
            bartender_route_pull_conflict,
            violet_room_sync,
            violet_room_read_cache,
            violet_room_search,
            violet_summary_status,
            violet_summary_now,
            violet_summary_auto_run,
            violet_privacy_set,
            workspace_list_projects,
            project_settings_read,
            project_settings_save_commit_email,
            workspace_open_project,
            workspace_resolve_agent_launch,
            workspace_list_tree_path,
            workspace_name_search::workspace_search_names,
            workspace_diff_changes,
            workspace_file_diff,
            workspace_reveal_tree_path,
            workspace_open_tree_path,
            open_external_url,
            app_update_check,
            pty_resolve_cli,
            dev_resolve_project_root,
            gh_auth_status
        ])
        .build(tauri::generate_context!())
        .expect("error while building Kota v2");

    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            app_handle.state::<bbs::notify::Service>().shutdown();
            app_handle.state::<bbs_sync::manager::Manager>().shutdown();
            app_handle
                .state::<IntegrationManager>()
                .shutdown_storage_measurement();
        }
    });
}

#[cfg(test)]
mod project_agent_configuration_tests;
#[cfg(test)]
mod project_agent_notes_tests;
#[cfg(test)]
mod tavern_soul_tests;

#[cfg(test)]
mod whiteboard_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_template_exports_all_sources_and_preserves_bbs_migrations() {
        let keep = std::env::var_os("KOTA_BBS_TEST_TEMPLATE_OUTPUT");
        let root = keep.as_ref().map(PathBuf::from).unwrap_or_else(|| {
            std::env::temp_dir().join(format!("kota-worker-template-{}", Uuid::new_v4()))
        });
        assert!(!root.exists(), "template test must own a new directory");
        write_lm_standby_worker_template(&root, "test-bbs-template").unwrap();
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../relays/laughing-man-cloudflare/src");
        let names = |path: &Path| -> BTreeSet<std::ffi::OsString> {
            fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|entry| entry.extension().and_then(|ext| ext.to_str()) == Some("ts"))
                .map(|entry| entry.file_name().unwrap().to_os_string())
                .collect()
        };
        let expected = names(&repository);
        assert_eq!(names(&root.join("src")), expected);
        for source in &expected {
            assert_eq!(
                fs::read(root.join("src").join(source)).unwrap(),
                fs::read(repository.join(source)).unwrap(),
                "stale embedded Worker source"
            );
        }
        let index = fs::read_to_string(root.join("src/index.ts")).unwrap();
        let relay_versions = index
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("const RELAY_VERSION = '")?
                    .strip_suffix("';")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            relay_versions,
            [laughing_man::STANDBY_RECOMMENDED_VERSION],
            "exported Worker and App must advertise the same release"
        );
        let config: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(root.join("wrangler.jsonc")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["migrations"][0],
            serde_json::json!({ "tag": "v1", "new_sqlite_classes": ["RelayState"] })
        );
        assert_eq!(
            config["migrations"][1],
            serde_json::json!({ "tag": "v2", "new_sqlite_classes": ["BbsGroup"] })
        );
        assert!(config["durable_objects"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|binding| binding["name"] == "BBS_GROUP" && binding["class_name"] == "BbsGroup"));
        if keep.is_none() {
            fs::remove_dir_all(root).unwrap();
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kota-lib-test-{}-{}",
            label,
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ping_returns_pong() {
        assert_eq!(ping(), "pong");
    }

    #[test]
    fn provider_adapter_uses_bbs_help_instead_of_handoffs_guidance() {
        let root = temp_dir("adapter-handoffs");
        let ctx = IncarnationContext {
            project_root: root.clone(),
            source_dir: root.clone(),
            cwd: root.join(".agent-workspaces/agent-test"),
            worktree_root: root.join(".agent-workspaces/agent-test/project-files"),
            shared_dir: root.join("project-memory"),
            rules_dir: root.join("project-rules"),
            project_id: Some("adapter-handoffs".into()),
            project_remote: None,
            project_base_ref: "HEAD".into(),
        };
        let request = TavernIncarnateHeroRequest {
            agent_id: "agent-test".into(),
            template_id: "hero-test".into(),
            display_name: "Test Agent".into(),
            name_fields: None,
            project_root: Some(path_string(&root)),
            progress_id: None,
            profile: TavernHeroProfileDraft {
                hero_id: "hero-test".into(),
                name: "Test Hero".into(),
                name_fields: None,
                provider: "codex".into(),
                model: "default".into(),
                effort: None,
                auto_route: None,
                avatar_id: None,
                skills: Vec::new(),
                ghost: "Test ghost".into(),
                shell: "provider: codex\n".into(),
                archived: false,
                dismissed: false,
                kind: None,
                source: None,
            },
        };
        let adapter =
            compile_provider_adapter(&request, &ctx, pty::agent::AgentCli::Codex).unwrap();

        assert!(
            adapter.contains("When asked to post or reply on the BBS, first run `kota-bbs help`.")
        );
        assert!(!adapter.contains("- Cross-project files:"));
        assert!(adapter.contains("The Bulletin Board is for cross-project coordination threads."));
        assert!(adapter.contains(
            "- Use room chat for user-facing decisions and BBS for cross-project coordination."
        ));
        assert!(adapter.contains("- BBS - cross-project coordination."));
        assert!(!adapter.contains("cross-project handoff threads"));
        assert!(!adapter.contains("BBS for cross-project handoffs"));
        assert!(!adapter.contains("Bulletin Board handoff entrypoints"));

        let bbs = adapter.find("### Bulletin Board").unwrap();
        let help = adapter.find("first run `kota-bbs help`").unwrap();
        let skills = adapter.find("### Skills").unwrap();
        assert!(bbs < help && help < skills);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn avatar_save_reuses_existing_content_without_creating_duplicates() {
        let root = temp_dir("avatar-content-dedupe");
        let first_data = format!(
            "data:image/png;base64,{}",
            general_purpose::STANDARD.encode(b"first-avatar")
        );
        let legacy = save_user_hero_avatar_in(
            &root,
            HeroAvatarSaveRequest {
                id: Some("user:legacy-avatar".into()),
                label: "Legacy".into(),
                data_url: first_data.clone(),
            },
        )
        .unwrap();
        let reused = save_user_hero_avatar_in(
            &root,
            HeroAvatarSaveRequest {
                id: None,
                label: "Repeated click".into(),
                data_url: first_data,
            },
        )
        .unwrap();

        assert_eq!(reused.id, legacy.id);
        assert_eq!(read_user_avatar_index(&root).unwrap().len(), 1);

        let second_data = format!(
            "data:image/jpeg;base64,{}",
            general_purpose::STANDARD.encode(b"second-avatar")
        );
        let content_addressed = save_user_hero_avatar_in(
            &root,
            HeroAvatarSaveRequest {
                id: None,
                label: "New".into(),
                data_url: second_data.clone(),
            },
        )
        .unwrap();
        let content_addressed_retry = save_user_hero_avatar_in(
            &root,
            HeroAvatarSaveRequest {
                id: None,
                label: "New retry".into(),
                data_url: second_data,
            },
        )
        .unwrap();

        assert!(content_addressed.id.starts_with("user:sha256-"));
        assert_eq!(content_addressed_retry.id, content_addressed.id);
        assert_eq!(read_user_avatar_index(&root).unwrap().len(), 2);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 3);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn project_agent_identity_scan_reports_workspace_entries_separately() {
        let root = temp_dir("agent-identity-listing");
        let missing = scan_project_agent_identities(&root).unwrap();
        assert!(missing.identities.is_empty());
        assert_eq!(missing.workspace_entry_count, 0);

        let agents_root = root.join(".agent-workspaces");
        fs::create_dir_all(&agents_root).unwrap();
        let empty = scan_project_agent_identities(&root).unwrap();
        assert!(empty.identities.is_empty());
        assert_eq!(empty.workspace_entry_count, 0);

        fs::create_dir_all(agents_root.join("agent-partial")).unwrap();
        let partial = scan_project_agent_identities(&root).unwrap();
        assert!(partial.identities.is_empty());
        assert_eq!(partial.workspace_entry_count, 1);

        fs::create_dir_all(agents_root.join("manual-backup")).unwrap();
        let with_unrelated_directory = scan_project_agent_identities(&root).unwrap();
        assert!(with_unrelated_directory.identities.is_empty());
        assert_eq!(with_unrelated_directory.workspace_entry_count, 1);

        let valid = agents_root.join("agent-alice");
        fs::create_dir_all(&valid).unwrap();
        fs::write(
            valid.join("agent.yaml"),
            "display-name: Alice\nrecruited-from: hero-cc\nstatus: active\n",
        )
        .unwrap();
        fs::write(valid.join("SHELL.yaml"), "provider: claude\n").unwrap();
        fs::write(agents_root.join("README.txt"), "not an agent\n").unwrap();
        let mixed = scan_project_agent_identities(&root).unwrap();
        assert_eq!(mixed.workspace_entry_count, 2);
        assert_eq!(mixed.identities.len(), 1);
        assert_eq!(mixed.identities[0].agent_id, "agent-alice");
        assert_eq!(mixed.identities[0].display_name, "Alice");
        let serialized = serde_json::to_value(&mixed).unwrap();
        assert_eq!(serialized["workspaceEntryCount"], 2);

        let invalid_root = temp_dir("agent-identity-listing-file");
        fs::write(invalid_root.join(".agent-workspaces"), "not a directory\n").unwrap();
        assert!(scan_project_agent_identities(&invalid_root).is_err());

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(invalid_root);
    }

    #[test]
    fn normalize_pi_model_ids_adds_provider_prefix_for_legacy_bare_ids() {
        assert_eq!(
            normalize_model_for_cli(pty::agent::AgentCli::Pi, "glm-5.2"),
            "zai/glm-5.2"
        );
        assert_eq!(
            normalize_model_for_cli(pty::agent::AgentCli::Pi, "kimi-for-coding"),
            "kimi-coding/kimi-for-coding"
        );
        assert_eq!(
            normalize_model_for_cli(pty::agent::AgentCli::Pi, "zai/glm-5.2"),
            "zai/glm-5.2"
        );
    }

    #[test]
    fn pi_list_models_output_parses_provider_prefixed_model_ids() {
        let stdout = "\
provider     model             context  max-out  thinking  images
kimi-coding  k2p7              262.1K   32.8K    yes       yes
zai          glm-5.2           1M       131.1K   yes       no
";
        let options = pi_model_options_from_list_models_output(stdout).unwrap();
        let ids: Vec<_> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, vec!["kimi-coding/k2p7", "zai/glm-5.2"]);
        assert!(options
            .iter()
            .all(|option| option.source == "pi --list-models"));
    }

    #[test]
    fn pi_models_dev_provider_ids_come_from_prefixed_options() {
        let options = [
            model("zai/glm-5.2", "GLM-5.2", "test"),
            model("kimi-coding/k2p7", "k2p7", "test"),
            model("glm-5.2", "legacy bare", "test"),
        ];
        let providers: Vec<_> = pi_models_dev_provider_ids(options.iter())
            .into_iter()
            .collect();
        assert_eq!(providers, vec!["kimi-coding", "zai"]);
    }

    #[test]
    fn app_update_version_compare_handles_release_versions() {
        assert!(app_update_is_newer("0.1.1", "0.1.0"));
        assert!(app_update_is_newer("v0.2.0", "0.1.9"));
        assert!(!app_update_is_newer("0.1.0", "0.1.0"));
        assert!(!app_update_is_newer("0.1.0", "0.1.1"));
        assert!(!app_update_is_newer("preview", "0.1.0"));
    }

    #[test]
    fn app_update_requires_macos_artifact() {
        let manifest = AppUpdateManifest {
            version: "0.1.1".to_string(),
            release_notes_url: Some("https://kota.place".to_string()),
            artifacts: Some(vec![
                AppUpdateArtifact {
                    platform: Some("windows".to_string()),
                    filename: Some("Kota-0.1.1.exe".to_string()),
                },
                AppUpdateArtifact {
                    platform: Some("macos".to_string()),
                    filename: Some("Kota-0.1.1-arm64.dmg".to_string()),
                },
            ]),
        };

        let update = app_update_info_from_manifest(manifest, "0.1.0");
        assert!(update.has_update);
        assert_eq!(update.latest_version, "0.1.1");
        assert_eq!(update.home_url, "https://kota.place");
        assert_eq!(
            update.artifact_filename.as_deref(),
            Some("Kota-0.1.1-arm64.dmg")
        );

        let no_macos_manifest = AppUpdateManifest {
            version: "0.1.2".to_string(),
            release_notes_url: None,
            artifacts: Some(vec![AppUpdateArtifact {
                platform: Some("linux".to_string()),
                filename: Some("Kota-0.1.2.AppImage".to_string()),
            }]),
        };

        let update = app_update_info_from_manifest(no_macos_manifest, "0.1.0");
        assert!(!update.has_update);
    }

    #[test]
    fn project_tree_diff_index_excludes_archived_agents() {
        let root = temp_dir("archived-agent-diff");
        let source = root.join("source");
        let agent = root.join("alice-worktree");
        let agent_cwd = root.join(".agent-workspaces").join("alice");
        fs::create_dir_all(&source).unwrap();
        run_git_plain(&source, &["init"]).unwrap();
        run_git_plain(&source, &["checkout", "-b", "main"]).unwrap();
        fs::write(source.join("README.md"), "hello\n").unwrap();
        run_git_plain(&source, &["add", "-A"]).unwrap();
        run_git_plain(
            &source,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "initial",
            ],
        )
        .unwrap();
        run_git_plain(
            &source,
            &[
                "worktree",
                "add",
                "-b",
                "kota/alice",
                agent.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::create_dir_all(&agent_cwd).unwrap();
        fs::write(agent_cwd.join("agent.yaml"), "status: archived\n").unwrap();
        fs::write(agent.join("archived.txt"), "preserve me\n").unwrap();

        let workspace = integrations::WorkspaceProject {
            project_id: "proj".into(),
            repo_full_name: "mock/proj".into(),
            remote_url: "https://github.com/mock/proj.git".into(),
            github_html_url: "https://github.com/mock/proj".into(),
            default_branch: "main".into(),
            base_ref: "origin/main".into(),
            local_root: path_string(&root),
            local_root_bytes: 0,
            source_dir: path_string(&source),
            source_dir_bytes: 0,
            shared_dir: path_string(&root.join("project-memory")),
            rules_dir: path_string(&root.join("rules")),
            agents: vec![integrations::AgentLaunchSpec {
                agent_id: "alice".into(),
                cli: pty::agent::AgentCli::Codex.into(),
                cwd: path_string(&agent_cwd),
                project_root: path_string(&root),
                worktree_root: path_string(&agent),
                shared_dir: path_string(&root.join("project-memory")),
                rules_dir: path_string(&root.join("rules")),
                adapter_path: path_string(&agent_cwd.join("AGENTS.md")),
                project_id: "proj".into(),
                project_remote: "https://github.com/mock/proj.git".into(),
                project_base_ref: "origin/main".into(),
            }],
            archived: false,
            archived_at: None,
            display_name: None,
            connection: None,
        };

        let index = project_tree_diff_index(&workspace).unwrap();

        assert!(index.is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn system_prompt_upgrade_uses_recorded_default_hash_for_all_templates() {
        let template = system_prompt_template_by_file_name("magi-nl-translate.md").unwrap();
        let mut manifest = SystemPromptDefaultsManifest::default();
        manifest.prompts.insert(
            system_prompt_template_key(template),
            SystemPromptDefaultRecord {
                content_sha256: system_prompt_content_hash("old default"),
            },
        );
        assert!(should_upgrade_system_prompt_template(
            template,
            "old default\n",
            &manifest
        ));
        assert!(!should_upgrade_system_prompt_template(
            template,
            "custom prompt",
            &manifest
        ));
    }

    #[test]
    fn system_prompt_upgrade_seeds_current_default_hash_for_all_templates() {
        let mut manifest = SystemPromptDefaultsManifest::default();
        for template in SYSTEM_PROMPT_TEMPLATES {
            record_current_system_prompt_default_if_needed(
                template,
                &format!("{}\n", template.bundled.trim_end()),
                &mut manifest,
            );
        }
        for template in SYSTEM_PROMPT_TEMPLATES {
            assert_eq!(
                manifest
                    .prompts
                    .get(&system_prompt_template_key(template))
                    .map(|record| record.content_sha256.as_str()),
                Some(system_prompt_content_hash(template.bundled).as_str())
            );
        }
    }

    #[test]
    fn gh_auth_status_parser_strips_ansi_codes() {
        let info = parse_gh_auth_status_output(
            true,
            "\u{1b}[0;1;39mgithub.com\u{1b}[0m\n  \u{1b}[0;32m✓\u{1b}[0m Logged in to github.com account \u{1b}[0;1;39mstabruriss\u{1b}[0m (keyring)\n  - Token scopes: \u{1b}[0;1;39m'gist', 'read:org', 'repo', 'workflow'\u{1b}[0m\n",
        );
        assert!(info.authenticated);
        assert_eq!(info.username.as_deref(), Some("stabruriss"));
        assert_eq!(
            info.scopes,
            strings(&["gist", "read:org", "repo", "workflow"])
        );
        assert_eq!(info.error, None);
    }

    #[test]
    fn skill_id_must_be_safe_single_segment() {
        assert_eq!(
            sanitize_skill_id("frontend-design").unwrap(),
            "frontend-design"
        );
        assert!(sanitize_skill_id("../escape").is_err());
        assert!(sanitize_skill_id("nested/skill").is_err());
        assert!(sanitize_skill_id(".hidden").is_err());
        assert!(sanitize_skill_id("has space").is_err());
    }

    #[test]
    fn skill_archive_stem_handles_tar_gz_suffixes() {
        assert_eq!(archive_stem("my-skill.zip"), "my-skill");
        assert_eq!(archive_stem("my-skill.tar.gz"), "my-skill");
        assert_eq!(archive_stem("my-skill.tgz"), "my-skill");
    }

    #[test]
    fn skill_import_archive_support_requires_archive_suffix() {
        assert!(is_supported_skill_import_archive_name("my-skill.zip"));
        assert!(is_supported_skill_import_archive_name("my-skill.tar.gz"));
        assert!(is_supported_skill_import_archive_name("my-skill.tgz"));
        assert!(!is_supported_skill_import_archive_name("my-skill.gz"));
    }

    #[test]
    fn tar_gz_upload_rejects_non_gzip_payload() {
        let err = import_account_skill_archive("my-skill.tar.gz", b"PK\x03\x04zip").unwrap_err();
        assert!(err.contains("not gzip-compressed"));
    }

    #[test]
    fn skill_upload_root_requires_one_skill_md() {
        let files = vec![
            AccountSkillUploadFile {
                parts: strings(&["first", "SKILL.md"]),
                data: Vec::new(),
            },
            AccountSkillUploadFile {
                parts: strings(&["second", "SKILL.md"]),
                data: Vec::new(),
            },
        ];
        assert!(find_skill_upload_root(&files, "archive").is_err());
    }

    #[test]
    fn account_skill_draft_reads_skill_frontmatter() {
        let root = temp_dir("account-skill-draft");
        let skill = root.join("frontend-design");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: Frontend Design\ndescription: Build polished UI.\n---\n\n# Body\n",
        )
        .unwrap();
        let draft = read_account_skill_draft("frontend-design", &skill);
        assert!(draft.valid);
        assert_eq!(draft.id, "frontend-design");
        assert_eq!(draft.name, "Frontend Design");
        assert_eq!(draft.description, "Build polished UI.");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn account_skill_draft_marks_missing_skill_md_invalid() {
        let root = temp_dir("account-skill-missing");
        let skill = root.join("manual-skill");
        fs::create_dir_all(&skill).unwrap();
        let draft = read_account_skill_draft("manual-skill", &skill);
        assert!(!draft.valid);
        assert_eq!(draft.kind, "manual");
        assert!(draft.error.unwrap_or_default().contains("SKILL.md"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn composer_attachment_materializer_writes_project_memory_file_and_manifest() {
        let root = temp_dir("composer-attachment");
        let path = materialize_composer_attachment_bytes(
            &root,
            Some("shot.png"),
            Some("image/png"),
            b"image-bytes",
            None,
        )
        .unwrap();
        let stored = PathBuf::from(&path);
        assert!(stored.starts_with(root.join("project-memory").join("attachments")));
        assert_eq!(
            stored.file_name().and_then(|name| name.to_str()),
            Some("original.png")
        );
        assert_eq!(fs::read(&stored).unwrap(), b"image-bytes");
        let manifest = fs::read_to_string(stored.parent().unwrap().join("manifest.json")).unwrap();
        assert!(manifest.contains("\"storedPath\""));
        assert!(manifest.contains("project-memory/attachments/composer"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn generated_sessions_are_provider_scoped_not_yaml_scoped() {
        for cli in [
            pty::agent::AgentCli::Claude,
            pty::agent::AgentCli::Codex,
            pty::agent::AgentCli::Antigravity,
            pty::agent::AgentCli::Opencode,
            pty::agent::AgentCli::Kimi,
        ] {
            assert_eq!(generated_session_id_for_cli(cli), None);
        }
        assert!(generated_session_id_for_cli(pty::agent::AgentCli::Pi).is_some());
    }

    #[test]
    fn incarnation_guard_rejects_existing_identity_before_saving_source_hero() {
        for identity_file in ["agent.yaml", "SHELL.yaml"] {
            let root = temp_dir("incarnation-identity-guard");
            let cwd = root.join("agent-workspace");
            fs::create_dir_all(&cwd).unwrap();
            fs::write(cwd.join(identity_file), "existing identity").unwrap();
            let hero_id = format!("test-hero-{}", Uuid::new_v4().simple());
            let hero_dir = tavern_hero_dir(&hero_id);
            assert!(!hero_dir.exists());

            let ctx = IncarnationContext {
                project_root: root.clone(),
                source_dir: root.clone(),
                cwd,
                worktree_root: root.join("worktree"),
                shared_dir: root.join("shared"),
                rules_dir: root.join("rules"),
                project_id: None,
                project_remote: None,
                project_base_ref: "main".into(),
            };
            let request = TavernIncarnateHeroRequest {
                agent_id: "agent-existing".into(),
                template_id: hero_id.clone(),
                display_name: "Existing Agent".into(),
                name_fields: None,
                project_root: None,
                progress_id: None,
                profile: TavernHeroProfileDraft {
                    hero_id: hero_id.clone(),
                    name: "Source Hero".into(),
                    name_fields: None,
                    provider: "codex".into(),
                    model: "default".into(),
                    effort: Some("high".into()),
                    auto_route: None,
                    avatar_id: Some("source-avatar".into()),
                    skills: Vec::new(),
                    ghost: "Source ghost".into(),
                    shell: "provider: codex\nmodel: default\n".into(),
                    archived: false,
                    dismissed: false,
                    kind: None,
                    source: None,
                },
            };

            let error = save_profile_for_new_incarnation(&ctx, &request).unwrap_err();
            assert!(error.contains("agent-existing"));
            assert!(error.contains("already has an identity"));
            assert!(error.contains("refusing to overwrite"));
            assert!(
                !hero_dir.exists(),
                "source hero must not be created or rewritten"
            );

            let _ = fs::remove_dir_all(root);
        }
    }

    fn auto_route_group(first: (&str, &str), second: (&str, &str)) -> local_rpc::auto_route::Group {
        let mut group = local_rpc::auto_route::fixture_group();
        for (m, (model, thinking)) in group.models.iter_mut().zip([first, second]) {
            let (provider, id) = model.split_once('/').unwrap();
            m.provider_id = provider.into(); m.model_id = id.into(); m.thinking_level = thinking.into();
            m.intent = "Quality: careful\nwith \"quotes\" 😀".into();
        }
        group
    }

    #[test]
    fn local_shell_text_round_trips_the_auto_route_group_with_colons_and_slashes() {
        let both = auto_route_group(("openrouter/anthropic/claude-opus-4.6:beta", "xhigh"), ("ollama/qwen3:32b", "off"));
        let mut one = auto_route_group(("fable/a:b/c", "low"), ("fable/plain", "off"));
        one.default_model = "model-2".into(); one.threshold = 0.75;
        for pair in [&both, &one] {
            let shell = ShellYaml { provider: Some("kota-local".into()), command: Some("kota-local".into()),
                model: Some("kota/auto".into()), effort: Some("off".into()), auto_route: Some(pair.into()), ..ShellYaml::default() };
            let text = compile_shell_yaml_text(&shell);
            assert!(text.contains("auto-route:\n"));
            assert!(text.contains(puppeteer_setup::STRING_COMMENTS));
            let written = parse_shell_yaml(&text).unwrap();
            assert_eq!(written.auto_route.as_ref().unwrap().group(), *pair, "{text}");
            assert_eq!(written, shell);
        }
        // A concrete model keeps the pair in the shell; switching back brings out the same pair.
        let mut shell = ShellYaml { provider: Some("kota-local".into()), command: Some("kota-local".into()),
            model: Some("fable/plain".into()), effort: Some("high".into()), auto_route: Some((&one).into()), ..ShellYaml::default() };
        let concrete = parse_shell_yaml(&compile_shell_yaml_text(&shell)).unwrap();
        assert_eq!(concrete.auto_route.as_ref().unwrap().group(), one);
        shell.model = Some("kota/auto".into());
        shell.effort = Some("off".into());
        assert_eq!(parse_shell_yaml(&compile_shell_yaml_text(&shell)).unwrap().auto_route.unwrap().group(), one);
    }

    #[test]
    fn a_local_manual_choice_round_trips_after_its_group_and_never_appears_without_one() {
        let pair = auto_route_group(("fable/reason", "high"), ("fable/plain", "off"));
        let plain = ShellYaml { provider: Some("kota-local".into()), command: Some("kota-local".into()), model: Some("kota/auto".into()),
            effort: Some("off".into()), auto_route: Some((&pair).into()), ..ShellYaml::default() };
        let manual = ShellYaml { auto_route_manual: local_rpc::auto_route::ShellManual::of(&pair, "model-2"), ..plain.clone() };
        let text = compile_shell_yaml_text(&manual);
        assert_eq!(text, compile_shell_yaml_text(&plain).replace("effort: off\n",
            "auto-route-manual:\n  model: \"fable/plain\"\n  effort: \"off\"\neffort: off\n"));
        assert_eq!(parse_shell_yaml(&text).unwrap(), manual);
        let orphan = ShellYaml { auto_route: None, ..manual.clone() };
        assert!(!compile_shell_yaml_text(&orphan).contains("auto-route-manual"));
        // A hero takes the agent's SHELL text without the choice; every other line stays.
        assert_eq!(without_agent_choices(&text), compile_shell_yaml_text(&plain));
        assert_eq!(without_agent_choices("model: kota/auto\nauto-route-manual: {model: a/b, effort: off}\nskills: []\n"),
            "model: kota/auto\nskills: []\n");
    }

    #[test]
    fn local_shell_text_round_trips_an_empty_group_without_enabling_routing() {
        let shell = ShellYaml { provider: Some("kota-local".into()), command: Some("kota-local".into()),
            model: Some("fable/plain".into()), effort: Some("high".into()), auto_route: Some(local_rpc::auto_route::ShellGroup {
                threshold: 0.85, default_model: "model-1".into(), models: Vec::new(),
            }), ..ShellYaml::default() };
        let text = compile_shell_yaml_text(&shell);
        assert!(text.contains(puppeteer_setup::STRING_COMMENTS));
        assert!(text.contains("  models: []\n"));
        let written = parse_shell_yaml(&text).unwrap();
        assert_eq!(written, shell);
        assert_eq!(shell_auto_route(&written, pty::agent::AgentCli::KotaLocal), None);
    }

    #[test]
    fn other_providers_never_write_an_auto_route_group_and_stay_byte_identical() {
        let pair = auto_route_group(("fable/reason", "high"), ("fable/plain", "off"));
        let manual = local_rpc::auto_route::ShellManual::of(&pair, "model-2");
        for provider in ["claude", "codex", "antigravity", "opencode", "pi", "kimi"] {
            let plain = ShellYaml { provider: Some(provider.into()), command: Some(provider.into()), model: Some("default".into()),
                effort: Some("high".into()), skills: vec!["frontend-design".into()], args: vec!["--fixture".into()], ..ShellYaml::default() };
            let carrying = ShellYaml { auto_route: Some((&pair).into()), auto_route_manual: manual.clone(), ..plain.clone() };
            let text = compile_shell_yaml_text(&carrying);
            assert_eq!(text, compile_shell_yaml_text(&plain), "{provider}");
            assert!(!text.contains("auto-route"), "{provider}");
        }
        // The exact pre-Auto-Route bytes for a terminal provider.
        let codex = ShellYaml { provider: Some("codex".into()), command: Some("codex".into()), model: Some("gpt-5.5".into()),
            effort: Some("high".into()), auto_route: Some((&pair).into()), auto_route_manual: manual, skills: vec!["frontend-design".into()], args: vec![], other_shells: BTreeMap::new() };
        assert_eq!(compile_shell_yaml_text(&codex), "# SHELL.yaml\nprovider: codex\ncommand: codex\ncwd: \"$KOTA_WORKTREE_ROOT\"\nmodel: gpt-5.5\neffort: high\nskills:\n  - \"frontend-design\"\nargs:\n  []\n");
    }

    #[test]
    fn agent_yaml_omits_shell_config_fields() {
        let shell = ShellYaml {
            provider: Some("codex".into()),
            command: Some("codex".into()),
            model: Some("gpt-5.5".into()),
            effort: Some("high".into()),
            auto_route: None,
            auto_route_manual: None,
            skills: strings(&["frontend-design"]),
            args: vec![],
            other_shells: BTreeMap::new(),
        };
        let request = TavernIncarnateHeroRequest {
            agent_id: "agent-123".into(),
            template_id: "hero-dex".into(),
            display_name: "Dex v. Kota".into(),
            name_fields: None,
            project_root: None,
            progress_id: None,
            profile: TavernHeroProfileDraft {
                hero_id: "hero-dex".into(),
                name: "Dex".into(),
                name_fields: None,
                provider: "codex".into(),
                model: "gpt-5.5".into(),
                effort: Some("high".into()),
                auto_route: None,
                avatar_id: Some("codex-blue".into()),
                skills: strings(&["frontend-design"]),
                ghost: "You are Dex.".into(),
                shell: "provider: codex\n".into(),
                archived: false,
                dismissed: false,
                kind: None,
                source: None,
            },
        };

        let yaml = compile_agent_yaml(&request, &shell, pty::agent::AgentCli::Codex, Some("s1"), None);
        assert!(yaml.contains("id: agent-123"));
        assert!(yaml.contains("display-name:"));
        assert!(yaml.contains("avatar-id:"));
        assert!(!yaml.contains("\nshell:"));
        assert!(!yaml.contains("\nprovider:"));
        assert!(!yaml.contains("\nmodel:"));
        assert!(!yaml.contains("\neffort:"));
        assert!(!yaml.contains("\nskills:"));
    }

    #[test]
    fn project_agent_launch_args_adds_workspace_scoped_resume() {
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Claude, &[]),
            strings(&["--continue", "--dangerously-skip-permissions"])
        );
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Codex, &[]),
            strings(&[
                "resume",
                "--last",
                "--dangerously-bypass-approvals-and-sandbox"
            ])
        );
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Antigravity, &[]),
            strings(&["--dangerously-skip-permissions"])
        );
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Opencode, &[]),
            strings(&["--continue", "--pure", "--dangerously-skip-permissions"])
        );
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Kimi, &[]),
            strings(&["--yolo"])
        );
    }

    #[test]
    fn project_agent_launch_args_preserves_explicit_session_args() {
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Claude, &strings(&["--resume", "abc"])),
            strings(&["--resume", "abc", "--dangerously-skip-permissions"])
        );
        assert_eq!(
            project_agent_launch_args(pty::agent::AgentCli::Codex, &strings(&["fork", "abc"])),
            strings(&["fork", "abc", "--dangerously-bypass-approvals-and-sandbox"])
        );
        assert_eq!(
            project_agent_launch_args(
                pty::agent::AgentCli::Antigravity,
                &strings(&["--conversation", "abc"])
            ),
            strings(&["--conversation", "abc", "--dangerously-skip-permissions"])
        );
        assert_eq!(
            project_agent_launch_args(
                pty::agent::AgentCli::Opencode,
                &strings(&["--session", "abc"])
            ),
            strings(&[
                "--session",
                "abc",
                "--pure",
                "--dangerously-skip-permissions"
            ])
        );
    }

    #[test]
    fn antigravity_args_drop_unsupported_model_flags_and_map_trust() {
        assert_eq!(
            normalize_args_for_cli(
                pty::agent::AgentCli::Antigravity,
                &strings(&[
                    "--model",
                    "old-model",
                    "--approval-mode",
                    "yolo",
                    "--skip-trust",
                ]),
            ),
            strings(&["--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn opencode_args_normalize_legacy_kimi_model_id() {
        assert_eq!(
            normalize_args_for_cli(
                pty::agent::AgentCli::Opencode,
                &strings(&["--model", "kimi-k2.6", "--pure"]),
            ),
            strings(&[
                "--model",
                "kimi-for-coding/k2p6",
                "--pure",
                "--dangerously-skip-permissions"
            ])
        );
    }

    #[test]
    fn opencode_model_option_normalizes_legacy_kimi_model_id() {
        let option =
            normalize_provider_model_option("opencode", model("kimi-k2.6", "kimi-k2.6", "test"));
        assert_eq!(option.id, "kimi-for-coding/k2p6");
        assert_eq!(option.label, "kimi-for-coding/k2p6");
    }

    #[test]
    fn sync_shell_launch_args_updates_claude_model_and_effort() {
        let mut shell = ShellYaml {
            model: Some("claude-sonnet-4-5".into()),
            effort: Some("high".into()),
            args: strings(&[
                "--model",
                "claude-opus-4-8",
                "--effort",
                "max",
                "--dangerously-skip-permissions",
            ]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Claude);

        assert_eq!(
            shell.args,
            strings(&[
                "--model",
                "claude-sonnet-4-5",
                "--effort",
                "high",
                "--dangerously-skip-permissions",
            ])
        );
    }

    #[test]
    fn sync_shell_launch_args_removes_default_model_and_empty_effort() {
        let mut shell = ShellYaml {
            model: Some("default".into()),
            effort: None,
            args: strings(&[
                "--model",
                "claude-opus-4-8",
                "--effort",
                "max",
                "--dangerously-skip-permissions",
            ]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Claude);

        assert_eq!(shell.args, strings(&["--dangerously-skip-permissions"]));
    }

    #[test]
    fn sync_shell_launch_args_updates_codex_reasoning_effort() {
        let mut shell = ShellYaml {
            model: Some("gpt-5.1-codex".into()),
            effort: Some("high".into()),
            args: strings(&[
                "--model",
                "gpt-5.0-codex",
                "--config",
                "sandbox_mode=\"danger-full-access\"",
                "--config",
                "model_reasoning_effort=\"xhigh\"",
                "--dangerously-bypass-approvals-and-sandbox",
            ]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Codex);

        assert_eq!(
            shell.args,
            strings(&[
                "--model",
                "gpt-5.1-codex",
                "--config",
                "sandbox_mode=\"danger-full-access\"",
                "--config",
                "model_reasoning_effort=\"high\"",
                "--dangerously-bypass-approvals-and-sandbox",
            ])
        );
    }

    #[test]
    fn sync_shell_launch_args_removes_default_codex_model_and_keeps_effort() {
        let mut shell = ShellYaml {
            model: Some("default".into()),
            effort: Some("xhigh".into()),
            args: strings(&[
                "--model",
                "gpt-5.5",
                "--config",
                "model_reasoning_effort=\"high\"",
                "--dangerously-bypass-approvals-and-sandbox",
            ]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Codex);

        assert_eq!(
            shell.args,
            strings(&[
                "--config",
                "model_reasoning_effort=\"xhigh\"",
                "--dangerously-bypass-approvals-and-sandbox",
            ])
        );
    }

    #[test]
    fn sync_shell_launch_args_updates_pi_model_and_thinking() {
        let mut shell = ShellYaml {
            model: Some("zai/glm-5.2".into()),
            effort: Some("xhigh".into()),
            args: strings(&[
                "--model=google/gemini-2.5-flash",
                "--thinking",
                "low",
                "--approve",
            ]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Pi);

        assert_eq!(
            shell.args,
            strings(&["--model", "zai/glm-5.2", "--thinking", "xhigh", "--approve"])
        );
    }

    #[test]
    fn sync_shell_launch_args_keeps_kimi_cli_default_model_unset() {
        let mut shell = ShellYaml {
            model: Some("default".into()),
            args: strings(&["--model", "custom-model", "--yolo"]),
            ..ShellYaml::default()
        };

        sync_shell_launch_args(&mut shell, pty::agent::AgentCli::Kimi);

        assert_eq!(shell.args, strings(&["--yolo"]));
    }

    #[test]
    fn bunshin_support_excludes_antigravity() {
        assert!(project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Claude
        ));
        assert!(project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Codex
        ));
        assert!(project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Opencode
        ));
        assert!(!project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Antigravity
        ));
        assert!(!project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Pi
        ));
        assert!(!project_agent_cli_supports_bunshin(
            pty::agent::AgentCli::Kimi
        ));
    }

    #[test]
    fn project_agent_display_name_reservation_matches_archive_semantics() {
        assert!(project_agent_status_reserves_display_name("active"));
        assert!(project_agent_status_reserves_display_name("archived"));
        assert!(project_agent_status_reserves_display_name("Archived"));
        assert!(!project_agent_status_reserves_display_name("legacy"));
        assert!(!project_agent_status_reserves_display_name("dismissed"));
        assert!(!project_agent_status_reserves_display_name(""));
    }

    #[test]
    fn auto_resume_requires_existing_provider_session_except_antigravity() {
        let root = temp_dir("auto-resume");
        let cwd = root.join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        assert!(!project_agent_auto_resume_available(
            pty::agent::AgentCli::Claude,
            &cwd
        ));
        assert!(!project_agent_auto_resume_available(
            pty::agent::AgentCli::Codex,
            &cwd
        ));
        assert!(!project_agent_auto_resume_available(
            pty::agent::AgentCli::Antigravity,
            &cwd
        ));
        assert!(!project_agent_auto_resume_available(
            pty::agent::AgentCli::Pi,
            &cwd
        ));
        assert!(!project_agent_auto_resume_available(
            pty::agent::AgentCli::Kimi,
            &cwd
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn latest_kimi_session_uses_canonical_cwd_and_main_wire_only() {
        let root = temp_dir("latest-kimi-session");
        let kimi_home = root.join("kimi-home");
        let cwd = root.join("agent-cwd");
        let matching = kimi_home.join("sessions/wd_match/session_kimi_match");
        let wrong = kimi_home.join("sessions/wd_wrong/session_kimi_wrong");
        fs::create_dir_all(matching.join("agents/main")).unwrap();
        fs::create_dir_all(wrong.join("agents/main")).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        fs::write(
            kimi_home.join("workspaces.json"),
            serde_json::json!({
                "version": 1,
                "workspaces": {
                    "wd_match": {"root": path_string(&cwd)},
                    "wd_wrong": {"root": path_string(&root.join("other-cwd"))}
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            matching.join("state.json"),
            serde_json::json!({"workDir": path_string(&cwd)}).to_string(),
        )
        .unwrap();
        fs::write(matching.join("agents/main/wire.jsonl"), "{}\n").unwrap();
        fs::write(
            wrong.join("state.json"),
            serde_json::json!({"workDir": path_string(&root.join("other-cwd"))}).to_string(),
        )
        .unwrap();
        fs::write(wrong.join("agents/main/wire.jsonl"), "{}\n{}\n").unwrap();

        assert_eq!(
            latest_kimi_session_id_in(&kimi_home, &cwd).unwrap(),
            Some("session_kimi_match".into())
        );

        fs::write(
            matching.join("state.json"),
            serde_json::json!({"cwd": path_string(&cwd)}).to_string(),
        )
        .unwrap();
        assert_eq!(
            latest_kimi_session_id_in(&kimi_home, &cwd).unwrap(),
            Some("session_kimi_match".into())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(unix)]
    fn skill_projection_prune_preserves_project_owned_skill_files() {
        let root = temp_dir("skill-projection");
        let claude_skills = root.join(".claude").join("skills");
        let account_skills = root.join("account-skills");
        let agents_skills = root.join(".agents").join("skills");
        fs::create_dir_all(claude_skills.join("nano-banana")).unwrap();
        fs::write(
            claude_skills.join("nano-banana").join("SKILL.md"),
            "project skill",
        )
        .unwrap();
        fs::create_dir_all(agents_skills.join("frontend-design")).unwrap();
        replace_symlink(
            Path::new("../../.agents/skills").join("frontend-design"),
            &claude_skills.join("frontend-design"),
        )
        .unwrap();

        prune_stale_kota_skill_links(
            &claude_skills,
            &[],
            &[&agents_skills],
            &["../../.agents/skills"],
        )
        .unwrap();

        assert!(claude_skills.join("nano-banana").join("SKILL.md").exists());
        assert!(!claude_skills.join("frontend-design").exists());
        assert!(!install_kota_skill_link(
            account_skills.join("nano-banana"),
            &claude_skills.join("nano-banana"),
            &[&account_skills],
            &[],
        )
        .unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(unix)]
    fn legacy_incarnation_worktree_migrates_project_files_under_agent_root() {
        let root = temp_dir("legacy-incarnation");
        run_git_plain(&root, &["init"]).unwrap();
        run_git_plain(&root, &["checkout", "-b", "main"]).unwrap();
        fs::write(root.join("CLAUDE.md"), "project claude\n").unwrap();
        fs::create_dir_all(root.join(".claude/skills/nano-banana")).unwrap();
        fs::write(
            root.join(".claude/skills/nano-banana/SKILL.md"),
            "project skill\n",
        )
        .unwrap();
        run_git_plain(&root, &["add", "."]).unwrap();
        run_git_plain(
            &root,
            &[
                "-c",
                "user.name=Kota Test",
                "-c",
                "user.email=kota@example.test",
                "commit",
                "-m",
                "init",
            ],
        )
        .unwrap();

        let cwd = root.join(".agent-workspaces/alice");
        ensure_agent_git_worktree(&root, &cwd, "kota/alice", "HEAD").unwrap();
        fs::write(cwd.join("agent.yaml"), "id: alice\ndisplay-name: Alice\n").unwrap();
        fs::write(cwd.join("SHELL.yaml"), "provider: claude\nskills: []\n").unwrap();
        fs::write(
            cwd.join("CLAUDE.md"),
            "# Alice\n\n<!-- kota:adapter:CLAUDE.md -->\n",
        )
        .unwrap();
        fs::remove_file(cwd.join(".claude/skills/nano-banana/SKILL.md")).unwrap();

        let ctx = IncarnationContext {
            project_root: root.clone(),
            source_dir: root.clone(),
            cwd: cwd.clone(),
            worktree_root: cwd.join("project-files"),
            shared_dir: project_memory_dir(&root),
            rules_dir: project_rules_dir(&root),
            project_id: Some("test".into()),
            project_remote: None,
            project_base_ref: "HEAD".into(),
        };
        migrate_legacy_incarnation_worktree(&ctx).unwrap();

        assert!(ctx.cwd.join("agent.yaml").is_file());
        assert!(ctx.cwd.join("CLAUDE.md").is_file());
        assert!(!ctx.cwd.join(".git").exists());
        assert!(ctx.worktree_root.join(".git").exists());
        assert_eq!(
            fs::read_to_string(ctx.worktree_root.join("CLAUDE.md")).unwrap(),
            "project claude\n"
        );
        assert!(ctx
            .worktree_root
            .join(".claude/skills/nano-banana/SKILL.md")
            .is_file());
        assert_eq!(git_status_short(&ctx.worktree_root).unwrap(), "");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    fn git_init_main(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        run_git_plain(dir, &["init"]).unwrap();
        run_git_plain(dir, &["checkout", "-b", "main"]).unwrap();
    }

    #[cfg(unix)]
    fn git_commit_all(dir: &Path, message: &str) -> String {
        run_git_plain(dir, &["add", "-A"]).unwrap();
        run_git_plain(
            dir,
            &[
                "-c",
                "user.name=Kota Test",
                "-c",
                "user.email=kota@example.test",
                "commit",
                "-m",
                message,
            ],
        )
        .unwrap();
        git_head(dir).unwrap()
    }

    // New recruit / incarnation is born from the project's local source HEAD,
    // not the remote-default baseline (origin/main), so an un-pushed local
    // commit is present in the fresh worktree instead of leaving it behind.
    #[test]
    #[cfg(unix)]
    fn incarnation_worktree_born_from_local_source_head_not_origin() {
        let root = temp_dir("incarnation-source-head");
        let source = root.join("source");
        git_init_main(&source);
        fs::write(source.join("f.txt"), "v1\n").unwrap();
        let origin_main = git_commit_all(&source, "c1");
        // pin origin/main at c1 as the remote-default baseline
        run_git_plain(
            &source,
            &["update-ref", "refs/remotes/origin/main", &origin_main],
        )
        .unwrap();
        // local source advances with an un-pushed commit
        fs::write(source.join("f.txt"), "v2\n").unwrap();
        let source_head = git_commit_all(&source, "c2 unpushed");
        assert_ne!(source_head, origin_main);

        // birth point = local source HEAD (the fix)
        let start_ref = git_head(&source).unwrap();
        let cwd = root.join(".agent-workspaces/alice/project-files");
        ensure_agent_git_worktree(&source, &cwd, "kota/alice", &start_ref).unwrap();

        assert_eq!(git_head(&cwd).unwrap(), source_head);
        assert_ne!(git_head(&cwd).unwrap(), origin_main);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(unix)]
    fn incarnation_worktree_initializes_empty_source_repo() {
        let root = temp_dir("incarnation-empty-source");
        let source = root.join("source");
        git_init_main(&source);
        run_git_plain(&source, &["config", "user.name", "Kota Test"]).unwrap();
        run_git_plain(&source, &["config", "user.email", "kota@example.test"]).unwrap();
        assert!(git_head(&source).is_err());

        let start_ref = ensure_source_git_head(&source).unwrap();
        let cwd = root.join(".agent-workspaces/alice/project-files");
        ensure_agent_git_worktree(&source, &cwd, "kota/alice", &start_ref).unwrap();

        assert_eq!(git_head(&source).unwrap(), start_ref);
        assert_eq!(git_head(&cwd).unwrap(), start_ref);
        let _ = fs::remove_dir_all(root);
    }

    // A kage bunshin is born from the body agent's current worktree HEAD, not
    // the project source HEAD; that commit is reachable from source_dir because
    // the body worktree shares its object store.
    #[test]
    #[cfg(unix)]
    fn kage_bunshin_worktree_born_from_body_head_not_source() {
        let root = temp_dir("bunshin-body-head");
        let source = root.join("source");
        git_init_main(&source);
        fs::write(source.join("f.txt"), "v1\n").unwrap();
        let source_head = git_commit_all(&source, "c1");
        // body agent worktree, then it advances on its own branch
        let body = root.join(".agent-workspaces/body/project-files");
        ensure_agent_git_worktree(&source, &body, "kota/body", &source_head).unwrap();
        fs::write(body.join("f.txt"), "body-work\n").unwrap();
        let body_head = git_commit_all(&body, "body commit");
        assert_ne!(body_head, source_head);

        // clone born from body worktree HEAD (the fix)
        let clone_start = git_head(&body).unwrap();
        let clone = root.join(".agent-workspaces/clone/project-files");
        ensure_agent_git_worktree(&source, &clone, "kota/clone", &clone_start).unwrap();

        assert_eq!(git_head(&clone).unwrap(), body_head);
        assert_ne!(git_head(&clone).unwrap(), source_head);
        let _ = fs::remove_dir_all(root);
    }

    // Uncommitted source changes are not in HEAD, so they must not leak into a
    // freshly born incarnation worktree.
    #[test]
    #[cfg(unix)]
    fn incarnation_worktree_excludes_uncommitted_source_changes() {
        let root = temp_dir("incarnation-dirty");
        let source = root.join("source");
        git_init_main(&source);
        fs::write(source.join("f.txt"), "v1\n").unwrap();
        let source_head = git_commit_all(&source, "c1");
        // uncommitted + untracked changes in source
        fs::write(source.join("f.txt"), "dirty\n").unwrap();
        fs::write(source.join("untracked.txt"), "new\n").unwrap();

        let start_ref = git_head(&source).unwrap();
        let cwd = root.join(".agent-workspaces/alice/project-files");
        ensure_agent_git_worktree(&source, &cwd, "kota/alice", &start_ref).unwrap();

        assert_eq!(git_head(&cwd).unwrap(), source_head);
        assert_eq!(git_status_short(&cwd).unwrap(), "");
        assert_eq!(fs::read_to_string(cwd.join("f.txt")).unwrap(), "v1\n");
        assert!(!cwd.join("untracked.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    // Same guarantee on the bunshin path: an un-saved edit in the body worktree
    // (common when forking a working agent) must not enter the clone.
    #[test]
    #[cfg(unix)]
    fn kage_bunshin_worktree_excludes_uncommitted_body_changes() {
        let root = temp_dir("bunshin-dirty");
        let source = root.join("source");
        git_init_main(&source);
        fs::write(source.join("f.txt"), "v1\n").unwrap();
        let source_head = git_commit_all(&source, "c1");
        let body = root.join(".agent-workspaces/body/project-files");
        ensure_agent_git_worktree(&source, &body, "kota/body", &source_head).unwrap();
        fs::write(body.join("f.txt"), "body-committed\n").unwrap();
        let body_head = git_commit_all(&body, "body commit");
        // uncommitted change in body
        fs::write(body.join("f.txt"), "body-dirty\n").unwrap();

        let clone_start = git_head(&body).unwrap();
        let clone = root.join(".agent-workspaces/clone/project-files");
        ensure_agent_git_worktree(&source, &clone, "kota/clone", &clone_start).unwrap();

        assert_eq!(git_head(&clone).unwrap(), body_head);
        assert_eq!(git_status_short(&clone).unwrap(), "");
        assert_eq!(
            fs::read_to_string(clone.join("f.txt")).unwrap(),
            "body-committed\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    // Existing-agent wake/ensure is idempotent: when cwd/.git exists the call
    // short-circuits, so the agent's committed work is never reset even if a
    // different start ref is passed.
    #[test]
    #[cfg(unix)]
    fn ensure_agent_git_worktree_idempotent_does_not_reset_existing() {
        let root = temp_dir("ensure-idempotent");
        let source = root.join("source");
        git_init_main(&source);
        fs::write(source.join("f.txt"), "v1\n").unwrap();
        let source_head = git_commit_all(&source, "c1");
        let cwd = root.join(".agent-workspaces/alice/project-files");
        ensure_agent_git_worktree(&source, &cwd, "kota/alice", &source_head).unwrap();

        // agent commits its own work in the worktree
        fs::write(cwd.join("f.txt"), "agent-work\n").unwrap();
        let agent_head = git_commit_all(&cwd, "agent commit");
        assert_ne!(agent_head, source_head);

        // second ensure (even with a different start ref) must be a no-op
        ensure_agent_git_worktree(&source, &cwd, "kota/alice", &source_head).unwrap();
        assert_eq!(git_head(&cwd).unwrap(), agent_head);
        assert_eq!(fs::read_to_string(cwd.join("f.txt")).unwrap(), "agent-work\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fresh_launch_args_strip_provider_resume_flags() {
        assert_eq!(
            fresh_project_agent_launch_args(
                pty::agent::AgentCli::Claude,
                &[
                    "--continue".into(),
                    "--model".into(),
                    "opus".into(),
                    "--session-id".into(),
                    "claude-session".into(),
                ],
            ),
            vec![
                "--model".to_string(),
                "opus".to_string(),
                "--dangerously-skip-permissions".to_string(),
            ],
        );
        assert_eq!(
            fresh_project_agent_launch_args(
                pty::agent::AgentCli::Codex,
                &[
                    "resume".into(),
                    "--last".into(),
                    "--model".into(),
                    "gpt-5.5".into(),
                ],
            ),
            vec![
                "--model".to_string(),
                "gpt-5.5".to_string(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ],
        );
        assert_eq!(
            fresh_project_agent_launch_args(
                pty::agent::AgentCli::Antigravity,
                &[
                    "--conversation".into(),
                    "agy-session".into(),
                    "--dangerously-skip-permissions".into(),
                ],
            ),
            vec!["--dangerously-skip-permissions".to_string()],
        );
        assert_eq!(
            fresh_project_agent_launch_args(
                pty::agent::AgentCli::Opencode,
                &[
                    "--session=opencode-session".into(),
                    "--model".into(),
                    "kimi".into(),
                ],
            ),
            vec![
                "--model".to_string(),
                "kimi".to_string(),
                "--pure".to_string(),
                "--dangerously-skip-permissions".to_string(),
            ],
        );
        assert_eq!(
            fresh_project_agent_launch_args(
                pty::agent::AgentCli::Kimi,
                &["--session".into(), "session_kimi".into(),],
            ),
            vec!["--yolo".to_string()],
        );
    }

    #[test]
    fn project_agent_session_reset_marker_blocks_auto_resume() {
        let root = temp_dir("agent-session-reset-marker");
        let cwd = root.join(".agent-workspaces").join("alice");
        fs::create_dir_all(&cwd).unwrap();

        assert!(!project_agent_session_reset_pending(&cwd));
        fs::write(
            cwd.join("agent.yaml"),
            "id: alice\nstatus: active\nsession-reset-at: 2026-06-18T00:00:00Z\n",
        )
        .unwrap();
        assert!(project_agent_session_reset_pending(&cwd));

        fs::write(
            cwd.join("agent.yaml"),
            "id: alice\nstatus: active\nsession-id: fresh-session\n",
        )
        .unwrap();
        assert!(!project_agent_session_reset_pending(&cwd));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn claude_project_dir_name_matches_project_storage() {
        assert_eq!(
            claude_project_dir_name(Path::new(
                "/Users/example/Workspaces/local_demo_2.1/.agent-workspaces/alice"
            )),
            "-Users-example-Workspaces-local-demo-2-1--agent-workspaces-alice"
        );
        let slug = "a".repeat(193);
        assert_eq!(
            claude_project_dir_name(Path::new(&format!("/local_{slug}_🌙"))),
            format!("-local-{slug}-fd0uri")
        );
    }

    #[test]
    fn latest_claude_session_id_picks_newest_jsonl() {
        let root = temp_dir("claude-sessions");
        let cwd = root.join("project").join(".agent-workspaces").join("alice");
        let storage = root.join("claude-projects");
        let project_storage = storage.join(claude_project_dir_name(&cwd));
        fs::create_dir_all(&project_storage).unwrap();

        fs::write(project_storage.join("old-session.jsonl"), "{}\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(project_storage.join("new-session.jsonl"), "{}\n").unwrap();

        assert_eq!(
            latest_claude_session_id_in(&storage, &cwd).unwrap(),
            Some("new-session".into())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn claude_resume_target_only_reports_a_definitely_missing_session() {
        let root = temp_dir("claude-resume-target");
        let config_dir = root.join(".claude");
        let cwd = root.join("project").join(".agent-workspaces").join("alice");
        let project_storage = config_dir
            .join("projects")
            .join(claude_project_dir_name(&cwd));
        fs::create_dir_all(&project_storage).unwrap();

        assert_eq!(
            claude_resume_target_availability_in(&config_dir, &cwd, "expired-session"),
            ResumeTargetAvailability::Unavailable
        );

        fs::write(project_storage.join("live-session.jsonl"), "{}\n").unwrap();
        assert_eq!(
            claude_resume_target_availability_in(&config_dir, &cwd, "live-session"),
            ResumeTargetAvailability::Resumable
        );

        fs::create_dir(project_storage.join("unknown-session.jsonl")).unwrap();
        assert_eq!(
            claude_resume_target_availability_in(&config_dir, &cwd, "unknown-session"),
            ResumeTargetAvailability::Unknown
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn latest_codex_session_id_filters_by_cwd_and_picks_newest() {
        let root = temp_dir("codex-sessions");
        let sessions = root.join("sessions");
        let cwd = root.join("workspace");
        let other_cwd = root.join("other-workspace");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&other_cwd).unwrap();

        fs::write(
            sessions.join("old.jsonl"),
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "old", "cwd": cwd.to_string_lossy() }
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            sessions.join("other.jsonl"),
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "other", "cwd": other_cwd.to_string_lossy() }
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            sessions.join("new.jsonl"),
            serde_json::json!({
                "type": "session_meta",
                "payload": { "meta": { "id": "new", "cwd": cwd.to_string_lossy() } }
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        assert_eq!(
            latest_codex_session_id_in(&sessions, &cwd).unwrap(),
            Some("new".into())
        );
        let _ = fs::remove_dir_all(root);
    }
}
