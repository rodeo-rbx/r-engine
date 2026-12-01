//! What a command line asks of an engine: the engine options every command takes, read from
//! arguments ([`parse`], or [`Args::accept`] inside a host's own parser), and the [`Options`],
//! project roots and mounts they come to ([`prepare`]).
//!
//!   [--roots "<dir>;<dir>"] [--project <dir>] [--place <place name>]
//!   [--mount Service/Name=<dir|file>]... [--instance Service/Name=<ClassName>]...
//!   [--rojo <file.project.json> [--rojo-at Service/Name]]
//!   [--place-file <file.rbxl|.rbxlx|.rbx>]
//!   [--snapshot <place.rbxl|.rbxlx|Service.rbxm|.rbxmx|.rbx>]... [--snapshot-dir <dir>] [--no-snapshots] [--viewport WxH]
//!   [--scale S] [--camera WxH] [--rotation-clipping enabled|disabled] [--mode edit|play] [--physics on|off] [--unemulated report|error]
//!   [--run-context client|server|loopback] [--client-profile <preset|file.json|{json}>]... [--player Name]
//!   [--device desktop|touch|gamepad|phone] [--place-id N] [--streaming R] [--offline] [--native] [--verbose]
//!   [--repo <dir>]
//!
//! The project's Rojo roots are `--roots`; without them there is no project (a run of the
//! harness and its mounts alone), and `--project` only names the project's folder.
//! `--mount` / `--instance` (in order, after the roots) place a directory, file or instance at an
//! instance path (r-interface's cli/rojo.mjs translates Rojo project files into them); with
//! mounts and no `--roots` there is no implicit project. `--rojo <file.project.json>` mounts a Rojo
//! project file's tree where the roots would mount ([`crate::startup::rojo`]; a tree that is not a DataModel at
//! ReplicatedStorage/<project name>, or at `--rojo-at Service/Name`), before the `--mount`s; it takes the
//! place of `--roots` (the two are refused together), and its folder is the place's root for what is
//! looked up by a root ([`crate::startup::mount::ProjectSpec::place_roots`]). Content naming a relative local path
//! (`output/x.mesh`) is read from the project's folder: `--project`, else the folder holding the `--rojo`
//! file, else the folder holding the first root, else the current directory ([`Options::project`]).
//! Everything about the emulated client and player is the client profile ([`client_profile`]): `--client-profile`
//! layers over R_ENGINE_CLIENT_PROFILE's, and `--player`, `--device`, `--viewport`, `--camera`, `--place-id` and `--streaming`
//! write fields of it. A layer that is a JSON array is a loopback run's roster, one real client an entry; an entry's `joinAt`
//! (seconds of the server's simulated time) has its player join the session in progress then ([`client_profile::roster`]).
//! Environment: R_INTERFACE_CAMERA / R_INTERFACE_PLACE_ID / R_INTERFACE_PLAYER / R_INTERFACE_PLAYER_ID / R_INTERFACE_PLAYER_DISPLAY /
//! R_ENGINE_DEVICE write fields of the profile below the command line's; R_INTERFACE_ROTATION_CLIPPING / R_INTERFACE_VERBOSE stand in for the
//! flags, and R_ENGINE_LOCALIZED_PLACES / R_ENGINE_MATCH_PLACES add places to the work clock's place prices
//! ([`crate::startup::cost::PlacePrices::with`]).

use std::{path::{Path, PathBuf}, rc::Rc};

use super::{Engine, Options, RunContext, project};

#[doc(hidden)]
pub use r_engine_project::launch::in_base;
#[doc(hidden)]
pub use r_engine_project::launch::in_project;
pub use in_base::absolute;
pub use in_project::{Args, parse, split_equals};
#[doc(hidden)]
pub use in_project::{
    absolute_path_list, environment_name, path_variables, resolve_path_variable, worker_environment,
};

/// `R_ENGINE_UNEMULATED`, a run's `--unemulated` where the flag is not passed: unset or empty is report. Any other value than
/// the two is refused, so that a misspelt `error` does not run as report.
#[doc(hidden)]
pub fn unemulated_variable(value: Option<&str>) -> Result<crate::startup::UnemulatedMode, String> {
    match value.filter(|value| !value.trim().is_empty()) {
        None => Ok(crate::startup::UnemulatedMode::Report),
        Some(value) => crate::startup::UnemulatedMode::parse(value).ok_or_else(|| format!("R_ENGINE_UNEMULATED must be report or error, not {value:?}")),
    }
}

