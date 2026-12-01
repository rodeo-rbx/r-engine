//! The `project` operations compiled in `r-engine-services`.

use super::*;
pub use r_engine_engine::dispatch::project::materialize_deep;
use r_engine_engine::dispatch::services;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use std::path::Path;
use super::super::dom::StudioNode;

/// Loads a place file (`--place-file`: `.rbxl`, `.rbxlx`, or a Roblox archive holding one) as the run's place, as a server
/// opens it: each top-level instance is the DataModel's service of its class, which takes the file's values for it (Lighting's,
/// Players.CharacterAutoLoads, the Workspace's) and holds what the file holds below it; an instance the engine made already in
/// a service (the Workspace's Camera and Terrain, StarterPlayer's script folders) takes the values of the file's of its name and
/// class instead of getting a second; references across the whole file resolve (an ObjectValue in ReplicatedStorage to a part
/// in the Workspace, Workspace.CurrentCamera). The values are the file's, not quantized as a client receives them. A top-level
/// instance that is no service refuses the file (a model file, which `--mount` takes). Returns how many instances were made.
pub fn load_place(engine: &Engine, path: &Path) -> Result<usize, String> {
    r_engine_engine::files::note(path);
    let bytes = std::fs::read(path).map_err(|error| format!("--place-file {}: {error}", path.display()))?;
    let (dom, notes) = decode_model(&bytes).map_err(|error| format!("--place-file {}: {error}", path.display()))?;
    in_engine::warn_notes(engine, &path.to_string_lossy(), &notes);
    let tops = dom.root().children();
    for &top in tops {
        let instance = dom.get_by_ref(top).unwrap();
        if !engine.reflection.class_id(instance.class.as_str()).is_some_and(|class| engine.reflection.class(class).service) {
            return Err(format!(
                "--place-file {}: its top-level {} ({}) is no service, so it is a model file, not a place (--mount Service/Name=<file> mounts a model)",
                path.display(),
                instance.name,
                instance.class
            ));
        }
    }
    let game = engine.world().game;
    let services: Vec<Option<InstanceId>> = tops
        .iter()
        .map(|&top| {
            let class = dom.get_by_ref(top).unwrap().class.as_str();
            services::get_service(engine, game, class).inspect_err(|_| engine.warn(format!("{}: the place's {class} is no service this engine makes; not loaded", path.display()))).ok()
        })
        .collect();
    let plan = ModelPlan::new(&engine.reflection, &dom, tops);
    Ok(plan.instantiate_over(engine, &services))
}

/// A scanned directory mounted on service `service` (a Rojo project node's `$path`, `<root>/<Service>`, a service's data root):
/// the tree of its `default.project.json`, else its own values and contents, given to the service ([`project_on_service`],
/// [`plain_directory_on_service`]), or, when Rojo makes another instance of it, that instance beside the service
/// ([`mount_beside_service`]). The instance it is, and whether it has a class of its own, which no `$className` can stand beside.
fn mount_service_directory(engine: &Engine, node: &ScanNode, service: InstanceId, service_name: &str, mount: &mut MountCounts) -> (InstanceId, bool) {
    let project = nested_project(engine, node);
    if let Some((project, tree)) = project.as_ref().and_then(|project| Some((project, project.json.get("tree")?.as_object()?))) {
        let project_file = default_project_path(node);
        let made = match project_on_service(engine, node, &project_file, project, service, service_name, mount) {
            Some(OnService::Other) => mount_beside_service(engine, service, service_name, &project_file, |game, name| {
                in_project(engine, project, &node.path, mount, |mount| mount_project_node(engine, node, &project_file, tree, None, game, name, mount, "", None))
            })
            .map(|made| (made, true)),
            on => on.map(|on| (service, on == OnService::Named)),
        };
        if let Some(made) = made {
            return made;
        }
    }
    let on = plain_directory_on_service(engine, node, service, service_name, mount);
    let beside = (on == OnService::Other).then(|| mount_beside_service(engine, service, service_name, &node.path, |game, name| Some(mount_plain_directory_as(engine, node, game, name, mount, &mut String::new(), None)))).flatten();
    beside.map_or((service, on == OnService::Named), |made| (made, true))
}

/// Scanned directory `node`, which a `$path` in a service's project names, given to service `service` as [`mount_service_directory`]
/// gives it the project's own. Nothing of it when Rojo makes another instance of it.
fn directory_on_service(engine: &Engine, node: &ScanNode, service: InstanceId, service_name: &str, mount: &mut MountCounts) -> OnService {
    nested_project(engine, node)
        .and_then(|project| project_on_service(engine, node, &default_project_path(node), &project, service, service_name, mount))
        .unwrap_or_else(|| plain_directory_on_service(engine, node, service, service_name, mount))
}

/// Project `project` (the file `project_file` in `folder`) given to service `service`, as `rojo build` 7.6.1 takes a service's
/// `$path` to a project's directory: its tree's values and contents are the service's ([`tree_on_service`]). None, reported, when
/// its tree is a `$path` that is refused or names nothing r-engine can mount: the directory mounts as it is. One past a limit gives
/// nothing.
fn project_on_service(engine: &Engine, folder: &ScanNode, project_file: &str, project: &ValidatedProject, service: InstanceId, service_name: &str, mount: &mut MountCounts) -> Option<OnService> {
    if let Some(reason) = projects_stopped(mount) {
        engine.warn(format!("{project_file}: {reason}; not mounted"));
        return Some(OnService::Folder);
    }
    let tree = project.json.get("tree")?.as_object()?;
    in_project(engine, project, &folder.path, mount, |mount| tree_on_service(engine, folder, project_file, tree, service, service_name, mount))
}

