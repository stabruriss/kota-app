//! Starting a harness with Kota's three hooks. Nothing here writes the user's own harness settings,
//! and nothing stops a launch: what goes wrong is logged and the harness starts without hooks.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;
use crate::pty::agent::{shell_single_quote, toml_basic_string};

/// Seconds a harness waits for one hook.
const TIMEOUT: u8 = 3;
/// How long Codex may take in all to say which hooks it trusts.
const ASK_WAIT: Duration = Duration::from_secs(10);

/// How the seat is about to be started.
pub(crate) struct Seat<'a> {
    pub(crate) harness: &'static str,
    pub(crate) home: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) program: &'a str,
    pub(crate) path: &'a str,
    /// Its arguments without hooks.
    pub(crate) args: &'a [String],
    /// Runs a command such as `codex exec`, not a session.
    pub(crate) subcommand: bool,
}

/// The arguments to put ahead of the seat's own. None with the switch off.
pub(crate) fn args(seat: &Seat) -> Vec<String> {
    prepare(seat).unwrap_or_else(|error| {
        crate::kota_debug_log(&format!(
            "[harness-hooks] {} in {} starts without hooks: {error}",
            seat.harness,
            seat.cwd.display()
        ));
        Vec::new()
    })
}

fn prepare(seat: &Seat) -> Result<Vec<String>, String> {
    let on = enabled();
    let exe = std::env::current_exe().ok();
    let command = hook_command(seat.home, exe.as_deref().and_then(Path::parent), seat.harness);
    let hook = json!({"type": "command", "command": command, "timeout": TIMEOUT});
    let mentions = |what: &str| seat.args.iter().any(|arg| arg.contains(what));
    match seat.harness {
        "antigravity" => {
            let group = json!({"SessionStart": [hook], "PreInvocation": [hook], "Stop": [hook]});
            set_antigravity_group(seat.cwd, on.then_some(group))?;
            Ok(Vec::new())
        }
        // `--settings` is taken once: the user's own stays.
        "claude" if on && !seat.subcommand && !mentions("--settings") => {
            let entry = json!([{"hooks": [hook]}]);
            let settings = json!({"hooks": {"SessionStart": entry, "UserPromptSubmit": entry, "Stop": entry}});
            Ok(vec!["--settings".into(), settings.to_string()])
        }
        // A hook setting of the user's own could undo the trust below, and Codex would open with a
        // review dialog.
        "codex" if on && !seat.subcommand && !mentions("hooks") => codex_args(seat, &command),
        _ => Ok(Vec::new()),
    }
}

/// Says nothing to the harness and always succeeds, whatever `hook-status` does. It runs the helper
/// of the App that launches the seat: the shared script in `~/Kota/bin` follows whichever Kota
/// started last, which may be one without `hook-status`. Only without a bundled one (a development
/// run) is that script used.
pub(super) fn hook_command(home: &Path, app_dir: Option<&Path>, harness: &str) -> String {
    let program = app_dir
        .and_then(bundled_agent_bus)
        .unwrap_or_else(|| home.join("Kota").join("bin").join("kota-agent-bus"));
    format!(
        "{} hook-status {harness} >/dev/null 2>&1 || true",
        shell_single_quote(&program.to_string_lossy())
    )
}

/// Where an App bundle keeps `kota-agent-bus`, as the shared script looks for it.
fn bundled_agent_bus(app_dir: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let triple = format!("kota-agent-bus-{}-apple-darwin", std::env::consts::ARCH);
    let resources = app_dir.join("..").join("Resources");
    [app_dir.join("kota-agent-bus"), resources.join("kota-agent-bus"), app_dir.join(&triple), resources.join(&triple)]
        .into_iter()
        .find(|path| fs::metadata(path).is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0))
        .map(|path| fs::canonicalize(&path).unwrap_or(path))
}

