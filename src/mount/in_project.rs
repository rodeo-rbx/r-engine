//! What the crate `project` has of `mount`, which itself is in `motion`

use super::*;
use std::time::Instant;

/// Where the project comes from.
#[derive(Clone, Debug, Default)]
pub struct ProjectSpec {
    pub roots: Vec<String>,
    /// Studio service exports or whole .rbxl/.rbxlx places loaded into the DataModel
    pub snapshots: Vec<String>,
    pub snapshot_dir: Option<String>,
    /// Explicit mounts after the roots (`--mount` / `--instance`, Rojo project files)
    pub mounts: Vec<project::Mount>,
    /// Where and which manifest bundles mount instead of r-interface.json `modelAssets`' choice
    pub model_assets: project::ModelAssetsOverride,
    /// A Rojo project file's tree (`--rojo`, crate::rojo), mounted where the roots mount: after the snapshots, before the
    /// data roots, the Studio names and the explicit mounts. It comes without roots; its folder stands for the place's
    /// root ([`ProjectSpec::place_roots`]).
    pub rojo: Option<crate::rojo::Tree>,
    /// A place file (`--place-file`, `project::load_place`) loaded where the roots mount: its services' values and contents,
    /// as a server opens the place. It comes without roots or a Rojo project file.
    pub place: Option<String>,
}

impl ProjectSpec {
    /// The folders the place is looked up by ([`place_roots`])
    pub fn place_roots(&self) -> Vec<String> {
        place_roots(&self.roots, self.rojo.as_ref())
    }
}

/// The folders a place is looked up by, as a root's folder names it (the Studio hierarchy snapshot and the Studio-only
/// instances it serves, the place id, r-interface.json's settings, the data roots, the Studio name map, the package stand-ins
/// and the manifest bundles): the roots, or, for a Rojo project file mounted without them, the project file's folder,
/// which stands for the place's root as the root folder holding a place's project file does
/// ([`project::PLACES_FILE`]'s `projectFile`). The layout mount (`<root>/<Service>/...`) is the roots' alone.
pub fn place_roots(roots: &[String], rojo: Option<&crate::rojo::Tree>) -> Vec<String> {
    match rojo {
        Some(tree) if roots.is_empty() => vec![tree.folder()],
        _ => roots.to_vec(),
    }
}

/// The mounted project.
#[derive(Debug)]
pub struct Project {
    /// Studio hierarchy snapshot in use (a scene's diagnostics.studioOnly.hierarchy)
    pub hierarchy: Option<String>,
    /// Seconds from the start to the end of the project mount
    pub mount_time: f64,
    pub started: Instant,
}
