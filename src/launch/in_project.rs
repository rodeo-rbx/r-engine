//! What the crate `project` has of `launch`, which itself is in `motion`

use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;

use crate::{in_base::UnemulatedMode, project};

/// The engine options of a command line.
#[derive(Default, Debug, Clone)]
pub struct Args {
    pub offline: bool,
    pub roots: Vec<String>,
    pub project: Option<String>,
    pub place: Option<String>,
    pub viewport: Option<(f64, f64)>,
    pub scale: Option<f64>,
    pub mode: Option<String>,
    pub physics: Option<bool>,
    /// `--unemulated report|error` ([`crate::in_base::Options::unemulated`])
    pub unemulated: Option<UnemulatedMode>,
    pub run_context: Option<String>,
    pub studio: Option<bool>,
    /// `--http-enabled true|false` ([`crate::in_base::Options::http_enabled`])
    pub http_enabled: Option<bool>,
    /// `--identity <2|4|5>`: the script identity the harness's own code runs at, and in a play run at 4 or 5 its VM, the Studio VM
    /// ([`crate::in_base::Options::identity`])
    pub identity: Option<u8>,
    pub load_module: bool,
    pub load_string: bool,
    pub native: bool,
    pub player: Option<String>,
    pub device: Option<String>,
    pub place_id: Option<f64>,
    pub streaming: Option<f64>,
    pub camera: Option<(f64, f64)>,
    pub rotation_clipping: Option<String>,
    pub snapshots: Vec<String>,
    pub snapshot_dir: Option<String>,
    pub no_snapshots: bool,
    pub verbose: bool,
    pub repo: Option<String>,
    pub mounts: Vec<project::Mount>,
    /// `--rojo <file.project.json>`: a Rojo project file whose tree is mounted (read by `launch::prepare`)
    pub rojo: Option<String>,
    /// `--rojo-at Service/Name`: where a `--rojo` tree that is not a DataModel mounts
    pub rojo_at: Option<String>,
    /// `--place-file <file.rbxl|.rbxlx|.rbx>`: a place file loaded as the run's place.
    pub place_file: Option<String>,
    /// `--client-profile <preset|file.json|{json}>`, repeatable: the client profile's layers, later over earlier
    /// (`client_profile`)
    pub client_profiles: Vec<String>,
}

#[doc(hidden)]
pub fn size(key: &str, text: &str) -> Result<(f64, f64), String> {
    let (w, h) = text.split_once(['x', 'X']).ok_or_else(|| format!("{key} needs WxH"))?;
    let number = |text: &str| text.parse::<f64>().map_err(|_| format!("{key}: not a number"));
    Ok((number(w)?, number(h)?))
}

impl Args {
    /// Takes `key` (with the argument after it, `value`) when it is an engine option: the number of
    /// arguments it used (1 for a flag, 2 for an option with a value), None for other keys.
    pub fn accept(&mut self, key: &str, value: Option<&String>) -> Result<Option<usize>, String> {
        let need = || value.cloned().ok_or_else(|| format!("{key} needs a value"));
        let number = |text: String| text.parse::<f64>().map_err(|_| format!("{key}: not a number"));
        match key {
            "--offline" => self.offline = true,
            "--verbose" => self.verbose = true,
            "--no-snapshots" => self.no_snapshots = true,
            "--load-module" => self.load_module = true,
            "--load-string" => self.load_string = true,
            "--native" => self.native = true,
            "--roots" => self.roots = need()?.split(';').filter(|r| !r.is_empty()).map(str::to_string).collect(),
            "--project" => self.project = Some(need()?),
            "--place" => self.place = Some(need()?),
            "--viewport" => self.viewport = Some(size(key, &need()?)?),
            "--camera" => self.camera = Some(size(key, &need()?)?),
            "--scale" => self.scale = Some(number(need()?)?),
            "--mode" => self.mode = Some(need()?),
            "--physics" => self.physics = Some(match need()?.as_str() {
                "on" => true,
                "off" => false,
                _ => return Err("--physics must be on or off".into()),
            }),
            "--unemulated" => self.unemulated = Some(UnemulatedMode::parse(&need()?).ok_or("--unemulated must be report or error")?),
            "--run-context" => self.run_context = Some(need()?),
            "--studio" => {
                self.studio = Some(match need()?.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err("--studio must be true or false".into()),
                })
            }
            "--http-enabled" => {
                self.http_enabled = Some(match need()?.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err("--http-enabled must be true or false".into()),
                })
            }
            "--identity" => {
                self.identity = Some(match need()?.as_str() {
                    "2" => 2,
                    "4" => 4,
                    "5" => 5,
                    _ => return Err("--identity must be 2 (a game script's, the default), 4 (the command bar's) or 5 (a plugin's)".into()),
                })
            }
            "--player" => self.player = Some(need()?),
            "--device" => self.device = Some(need()?),
            "--place-id" => self.place_id = Some(number(need()?)?),
            "--streaming" => self.streaming = Some(number(need()?)?),
            "--rotation-clipping" => self.rotation_clipping = Some(need()?),
            "--snapshot" => self.snapshots.push(need()?),
            "--snapshot-dir" => self.snapshot_dir = Some(need()?),
            "--repo" => self.repo = Some(need()?),
            "--mount" => self.mounts.push(project::Mount::parse(&need()?, false)?),
            "--instance" => self.mounts.push(project::Mount::parse(&need()?, true)?),
            "--rojo" => self.rojo = Some(need()?),
            "--rojo-at" => self.rojo_at = Some(need()?),
            "--place-file" => self.place_file = Some(need()?),
            "--client-profile" => self.client_profiles.push(need()?),
            _ => return Ok(None),
        }
        Ok(Some(if matches!(key, "--offline" | "--verbose" | "--no-snapshots" | "--load-module" | "--load-string" | "--native") { 1 } else { 2 }))
    }
}

