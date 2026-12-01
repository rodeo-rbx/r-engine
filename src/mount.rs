//! Mounting a project: Engine.Start, Studio
//! snapshots, the Rojo roots (or a Rojo project file's tree), data roots, explicit mounts, package
//! stand-ins, the local player joining, the place's Studio hierarchy and the manifest bundles.
//!
//! [`mount_project`] does all of it. A host that adds its own setup between the player joining and
//! the Studio hierarchy (r-interface loads its story host there and sets
//! [`crate::startup::project::ProjectState::client_gui_mount`]) calls [`begin_project`], does its part, then
//! [`Mounting::finish`]. R_INTERFACE_ENGINE_TIMINGS=1 prints phase timings; R_INTERFACE_ENGINE_DUMP=<file> writes
//! every instance after the mount.
//!
//! A host that mounts one project into many engines makes a [`DomTemplate`] of it and mounts that
//! ([`mount_template`], [`DomTemplate::begin`]): the project's files are listed and read by the first
//! mount and answered from the template afterwards.

use std::{path::PathBuf, rc::Rc, time::Instant};

use crate::luau::prelude::*;

use super::{
    Engine,
    lua::{self as engine_lua, globals::join_local_player},
    project, services,
};

#[doc(hidden)]
pub mod in_project {
    pub use r_engine_project::mount::in_project::*;

    #[doc(hidden)]
    pub fn lua_error(error: crate::luau::Error) -> String {
        error.to_string()
    }
}
#[doc(hidden)]
pub use r_engine_engine::mount::in_engine;
#[doc(hidden)]
pub use r_engine_services::mount::in_services;
pub(crate) mod in_motion;
use in_project::lua_error;
pub use in_project::{Project, ProjectSpec, place_roots};
pub use in_engine::{DomTemplate, Mounting};
#[doc(hidden)]
pub use in_services::{DomTemplateInServices, MountingInServices};
#[doc(hidden)]
pub use in_motion::DomTemplateInMotion;

/// Engine.Start and the project mount up to the local player joining: snapshots, roots (or a Rojo
/// project file's tree), data roots, mounts, package stand-ins, JoinLocalPlayer. `started` is when the
/// run began (timings count from it).
pub fn begin_project(lua: &Lua, engine: &Rc<Engine>, spec: &ProjectSpec, started: Instant) -> Result<Mounting, String> {
    begin_project_with_prescan(lua, engine, spec, started, None)
}