/// Codex runs a hook only with the hash it computes itself, so it is asked for the hash and then
/// whether it trusts the result. Its answer holds until Codex is updated or Kota starts again.
fn codex_args(seat: &Seat, command: &str) -> Result<Vec<String>, String> {
    static ANSWER: Mutex<Option<(String, Result<Vec<String>, String>)>> = Mutex::new(None);
    let version = fs::canonicalize(seat.program)
        .and_then(fs::metadata)
        .ok()
        .and_then(|program| crate::file_preview::metadata_version(&program))
        .ok_or("no program file")?;
    // Held while asking: seats starting together share one answer.
    let mut answer = ANSWER.lock().unwrap_or_else(PoisonError::into_inner);
    match answer.as_ref() {
        Some((asked, told)) if *asked == version => told.clone(),
        _ => {
            let told = trusted_codex_args(seat, command);
            *answer = Some((version, told.clone()));
            told
        }
    }
}

fn trusted_codex_args(seat: &Seat, command: &str) -> Result<Vec<String>, String> {
    let deadline = Instant::now() + ASK_WAIT;
    let mut args = Vec::new();
    for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
        let command = toml_basic_string(command);
        args.push("-c".to_string());
        args.push(format!(
            "hooks.{event}=[{{hooks=[{{type=\"command\",command=\"{command}\",timeout={TIMEOUT}}}]}}]"
        ));
    }
    let state = codex_hooks(seat, &args, command, deadline)?
        .iter()
        .map(|hook| {
            let text = |key: &str| hook[key].as_str().map(toml_basic_string).ok_or("no hash");
            Ok(format!("\"{}\"={{trusted_hash=\"{}\"}}", text("key")?, text("currentHash")?))
        })
        .collect::<Result<Vec<_>, String>>()?;
    args.push("-c".into());
    args.push(format!("hooks.state={{{}}}", state.join(",")));
    if codex_hooks(seat, &args, command, deadline)?.iter().any(|hook| hook["trustStatus"] != "trusted") {
        return Err("not trusted".into());
    }
    Ok(args)
}

/// Our three hooks as `codex <args>` lists them. The process is gone when this returns.
fn codex_hooks(seat: &Seat, args: &[String], command: &str, deadline: Instant) -> Result<Vec<Value>, String> {
    use std::os::unix::process::CommandExt;

    struct Ended(Child);
    impl Drop for Ended {
        fn drop(&mut self) {
            // It ends by itself once its input is closed.
            drop(self.0.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(1);
            while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }

    let mut codex = Command::new(seat.program);
    codex.args(args).arg("app-server").current_dir(seat.cwd);
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_none_or(|key| !crate::pty::agent::local_rpc_inherits_environment(key)) {
            codex.env_remove(key);
        }
    }
    codex.env("PATH", seat.path).process_group(0);
    codex.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut codex = Ended(codex.spawn().map_err(|err| err.to_string())?);

    let (send, answers) = mpsc::channel();
    let output = BufReader::new(codex.0.stdout.take().ok_or("no output")?);
    std::thread::spawn(move || {
        for line in output.split(b'\n').map_while(Result::ok) {
            if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                if send.send(message).is_err() {
                    break;
                }
            }
        }
    });
    let mut input = codex.0.stdin.take().ok_or("no input")?;
    let mut say = |message: Value| input.write_all(format!("{message}\n").as_bytes()).map_err(|err| err.to_string());
    let answer = |id: u8| loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let message = answers.recv_timeout(left).map_err(|_| "no answer from codex app-server")?;
        if message["id"] == id {
            return Ok::<Value, String>(message);
        }
    };
    say(json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "kota", "title": "Kota", "version": env!("CARGO_PKG_VERSION")}}}))?;
    answer(1)?;
    say(json!({"method": "initialized"}))?;
    say(json!({"id": 2, "method": "hooks/list", "params": {"cwds": [seat.cwd.to_string_lossy()]}}))?;
    let listed = answer(2)?;
    let ours: Vec<Value> = listed["result"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|folder| folder["hooks"].as_array().into_iter().flatten())
        .filter(|hook| hook["command"] == command)
        .cloned()
        .collect();
    if ours.len() == 3 {
        Ok(ours)
    } else {
        Err(format!("codex lists {} of 3 hooks", ours.len()))
    }
}