/// `args` with every `--key=value` as `--key` `value` (the first `=` splits; values may hold more), so
/// both spellings parse alike: callers join values that start with "-" (a negative number) to their key.
pub fn split_equals(args: &[String]) -> Vec<String> {
    args.iter()
        .flat_map(|arg| match arg.strip_prefix("--").and_then(|rest| rest.split_once('=')) {
            Some((key, value)) if !key.is_empty() => vec![format!("--{key}"), value.to_string()],
            _ => vec![arg.clone()],
        })
        .collect()
}

/// The engine options of `args`; other arguments are skipped one at a time.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut result = Args::default();
    let mut index = 0;
    while index < args.len() {
        index += result.accept(&args[index], args.get(index + 1))?.unwrap_or(1);
    }
    Ok(result)
}

/// R_INTERFACE_STATE_DIR / R_INTERFACE_CACHE_DIR when relative, made absolute (from the current directory): a service
/// runs in its state dir, where a relative one would name another directory.
fn relative_state_variables() -> Vec<(&'static str, PathBuf)> {
    ["R_INTERFACE_STATE_DIR", "R_INTERFACE_CACHE_DIR"]
        .into_iter()
        .filter_map(|name| {
            let value = std::env::var_os(name).filter(|value| !value.is_empty() && Path::new(value).is_relative())?;
            Some((name, std::path::absolute(value).ok()?))
        })
        .collect()
}

/// Environment variables naming a file or folder the client chose: the recorded clock, the engine dump and the profile
/// outputs. A service runs in its state dir, where a relative value would name another file than the client meant.
const CLIENT_PATH_VARIABLES: [&str; 6] =
    ["R_INTERFACE_ENGINE_DUMP", "R_INTERFACE_CLOCK", "R_INTERFACE_BOUNDARY_PROFILE", "R_INTERFACE_LUAU_PROFILE", "R_INTERFACE_LUAU_ALLOC_PROFILE", "R_ENGINE_PROFILE_OUT"];

/// The per-user cache roots and temporary folders. The OS, Rust's temp-folder lookup and child processes read them, so
/// the service must see the client's folders, and two clients in different folders must not share a service key.
const USER_FOLDER_VARIABLES: [&str; 8] = ["LOCALAPPDATA", "HOME", "XDG_CACHE_HOME", "APPDATA", "USERPROFILE", "TMP", "TEMP", "TMPDIR"];

/// The absolute form of a path the client passes to a service or worker, or `None` when it cannot be made absolute.
///
/// The cache lookup ignores a relative per-user folder, but a service or worker runs in the state dir, where the same
/// relative spelling would name another folder than the client meant. So these values are resolved against the client's
/// current folder before they are forwarded. That cannot turn an ignored folder into the cache: the state dir is pinned
/// by then (see `resolve_standalone_state`), and a later lookup returns the pinned folder.
#[doc(hidden)]
pub fn resolve_path_variable(value: OsString) -> Option<OsString> {
    std::path::absolute(value).ok().map(PathBuf::into_os_string)
}