/// The top node of a project's tree (`$path`s relative to `base`, the folder of `project_file`) given to service `service`: what its
/// `$path` names, its `$properties` and `$attributes`, then its child nodes, as [`mount_project_node`] gives them to a child. Its class
/// is its `$className`, else its `$path`'s; a Folder takes the service's class only once the node is built, so its `$properties` are a
/// Folder's ("Unknown property Folder.Gravity"). Nothing is mounted when that class is another ([`OnService::Other`]).
fn tree_on_service(engine: &Engine, base: &ScanNode, project_file: &str, tree: &serde_json::Map<String, serde_json::Value>, service: InstanceId, service_name: &str, mount: &mut MountCounts) -> Option<OnService> {
    let reflection = &engine.reflection;
    let class_name = tree.get("$className").and_then(serde_json::Value::as_str);
    let own = match class_name {
        None | Some("Folder") => OnService::Folder,
        Some(class_name) if class_name == service_name => OnService::Named,
        Some(class_name) if reflection.class_id(class_name).is_some_and(|class| !reflection.class(class).service) => return Some(OnService::Other),
        Some(class_name) => {
            engine.warn(format!("{project_file}: \"$className\": \"{class_name}\" is no class r-engine makes of a project's node (Rojo builds an instance of that class, named {service_name}, not the service); mounted on the service"));
            OnService::Folder
        }
    };
    let before: FxHashSet<InstanceId> = engine.state.borrow().dom.children_of(service).iter().copied().collect();
    let optional = tree.get("$path").and_then(|value| value.get("optional")?.as_str());
    let on = match optional.or_else(|| tree.get("$path")?.as_str()) {
        Some(path) => {
            let segments: Vec<&str> = path.split(['/', '\\']).filter(|segment| !segment.is_empty() && *segment != ".").collect();
            if leaves_project_folder(path, &segments) {
                engine.warn(format!("{project_file}: $path {path} leaves the project's folder; not mounted"));
                return None;
            }
            match (listed_path_on_service(engine, base, path, &segments, service, service_name, mount), class_name) {
                (Some(OnService::Folder), _) => own,
                // (mount_project_node, which mounts it beside the service, reports a `$className` there)
                (Some(OnService::Other), _) => return Some(OnService::Other),
                (Some(OnService::Named), class_name) => {
                    if let Some(class_name) = class_name {
                        engine.warn(class_refused(project_file, service_name, class_name, path, service_name));
                    }
                    OnService::Named
                }
                // (an optional `$path` that is missing leaves a node with a `$className` that instance, and nothing of one without)
                (None, Some(_)) if optional.is_some() => own,
                (None, None) if optional.is_some() => return Some(OnService::Folder),
                (None, _) => {
                    engine.warn(format!("{project_file}: $path {path} names nothing r-engine can mount; not mounted"));
                    return None;
                }
            }
        }
        None => {
            if class_name.is_none() {
                engine.warn(format!("{project_file}: the tree is missing some required information, a $className or a $path (Rojo refuses the build); mounted on the service"));
            }
            own
        }
    };
    if let Some(id) = tree.get("$id").and_then(serde_json::Value::as_str) {
        note_rojo_id(&mut engine.state.borrow_mut(), service, id);
    }
    // (checked when the project was read)
    if let Ok(Some(values)) = json_model::NodeValues::new(tree.get("$properties"), tree.get("$attributes"), service_name, project_file) {
        apply_node_values_as(engine, service, (on == OnService::Folder).then_some("Folder"), &values);
    }
    mount_child_nodes(engine, base, project_file, tree, service, &names_made(engine, service, &before), mount, service_name);
    Some(on)
}

/// The target of a `$path` ([`listed_target`]) of a service's project given to service `service`. None when there is none, or Rojo
/// makes nothing of it. Nothing of it is mounted when Rojo makes another instance of it.
fn listed_path_on_service(engine: &Engine, base: &ScanNode, path: &str, segments: &[&str], service: InstanceId, service_name: &str, mount: &mut MountCounts) -> Option<OnService> {
    let (target, ignored) = listed_target(engine, base, path, segments)?;
    with_ignored(engine, ignored, || match target {
        Listed::Base => Some(plain_directory_on_service(engine, base, service, service_name, mount)),
        Listed::Directory(dir) => Some(directory_on_service(engine, dir, service, service_name, mount)),
        Listed::File(folder, file) if json_rule_name(&file).ends_with(".project.json") => {
            let project = read_project_file(engine, &file, mount)?;
            project_on_service(engine, folder, &file, &project, service, service_name, mount)
        }
        Listed::File(_, file) => match mount_service_model(engine, &file, service, service_name) {
            Ok(made) => made.map(|made| if Some(made) == engine.reflection.k(KClass::Folder) { OnService::Folder } else { OnService::Named }),
            Err(NotService::Other(_)) => Some(OnService::Other),
            Err(NotService::Refused(problem)) => {
                engine.warn(problem);
                None
            }
        },
    })
}

/// Applies one [`Mount`]: the service, Folders for missing intermediate instances, then the
/// directory / file / class instance at the last segment. A directory mounted at a service
/// merges its contents into the service.
pub fn mount_at(engine: &Engine, spec: &Mount) -> Result<MountCounts, String> {
    mount_at_with_node(engine, spec, None)
}

/// [`mount_at`] once the project is mounted (Context.Mount): its reference attributes are resolved, and the rigs it brought into the
/// Workspace sized, as the end of the project's own mount does for its.
pub fn mount_later(engine: &Engine, spec: &Mount) -> Result<MountCounts, String> {
    let before = r_engine_engine::dispatch::world::physics::humanoid::scale::in_services::rigs_before(engine);
    let counts = mount_at(engine, spec)?;
    resolve_rojo_refs(engine);
    r_engine_engine::dispatch::world::physics::humanoid::scale::in_services::rigs_made(engine, before);
    Ok(counts)
}