/// What a run needs from its arguments: the engine options, project roots, snapshot directory and
/// mounts.
pub struct Prepared {
    pub options: Options,
    pub roots: Vec<String>,
    pub snapshot_dir: Option<String>,
    /// --mount / --instance, relative paths resolved
    pub mounts: Vec<project::Mount>,
    /// `--rojo`'s project tree, mounted where the roots would mount ([`crate::startup::mount::ProjectSpec::rojo`])
    pub rojo: Option<crate::startup::rojo::Tree>,
    /// `--place-file`, absolute ([`crate::startup::mount::ProjectSpec::place`])
    pub place_file: Option<String>,
}

impl Prepared {
    /// The folders the run's place is looked up by ([`crate::startup::mount::place_roots`])
    pub fn place_roots(&self) -> Vec<String> {
        crate::startup::mount::place_roots(&self.roots, self.rojo.as_ref())
    }
}

/// main.luau's option handling: engine options, roots and snapshots of `args`. `default_repo` is
/// the host's checkout when `--repo` is not given ([`Options::repo`]).
pub fn prepare(args: &Args, default_repo: &Path) -> Result<Prepared, String> {
    let repo = args.repo.as_ref().map(PathBuf::from).unwrap_or_else(|| default_repo.to_path_buf());
    // runs need state, so report a missing standalone cache before preparing the engine
    crate::startup::try_state_dir(&repo)?;
    if args.rojo.is_none() && args.rojo_at.is_some() {
        return Err("--rojo-at places a Rojo project: it needs --rojo <file.project.json>".into());
    }
    if args.rojo.is_some() && !args.roots.is_empty() {
        return Err("--rojo and --roots both name the project's sources: pass one (a Rojo project file maps every folder it mounts)".into());
    }
    if args.place_file.is_some() && (args.rojo.is_some() || !args.roots.is_empty()) {
        return Err("--place-file is the whole place: pass it without --rojo or --roots (build a project into a place file first: rojo build <project> -o <file.rbxl>)".into());
    }
    let place_file = args.place_file.as_deref().map(absolute);
    if let Some(file) = &place_file
        && !Path::new(file).is_file()
    {
        return Err(format!("--place-file {file}: no such file"));
    }
    // The Rojo project file's tree, read here (a run prepared ahead notes the files read from here on: record/prepare.rs)
    let rojo = args.rojo.as_deref().map(|file| crate::startup::rojo::Tree::read(Path::new(file), args.rojo_at.as_deref())).transpose()?;
    // Studio snapshots: the ones named (--snapshot-dir / --snapshot)
    let snapshot_dir = args.snapshot_dir.as_ref().map(|d| absolute(d));
    // Options::project: the project named, else the first root's folder, else here
    let project_dir = args.project.as_deref().map(|dir| PathBuf::from(absolute(dir)));
    // Without --roots there is no project: the run has its harness and mounts alone
    let roots: Vec<String> = args.roots.iter().map(|r| absolute(r)).collect();
    let project_dir = project_dir
        .or_else(|| rojo.as_ref().map(|tree| PathBuf::from(tree.folder())))
        .or_else(|| place_file.as_deref().and_then(|file| Path::new(file).parent()).map(Path::to_path_buf))
        .or_else(|| roots.first().and_then(|root| Path::new(root).parent()).map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok());
    // (a Rojo project's folder stands for the place's root where a place is looked up)
    let place_roots = crate::startup::mount::place_roots(&roots, rojo.as_ref());

    let rotation_clipping = args
        .rotation_clipping
        .clone()
        .or_else(|| crate::startup::env_track::var(crate::startup::env_track::Key::R_INTERFACE_ROTATION_CLIPPING))
        .unwrap_or_else(|| "enabled".into());
    if rotation_clipping != "enabled" && rotation_clipping != "disabled" {
        return Err("rotation-clipping must be enabled or disabled".into());
    }
    let mode = args.mode.clone().unwrap_or_else(|| "edit".into());
    let run_context = args.run_context.as_deref().map(RunContext::parse).transpose()?.unwrap_or_default();
    let place_prices = crate::startup::cost::PlacePrices::default().with(crate::startup::env_track::var(crate::startup::env_track::Key::R_ENGINE_LOCALIZED_PLACES).as_deref(), crate::startup::env_track::var(crate::startup::env_track::Key::R_ENGINE_MATCH_PLACES).as_deref())?;
    // A Studio Play-mode server: no local player, and no edit-mode server (Studio's edit DataModel is
    // both sides at once)
    if run_context == RunContext::Edit && mode != "edit" {
        return Err("--run-context edit needs --mode edit".into());
    }
    // A server and its client (src/loopback): a play session's two sides
    if run_context == RunContext::Loopback && mode == "edit" {
        return Err("--run-context loopback needs --mode play".into());
    }
    if run_context == RunContext::Server {
        if mode == "edit" {
            return Err("--run-context server needs --mode play".into());
        }
        if args.player.is_some() {
            return Err("--player names the local player; a server has none (a harness adds its players)".into());
        }
    }
    let (profile, names_player, roster) = client_profiles(args, &place_roots)?;
    // (a roster is the real clients of a server's play session: a loopback run's)
    if roster.is_some() && run_context != RunContext::Loopback {
        return Err("a --client-profile roster (a JSON array of client profiles) lists a loopback run's clients: pass --run-context loopback".into());
    }
    // (Roblox's default player scripts come from a server to its client: player_scripts.rs)
    if profile.player_scripts == Some(true) && run_context != RunContext::Loopback {
        return Err("client profile playerScripts: Roblox's default player scripts come from a server to its client: pass --run-context loopback".into());
    }
    let local_player = match run_context {
        RunContext::Server => false,
        // Studio's edit DataModel has no player (Players is empty and LocalPlayer nil for a plugin or the command bar
        // outside Team Create; not measured: a headless session has no edit DataModel); a command line that names one
        // (`--player`, or a `--client-profile` with identity.name) gives the run one all the same
        RunContext::Edit => names_player,
        RunContext::Client | RunContext::Loopback => true,
    };
    let defaults = Options::default();
    let options = Options {
        offline: args.offline,
        clips_descendants_supports_rotation: rotation_clipping == "enabled",
        pixel_scale: args.scale.unwrap_or(1.5),
        mode,
        run_context,
        studio: args.studio.unwrap_or(true),
        http_enabled: args.http_enabled,
        physics: args.physics.unwrap_or(defaults.physics),
        unemulated: match args.unemulated {
            Some(mode) => mode,
            None => unemulated_variable(crate::startup::env_track::var(crate::startup::env_track::Key::R_ENGINE_UNEMULATED).as_deref())?,
        },
        identity: args.identity.unwrap_or(2),
        explicit_identity: args.identity.is_some(),
        load_module: args.load_module,
        load_string: args.load_string,
        native: args.native,
        verbose: args.verbose || crate::startup::env_track::var(crate::startup::env_track::Key::R_INTERFACE_VERBOSE).as_deref() == Some("1"),
        local_player,
        profile,
        roster: roster.unwrap_or_default(),
        clock_tape: defaults.clock_tape.clone(),
        place_name: args.place.clone().unwrap_or_else(|| "Place1".into()),
        repo: repo.clone(),
        project: project_dir,
        place_prices,
        clock_probe: None,
    };
    let mounts = args
        .mounts
        .iter()
        .map(|mount| match &mount.target {
            project::MountTarget::Path(path) => project::Mount { target: project::MountTarget::Path(absolute(path)), ..mount.clone() },
            _ => mount.clone(),
        })
        .collect();
    Ok(Prepared { options, roots, snapshot_dir, mounts, rojo, place_file })
}