/// `list` (a PATH-style list) with each relative directory made absolute, or `None` when one cannot be.
///
/// A worker runs in the state dir, so a relative PATH entry would lead somewhere else there. What an empty entry means
/// differs by platform and variable, so `empty_is_current` selects the search rule:
/// - Unix searches the current folder for an empty entry, so it becomes the client's folder (as an absolute path).
/// - Windows has no such rule: `Command` skips an empty entry and never searches the current folder, and a project
///   file must not stand in for the worker. The entry stays empty; made absolute it would become a searched folder.
#[doc(hidden)]
pub fn absolute_path_list(list: &OsStr, empty_is_current: bool) -> Option<OsString> {
    let mut directories = Vec::new();
    for directory in std::env::split_paths(list) {
        let is_empty = directory.as_os_str().is_empty();
        if is_empty && !empty_is_current {
            directories.push(directory);
            continue;
        }
        let directory = if is_empty { PathBuf::from(".") } else { directory };
        directories.push(std::path::absolute(directory).ok()?);
    }
    std::env::join_paths(directories).ok()
}

/// The relative state directories, and, for a standalone binary, all environment paths and worker paths.
/// The service key and environment use the same values before its working directory changes.
#[doc(hidden)]
pub fn path_variables() -> Vec<(&'static str, OsString)> {
    let mut variables: Vec<(&'static str, OsString)> = Vec::new();
    for (name, path) in relative_state_variables() {
        variables.push((name, path.into_os_string()));
    }
    // the default client profile's files, from the client's folder (its presets and inline JSON as they are)
    if let Some(spec) = std::env::var(crate::client_profile::ENV).ok().filter(|spec| !spec.trim().is_empty()) {
        variables.push((crate::client_profile::ENV, crate::client_profile::absolute_spec(&spec).into()));
    }
    if crate::is_standalone_binary() {
        for name in CLIENT_PATH_VARIABLES.into_iter().chain(USER_FOLDER_VARIABLES) {
            let Some(value) = std::env::var_os(name).filter(|value| !value.is_empty()) else { continue };
            if let Some(value) = resolve_path_variable(value) {
                variables.push((name, value));
            }
        }
        // These are lists, so each directory is resolved, not the list as one path. Node ignores an empty NODE_PATH
        // entry on every platform, while PATH searches it as the current folder on Unix only.
        for (name, empty_is_current) in [("PATH", !cfg!(windows)), ("NODE_PATH", false)] {
            if let Some(list) = std::env::var_os(name).and_then(|list| absolute_path_list(&list, empty_is_current)) {
                variables.push((name, list));
            }
        }
        // Windows: the client resolves the worker once and forwards an absolute path or the lookup failure, so a copied
        // service never searches beside its own executable. Unix: a bare name stays bare, for native search against this PATH.
        #[cfg(feature = "bundles")]
        variables.extend(crate::project::model_assets::worker_variables());
    }
    variables
}

/// A variable name as the platform compares it: Windows environment names are case-insensitive, so two spellings must
/// collapse to one entry. Unix names stay as they are.
#[doc(hidden)]
pub fn environment_name(name: OsString) -> OsString {
    if cfg!(windows) { name.to_ascii_uppercase() } else { name }
}

/// The full environment a standalone worker receives, which is also what its service is started with and what the
/// service key hashes. Using one value for all three keeps a direct run and a served run in agreement for any variable,
/// including ones only a custom worker reads, and a different environment selects a different service.
///
/// Only the variables r-engine knows to hold paths are resolved against the client's folder (the ones in `path_variables`).
/// Every other value is passed unchanged: r-engine cannot tell a path from any other text, so a relative path in an unknown
/// variable is read from the worker's working folder, the state dir, both directly and through a service.
#[doc(hidden)]
pub fn worker_environment() -> Vec<(OsString, OsString)> {
    let mut variables: rustc_hash::FxHashMap<OsString, OsString> = std::env::vars_os().map(|(name, value)| (environment_name(name), value)).collect();
    for (name, value) in path_variables() {
        variables.insert(environment_name(name.into()), value);
    }
    // A flag-only service has its state from `--state-dir`, not from the environment: name it for the worker so the
    // service and a client that sets the same variable agree.
    let state = crate::state_dir(&crate::default_repo());
    variables.insert("R_INTERFACE_STATE_DIR".into(), state.into_os_string());
    let mut list: Vec<(OsString, OsString)> = variables.into_iter().collect();
    crate::sort::by(&mut list, |(a, _), (b, _)| a.cmp(b));
    list
}