#[doc(hidden)]
pub fn mount_at_with_node(engine: &Engine, spec: &Mount, pre_node: Option<std::sync::Arc<ScanNode>>) -> Result<MountCounts, String> {
    let _body_colors = services::body_colors::mounting(engine);
    let mut mount = MountCounts { emit_legacy_scripts: spec.emit_legacy_scripts, ..MountCounts::default() };
    let reflection = &engine.reflection;
    let service_name = &spec.segments[0];
    if !spec.starts_with_service(reflection) {
        return Err(format!("{}: {service_name} is not a service (paths start with one, e.g. ReplicatedStorage/{})", spec.segments.join("/"), spec.segments.join("/")));
    }
    let game = engine.world().game;
    let service = services::get_service(engine, game, service_name).map_err(|_| format!("{service_name}: not a service"))?;
    let (last, middle) = spec.segments[1..].split_last().map_or((None, &[][..]), |(last, middle)| (Some(last), middle));
    // (a tree's nodes below a service are below what its `$path` made in its place)
    let beside_service = last.filter(|_| spec.node.in_tree).and_then(|_| engine.state.borrow().project.beside_services.get(&service).copied());
    let mut parent = beside_service.unwrap_or(service);
    for segment in middle {
        let mut state = engine.state.borrow_mut();
        // (a tree's node is the last instance of its name: what its parent's `$path` made comes before it)
        if let Some(node) = spec.node.in_tree.then(|| last_child(&state, parent, segment)).flatten() {
            parent = node;
            continue;
        }
        let class = place_class(&reflection.class(state.dom.at(parent).class).name, segment).unwrap_or("Folder");
        parent = ensure_child(&mut state, reflection, parent, segment, class, &mut mount);
    }
    let relative = spec.segments[usize::from(beside_service.is_some())..].join("/");
    // (a node beside an instance of its name that its parent's `$path` made is another instance: it mounts under a name of its own,
    // then takes its name, as `rojo build` 7.6.1 makes both)
    let beside = last.filter(|last| spec.node.beside_path && engine.state.borrow().project.rojo_made.get(&parent).is_some_and(|made| made.contains(last.as_bytes()))).map(|last| beside_name(last));
    let named = last;
    let last = beside.as_ref().or(last);
    // (what was below the node's instance before its `$path` mounted, when the node has child nodes: the rest its `$path` made)
    let before: Option<FxHashSet<InstanceId>> = (spec.node.has_child_nodes && matches!(spec.target, MountTarget::Path(_))).then(|| {
        let state = engine.state.borrow();
        let target = match last {
            Some(last) => find_child(&state, parent, last),
            None => Some(service),
        };
        target.map(|target| state.dom.children_of(target).iter().copied().collect()).unwrap_or_default()
    });
    // (whether what a service's `$path` names has a class of its own, the service's or that of what stands beside it)
    let mut path_class = false;
    // (the instance the mount stands for, which its project nodes' values go to)
    let mounted = match &spec.target {
        MountTarget::Class(class_name) => match last {
            None => Some(service),
            Some(last) => {
                let class = reflection.class_id(class_name).filter(|&c| !reflection.class(c).service);
                let class_name = if class.is_some() { class_name.as_str() } else { "Folder" };
                let mut state = engine.state.borrow_mut();
                Some(ensure_child(&mut state, reflection, parent, last, class_name, &mut mount))
            }
        },
        MountTarget::Path(path) => {
            let path = normalize(path).trim_end_matches('/').to_string();
            r_engine_engine::files::note(Path::new(&path));
            let files = template_files();
            let is_dir = match &files {
                Some(files) => files.is_dir(&path),
                None => std::fs::metadata(&path).map(|metadata| metadata.is_dir()),
            };
            if is_dir.map_err(|e| format!("{}={path}: {e}", spec.segments.join("/")))? {
                // Check the mount itself at its turn. Edits inside a directory after its scan
                // can still be missed, just as with the other prescanned roots.
                let node = pre_node.filter(|_| files.is_none()).unwrap_or_else(|| listed(path.clone()));
                engine.state.borrow_mut().dom.reserve(node.approx_instances);
                let ignored = (!spec.ignored.is_empty()).then(|| spec.ignored.iter().map(|rule| rule.clone().at(&node.path)).collect());
                let mounted = with_ignored(engine, ignored, || match last {
                    Some(last) => mount_directory_as(engine, &node, parent, last, &mut mount, &relative, None),
                    None => {
                        let (mounted, has_class) = mount_service_directory(engine, &node, service, service_name, &mut mount);
                        path_class = has_class;
                        mounted
                    }
                });
                keep_listing(engine, node);
                Some(mounted)
            } else if let Some(last) = last {
                let file_name = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if ends_with_ignore_ascii_case(&file_name, ".rbx") {
                    // a Roblox archive mounted on its own, as a model file is (a Rojo tree holds none: Rojo does not
                    // read them, so mount_file leaves them out of directories)
                    mounted_plan(engine, &path).and_then(|plan| instantiate_model(engine, &plan, Some(last), parent))
                } else {
                    let directory = path.rsplit_once('/').map_or("", |(dir, _)| dir);
                    let rules = (!spec.ignored.is_empty()).then(|| spec.ignored.iter().map(|rule| rule.clone().at(directory)).collect());
                    with_ignored(engine, rules, || mount_file(engine, &path, &file_name, Some(last), parent, &mut mount, None, None))
                }
            } else {
                let made = mount_service_model(engine, &path, service, service_name).map_err(|(NotService::Other(why) | NotService::Refused(why))| why)?;
                path_class = made.is_some_and(|made| Some(made) != reflection.k(KClass::Folder));
                Some(service)
            }
        }
    };
    // (a `$className` beside such a `$path`: Rojo refuses the build, for the service's own class too; take_node_class below reports
    // any other class, but passes over a service's)
    if let (true, Some(mounted), Some(class), MountTarget::Path(path)) = (path_class, mounted, &spec.node.class, &spec.target)
        && reflection.class_by_name(&class.class_name).is_some_and(|c| c.service)
    {
        let made = reflection.class(engine.state.borrow().dom.at(mounted).class).name.to_string();
        engine.warn(class_refused(&class.file, service_name, &class.class_name, path, &made));
    }
    if let (Some(mounted), Some(_), Some(named)) = (mounted, &beside, named) {
        rename(engine, mounted, named);
    }
    if let (Some(mounted), Some(named), None, MountTarget::Path(_), true) = (mounted, named, &spec.node.class, &spec.target, spec.node.in_tree) {
        let place = place_class(&reflection.class(engine.state.borrow().dom.at(parent).class).name, named);
        take_place_class(engine, mounted, place);
    }
    if let (Some(mounted), Some(before)) = (mounted, before) {
        let mut state = engine.state.borrow_mut();
        let made: FxHashSet<Box<[u8]>> = state.dom.children_of(mounted).iter().filter(|child| !before.contains(child)).map(|&child| Box::from(state.dom.at(child).name.as_bytes())).collect();
        if !made.is_empty() {
            state.project.rojo_made.insert(mounted, made);
        }
    }
    if let (Some(mounted), Some(id)) = (mounted, &spec.node.id) {
        note_rojo_id(&mut engine.state.borrow_mut(), mounted, id);
    }
    if let (Some(mounted), Some(class), MountTarget::Path(path)) = (mounted, &spec.node.class, &spec.target)
        && !reflection.class_by_name(&class.class_name).is_some_and(|c| c.service)
        && let Err(made) = take_node_class(engine, mounted, &class.class_name)
    {
        engine.warn(class_refused(&class.file, named.map_or(service_name, |last| last), &class.class_name, path, &made));
    }
    if let Some(mounted) = mounted {
        for values in &spec.node.values {
            apply_node_values(engine, mounted, values);
        }
    }
    Ok(mount)
}