pub(crate) fn begin_project_with_prescan(
    lua: &Lua,
    engine: &Rc<Engine>,
    spec: &ProjectSpec,
    started: Instant,
    prescan: Option<project::Prescan>,
) -> Result<Mounting, String> {
    let mut mounting = Mounting { started, phase_start: started, timings: std::env::var("R_INTERFACE_ENGINE_TIMINGS").as_deref() == Ok("1"), rigs: None };
    mounting.phase(engine, "engine (reflection)");
    let place_roots = spec.place_roots();
    // (the roots and Rojo $paths listed on other threads during Engine.Start)
    let mut prescan = prescan.unwrap_or_else(|| project::Prescan::start_for(&spec.roots, &place_roots, &engine.reflection));
    let mut next_scan = spec.rojo.as_ref().map_or(0, |tree| prescan.start_rojo(&tree.mounts, &engine.reflection));
    engine_lua::start(lua, engine).map_err(lua_error)?;
    mounting.rigs = Some(crate::startup::world::humanoid::in_engine::RigsMounting::new(engine));
    // Scheduler.MainThread (Engine.Start runs on the main thread)
    engine.state.borrow_mut().sched.set_main_thread(&lua.current_thread().map_err(lua_error)?);
    // In a bare Edit place a Parent handler runs inside the assignment (Studio 0.751). A setting loaded
    // from the place takes precedence before scripts run (scheduler::read_signal_mode).
    if engine.options.edit_mode() {
        engine.state.borrow_mut().sched.signal_mode = crate::startup::scheduler::SignalMode::Immediate;
    }
    mounting.phase(engine, "start");

    // (the BodyColors of everything mounted from here on write their characters' parts once it is all there)
    let body_colors = services::body_colors::mounting(engine);
    // Snapshots (Studio exports: <dir>/<Service>.rbxm, .rbxmx, or a Roblox archive .rbx)
    let game = engine.world().game;
    let service_of = |path: &str| -> Option<String> {
        let name = PathBuf::from(path).file_name()?.to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let stem = if lower.ends_with(".rbxmx") {
            &name[..name.len() - 6]
        } else if lower.ends_with(".rbxm") {
            &name[..name.len() - 5]
        } else if lower.ends_with(".rbx") {
            &name[..name.len() - 4]
        } else {
            return None;
        };
        Some(stem.to_string())
    };
    let mut place_file = false;
    for snapshot in &spec.snapshots {
        use lune_roblox::document::DocumentKind;
        let path = std::path::Path::new(snapshot);
        let kind = path.extension().and_then(|ext| ext.to_str()).and_then(|ext| DocumentKind::from_extension(ext.to_ascii_lowercase()));
        let target = if kind == Some(DocumentKind::Place) {
            game
        } else {
            let Some(service_name) = service_of(snapshot) else {
                engine.warn(format!("snapshot {snapshot}: not a .rbxl, .rbxlx, .rbxm, .rbxmx or .rbx file"));
                continue;
            };
            let Ok(service) = services::get_service(engine, game, &service_name) else {
                engine.warn(format!("snapshot {snapshot}: {service_name} is not a service"));
                continue;
            };
            service
        };
        match project::load_snapshot(engine, path, target) {
            Ok(_) => place_file |= target == game,
            Err(error) => engine.warn(format!("snapshot {snapshot}: {error}")),
        }
    }
    if place_file {
        project::migrate_place_lighting(engine);
    }
    if let Some(dir) = &spec.snapshot_dir {
        crate::startup::files::note_listing(std::path::Path::new(dir));
        match std::fs::read_dir(dir) {
            Ok(read) => {
                for entry in read.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Some(service_name) = service_of(&name) else { continue };
                    if let Ok(service) = services::get_service(engine, game, &service_name) {
                        let path = format!("{dir}/{name}");
                        if let Err(error) = project::load_snapshot(engine, std::path::Path::new(&path), service) {
                            engine.warn(format!("snapshot {path}: {error}"));
                        }
                    }
                }
            }
            // (somebody named it: a run passes the folder nobody named only when it is there, launch.rs)
            Err(error) => engine.warn(format!("snapshot folder {dir}: {error}")),
        }
    }

    mounting.phase(engine, "snapshots");
    // (a directory several of these mount lists their entries as one listing would: project::merge_listed)
    project::begin_root_listings(engine);
    for root in &spec.roots {
        prescan.mount(engine, root);
        mounting.phase(engine, &format!("mount {root}"));
    }
    // A Rojo project file's tree, where the roots mount; a `$path` it maps that doesn't exist is reported (an optional
    // one is not)
    if let Some(tree) = &spec.rojo {
        for missing in &tree.missing {
            engine.warn(format!("{missing}; not mounted"));
        }
        for (index, mount) in tree.mounts.iter().enumerate() {
            if index == next_scan {
                next_scan += prescan.start_rojo(&tree.mounts[index..], &engine.reflection);
            }
            if let Err(error) = prescan.mount_at(engine, mount) {
                project::end_root_listings(engine);
                return Err(error);
            }
        }
        mounting.phase(engine, &format!("mount {}", tree.file.display()));
    }
    if let Some(place) = &spec.place {
        if let Err(error) = project::load_place(engine, std::path::Path::new(place)) {
            project::end_root_listings(engine);
            return Err(error);
        }
        mounting.phase(engine, &format!("place {place}"));
    }
    prescan.mount_data(engine, &place_roots);
    project::end_root_listings(engine);
    mounting.phase(engine, "data roots");
    if engine.options.server() {
        project::apply_studio_names(engine, &place_roots);
        mounting.phase(engine, "studio names");
    }
    for mount in &spec.mounts {
        project::mount_at(engine, mount)?;
    }
    if !spec.mounts.is_empty() {
        mounting.phase(engine, "mounts");
    }
    // (Rojo's Ref attributes, once everything a project builds is there)
    project::resolve_rojo_refs(engine);
    drop(body_colors);
    crate::startup::world::terrain_saved::load(engine);
    project::mount_stand_in_packages(engine, &place_roots);
    join_local_player(engine);
    mounting.phase(engine, "stand-ins, player");
    Ok(mounting)
}

/// Engine.Start plus the whole project mount.
pub fn mount_project(lua: &Lua, engine: &Rc<Engine>, spec: &ProjectSpec, started: Instant) -> Result<Project, String> {
    begin_project(lua, engine, spec, started)?.finish(engine, spec)
}

pub(crate) fn mount_project_with_prescan(
    lua: &Lua,
    engine: &Rc<Engine>,
    spec: &ProjectSpec,
    started: Instant,
    prescan: project::Prescan,
) -> Result<Project, String> {
    begin_project_with_prescan(lua, engine, spec, started, Some(prescan))?.finish(engine, spec)
}

/// [`mount_project`] of a template's project ([`DomTemplate::mount`])
pub fn mount_template(lua: &Lua, engine: &Rc<Engine>, template: &DomTemplate, started: Instant) -> Result<Project, String> {
    template.mount(lua, engine, started)
}