/// The flags that write a field of the client profile, and the field: `--player` and the rest are shorthands for it.
pub const PROFILE_FLAGS: [(&str, &str); 6] = [
    ("--player", "identity.name"),
    ("--device", "device.kind"),
    ("--viewport", "device.viewport"),
    ("--camera", "device.camera"),
    ("--place-id", "game.placeId"),
    ("--streaming", "game.streamingTargetRadius"),
];

/// The environment variables that write a field of the client profile, and the field (below every command-line layer).
pub const PROFILE_VARIABLES: [(&str, &str); 6] = [
    ("R_INTERFACE_PLAYER", "identity.name"),
    ("R_INTERFACE_PLAYER_ID", "identity.userId"),
    ("R_INTERFACE_PLAYER_DISPLAY", "identity.displayName"),
    ("R_INTERFACE_PLACE_ID", "game.placeId"),
    ("R_INTERFACE_CAMERA", "device.camera"),
    ("R_ENGINE_DEVICE", "device.kind"),
];

/// `value` at the dotted `path` of a new JSON object
fn at_path(path: &str, value: serde_json::Value) -> serde_json::Value {
    path.rsplit('.').fold(value, |inner, key| serde_json::json!({ key: inner }))
}

/// The run's client profile ([`crate::startup::client_profile`]) from `args` and the environment, and whether the command line
/// names the player (`--player`, or identity.name in a `--client-profile`). Its layers, each over the ones before it:
///
/// 1. `R_ENGINE_CLIENT_PROFILE`'s layers;
/// 2. the environment's shorthands ([`PROFILE_VARIABLES`]: R_INTERFACE_PLAYER, R_INTERFACE_PLAYER_ID, R_INTERFACE_PLAYER_DISPLAY, R_INTERFACE_PLACE_ID,
///    R_INTERFACE_CAMERA, R_ENGINE_DEVICE);
/// 3. the command line's `--client-profile` layers, in their order;
/// 4. the command line's flags ([`PROFILE_FLAGS`]: --player, --device, --viewport, --camera, --place-id, --streaming).
///
/// The command line wins over the environment. A flag that sets a field a `--client-profile` file or inline JSON sets to
/// another value is refused, naming both: one command line saying two things of one field is a mistake. A preset is a
/// default the flags go over (`--client-profile phone --viewport 1170x2532` is a phone of that screen). Fields still unset then take the
/// project's: the place id (r-interface.json `placeIds`, a declared place id) and the streaming radius (r-interface.json
/// `streamingTargetRadius`).
pub fn client_profile(args: &Args, place_roots: &[String]) -> Result<(crate::startup::client_profile::ClientProfile, bool), String> {
    client_profiles(args, place_roots).map(|(profile, names_player, _)| (profile, names_player))
}