/// Service `service` given the model file at `path` (`.model.json`, `.rbxm` or `.rbxmx`) that a `$path` of its Rojo project node
/// names, as `rojo build` 7.8.0 builds such a node (snapshot_project_node takes the class, properties and children of the file's
/// snapshot): the values of the file's one top instance over the service's, and its children made below the service after the
/// service's own (a reference to the top instance reads nil, as a place file's service root's does). The top instance is of the
/// service's class, or a Folder, which Rojo gives the service's class. The top instance's class when the file gave the service
/// something: a `.model.json` of white space gives nothing (Rojo: the service as it is), and one that doesn't decode is reported
/// and gives nothing, as one in a directory is. Err when Rojo builds something other than the service there: any other file, or a
/// model whose top instance is of another class, is an instance of that class named after the service (the file's class wins
/// over the service's name), and a `.rbxm` / `.rbxmx` without exactly one top instance Rojo refuses ([`NotService`]).
fn mount_service_model(engine: &Engine, path: &str, service: InstanceId, service_name: &str) -> Result<Option<ClassId>, NotService> {
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !(json_rule_name(&file_name).ends_with(".model.json") || file_name.ends_with(".rbxm") || file_name.ends_with(".rbxmx")) {
        return Err(NotService::Other(format!("{service_name}={path}: only a model file (.model.json, .rbxm, .rbxmx) whose top instance is a {service_name} can stand for a service; Rojo builds what this file makes, named {service_name}, not the service")));
    }
    let Some(plan) = mounted_plan(engine, path) else { return Ok(None) };
    if plan.root_count() != 1 {
        return Err(NotService::Refused(format!("{service_name}={path}: Rojo currently only supports model files with one top-level instance (this one has {})", plan.root_count())));
    }
    let reflection = &engine.reflection;
    let class = engine.state.borrow().dom.at(service).class;
    let made = plan.root_class();
    if let Some(made) = made.filter(|&made| made != class && Some(made) != reflection.k(KClass::Folder)) {
        let made = &reflection.class(made).name;
        return Err(NotService::Other(format!("{service_name}={path}: the model's top instance is a {made}, not a {service_name}; Rojo builds a {made} named {service_name}, not the service")));
    }
    r_engine_engine::dispatch::lua::instance::in_services::materialize(engine, service);
    {
        let mut state = engine.state.borrow_mut();
        plan.merge_root_into(&mut state, reflection, service, plan::Given::default());
        lighting_given(&mut state, reflection, service, |property| reflection.name_id(property).is_some_and(|name| plan.root_gives(name)));
    }
    plan.instantiate_root_children(engine, service);
    if let Some(id) = model_json_id(path).filter(|_| json_rule_name(&file_name).ends_with(".model.json")) {
        note_rojo_id(&mut engine.state.borrow_mut(), service, &id);
    }
    Ok(made)
}

/// Mounts `<Root>/<Service>/...` directories onto the matching services.
pub fn mount_layout_root(engine: &Engine, root: &str) -> MountCounts {
    mount_scanned_layout_root(engine, scan_layout_root(root, &engine.reflection))
}

type ScanListing = Vec<(String, std::sync::Arc<ScanNode>)>;

fn mount_scanned_layout_root(engine: &Engine, scanned: ScanListing) -> MountCounts {
    let _body_colors = services::body_colors::mounting(engine);
    let approx: usize = scanned.iter().map(|(_, node)| node.approx_instances).sum();
    engine.state.borrow_mut().dom.reserve(approx);
    let mut mount = MountCounts::default();
    let game = engine.world().game;
    for (name, node) in scanned {
        let Ok(service) = services::get_service(engine, game, &name) else { continue };
        mount_service_directory(engine, &node, service, &name, &mut mount);
        keep_listing(engine, node);
    }
    mount
}

/// Layout roots listed on the thread pool while the caller goes on (the mount lists them during
/// Engine.Start, which needs no files): [`Prescan::mount`] mounts each as [`mount_layout_root`] would.
/// A pool of the caller's thread alone lists them when the caller waits ([`listing`]).
pub struct Prescan {
    roots: Vec<(String, r_engine_engine::sort::channel::Receiver<ScanListing>)>,
    early_roots: Vec<(String, r_engine_engine::sort::channel::Receiver<Vec<EarlyEntry>>)>,
    /// The data roots ([`data_roots`]) and their subtrees listed: (relative path, listing) in order
    data: Option<r_engine_engine::sort::channel::Receiver<ScanListing>>,
    /// Directory trees of a Rojo project's `$path` mounts listed in parallel during Engine.Start
    #[doc(hidden)]
    pub rojo: FxHashMap<String, r_engine_engine::sort::channel::Receiver<std::sync::Arc<ScanNode>>>,
    /// Whether this prescan schedules background directory listings (false for [`Prescan::none`])
    enabled: bool,
}

impl Prescan {
    /// A prescan that lists nothing ahead: [`Prescan::mount`] and [`Prescan::mount_data`] list what they mount (a
    /// template's mount, whose listings are the template's)
    #[doc(hidden)]
    pub fn none() -> Prescan {
        Prescan { roots: Vec::new(), early_roots: Vec::new(), data: None, rojo: FxHashMap::default(), enabled: false }
    }

    pub fn start(roots: &[String], reflection: &std::sync::Arc<Reflection>) -> Prescan {
        Prescan::start_for(roots, roots, reflection)
    }

    /// Starts listing layout and data roots before [`Reflection`] has finished loading, so NTFS
    /// directory scans overlap with both reflection deserialization and VM startup. Common service
    /// directories are scanned eagerly; any uncommon top-level directory is checked against
    /// reflection and scanned in order during [`Prescan::mount`].
    #[doc(hidden)]
    pub fn start_early(roots: &[String], place_roots: &[String]) -> Prescan {
        if r_engine_engine::lua::modules::in_project::is_batch_frozen() {
            return Prescan { roots: Vec::new(), early_roots: Vec::new(), data: None, rojo: FxHashMap::default(), enabled: false };
        }
        let given = place_roots.to_vec();
        let early_roots: Vec<_> = roots
            .iter()
            .map(|root| {
                let (send, receive) = r_engine_engine::sort::channel::channel();
                let path = root.clone();
                rayon::spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        drop(send.send(scan_layout_root_early(&path)));
                    }));
                });
                (root.clone(), receive)
            })
            .collect();
        let (send, receive) = r_engine_engine::sort::channel::channel();
        rayon::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let listed: ScanListing = data_roots(&given).into_iter().flat_map(|(root, paths)| paths.into_iter().map(move |path| (root.clone(), path))).map(|(root, path)| { let node = listed(format!("{root}/{path}")); (path, node) }).collect();
                drop(send.send(listed));
            }));
        });
        Prescan { roots: Vec::new(), early_roots, data: Some(receive), rojo: FxHashMap::default(), enabled: true }
    }

    /// [`Prescan::start`] of layout roots `roots`, with the data roots of the place `place_roots` names
    /// ([`r_engine_engine::dispatch::mount::place_roots`]: a Rojo project file's folder when it is mounted without roots).
    pub fn start_for(roots: &[String], place_roots: &[String], reflection: &std::sync::Arc<Reflection>) -> Prescan {
        // In `r-engine run --batch`, OS worker threads share `batch_listed` directly instead of queuing
        // duplicate prescan jobs onto the global rayon pool.
        if r_engine_engine::lua::modules::in_project::is_batch_frozen() {
            return Prescan { roots: Vec::new(), early_roots: Vec::new(), data: None, rojo: FxHashMap::default(), enabled: false };
        }
        let given = place_roots.to_vec();
        let layout: Vec<_> = roots
            .iter()
            .map(|root| {
                let (send, receive) = r_engine_engine::sort::channel::channel();
                let (path, reflection) = (root.clone(), reflection.clone());
                rayon::spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        drop(send.send(scan_layout_root(&path, &reflection)));
                    }));
                });
                (root.clone(), receive)
            })
            .collect();
        let (send, receive) = r_engine_engine::sort::channel::channel();
        rayon::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let listed: ScanListing = data_roots(&given).into_iter().flat_map(|(root, paths)| paths.into_iter().map(move |path| (root.clone(), path))).map(|(root, path)| { let node = listed(format!("{root}/{path}")); (path, node) }).collect();
                drop(send.send(listed));
            }));
        });
        Prescan { roots: layout, early_roots: Vec::new(), data: Some(receive), rojo: FxHashMap::default(), enabled: true }
    }

    /// Queue directory listings in mount order. Returns the number of mounts to apply before scanning can resume.
    #[doc(hidden)]
    pub fn start_rojo(&mut self, mounts: &[Mount], reflection: &Reflection) -> usize {
        if !self.enabled || r_engine_engine::lua::modules::in_project::is_batch_frozen() || template_files().is_some() || r_engine_engine::files::is_noting() {
            return mounts.len();
        }
        for (index, mount) in mounts.iter().enumerate() {
            // Leave errors to the sequential mount, which reports the first one in project order.
            if !mount.starts_with_service(reflection) {
                return index + 1;
            }
            let MountTarget::Path(raw) = &mount.target else { continue };
            let path = normalize(raw).trim_end_matches('/').to_string();
            if self.rojo.contains_key(&path) {
                continue;
            }
            if self.rojo.len() >= MAX_ROJO_LISTINGS {
                return index;
            }
            let Ok(metadata) = std::fs::metadata(&path) else { return index + 1 };
            if !metadata.is_dir() {
                // Only mount_service_model can decide whether a file can stand for a service.
                if mount.segments.len() == 1 {
                    return index + 1;
                }
                continue;
            }
            let (send, receive) = r_engine_engine::sort::channel::channel();
            let scan_path = path.clone();
            rayon::spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    drop(send.send(listed_now(scan_path)));
                }));
            });
            self.rojo.insert(path, receive);
        }
        mounts.len()
    }

    /// Applies one Rojo tree [`Mount`], reusing its prescanned directory listing if ready
    #[doc(hidden)]
    pub fn mount_at(&mut self, engine: &Engine, spec: &Mount) -> Result<MountCounts, String> {
        let pre_node = if let MountTarget::Path(raw) = &spec.target {
            let path = normalize(raw).trim_end_matches('/').to_string();
            self.rojo.remove(&path).and_then(listing)
        } else {
            None
        };
        mount_at_with_node(engine, spec, pre_node)
    }

    /// The data roots' subtrees mounted from their listings (as mount_subtree mounts each, in
    /// [`data_roots`]' order; listed now if they were not listed ahead).
    pub fn mount_data(&mut self, engine: &Engine, roots: &[String]) {
        let listed = self.data.take().and_then(listing);
        let listed: ScanListing = listed.unwrap_or_else(|| data_roots(roots).into_iter().flat_map(|(root, paths)| paths.into_iter().map(move |path| (root.clone(), path))).map(|(root, path)| { let node = super::listed(format!("{root}/{path}")); (path, node) }).collect());
        let approx: usize = listed.iter().map(|(_, node)| node.approx_instances).sum();
        engine.state.borrow_mut().dom.reserve(approx);
        for (relative, node) in listed {
            mount_scanned_subtree(engine, &relative, node);
        }
    }

    /// Layout root `root` mounted from its listing (listed now if it was not listed ahead).
    pub fn mount(&mut self, engine: &Engine, root: &str) -> MountCounts {
        if let Some(index) = self.early_roots.iter().position(|(path, _)| path == root)
            && let Some(entries) = listing(self.early_roots.remove(index).1)
        {
            let mut scanned = Vec::with_capacity(entries.len());
            for entry in entries {
                match entry {
                    EarlyEntry::Scanned(name, node) => {
                        if engine.reflection.class_by_name(&name).is_some_and(|c| c.service) {
                            scanned.push((name, node));
                        }
                    }
                    EarlyEntry::Deferred(name) => {
                        if engine.reflection.class_by_name(&name).is_some_and(|c| c.service) {
                            let node = listed(format!("{root}/{name}"));
                            scanned.push((name, node));
                        }
                    }
                }
            }
            return mount_scanned_layout_root(engine, scanned);
        }
        let listed = match self.roots.iter().position(|(path, _)| path == root) {
            Some(index) => listing(self.roots.remove(index).1),
            None => None,
        };
        mount_scanned_layout_root(engine, listed.unwrap_or_else(|| scan_layout_root(root, &engine.reflection)))
    }
}