/// [`client_profile`], and a loopback run's other real clients when a `--client-profile` layer is a roster (a JSON array of
/// profiles, [`crate::startup::client_profile::roster`]): the profile is then the roster's first client's, and the list the rest of it
/// (empty for a roster of one). One roster at most, on the command line.
pub fn client_profiles(args: &Args, place_roots: &[String]) -> Result<(crate::startup::client_profile::ClientProfile, bool, Option<Vec<crate::startup::client_profile::ClientProfile>>), String> {
    use crate::startup::client_profile::{DeviceKind, ENV, Layers, get, merge_patch};
    use serde_json::{Value as Json, json};
    let variable = |name: &str| crate::startup::env_track::var_named(name).filter(|value| !value.is_empty());
    let mut layers = Layers::default();
    if let Some(spec) = variable(ENV) {
        layers.add_spec(&spec).map_err(|error| format!("{ENV}: {error}"))?;
    }
    // (the profile's sources are its profile layers, the environment's and the command line's, and the device a shorthand names, which
    // a recording's reader needs to know, as Roblox's own GUI is another on a touch screen: not the other shorthands)
    let mut sources = layers.sources().to_vec();
    let device_kind = |device: &str| {
        DeviceKind::parse(device).map(DeviceKind::name).ok_or_else(|| format!("--device must be desktop, touch, gamepad or phone, not {device}"))
    };
    // (as before: a number or size these variables cannot be read as is left out)
    let mut shorthands = Json::Object(Default::default());
    let mut named = Vec::new();
    for (name, path) in PROFILE_VARIABLES {
        let Some(value) = variable(name) else { continue };
        let value = match name {
            "R_INTERFACE_PLAYER" | "R_INTERFACE_PLAYER_DISPLAY" => json!(value),
            "R_INTERFACE_PLAYER_ID" | "R_INTERFACE_PLACE_ID" => match value.trim().parse::<f64>() {
                Ok(number) => json!(number),
                Err(_) => continue,
            },
            "R_INTERFACE_CAMERA" => match in_project::size(name, &value) {
                Ok((w, h)) => json!([w, h]),
                Err(_) => continue,
            },
            _ => json!(device_kind(&value)?),
        };
        merge_patch(&mut shorthands, &at_path(path, value));
        named.push(name);
    }
    if !named.is_empty() {
        layers.add(shorthands, &named.join(", "))?;
    }
    sources.extend(named.contains(&"R_ENGINE_DEVICE").then(|| "R_ENGINE_DEVICE".to_string()));
    // (the command line's layers on their own too, for the player it names, and its files and inline JSON, which a flag may
    // not disagree with: a preset is a default the flags go over)
    let mut command_line = Layers::default();
    let mut given = Layers::default();
    let mut roster: Option<(Vec<Json>, String)> = None;
    for spec in &args.client_profiles {
        for (value, source) in crate::startup::client_profile::read_spec(spec)? {
            // (a roster, the run's real clients: its entries go over the profile the other layers make)
            if let Json::Array(entries) = value {
                if roster.is_some() {
                    return Err(format!("client profile {source}: a second roster (a run has one list of its clients)"));
                }
                roster = Some((entries, source));
                continue;
            }
            if crate::startup::client_profile::preset(&source).is_none() {
                given.add(value.clone(), &source)?;
            }
            command_line.add(value.clone(), &source)?;
            layers.add(value, &source)?;
        }
    }
    sources.extend(command_line.sources().iter().cloned());
    let profiled = given.json();
    let mut flags = Json::Object(Default::default());
    let mut set = Vec::new();
    for (flag, path) in PROFILE_FLAGS {
        // (the field's value, and the flag's own spelling of it for a refusal)
        let value = match flag {
            "--player" => args.player.as_ref().map(|name| (json!(name), name.clone())),
            "--device" => args.device.as_deref().map(device_kind).transpose()?.map(|kind| (json!(kind), kind.to_string())),
            "--viewport" => args.viewport.map(|(w, h)| (json!([w, h]), format!("{w}x{h}"))),
            "--camera" => args.camera.map(|(w, h)| (json!([w, h]), format!("{w}x{h}"))),
            "--place-id" => args.place_id.map(|id| (json!(id), id.to_string())),
            _ => args.streaming.map(|radius| (json!(radius), radius.to_string())),
        };
        let Some((value, spelled)) = value else { continue };
        if let Some(given) = get(&profiled, path) {
            let same = match (given.as_f64(), value.as_f64()) {
                (Some(a), Some(b)) => a == b,
                _ => crate::startup::client_profile::ClientProfile::from_json(&at_path(path, given.clone())).ok() == crate::startup::client_profile::ClientProfile::from_json(&at_path(path, value.clone())).ok(),
            };
            if !same {
                return Err(format!("{flag} {spelled} and --client-profile (which sets {path} to {given}) both set {path}: pass one"));
            }
        }
        merge_patch(&mut flags, &at_path(path, value));
        set.push(flag);
    }
    if !set.is_empty() {
        layers.add(flags, &set.join(", "))?;
    }
    sources.extend(set.contains(&"--device").then(|| "--device".to_string()));
    let mut profile = layers.profile()?;
    profile.sources = sources;
    if profile.game.place_id.is_none() {
        profile.game.place_id = project::project_setting(place_roots, "placeIds").and_then(|v| v.as_f64()).or_else(|| project::declared_place_id(place_roots));
    }
    if profile.game.streaming_target_radius.is_none() {
        profile.game.streaming_target_radius = project::project_setting(place_roots, "streamingTargetRadius").and_then(|v| v.as_f64());
    }
    let names_player = args.player.is_some() || get(&command_line.json(), "identity.name").is_some();
    let Some((entries, source)) = roster else { return Ok((profile, names_player, None)) };
    let mut clients = crate::startup::client_profile::roster(&profile.to_json(), &entries, &source, &profile.sources)?;
    let primary = clients.remove(0);
    Ok((primary, names_player, Some(clients)))
}

/// What a program running engine commands brings to the engines they start: its name (the prefix
/// of the status lines on stderr), its checkout (the default [`Options::repo`]) and how an engine
/// is made (with its layers and bundle source). [`Host::default`] is `r-engine`'s own: no layers.
#[derive(Clone)]
pub struct Host {
    pub name: &'static str,
    pub repo: PathBuf,
    pub new_engine: Rc<dyn Fn(Options) -> Result<Rc<Engine>, String>>,
}

impl Default for Host {
    fn default() -> Self {
        Self { name: "r-engine", repo: crate::startup::default_repo(), new_engine: Rc::new(Engine::new) }
    }
}