/// Mounts `<Root>/<RelativePath>` onto the instance at the same path below the DataModel.
pub fn mount_subtree(engine: &Engine, root: &str, relative: &str) -> MountCounts {
    mount_scanned_subtree(engine, relative, listed(format!("{root}/{relative}")))
}

fn mount_scanned_subtree(engine: &Engine, relative: &str, node: std::sync::Arc<ScanNode>) -> MountCounts {
    let _body_colors = services::body_colors::mounting(engine);
    let mut mount = MountCounts::default();
    let segments: Vec<&str> = relative.split('/').collect();
    let reflection = &engine.reflection;
    if !reflection.class_by_name(segments[0]).is_some_and(|c| c.service) {
        return mount;
    }
    let game = engine.world().game;
    let Ok(mut current) = services::get_service(engine, game, segments[0]) else { return mount };
    for segment in &segments[1..] {
        let mut state = engine.state.borrow_mut();
        current = ensure_child(&mut state, reflection, current, segment, "Folder", &mut mount);
    }
    if segments.len() == 1 {
        mount_service_directory(engine, &node, current, relative, &mut mount);
    } else {
        mount_directory(engine, &node, current, &mut mount, relative);
    }
    keep_listing(engine, node);
    mount
}

/// Place content: the instances a place stores that its hierarchy snapshot lists by name and class
/// only (a Studio-only Model is a default one: scale 1, no pivot, no sizes). `<repo>/data/place-content/
/// <Place>/<parent path>/*.rbxm` (or `.rbxmx`, `.rbx`) holds them as Studio serialized them: the directories below the place
/// are the path of the parent (`ReplicatedStorage/Shared/Rigs`), each file's
/// roots become its children and replace the snapshot's placeholders of the same names, and the
/// snapshot adds nothing below them (it can be older than the place). An `init.meta.json` there gives the place's instance at its
/// folder's path the values the place file stores for it, in Rojo's meta file form (`{ "properties": { ... }, "attributes": { ... } }`,
/// [`apply_meta`]): `<Place>/Players/init.meta.json` holds the place's Players' properties (CharacterAutoLoads, RespawnTime), as
/// a place file carries its services' values. Returns how many roots were mounted.
pub fn mount_place_content(engine: &Engine, hierarchy: &str) -> usize {
    let _body_colors = services::body_colors::mounting(engine);
    // a standalone run has no checkout of its own: it reads place content only from a repo named with `--repo`
    let names_input_repo = !engine.options.repo.as_os_str().is_empty();
    if r_engine_engine::in_base::is_standalone(&engine.options.repo) && !names_input_repo {
        return 0;
    }
    let Some(place) = Path::new(hierarchy).file_stem().map(|stem| stem.to_string_lossy().into_owned()) else { return 0 };
    let top = repo_path(engine, "data/place-content").join(&place);
    let mut files = Vec::new();
    let mut metas = Vec::new();
    let mut loops = Vec::new();
    place_content_files(&top, None, &mut files, &mut metas, &mut loops);
    for (link, above) in loops {
        engine.warn(format!("place content {}: a link back to {}, which would hold itself; not read", normalize(&link), normalize(&above)));
    }
    r_engine_engine::sort::ord(&mut files);
    let mut mounted = 0;
    for file in files {
        let segments: Vec<String> = file.parent().and_then(|dir| dir.strip_prefix(&top).ok()).map(|rel| rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        let path = normalize(&file.to_string_lossy());
        let Some(service_name) = segments.first() else {
            engine.warn(format!("place content {path}: files go in the folder of their parent's path"));
            continue;
        };
        let game = engine.world().game;
        let Ok(mut parent) = services::get_service(engine, game, service_name) else {
            engine.warn(format!("place content {path}: {service_name} is not a service"));
            continue;
        };
        let mut missing = None;
        for segment in &segments[1..] {
            r_engine_engine::dispatch::lua::instance::in_services::materialize(engine, parent);
            match find_child(&engine.state.borrow(), parent, segment) {
                Some(child) => parent = child,
                None => {
                    missing = Some(segment.clone());
                    break;
                }
            }
        }
        if let Some(segment) = missing {
            engine.warn(format!("place content {path}: no {segment} in the place"));
            continue;
        }
        r_engine_engine::dispatch::lua::instance::in_services::materialize(engine, parent);
        let Some(plan) = mounted_plan(engine, &path) else {
            engine.warn(format!("place content {path}: does not read as a model file"));
            continue;
        };
        // (only the snapshot's placeholders give way, as imported bundles do)
        let names: FxHashSet<&[u8]> = plan.root_names().collect();
        let obsolete: Vec<InstanceId> = {
            let state = engine.state.borrow();
            state.dom.at(parent).children.iter().copied().filter(|&child| state.dom.at(child).has(flags::STUDIO_ONLY) && names.contains(state.dom.at(child).name.as_bytes())).collect()
        };
        // (a directory the hierarchy gave its class keeps what the source tree mounted in it: it moves into the stored
        // instance, a stored script of the same name giving way to the source tree's)
        let carried: Vec<(Str, Vec<InstanceId>)> = {
            let state = engine.state.borrow();
            obsolete
                .iter()
                .map(|&child| {
                    let kept = state.dom.at(child).children.iter().copied().filter(|&kid| !state.dom.at(kid).has(flags::STUDIO_ONLY)).collect();
                    (state.dom.at(child).name.clone(), kept)
                })
                .collect()
        };
        for child in obsolete {
            r_engine_engine::dispatch::lua::instance::in_services::set_parent(engine, child, None).ok();
        }
        // (and the file is the whole subtree: the snapshot, which can be older than the place, adds nothing below it)
        let roots = plan.instantiate(engine, Some(parent));
        for (name, kids) in carried {
            let Some(root) = roots.iter().copied().find(|&root| engine.state.borrow().dom.at(root).name == name) else { continue };
            for kid in kids {
                let stored = {
                    let state = engine.state.borrow();
                    let kid_name = state.dom.at(kid).name.clone();
                    find_child(&state, root, &kid_name.to_str_lossy()).map(|stored| {
                        let script = |id: InstanceId| engine.reflection.is_k(state.dom.at(id).class, KClass::LuaSourceContainer);
                        (stored, script(stored) && script(kid))
                    })
                };
                match stored {
                    Some((stored, true)) => {
                        r_engine_engine::dispatch::lua::instance::in_services::set_parent(engine, stored, None).ok();
                    }
                    Some((_, false)) => continue,
                    None => {}
                }
                r_engine_engine::dispatch::lua::instance::in_services::set_parent(engine, kid, Some(root)).ok();
            }
        }
        let mut state = engine.state.borrow_mut();
        for &root in &roots {
            state.dom.at_mut(root).set_studio_node(StudioNode::None);
        }
        mounted += roots.len();
    }
    // (then the values the place stores for its own instances, a service's first)
    r_engine_engine::sort::ord(&mut metas);
    for file in metas {
        let path = normalize(&file.to_string_lossy());
        let segments: Vec<String> = file.parent().and_then(|dir| dir.strip_prefix(&top).ok()).map(|rel| rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        let Some(service_name) = segments.first() else {
            engine.warn(format!("place content {path}: an init.meta.json goes in the folder of its instance's path (Players/init.meta.json)"));
            continue;
        };
        let game = engine.world().game;
        let Ok(mut target) = services::get_service(engine, game, service_name) else {
            engine.warn(format!("place content {path}: {service_name} is not a service"));
            continue;
        };
        let mut missing = None;
        for segment in &segments[1..] {
            r_engine_engine::dispatch::lua::instance::in_services::materialize(engine, target);
            match find_child(&engine.state.borrow(), target, segment) {
                Some(child) => target = child,
                None => {
                    missing = Some(segment.clone());
                    break;
                }
            }
        }
        if let Some(segment) = missing {
            engine.warn(format!("place content {path}: no {segment} in the place"));
            continue;
        }
        let Some(meta) = read_meta(engine, &path, true) else { continue };
        if let Some(class_name) = &meta.class_name {
            engine.warn(format!("place content {path}: className {class_name} names no class here (the place's instance is there); its values are applied"));
        }
        apply_meta(engine, target, meta, &path);
    }
    mounted
}

/// Turns a mounted place file's Technology into its LightingStyle and PrioritizeLightingQuality, as Roblox does where the file's
/// Lighting lacks [`MIGRATED_LIGHTING`] (or has it false): Studio as it opens the place reads the migrated values whatever the file
/// saves, and a play test's server starts from that copy, so it and its clients have them (unmodified Studio 0.751.0.7511587, a play
/// test of a Compatibility place: the server's Script and the client's LocalScript read Soft and false and the same two effects, the
/// client's replicated from the server's). The table is the one measured 2026-12-13 on 0.750 for Technology 0 to 5 and none; with the
/// marker every side reads the file's. A Compatibility place also gets Studio's ColorGrading and Bloom ([`add_compatibility_effects`]).
/// Only a live game's server (`--studio false`) has what the file saves, as a Roblox server had in that measurement: no Studio opened
/// its place. Called once the place's snapshots are mounted and before a project's values, which win ([`merge_values`]).
#[doc(hidden)]
pub fn migrate_place_lighting(engine: &Engine) {
    let Ok(lighting) = services::get_service(engine, engine.world().game, "Lighting") else { return };
    let migrated = {
        let state = engine.state.borrow();
        let cold = state.dom.at(lighting).cold();
        if cold.attributes.iter().any(|(name, value)| name.as_bytes() == MIGRATED_LIGHTING.as_bytes() && matches!(value, Value::Bool(true))) {
            return;
        }
        let technology = cold.unmodeled.as_ref().and_then(|unmodeled| unmodeled.iter().find(|(name, _)| *name == "Technology")).and_then(|(_, value)| match value {
            rbx_dom_weak::types::Variant::Enum(item) => Some(item.to_u32()),
            _ => None,
        });
        (migrated_lighting(technology), technology)
    };
    let (migrated, technology) = migrated;
    engine.state.borrow_mut().project.migrated_lighting = migrated;
    if engine.options.server() && !engine.options.studio {
        return;
    }
    give_migrated_lighting(engine, lighting, migrated);
    // (Studio leaves on the Lighting it migrates (edit view, 0.751.0.7511587): RBX_LightingTechnologyUnifiedMigration true and
    // RBX_OriginalTechnologyOnFileLoad, the file's Technology (Legacy recorded as 1, a Lighting saving none as 2), on every place; on a
    // Compatibility place also RBX_BackupBrightness and RBX_BackupExposureCompensation, the values it had before (1 and 0 where it saved
    // none), and RBX_LightingCompatibilityMigrated true. A Voxel place gets no backups.)
    let original = match technology {
        None => 2,
        Some(0) => 1,
        Some(technology) => technology,
    };
    let mut state = engine.state.borrow_mut();
    core::in_services::set_attribute(&mut state, &engine.reflection, lighting, Str::from(MIGRATED_LIGHTING), Value::Bool(true));
    core::in_services::set_attribute(&mut state, &engine.reflection, lighting, Str::from("RBX_OriginalTechnologyOnFileLoad"), Value::Number(f64::from(original)));
}

/// Gives `lighting` a place's migrated values ([`migrate_place_lighting`])
#[doc(hidden)]
pub fn give_migrated_lighting(engine: &Engine, lighting: InstanceId, migrated: MigratedLighting) {
    let style = migrated.soft.and_then(|soft| dom_enum_value(&engine.reflection, "Lighting", "LightingStyle", u32::from(soft)));
    let quality = migrated.prioritize_quality.map(Value::Bool);
    for (property, value) in [("LightingStyle", style), ("PrioritizeLightingQuality", quality)] {
        if let (Some(value), Some(name)) = (value, engine.reflection.name_id(property)) {
            core::raw_set_silent(&mut engine.state.borrow_mut(), &engine.reflection, lighting, name, value);
        }
    }
    if migrated.compatibility {
        migrate_compatibility(engine, lighting);
    }
}

/// What Studio does to a Compatibility place's Lighting beside the style (Studio's edit view, 0.751.0.7511587, read before any script
/// ran, on Compatibility places saving no effect, a disabled BloomEffect, an enabled one, an enabled or a disabled ColorGradingEffect,
/// an enabled BloomEffect and a ColorGradingEffect, a disabled BloomEffect and a disabled ColorGradingEffect, and an enabled
/// ColorCorrectionEffect):
/// - its first saved ColorGradingEffect is enabled and given the Retro tonemapper (a Voxel place reads a saved preset 0 as Default:
///   the migration does it), or where it saves none, "ColorGrading" (Retro) is added ([`add_compatibility_effects`]);
/// - where it saves no enabled BloomEffect, "Bloom" (Intensity 0, Size 24, Threshold 0.95) is added, beside a disabled one it keeps;
/// - what is added comes after the saved children, the ColorGradingEffect first; other children (a ColorCorrectionEffect) do not count
///   and are kept (a Sky is not read);
/// - Brightness becomes [`compatibility_brightness`] of it (an unsaved Brightness reads 1 in such a file) and ExposureCompensation 0,
///   whatever it saved: Studio's grid of saved Brightness 0.5, 1, 2, 2.5 and 3 at ExposureCompensation -1, 0 and 0.5 reads 0.5605743,
///   1.9812492, 3.1333864, 3.135266 and 3.135266 at every exposure, as the conversion gives them, and 0 for the exposure.
///
/// (r-object does the same as it reads such a place: scene/environment.rs migrate_compatibility.)
fn migrate_compatibility(engine: &Engine, lighting: InstanceId) {
    let reflection = &engine.reflection;
    let (grading, enabled_bloom, brightness, exposure) = {
        let state = engine.state.borrow();
        let class = |child: InstanceId| &*reflection.class(state.dom.at(child).class).name;
        let enabled = |child: InstanceId| !reflection.name_id("Enabled").is_some_and(|enabled| matches!(state.dom.at(child).props().get(enabled), Some(Value::Bool(false))));
        let children = state.dom.children_of(lighting);
        let grading = children.iter().copied().find(|&child| class(child) == "ColorGradingEffect");
        let enabled_bloom = children.iter().any(|&child| class(child) == "BloomEffect" && enabled(child));
        // (a property the file leaves out reads as Studio reads it there: Brightness 1, ExposureCompensation 0)
        let number = |property: &str| reflection.name_id(property).and_then(|name| match state.dom.at(lighting).props().get(name) {
            Some(Value::Number(value)) => Some(*value),
            _ => None,
        });
        (grading, enabled_bloom, number("Brightness"), number("ExposureCompensation"))
    };
    let converted = f64::from(compatibility_brightness(brightness.unwrap_or(1.0) as f32));
    let backups = [
        ("RBX_BackupBrightness", Value::Number(brightness.unwrap_or(1.0))),
        ("RBX_BackupExposureCompensation", Value::Number(exposure.unwrap_or(0.0))),
        ("RBX_LightingCompatibilityMigrated", Value::Bool(true)),
    ];
    for (name, value) in backups {
        core::in_services::set_attribute(&mut engine.state.borrow_mut(), reflection, lighting, Str::from(name), value);
    }
    for (property, value) in [("Brightness", converted), ("ExposureCompensation", 0.0)] {
        if let Some(name) = reflection.name_id(property) {
            core::raw_set_silent(&mut engine.state.borrow_mut(), reflection, lighting, name, Value::Number(value));
        }
    }
    let retro = dom_enum_value(reflection, "ColorGradingEffect", "TonemapperPreset", 1);
    match grading {
        Some(grading) => {
            for (property, value) in [("Enabled", Some(Value::Bool(true))), ("TonemapperPreset", retro)] {
                if let (Some(value), Some(name)) = (value, reflection.name_id(property)) {
                    core::raw_set_silent(&mut engine.state.borrow_mut(), reflection, grading, name, value);
                }
            }
        }
        None => add_compatibility_effects(engine, lighting, &["ColorGradingEffect"]),
    }
    if !enabled_bloom {
        add_compatibility_effects(engine, lighting, &["BloomEffect"]);
    }
}

/// The ColorGradingEffect "ColorGrading" with the Retro tonemapper and the BloomEffect "Bloom" of Intensity 0, Size 24 and Threshold
/// 0.95, both enabled, that Studio adds under a Compatibility place's Lighting ([`migrate_compatibility`]); a play test's server holds
/// them and its client takes them with the server's Lighting. (r-object does the same as it reads such a place:
/// scene/environment.rs migrate_compatibility.)
fn add_compatibility_effects(engine: &Engine, lighting: InstanceId, classes: &[&str]) {
    let reflection = &engine.reflection;
    let retro = dom_enum_value(reflection, "ColorGradingEffect", "TonemapperPreset", 1);
    let effects = [
        ("ColorGradingEffect", "ColorGrading", vec![("Enabled", Some(Value::Bool(true))), ("TonemapperPreset", retro)]),
        (
            "BloomEffect",
            "Bloom",
            vec![
                ("Enabled", Some(Value::Bool(true))),
                ("Intensity", Some(Value::Number(0.0))),
                ("Size", Some(Value::Number(24.0))),
                ("Threshold", Some(Value::Number(0.95))),
            ],
        ),
    ];
    let hooks = engine.hooks.borrow();
    let mut state = engine.state.borrow_mut();
    for (class, name, values) in effects.into_iter().filter(|(class, _, _)| classes.contains(class)) {
        let Some(class) = reflection.class_id(class) else { continue };
        let id = core::create(&mut state, reflection, class);
        core::raw_set_silent(&mut state, reflection, id, K::Name as NameId, Value::String(Str::from(name)));
        for (property, value) in values {
            if let (Some(value), Some(property)) = (value, reflection.name_id(property)) {
                core::raw_set_silent(&mut state, reflection, id, property, value);
            }
        }
        if let Err(error) = core::in_services::set_parent(&mut state, reflection, &hooks, id, Some(lighting)) {
            drop(state);
            drop(hooks);
            engine.warn(format!("Lighting's {name}: {error:?}"));
            return;
        }
    }
}
