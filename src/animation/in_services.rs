//! The `animation` operations compiled in `r-engine`.

use super::*;
use crate::behaviors::lua::none;
use crate::behaviors::lua::signal_value;
use crate::behaviors::lua::values;
use crate::behaviors::services::Behaviors;
use crate::behaviors::services::FIRST;
use crate::behaviors::services::content_provider::Status;
use crate::behaviors::services::content_provider;
use crate::behaviors::services::method;
use crate::behaviors::services::strings;
use crate::luau::prelude::*;
use std::rc::Rc;
use std::sync::Arc;
use crate::behaviors::lua::instance_value;

/// The Animator of a Humanoid or AnimationController: its Animator child, else a new one (as
/// Humanoid:LoadAnimation makes it).
fn animator_of(engine: &Engine, names: &Names, owner: InstanceId, make: bool) -> Result<Option<InstanceId>, Flow> {
    let mut state = engine.state.borrow_mut();
    if state.dom.at(owner).class == names.animator_class {
        return Ok(Some(owner));
    }
    let found = state.dom.children_of(owner).iter().copied().find(|&child| state.dom.at(child).class == names.animator_class);
    if found.is_some() || !make {
        return Ok(found);
    }
    let hooks = engine.hooks.borrow();
    let animator = core::new_instance(&mut state, &engine.reflection, &hooks, "Animator", Some(owner)).map_err(Flow::Error)?;
    Ok(Some(animator))
}

enum Asset {
    Animation(String),
    Downloading(String, crate::behaviors::fetches::Receipt),
    Sound(Str),
    /// An image's or a mesh's, which another property names (content_provider.rs `held`)
    Held(String, content_provider::Kind),
    Uri(String),
    File(String, crate::behaviors::fetches::PreloadFile),
}

/// ContentProvider:PreloadAsync's animations: every Animation among `items` and their descendants
/// starts its asset's fetch (cost::ANIMATION_FETCH). Returns the seconds until the last of them arrives
/// (0 when all are here; None while a live engine downloads one of them, crate::behaviors::fetches: ask again, `again` false) and, for each item that is or holds an Animation, the ids of those that have one, in tree
/// order, with whether each loads ([`source::preloaded`]): what PreloadAsync calls back with (None for an item that
/// holds none). Measured:
/// PreloadAsync waits for them, then LoadAnimation has Length at once; in Studio 0.747's client
/// (2026-11-24) it calls back once per Animation that has an id, with that id and Success or Failure,
/// and not for the Folder holding them or an Animation without one.
///
/// A server never ends an image's fetch (Studio 0.751, `studio_preload_files`): true when an item names an image there, and its report
/// holds what else it names. The last result marks a list of registered clips on a playing client. Each callback has
/// its own thread, and the already successful clips report before the others (Studio 0.751).
#[doc(hidden)]
pub fn preload_items(
    engine: &Rc<Engine>,
    items: &[PreloadItem],
    again: bool,
    after_ready: Option<&mut Vec<String>>,
) -> (Option<f64>, Vec<Preloaded>, bool, bool) {
    let mut batch = preload_batch(engine, items, again);
    poll_preload(engine, &mut batch, again, after_ready)
}

/// An instance tree can change or disappear while its first fetch is on the way. Studio 0.751
/// reports the ids it saw at submission, including when a caller changes a MeshId or clears the list.
#[doc(hidden)]
pub struct PreloadBatch {
    items: Vec<Option<Vec<Asset>>>,
    #[doc(hidden)]
    pub number: u64,
    #[doc(hidden)]
    pub detached: bool,
}

#[doc(hidden)]
pub fn preload_batch(engine: &Engine, items: &[PreloadItem], again: bool) -> PreloadBatch {
    let Some((_, names)) = extension(engine).state.borrow().clone() else {
        return PreloadBatch { items: (0..items.len()).map(|_| None).collect(), number: 0, detached: false };
    };
    let state = engine.state.borrow();
    let mut uris = Vec::with_capacity(items.len());
    let (mut looked, mut images, mut emitters, mut meshes, mut sounds) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for item in items {
        let item = match item {
            PreloadItem::Instance(id) => *id,
            PreloadItem::Uri(uri) => {
                images += usize::from(!uri.is_empty());
                uris.push(Some(vec![Asset::Uri(uri.clone())]));
                continue;
            }
        };
        let mut held = Vec::new();
        let mut others = Vec::new();
        if state.dom.get(item).is_some() {
            for id in std::iter::once(item).chain(state.dom.descendants(item)) {
                looked += 1;
                let class = state.dom.at(id).class;
                if class == names.animation_class {
                    held.push(Asset::Animation(animation_uri(&state, &names, id)));
                } else if let Some(uri) = crate::behaviors::world::sound::preload_uri(&state, id) {
                    sounds += usize::from(!uri.is_empty());
                    held.push(Asset::Sound(uri));
                } else {
                    content_provider::held(engine, &state, id, &mut others);
                    let shown = others.iter().filter(|(uri, kind)| !uri.is_empty() && *kind == content_provider::Kind::Image).count();
                    images += shown;
                    emitters += usize::from(shown > 0 && class == names.emitter_class);
                    meshes += others.iter().filter(|(uri, kind)| !uri.is_empty() && *kind == content_provider::Kind::Mesh).count();
                    held.extend(others.drain(..).map(|(uri, kind)| Asset::Held(uri, kind)));
                }
            }
        }
        uris.push((!held.is_empty()).then_some(held));
    }
    // (charge for walking the tree once, even when downloads take several frames)
    if again {
        let first = state.sched.touched.borrow_mut().first_path(crate::behaviors::cost::Path::Preload);
        let seconds = first
            + crate::behaviors::cost::PRELOAD_CALL
            + looked as f64 * crate::behaviors::cost::PRELOAD_LOOKED
            + if images + meshes + sounds > 0 { crate::behaviors::cost::PRELOAD_FETCH } else { 0.0 }
            + images as f64 * crate::behaviors::cost::PRELOAD_IMAGE
            + emitters as f64 * crate::behaviors::cost::PRELOAD_EMITTER
            + meshes as f64 * crate::behaviors::cost::PRELOAD_MESH
            + sounds as f64 * crate::behaviors::cost::PRELOAD_SOUND
            + if sounds > 0 { crate::behaviors::cost::PRELOAD_FIRST_SOUND } else { 0.0 };
        state.sched.charge(seconds);
        crate::behaviors::boundary::add_cost(seconds);
    }
    PreloadBatch { items: uris, number: content_provider::batch_number(engine), detached: false }
}

/// Poll the original batch without re-reading instances or charging for a second walk.
#[doc(hidden)]
pub fn poll_preload(
    engine: &Rc<Engine>,
    batch: &mut PreloadBatch,
    again: bool,
    after_ready: Option<&mut Vec<String>>,
) -> (Option<f64>, Vec<Preloaded>, bool, bool) {
    let uris = &mut batch.items;
    let server = engine.options.server();
    let now = engine.state.borrow().sched.now;
    let mut wait: f64 = 0.0;
    let (mut fetching, mut never) = (false, false);
    let playing = again && !server && !engine.options.edit_mode();
    // Decide for the whole list before publishing its first Loading. A later sound,
    // file or curve must not reorder the notifications of an eligible prefix.
    let mut after_ready = after_ready.filter(|_| {
        if !playing {
            return false;
        }
        let clips = source::loader(engine).borrow();
        uris.iter().flatten().flatten().all(|asset| {
            let Asset::Animation(uri) = asset else { return false };
            let key = uri.trim();
            !source::is_active(key) && clips.registered.contains_key(key)
                && clips.kept.get(key).and_then(|(_, tree)| tree.nodes().first())
                    .is_some_and(|root| &*engine.reflection.class(root.class).name == "KeyframeSequence")
        })
    });
    let mut registered = playing;
    let mut has_ready = false;
    let mut reports = Vec::with_capacity(uris.len());
    let mut files = rustc_hash::FxHashMap::default();
    for held in uris {
        let Some(held) = held else {
            reports.push(None);
            continue;
        };
        let mut report = Vec::new();
        for asset in held {
            // A provider property and a direct id can name the same number but wait
            // for different files. Bind to the submitted request, not the current cache.
            let mut detach = false;
            let mut publish_loading = true;
            let file = match &*asset {
                Asset::Held(uri, content_provider::Kind::Image) if !server && !uri.is_empty() && !content_provider::is_content_file(uri) => {
                    // In three sessions a numeric image request kept its previous status until the
                    // callback. It did not publish Loading like a mesh (api_client_image_signals).
                    publish_loading = false;
                    crate::behaviors::content_id::asset(uri).map(|id| {
                        detach = again;
                        let file = files.entry((content_provider::Kind::Image, id)).or_insert_with(|| crate::behaviors::images::preload(engine, uri, id, again));
                        (uri.clone(), file.clone())
                    })
                }
                Asset::Held(uri, content_provider::Kind::Mesh) if !uri.is_empty() => {
                    let file = if content_provider::is_content_file(uri) {
                        detach = again;
                        let (loads, _) = content_provider::fetch(engine, uri, content_provider::Kind::Mesh);
                        crate::behaviors::fetches::PreloadFile::Ready(loads)
                    } else if let Some(asset) = crate::behaviors::content_id::asset(uri) {
                        detach = again;
                        files.entry((content_provider::Kind::Mesh, asset)).or_insert_with(|| crate::behaviors::meshes::preload(engine, uri, again)).clone()
                    } else {
                        crate::behaviors::fetches::PreloadFile::Ready(false)
                    };
                    Some((uri.clone(), file))
                }
                Asset::Uri(uri) if !server && !uri.is_empty() && !source::known_animation(engine, uri) => {
                    let (file, submitted) = content_provider::preload_uri(engine, uri, again);
                    publish_loading = false;
                    detach = again && submitted;
                    Some((uri.clone(), file))
                }
                _ => None,
            };
            if let Some((uri, file)) = file {
                batch.detached |= detach;
                if publish_loading && detach {
                    content_provider::start_file(engine, &uri);
                }
                *asset = Asset::File(uri, file);
            }
            if let Asset::File(uri, file) = asset {
                registered = false;
                fetching |= detach;
                if let Some(loads) = file.poll() {
                    report.push((uri.clone(), loads));
                } else {
                    fetching = true;
                }
                continue;
            }
            let item = &*asset;
            let uri = match item {
                Asset::File(..) => unreachable!(),
                Asset::Animation(uri) | Asset::Downloading(uri, _) | Asset::Held(uri, _) | Asset::Uri(uri) => uri.as_str(),
                Asset::Sound(uri) => &uri.to_str_lossy(),
            };
            if uri.is_empty() {
                continue;
            }
            // (a text id is fetched as an image, but one of a clip r-engine has: a script's AnimationId)
            let image = match item {
                Asset::Held(_, kind) => *kind == content_provider::Kind::Image,
                Asset::Uri(uri) => !source::known_animation(engine, uri),
                Asset::Animation(_) | Asset::Downloading(..) | Asset::Sound(_) | Asset::File(..) => false,
            };
            if server && image {
                never = true;
                continue;
            }
            let first_clip = playing && engine.options.studio && matches!(item, Asset::Animation(_)) && !source::is_loaded(engine, uri);
            // (every one is asked for before the first is waited for)
            let result = match item {
                // (a Sound's file of Roblox's own reads Success on a client and a server, there or not)
                Asset::Sound(_) if content_provider::is_content_file(uri) => Some((false, true)),
                Asset::Sound(sound) => crate::behaviors::world::sound::length_of(engine, sound).map(|result| (false, result.is_ok())),
                Asset::Held(uri, kind) => {
                    let (loads, logged) = content_provider::fetch(engine, uri, *kind);
                    // (the call waits a frame at least, so that what it logged reaches MessageOut first)
                    if logged {
                        wait = wait.max(f64::MIN_POSITIVE);
                    }
                    Some((false, loads))
                }
                // Use the ordinary clip decoder for a delivery that arrived. Never
                // consult the retry's cache entry for a delivery that failed.
                Asset::Downloading(_, receipt) if receipt.result().is_none() => None,
                Asset::Downloading(_, receipt) if matches!(receipt.result(), Some(Err(_))) => {
                    crate::behaviors::files::note_unchecked("an animation failed to load");
                    Some((false, false))
                }
                _ => match source::preloaded(engine, uri, again) {
                    Ok(result) => Some(result),
                    Err(receipt) => {
                        batch.detached = true;
                        content_provider::animation_download(engine, uri, &receipt, batch.number);
                        *asset = Asset::Downloading(uri.to_owned(), receipt);
                        fetching = true;
                        continue;
                    }
                },
            };
            let Some((fetched, loads)) = result else {
                content_provider::loading(engine, uri, batch.number);
                fetching = true;
                continue;
            };
            // The first response still arrives asynchronously for scripts when the
            // host did the download before returning. Keep the queue alive independently
            // of the caller until then. Registered and malformed ids have no download.
            if again && !loads && !fetched && matches!(item, Asset::Animation(_))
                && crate::behaviors::content_id::animation(uri).ok().flatten().is_some()
                && crate::behaviors::fetches::loading(engine).is_some_and(|loading| loading.download)
                && !source::is_registered(engine, uri)
            {
                content_provider::animation_failure(engine, uri, batch.number);
                batch.detached = true;
                fetching = true;
            }
            if fetched {
                let remaining = source::arrival(engine, uri) - now;
                if remaining > 0.0 {
                    if !again {
                        content_provider::loading(engine, uri, batch.number);
                    } else if loads {
                        content_provider::animation_wait(engine, uri, batch.number);
                    } else {
                        content_provider::animation_failure(engine, uri, batch.number);
                    }
                    batch.detached = true;
                    fetching |= again;
                    wait = wait.max(remaining);
                }
            } else if loads && !server && !engine.options.edit_mode() && matches!(item, Asset::Animation(_)) {
                if first_clip {
                    charge_sequence(engine, uri, crate::behaviors::cost::prepare_sequence);
                    if source::pending_preload(engine, uri) {
                        if let Some(later) = after_ready.as_deref_mut().filter(|_| has_ready && registered) {
                            later.push(uri.to_owned());
                        } else {
                            content_provider::loading(engine, uri, batch.number);
                        }
                    }
                }
                has_ready |= after_ready.is_some() && content_provider::status(engine, uri) == "Success";
                // A registered clip has no download. Even a repeat PreloadAsync of its Animation
                // yields on a playing client (Studio 0.751). services.luau selects the resumption point.
                wait = wait.max(f64::MIN_POSITIVE);
            }
            registered &= !fetched && loads && matches!(item, Asset::Animation(_));
            report.push((uri.to_owned(), loads));
            // Preserve a completed item while its neighbours wait. In particular,
            // fetching a missing local file again would log once per frame.
            if !fetched {
                *asset = Asset::File(uri.to_owned(), crate::behaviors::fetches::PreloadFile::Ready(loads));
            }
        }
        reports.push(Some(report));
    }
    ((!fetching).then_some(wait), reports, never, registered && wait > 0.0 && !fetching)
}

// Use the registered snapshot. The instance may have changed or been destroyed, and
// a second registration of the same content can share the first registration's ID.
fn charge_sequence(engine: &Engine, uri: &str, price: fn(usize, usize) -> f64) {
    let clips = source::loader(engine).borrow();
    let Some((_, tree)) = clips.kept.get(uri.trim()) else { return };
    let Some((root, nodes)) = tree.nodes().split_first() else { return };
    if &*engine.reflection.class(root.class).name != "KeyframeSequence" {
        return;
    }
    let (mut keys, mut poses) = (0, 0);
    for node in nodes {
        match &*engine.reflection.class(node.class).name {
            "Keyframe" => keys += 1,
            "Pose" => poses += 1,
            _ => {}
        }
    }
    let seconds = price(keys, poses);
    engine.state.borrow().sched.charge(seconds);
    crate::behaviors::boundary::add_cost(seconds);
}

fn load(lua: &Lua, engine: &Rc<Engine>, shared: &Shared, names: &Names, owner: InstanceId, args: &Args) -> Result<LuaMultiValue, Flow> {
    let animation = args.instance(1).filter(|&id| engine.state.borrow().dom.at(id).class == names.animation_class);
    let Some(animation) = animation else {
        return Err(Flow::Error(ScriptError::plain("LoadAnimation requires an Animation object")));
    };
    let animator = animator_of(engine, names, owner, true)?.expect("made");
    let track = load_track(engine, shared, names, animator, animation, Relay::Own, true)?;
    Ok(values([instance_value(lua, engine, track)?]))
}

/// A new track of `animator` for `animation` (LoadAnimation's work)
fn load_track(
    engine: &Rc<Engine>, shared: &Shared, names: &Names, animator: InstanceId, animation: InstanceId, relay: Relay, script: bool,
) -> Result<InstanceId, Flow> {
    let (uri, animation_name) = {
        let state = engine.state.borrow();
        (animation_uri(&state, names, animation), state.dom.at(animation).name.clone())
    };

    let asked = asks(&engine.state.borrow(), &engine.reflection, names, animator);
    let registered = source::is_registered(engine, &uri);
    let unplaced = !asked && registered && !source::is_active(&uri);
    // (a rig outside the DataModel loads nothing yet, so it takes the copy that is played as it comes in)
    let played_copy = if unplaced { None } else { source::played_copy(engine, &uri) };
    // (an `active://` id that is none, or names no registered clip, raises here)
    let live = match source::active_clip(engine, &uri) {
        Some(found) => Some(found.map_err(|problem| Flow::Error(ScriptError::plain(problem)))?),
        None => played_copy,
    };
    // (measured in Studio 0.747's client, 2026-11-24: an empty id, and one the Animator cannot read, raise here too;
    // crate::behaviors::content_id::animation)
    if uri.is_empty() {
        return Err(Flow::Error(ScriptError::plain(crate::behaviors::content_id::EMPTY_FOR_LOAD)));
    }
    // An Animator outside the DataModel reads no id: one no client can read ("SoundId", "4848") gives it a track of no length
    // that plays, with no warning, and still plays once the Animator is moved in; inside the DataModel (under any service) the
    // same id raises (measured, Studio 0.748, a playing client and a server alike, 2026-12-01: an Animator with no parent, or
    // under a Humanoid or an AnimationController in a parentless model or one taken out of the Workspace)
    let unread_outside = if !registered && let Err(problem) = crate::behaviors::content_id::animation(&uri) {
        if placement(&engine.state.borrow(), &engine.reflection, names, animator) != Placement::Outside {
            return Err(Flow::Error(ScriptError::plain(problem)));
        }
        true
    } else {
        false
    };
    let mut wait = Wait::None;
    let mut live_built: Option<Arc<clip::Clip>> = None;
    let clip = if unread_outside {
        None
    } else if let Some(copy) = live {
        follow(engine, shared);
        match shared.borrow().live_cached(copy) {
            Some(cached) => Some(cached),
            None => {
                let built = Arc::new(live_clip(engine, copy));
                live_built = Some(Arc::clone(&built));
                Some(built)
            }
        }
    } else {
        match source::resolve(engine, &uri, true) {
            Ok(source::Plays::Clip(clip)) => Some(clip),
            Ok(source::Plays::Nothing) => None,
            // (Length 0 until it arrives, as a client's first fetch: [`fetched`])
            Ok(source::Plays::Fetching(file)) => {
                wait = Wait::File { file: file.into_boxed_str(), asked };
                None
            }
            Err(error) => {
                warn_unloaded(engine, &uri, &error);
                None
            }
        }
    };
    if live.is_none() && !unplaced && clip.as_ref().is_some_and(|clip| !clip.curve)
        && source::loaded_as_registered(engine, &uri)
        && script && engine.options.studio && !engine.options.server() && !engine.options.edit_mode()
    {
        charge_sequence(engine, &uri, crate::behaviors::cost::first_sequence_track);
    }
    // An asset not fetched yet arrives later (cost::ANIMATION_FETCH), a registered clip's first tracks take it a frame later
    let clip = match clip {
        Some(found) if !registered => {
            let arrives = source::arrival(engine, &uri);
            // (nor one that is here already, to an Animator outside the DataModel: [`Placement::Outside`])
            let outside = || placement(&engine.state.borrow(), &engine.reflection, names, animator) == Placement::Outside;
            if !asked {
                wait = Wait::UnplacedAsset(arrives, found);
                None
            } else if arrives > engine.state.borrow().sched.now + 1e-9 || outside() {
                wait = Wait::At(arrives, found);
                None
            } else {
                Some(found)
            }
        }
        Some(found) if unplaced => {
            wait = Wait::UnplacedRegistered(found);
            None
        }
        Some(found) if !source::track_ready(engine, &uri) => {
            if source::needs_provider_response(engine, &uri, false) {
                content_provider::finish(engine, &uri, true);
            }
            wait = Wait::Registered(found);
            None
        }
        other => other,
    };
    let reflection = &engine.reflection;
    let track = {
        let mut state = engine.state.borrow_mut();
        let track = core::create(&mut state, reflection, names.track_class);
        set(&mut state, reflection, track, crate::behaviors::K::Name as NameId, Value::String(animation_name));
        set(&mut state, reflection, track, names.animation, Value::Instance(animation));
        let (length, looped, priority) = clip.as_ref().map_or((0.0, false, clip::PRIORITY_ACTION), |clip| (clip.length as f64, clip.looped, clip.priority));
        set(&mut state, reflection, track, names.length, Value::Number(length));
        set(&mut state, reflection, track, names.looped, Value::Bool(looped));
        if let Some(item) = names.priority_item(priority) {
            set(&mut state, reflection, track, names.priority, Value::EnumItem(item));
        }
        set(&mut state, reflection, track, names.is_playing, Value::Bool(false));
        set(&mut state, reflection, track, names.speed, Value::Number(1.0));
        set(&mut state, reflection, track, names.time_position, Value::Number(0.0));
        // (measured: WeightTarget is 0 until the track is played)
        set(&mut state, reflection, track, names.weight_current, Value::Number(0.0));
        set(&mut state, reflection, track, names.weight_target, Value::Number(0.0));
        track
    };
    if matches!(wait, Wait::UnplacedRegistered(_) | Wait::UnplacedAsset(..) | Wait::File { asked: false, .. }) {
        follow_rigs(engine, shared);
    }
    let mut animations = shared.borrow_mut();
    if wait.is_waiting() {
        if !registered {
            if let Wait::File { file, .. } = &wait {
                let receipt = crate::behaviors::fetches::Receipt::pending(engine, file);
                content_provider::animation_download(engine, &uri, &receipt, content_provider::batch_number(engine));
            } else {
                content_provider::animation_wait(engine, &uri, content_provider::batch_number(engine));
            }
        }
    } else if clip.is_some() && !registered {
        content_provider::finish(engine, &uri, true);
    }
    animations.insert_track(
        track,
        Track::new(animator, clip, Str::from(uri.as_str()), relay),
        wait,
        live.map(|copy| (copy, live_built)),
    );
    Ok(track)
}

/// A new track of `animator` for `animation` that the engine plays itself in a client script's place (world/character_mood.rs), its
/// Priority written Core; None where LoadAnimation raises.
pub(crate) fn load_engine_track(engine: &Rc<Engine>, animator: InstanceId, animation: InstanceId) -> Option<InstanceId> {
    let (shared, names) = engine.extension::<AnimationExtension>()?.state.borrow().clone()?;
    let track = load_track(engine, &shared, &names, animator, animation, Relay::Own, false).ok()?;
    if let Some(core) = names.priority_item(clip::PRIORITY_CORE) {
        write_flag(engine, &shared, &names, track, names.priority, Value::EnumItem(core));
    }
    Some(track)
}

/// GetPlayingAnimationTracks: the tracks the Animator steps, in the order they joined, so a stopped one is listed until the step after its
/// fade drops it (tools/parity/probes/studio_track_list.luau).
fn playing_tracks(lua: &Lua, engine: &Rc<Engine>, shared: &Shared, names: &Names, owner: InstanceId) -> Result<LuaMultiValue, Flow> {
    let table = lua.create_table()?;
    if let Some(animator) = animator_of(engine, names, owner, false)? {
        for id in shared.borrow().animator_active_tracks(animator) {
            table.raw_push(&instance_value(lua, engine, id)?)?;
        }
    }
    Ok(values([LuaValue::Table(table)]))
}

/// The other side's track changed (loopback/replicate.rs): its copy here, the one track of `animator` for `asset` (however many
/// tracks of the asset the sender has, they all drive the one copy: measured, two played on the server list one track on a client,
/// with the weight of the last played and the Looped written to the first, and a stop of either stops it), made by the first Play
/// (named "Animation" after its Animation, a new one that is in no place with the sender's AnimationId) and let go once
/// it has ended (the asset's next Play then makes a new one, whose fade starts from 0: a server and two clients
/// of Studio 0.751 our own automation tool ran, two sessions alike, recording automation/loopback/animation_replication), takes the
/// change as a script's own call would: AnimationPlayed fires at each Play, a playing copy's fade starts from the weight it has,
/// the time runs on from the sender's time at the change, held while its asset is on the way here, and it steps and poses here. On
/// the server, `from` is the player whose client sent it: its changes go on to the other clients ([`replicate`]).
#[doc(hidden)]
pub fn receive(engine: &Rc<Engine>, animator: InstanceId, asset: &Str, op: &TrackOp, from: Option<InstanceId>) {
    let Some((shared, names)) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()) else { return };
    if engine.state.borrow().dom.get(animator).is_none_or(|instance| instance.class != names.animator_class || instance.has(crate::behaviors::dom::flags::DESTROYED)) {
        return;
    }
    let mut found = shared.borrow().copies.get(&animator).and_then(|copies| copies.iter().find(|(kept, _)| kept == asset).map(|&(_, track)| track));
    if let Some(track) = found.filter(|&track| matches!(op, TrackOp::Play { .. }) && !shared.borrow().is_active(track)) {
        if let Some(copies) = shared.borrow_mut().copies.get_mut(&animator) {
            copies.retain(|&(_, kept)| kept != track);
        }
        engine.state.borrow_mut().dom.unpin(track);
        found = None;
    }
    let track = match found {
        Some(track) => track,
        None => {
            if !matches!(op, TrackOp::Play { .. }) {
                return;
            }
            let animation = {
                let hooks = engine.hooks.borrow();
                let mut state = engine.state.borrow_mut();
                let Ok(animation) = core::new_instance(&mut state, &engine.reflection, &hooks, "Animation", None) else { return };
                set(&mut state, &engine.reflection, animation, names.animation_id, Value::String(asset.clone()));
                animation
            };
            let relay = Relay::Copy(from);
            let Ok(track) = load_track(engine, &shared, &names, animator, animation, relay, false) else { return };
            engine.state.borrow_mut().dom.pin(track);
            shared.borrow_mut().copies.entry(animator).or_default().push((asset.clone(), track));
            track
        }
    };
    match *op {
        TrackOp::Play { fade, weight, speed, time, looped, priority } => {
            if let Some(looped) = looped {
                write_flag(engine, &shared, &names, track, names.looped, Value::Bool(looped));
            }
            if let Some(priority) = priority {
                write_flag(engine, &shared, &names, track, names.priority, Value::EnumItem(priority));
            }
            play(engine, &shared, &names, track, fade, weight, speed);
            let started = shared.borrow().tracks.get(&track).map(|kept| kept.time);
            if started.is_some_and(|started| started != time) {
                write_time(engine, &shared, &names, track, time);
            }
        }
        TrackOp::Stop(fade) => {
            // (one already stopped, by the sender's other track of its asset, fires Stopped again: measured, two stopped in one frame
            // fire it twice on each client)
            if shared.borrow().tracks.get(&track).is_some_and(|kept| kept.playing) {
                stop(engine, &shared, &names, track, fade);
            } else {
                let mut state = engine.state.borrow_mut();
                if state.dom.get(track).is_some() {
                    core::fire_event(&mut state, track, names.stopped, Vec::new());
                }
            }
        }
        TrackOp::Speed(speed) => adjust_speed(engine, &shared, &names, track, speed),
        TrackOp::Weight(weight, fade) => adjust_weight(engine, &shared, &names, track, weight, fade),
        TrackOp::Time(time) => write_time(engine, &shared, &names, track, time),
        TrackOp::Looped(looped) => write_flag(engine, &shared, &names, track, names.looped, Value::Bool(looped)),
        TrackOp::Priority(priority) => write_flag(engine, &shared, &names, track, names.priority, Value::EnumItem(priority)),
    }
}

pub fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let Some(names) = Names::new(&engine.reflection) else { return };
    let names = Rc::new(names);
    let shared: Shared = Rc::default();

    // A freed track (unreachable and not playing) drops its state in O(1)
    let freed = shared.clone();
    engine.hooks.borrow_mut().instance_freed.push(Box::new(move |state, id| {
        let mut animations = freed.borrow_mut();
        animations.remove_track(id);
        // (an Animator freed lets its copies of the other side's tracks go: receive)
        if !animations.copies.is_empty()
            && let Some(copies) = animations.copies.remove(&id)
        {
            for (_, track) in copies {
                state.dom.unpin(track);
            }
        }
        // (and, destroyed before, the tracks it still listed: release)
        if !animations.left.is_empty() {
            for track in animations.left.remove(&id).unwrap_or_default() {
                state.dom.unpin(track);
            }
        }
        if !animations.rigs.is_empty() {
            animations.rigs.remove(&id);
        }
        if !animations.last_poses.is_empty() {
            animations.last_poses.remove(&id);
        }
        if !animations.placement_cache.is_empty() {
            animations.placement_cache.remove(&id);
        }
    }));

    // Looped and Priority a script writes hold when the asset arrives (measured)
    for property in [names.looped, names.priority] {
        let (s, n) = (shared.clone(), names.clone());
        let setter: crate::behaviors::services::SetterFn = Rc::new(move |lua, engine, id, value| {
            let class = engine.state.borrow().dom.at(id).class;
            let Some(info) = engine.reflection.class_property(class, property).cloned() else { return Ok(()) };
            let coerced = crate::behaviors::lua::convert::coerce(lua, engine, &info, &value)?;
            write_flag(engine, &s, &n, id, property, coerced);
            Ok(())
        });
        behaviors.add_setter(names.track_class, property, setter);
    }


    // TimePosition written by a script reads at once as the step will take it ([`write_time`])
    let (s, n) = (shared.clone(), names.clone());
    behaviors.add_setter(names.track_class, names.time_position, Rc::new(move |lua, engine, id, value| {
        let class = engine.state.borrow().dom.at(id).class;
        let Some(info) = engine.reflection.class_property(class, n.time_position).cloned() else { return Ok(()) };
        let coerced = crate::behaviors::lua::convert::coerce(lua, engine, &info, &value)?;
        // (NaN changes nothing, a quiet write: the time held reads on, playing or not; measured, a 0.747 client and server, a track
        // whose asset had not arrived: track_write_price.luau)
        if let Value::Number(time) = coerced
            && !time.is_nan()
        {
            write_time(engine, &s, &n, id, time);
        }
        Ok(())
    }));
    // A Transform a script writes fires no Changed, a Motor6D's, a Bone's or an AnimationConstraint's (measured likewise; the
    // constraint's in a 0.747 client and server, animation_constraints.luau), as the Animator's own writes
    for class in [Some(names.motor6d), Some(names.bone), names.animation_constraint].into_iter().flatten() {
        let n = names.clone();
        behaviors.add_setter(class, names.transform, Rc::new(move |lua, engine, id, value| {
            let class = engine.state.borrow().dom.at(id).class;
            let Some(info) = engine.reflection.class_property(class, n.transform).cloned() else { return Ok(()) };
            let coerced = crate::behaviors::lua::convert::coerce(lua, engine, &info, &value)?;
            let hooks = engine.hooks.borrow();
            let mut state = engine.state.borrow_mut();
            crate::behaviors::world::joints::in_world::write_transform(&mut state, &engine.reflection, &hooks, id, n.transform, coerced);
            Ok(())
        }));
    }

    let reflection = engine.reflection.clone();
    let add = |behaviors: &mut Behaviors, class: &str, name: &str, function: crate::behaviors::services::MethodFn| {
        if let (Some(class), Some(name)) = (reflection.class_id(class), reflection.name_id(name)) {
            behaviors.add_method(class, name, function);
        }
    };

    for class in ["Animator", "Humanoid", "AnimationController"] {
        let (s, n) = (shared.clone(), names.clone());
        add(behaviors, class, "LoadAnimation", method(move |lua, engine, id, args| load(lua, engine, &s, &n, id, args)));
        let (s, n) = (shared.clone(), names.clone());
        add(behaviors, class, "GetPlayingAnimationTracks", method(move |lua, engine, id, _| playing_tracks(lua, engine, &s, &n, id)));
    }

    // Animator:GetTrackByAnimationId(id): the first played of this animator's tracks that play or fade out whose Animation's
    // AnimationId is that text exactly (measured, a 0.747 playing client: a track loaded and not played, or stopped and faded,
    // is not found; " rbxassetid://0" and "rbxassetid://00" do not find one of "rbxassetid://0"; an AnimationId changed after the
    // load counts as it is now). The id is a ContentId: nil "Argument 1 missing or nil", another value "Unable to cast <value> to
    // ContentId".
    let (s, n) = (shared.clone(), names.clone());
    add(behaviors, "Animator", "GetTrackByAnimationId", method(move |lua, engine, id, args| {
        let wanted = match args.get(1) {
            LuaValue::Nil => return Err(Flow::Error(ScriptError::plain("Argument 1 missing or nil"))),
            LuaValue::String(text) => text.bytes().expect("live string").to_vec(),
            other => return Err(Flow::Error(ScriptError::plain(format!("Unable to cast {} to ContentId", crate::behaviors::services::tween::cast_name(engine, other))))),
        };
        let found = s.borrow().animator_active_tracks(id);
        let matching = {
            let state = engine.state.borrow();
            found.into_iter().find(|&track| match state.dom.get(track).and_then(|instance| instance.stored(n.animation)) {
                Some(Value::Instance(animation)) => state.dom.get(*animation).is_some() && state.dom.raw_get(*animation, n.animation_id).and_then(Value::as_str).is_some_and(|text| text.as_bytes() == wanted.as_slice()),
                _ => false,
            })
        };
        match matching {
            Some(track) => Ok(values([instance_value(lua, engine, track)?])),
            None => Ok(values([LuaValue::Nil])),
        }
    }));

    // Animator:StepAnimations(delta): this animator's tracks advance and pose its rig, as the frame's step does for all.
    // Plugin security (Roblox's API reference): a game's script may not call it (lua/capabilities.rs), the command bar and
    // plugins of an edit session may (measured there, Studio 0.747), where a running game refuses the command bar's call.
    let edit = engine.options.edit_mode();
    add(behaviors, "Animator", "StepAnimations", method(move |_, engine, id, args| {
        if !edit {
            return Err(Flow::Error(ScriptError::plain("Animator:StepAnimations() can only be used when the game is not running!")));
        }
        // (measured: a number, or a string of one. A delta below 0, or one that is no number, steps like any other:
        // `advance` and `fade_step` say what comes of it)
        let delta = match args.get(1) {
            LuaValue::Nil => return Err(Flow::Error(ScriptError::plain("Argument 1 missing or nil"))),
            LuaValue::Number(n) => *n,
            LuaValue::Boolean(flag) => *flag as u8 as f64,
            LuaValue::String(text) => match text.to_string_lossy().trim().parse::<f64>() {
                Ok(number) => number,
                Err(_) => return Err(Flow::Error(ScriptError::plain("Unable to cast string to float"))),
            },
            LuaValue::Table(_) => return Err(Flow::Error(ScriptError::plain("Unable to cast Array to float"))),
            other => return Err(Flow::Error(ScriptError::plain(format!("Unable to cast {} to float", crate::behaviors::lua::typeof_value(engine, other))))),
        };
        step_of(engine, delta, Some(id));
        Ok(none())
    }));

    let (s, n) = (shared.clone(), names.clone());
    add(behaviors, "AnimationTrack", "Play", method(move |_, engine, _, args| {
        play(engine, &s, &n, track_of(args)?, number_arg(args, 1, DEFAULT_FADE), number_arg(args, 2, 1.0), number_arg(args, 3, 1.0));
        Ok(none())
    }));
    let (s, n) = (shared.clone(), names.clone());
    add(behaviors, "AnimationTrack", "Stop", method(move |_, engine, _, args| {
        stop(engine, &s, &n, track_of(args)?, number_arg(args, 1, DEFAULT_FADE));
        Ok(none())
    }));
    let (s, n) = (shared.clone(), names.clone());
    add(behaviors, "AnimationTrack", "AdjustSpeed", method(move |_, engine, _, args| {
        adjust_speed(engine, &s, &n, track_of(args)?, number_arg(args, 1, 1.0));
        Ok(none())
    }));
    let (s, n) = (shared.clone(), names.clone());
    add(behaviors, "AnimationTrack", "AdjustWeight", method(move |_, engine, _, args| {
        adjust_weight(engine, &s, &n, track_of(args)?, number_arg(args, 1, 1.0), number_arg(args, 2, DEFAULT_FADE));
        Ok(none())
    }));
    // (a marker's and a keyframe's name read as a client reads a string parameter: services::strings)
    add(behaviors, "AnimationTrack", "GetMarkerReachedSignal", strings(FIRST, method(move |lua, engine, _, args| {
        let id = track_of(args)?;
        let name = args.string(1).map(|s| s.to_string_lossy()).unwrap_or_default();
        let signal = {
            let state = &mut *engine.state.borrow_mut();
            let existing = marker_signal(state, id, &name);
            // (one of the track's own, so that Destroy disconnects it as it does DidLoop: animation_registered_arrival.luau)
            existing.unwrap_or_else(|| {
                let signal = state.signals.create(Str::from(name.as_str()));
                state.dom.at_mut(id).cold_mut().signals.get_or_insert_with(Box::default).messages.push((Str::from(name.as_str()), signal));
                signal
            })
        };
        Ok(values([signal_value(lua, engine, signal)?]))
    })));
    let s = shared.clone();
    add(behaviors, "AnimationTrack", "GetTimeOfKeyframe", strings(FIRST, method(move |_, _, _, args| {
        let id = track_of(args)?;
        let name = args.string(1).map(|s| s.to_string_lossy()).unwrap_or_default();
        let clip = s.borrow().tracks.get(&id).and_then(|track| track.clip.clone());
        // Measured (Studio 0.747): a CurveAnimation's track knows no keyframe names
        if clip.as_ref().is_some_and(|clip| clip.curve) {
            return Err(Flow::Error(ScriptError::plain("Invalid operation for this animation format.")));
        }
        // Measured (a 0.747 playing client and server: animation_writes.luau): before the clip arrived it raises the format's
        // error; a name no keyframe has "Could not find a keyframe by that name!" (Studio 0.747)
        let Some(clip) = clip.filter(|clip| clip.length > 0.0 || !clip.names.is_empty()) else {
            return Err(Flow::Error(ScriptError::plain("Invalid operation for this animation format.")));
        };
        match clip.time_of(&name) {
            Some(time) => Ok(values([LuaValue::Number(time as f64)])),
            None => Err(Flow::Error(ScriptError::plain("Could not find a keyframe by that name!"))),
        }
    })));

    // Registering a clip of this run: a temporary id for it (GetKeyframeSequenceAsync and GetAnimationClipAsync yield: Luau
    // stubs, lua/services.luau, over source::sequence and source::animation_clip). Measured in Studio 0.747:
    // KeyframeSequenceProvider:RegisterKeyframeSequence takes a CurveAnimation as it takes a KeyframeSequence, and does
    // not look inside it; it takes any other instance too, a Folder say, whose id plays nothing (source::register).
    // AnimationClipProvider's two refuse a CurveAnimation whose Position or Rotation child is of another class
    // (curve_clip::validate) and anything that is not a clip; the Active ones give "active://N", counted from 0 across
    // each service (source::active_clip), and KeyframeSequenceProvider's takes a KeyframeSequence only. The two that
    // are not Active keep the clip as it is when registered and give the id that content has (source::register).
    // A live game (`--studio false`) refuses all four first, before their argument: "Usage error: RegisterKeyframeSequence can
    // only be called in Studio." and "... can only be used in Solo mode." (RegisterActiveAnimationClip's names
    // RegisterActiveKeyframeSequence), as a running 0.747 client and server do (tools/parity/probes/animation_members.luau); a
    // Studio session, r-engine's default, registers, as Studio's previews of unpublished animations do; but a Studio play test
    // refuses the two Active ones with the same "Solo mode" message, on its client as on its server (Studio 0.751:
    // tools/parity/probes/docs_animation_clip_provider.luau and docs_keyframe_sequence_provider.luau), so only an edit session
    // gives an active id.
    let register = |active: bool, curves: bool, checked: bool, refusal: &'static str, live: &'static str| {
        method(move |lua, engine, _, args| {
            if (!engine.options.studio && !engine.options.edit_mode()) || (active && !engine.options.edit_mode()) {
                return Err(Flow::Error(ScriptError::plain(live)));
            }
            if args.get(1).is_nil() {
                return Err(Flow::Error(ScriptError::plain("Argument 1 missing or nil")));
            }
            if !active && args.instance(1).is_none() {
                return Err(Flow::Error(ScriptError::plain("Unable to cast value to Object")));
            }
            let class = args.instance(1).map(|id| engine.reflection.class(engine.state.borrow().dom.at(id).class).name.clone());
            // (whether it is a CurveAnimation; None for what is no clip)
            let (instance, curve) = match (args.instance(1), class.as_deref()) {
                (Some(id), Some("KeyframeSequence")) => (id, Some(false)),
                (Some(id), Some("CurveAnimation")) if curves => (id, Some(true)),
                (Some(id), _) if !active && !checked => (id, None),
                _ => return Err(Flow::Error(ScriptError::plain(refusal))),
            };
            if checked && curve == Some(true) {
                let state = engine.state.borrow();
                let tree = clip::EngineTree { state: &state, reflection: &engine.reflection };
                curve_clip::validate(&tree, instance).map_err(|problem| Flow::Error(ScriptError::plain(problem)))?;
            }
            let uri = if active {
                let mut loader = source::loader(engine).borrow_mut();
                // (AnimationClipProvider's list is the one that checks its clips)
                let list = if checked { &mut loader.active_clips } else { &mut loader.active_sequences };
                list.push(instance);
                let uri = format!("active://{}", list.len() - 1);
                drop(loader);
                engine.state.borrow_mut().dom.pin(instance);
                uri
            } else {
                source::register(engine, instance, curve)
            };
            Ok(values([LuaValue::String(lua.create_string(&uri)?)]))
        })
    };
    add(behaviors, "KeyframeSequenceProvider", "RegisterKeyframeSequence", register(false, true, false, "RegisterKeyframeSequence requires a KeyframeSequence", "Usage error: RegisterKeyframeSequence can only be called in Studio."));
    add(behaviors, "KeyframeSequenceProvider", "RegisterActiveKeyframeSequence", register(true, false, false, "Argument must be a 'KeyframeSequence' object", "Usage error: RegisterActiveKeyframeSequence can only be used in Solo mode."));
    add(behaviors, "AnimationClipProvider", "RegisterAnimationClip", register(false, true, true, "Invalid AnimationClip instance passed to registerAnimationClip", "Usage error: RegisterAnimationClip can only be called in Studio."));
    add(behaviors, "AnimationClipProvider", "RegisterActiveAnimationClip", register(true, true, true, "Argument must be an 'AnimationClip' object", "Usage error: RegisterActiveKeyframeSequence can only be used in Solo mode."));

    curves::install(engine, behaviors);
    members::install(engine, behaviors);

    *extension(engine).state.borrow_mut() = Some((shared, names));
}

/// Tracks whose asset has arrived take its clip: Length, and Looped / Priority unless a script set
/// them; a playing one starts from its TimePosition and its fade from weight 0 (measured). `here`: which are to arrive now.
/// Tracks whose asset has arrived take its clip: Length, and Looped / Priority unless a script set
/// them; a playing one starts from its TimePosition and its fade from weight 0 (measured).
fn deliver_arrived(engine: &Rc<Engine>, shared: &Shared, names: &Names, mut raw: Vec<(u64, InstanceId, Arc<clip::Clip>)>) {
    if raw.is_empty() {
        return;
    }
    if raw.len() > 1 {
        crate::behaviors::sort::by_key(&mut raw, |&(seq, ..)| seq);
    }
    let arrived = {
        let mut animations = shared.borrow_mut();
        let state = engine.state.borrow();
        let mut arrived = Vec::with_capacity(raw.len());
        for (_, id, clip) in raw {
            let Some((live, was_stale)) = animations.tracks.get_mut(&id).map(|track| (track.live(), std::mem::take(&mut track.stale))) else {
                continue;
            };
            // (a copy AnimationClipProvider gave out while it waited is read as it is now)
            let clip = match live {
                Some(copy) if was_stale => animations.live_clip_cached_in(&state, &engine.reflection, copy),
                _ => clip,
            };
            if let Some(track) = animations.tracks.get_mut(&id) {
                arrived.push((id, track.take(clip), track.asset.clone()));
            }
        }
        arrived
    };
    let reflection = &engine.reflection;
    let mut state = engine.state.borrow_mut();
    for (id, header, uri) in arrived {
        let uri = uri.to_str_lossy();
        if source::is_registered(engine, &uri) {
            source::loaded(engine, &uri);
        } else {
            content_provider::set(engine, &mut state, &uri, Status::Success);
        }
        set_header(&mut state, reflection, names, id, header);
    }
}

#[doc(hidden)]
pub fn provider_arrivals(engine: &Rc<Engine>) {
    if !source::finish_copies(engine) {
        return;
    }
    for uri in source::loader(engine).borrow().preload_responses() {
        content_provider::finish(engine, uri, true);
    }
    let Some((shared, names)) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()) else { return };
    let mut raw = Vec::new();
    {
        let loader = source::loader(engine).borrow();
        shared.borrow_mut().take_registered_if(&mut raw, |uri| loader.provider_responded(uri));
    }
    deliver_arrived(engine, &shared, &names, raw);
}

/// The registered clips that tracks loaded since the last frame's PreAnimation asked for first, just before this one's handlers. Until
/// then such a track reads as one whose asset is on its way: Length 0, not Looped, Priority Action, and played backwards it starts
/// from 0, so one that is not looped ends as its clip comes. The step after these handlers poses it (a Studio 0.751 play test's client
/// and server: tools/parity/probes/animation_registered_arrival.luau). An edit session fires no PreAnimation: the clip is there by the
/// next Heartbeat, which [`arrivals`] gives, and a StepAnimations before it poses nothing (Studio 0.751: curve_golden/registered_edit.txt).
pub fn registered_arrivals(engine: &Rc<Engine>) {
    let Some(extension) = engine.extension::<AnimationExtension>() else { return };
    let active = extension.state.borrow().clone();
    let mut raw = Vec::new();
    {
        let mut loader = source::loader(engine).borrow_mut();
        if let Some((shared, _)) = &active {
            shared.borrow_mut().take_registered_if(&mut raw, |uri| loader.ready_at_animation(uri));
        }
        loader.end_responses();
    }
    if let Some((shared, names)) = active {
        deliver_arrived(engine, &shared, &names, raw);
    }
}

fn warn_unloaded(engine: &Engine, uri: &str, error: &str) {
    content_provider::finish(engine, uri, false);
    if !source::reads_without_clip(uri) && source::first_failure(engine, uri) {
        engine.warn(format!("Failed to load animation {uri}: {error} (its tracks play without keyframes)"));
    }
}

/// Files a live engine downloaded are here (crate::behaviors::fetches): the tracks that wait for them have their clips, which they take as
/// any other asset's ([`deliver_arrived`]), not before the time a client's first fetch takes ([`source::arrival`]). A track whose file
/// could not be had plays without keyframes.
pub(crate) fn fetched(engine: &Engine, arrivals: &[crate::behaviors::fetches::Arrival]) {
    let Some((shared, names)) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()) else { return };
    let mut waiting: Vec<(u64, InstanceId, Str, bool)> = Vec::new();
    {
        let mut animations = shared.borrow_mut();
        if !animations.has_pending_file() {
            return;
        }
        for arrival in arrivals {
            animations.take_pending_file(&arrival.file, &mut waiting);
        }
    }
    if waiting.len() > 1 {
        crate::behaviors::sort::by_key(&mut waiting, |&(seq, ..)| seq);
    }
    enum Resolved {
        Clip(f64, Arc<clip::Clip>),
        Fetching(String),
        None,
    }
    for (_, id, asset, was_asked) in waiting {
        let uri = String::from_utf8_lossy(asset.as_bytes()).into_owned();
        let resolved = match source::resolve(engine, &uri, false) {
            Ok(source::Plays::Clip(clip)) => Resolved::Clip(source::arrival(engine, &uri), clip),
            Ok(source::Plays::Fetching(file)) => Resolved::Fetching(file),
            Ok(source::Plays::Nothing) => Resolved::None,
            Err(error) => {
                warn_unloaded(engine, &uri, &error);
                Resolved::None
            }
        };
        let asked = was_asked || {
            let animations = shared.borrow();
            animations.tracks.get(&id).is_some_and(|track| asks(&engine.state.borrow(), &engine.reflection, &names, track.animator))
        };
        let wait = match resolved {
            Resolved::Clip(arrives, clip) if asked => Wait::At(arrives, clip),
            Resolved::Clip(arrives, clip) => Wait::UnplacedAsset(arrives, clip),
            Resolved::Fetching(file) => Wait::File { file: file.into_boxed_str(), asked },
            Resolved::None => Wait::None,
        };
        let mut animations = shared.borrow_mut();
        if animations.tracks.contains_key(&id) {
            animations.set_wait(id, wait);
        }
    }
}

/// Animation assets arriving where no Animator steps (edit mode).
pub fn arrivals(engine: &Rc<Engine>) {
    let Some((shared, names)) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()) else { return };
    let raw = {
        let mut animations = shared.borrow_mut();
        if !animations.has_pending_registered() && !animations.has_pending_at() {
            return;
        }
        let mut raw = Vec::new();
        animations.take_pending_registered(&mut raw);
        if animations.has_pending_at() {
            let now = engine.state.borrow().sched.now;
            animations.take_due_at(now, &mut raw);
        }
        raw
    };
    if !raw.is_empty() {
        deliver_arrived(engine, &shared, &names, raw);
    }
}

/// The Animator step (play mode, after PreAnimation): every active track advances by `delta`, then
/// each animator writes its rig's blended pose.
pub fn step(engine: &Rc<Engine>, delta: f64) {
    step_of(engine, delta, None);
}

/// [`step`] for every animator, or for `only` (Animator:StepAnimations).
fn step_of(engine: &Rc<Engine>, delta: f64, only: Option<InstanceId>) {
    let Some((shared, names)) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()) else { return };
    let raw = {
        let mut animations = shared.borrow_mut();
        if animations.has_pending_at() {
            let now = engine.state.borrow().sched.now;
            let mut raw = Vec::new();
            animations.take_due_at(now, &mut raw);
            raw
        } else {
            Vec::new()
        }
    };
    if !raw.is_empty() {
        deliver_arrived(engine, &shared, &names, raw);
    }
    if shared.borrow().active.is_empty() {
        return;
    }
    let reflection = &engine.reflection;
    let mut scratch = std::mem::take(&mut shared.borrow_mut().scratch);
    scratch.active.clear();
    scratch.held.clear();
    scratch.rigs.clear();
    scratch.still.clear();
    for (_, mut tracks) in scratch.animators.drain(..) {
        tracks.clear();
        scratch.track_pool.push(tracks);
    }
    scratch.animator_at.clear();
    // (the step passes over the animators outside a WorldRoot, and lets go of a destroyed one's tracks; so does Animator:StepAnimations
    // called on one: no time, weight or event moves, in an edit session's Studio 0.751)
    let mut released = Vec::new();
    let has_live = {
        let mut animations = shared.borrow_mut();
        let state = engine.state.borrow();
        let structure_version = state.dom.structure_version;
        if animations.placement_version != structure_version {
            animations.placement_version = structure_version;
            animations.placement_cache.clear();
        }
        let has_live = animations.has_live();
        let Animations { active, tracks, placement_cache, .. } = &mut *animations;
        for id in active.iter() {
            let animator = tracks[&id].animator;
            let skipped = *scratch.held.entry(animator).or_insert_with(|| {
                let destroyed = state.dom.get(animator).is_none_or(|instance| instance.has(crate::behaviors::dom::flags::DESTROYED));
                destroyed || *placement_cache.entry(animator).or_insert_with(|| placement(&state, reflection, &names, animator)) != Placement::World
            });
            if !skipped {
                if only.is_none_or(|only| animator == only) {
                    scratch.active.push(id);
                }
            } else if state.dom.get(animator).is_none_or(|instance| instance.has(crate::behaviors::dom::flags::DESTROYED)) {
                released.push(id);
            }
        }
        has_live
    };
    if !released.is_empty() {
        let mut animations = shared.borrow_mut();
        let mut state = engine.state.borrow_mut();
        for id in released {
            animations.deactivate(id);
            release(&mut animations, &mut state, id);
        }
    }
    if has_live {
        for &id in &scratch.active {
            refresh(engine, &shared, id);
        }
    }
    // Advance every active track under one borrow of `shared` and `state` (no hooks run here: only raw_set_silent and
    // deferred event queueing).
    let mut last_poses = {
        let mut animations = shared.borrow_mut();
        let mut state = engine.state.borrow_mut();
        for &id in &scratch.active {
            scratch.fired.clear();
            let animator = animations.tracks[&id].animator;
            let still = *scratch.still.entry(animator).or_insert_with(|| {
                let rig = scratch.rigs.entry(animator).or_insert_with(|| cached_rig_in(&mut animations.rigs, &mut state, reflection, &names, animator));
                rig.as_ref().is_some_and(|rig| {
                    let joints = rig.all.iter().copied().zip(rig.is_constraint.iter().copied());
                    rig.bones.is_empty() && !crate::behaviors::world::joints::any_poses(&mut state, reflection, joints)
                })
            });
            let track_inst = state.dom.get(id);
            let alive = track_inst.is_some();
            let inst_version = track_inst.map(|i| i.version);
            let track = animations.tracks.get_mut(&id).expect("active track");
            let cache_valid = track.prop_cached && inst_version == Some(track.prop_version);
            let (looped, priority_rank_val, set_time) = if cache_valid {
                (track.cached_looped, u32::from(track.cached_priority_rank), track.written)
            } else {
                let looped = state.dom.boolean(id, names.looped).unwrap_or(false);
                let priority = state.dom.raw_get(id, names.priority).and_then(Value::as_enum).map_or(clip::PRIORITY_ACTION, |item| reflection.enum_item_info(item).value as u32);
                let set_time = track.written.or_else(|| state.dom.number(id, names.time_position).filter(|&t| t != track.time && !(t.is_nan() && track.time.is_nan())));
                (looped, priority_rank(priority), set_time)
            };
            track.written = None;
            // (a track whose asset is on the way holds: TimePosition as set, weight 0. Stopped with a fade it is listed until the fade that
            // starts when the asset is here is over; stopped with none it ends at this step: tools/parity/probes/studio_track_waits.luau)
            let waiting = track.is_waiting();
            // (no step has moved it since its clip came; where none of the rig's joints is on, none does: animation_registered_arrival.luau)
            let late = !waiting && track.late;
            track.late &= still;
            let set_time = set_time.or(late.then_some(track.time));
            let mut finished = !alive || waiting && !track.playing && track.fade_left <= 0.0;
            // (measured: a track whose weight is no number, after a delta below 0 on a finished fade, is stepped no
            // more: its time, weight and IsPlaying stay)
            if alive && !waiting && track.weight.is_finite() {
                if track.fade_left <= 0.0 && (!track.playing || track.weight_target.abs() <= IDLE_WEIGHT) {
                    // Its fade is over and it is stopped or was faded to nothing: it ends before anything else moves
                    finished = true;
                } else {
                    let clip = track.clip.clone();
                    let mut outside = false;
                    if let (Some(time), Some(clip)) = (set_time, clip.as_ref()) {
                        // A script set TimePosition: play on from there (what was skipped does not fire). Measured: a clip of
                        // Length 0 takes any time; a looped track takes the time into the clip (5 or 1 of a 1 s clip read
                        // 0, 7.25 reads 0.25, -0.3 reads 0.7, -2.5 reads 0.5), and a CurveAnimation's that lands on 0 s from
                        // below ends a pass (-1 fires "End"); one that does not loop is held inside the clip
                        let (time, length) = (time as f32, clip.length);
                        // (one set outside the clip before the clip was there is still to be taken into it: [`advance`]'s `outside`)
                        outside = late && track.playing && length > 0.0 && (time < 0.0 || time >= length) && time.is_finite();
                        track.time = if length <= 0.0 || outside {
                            time
                        } else if looped {
                            let inside = time.rem_euclid(length);
                            if clip.curve && time < 0.0 && inside == 0.0 {
                                scratch.fired.push(Fire::Keyframe("End".to_string()));
                            }
                            inside
                        } else {
                            time.clamp(0.0, length)
                        } as f64;
                    }
                    if !still {
                        fade_step(track, delta);
                        if let Some(clip) = clip {
                            if track.playing { advance(track, &clip, delta, looped, outside, &mut scratch.fired) } else { drift(track, &clip, delta, looped) }
                        }
                    }
                }
            }
            let (time, weight, mut playing) = (track.time, track.weight, track.playing);
            let (prev_time, prev_weight, prev_playing) = (track.stored_time, track.stored_weight, track.stored_playing);
            if finished {
                track.active = false;
                track.prop_cached = false;
                if track.playing {
                    // (it was faded to nothing)
                    track.playing = false;
                    playing = false;
                    scratch.fired.push(Fire::Stopped);
                }
                scratch.fired.push(Fire::Ended);
                animations.deactivate(id);
            }
            if inst_version.is_none() {
                continue;
            }
            if !finished {
                if !waiting && (!cache_valid || time.to_bits() != prev_time.to_bits()) {
                    set(&mut state, reflection, id, names.time_position, Value::Number(time));
                }
                if !cache_valid || weight.to_bits() != prev_weight.to_bits() {
                    set(&mut state, reflection, id, names.weight_current, Value::Number(weight as f64));
                }
            }
            let new_playing = playing && !finished;
            if (!cache_valid || new_playing != prev_playing) && !scratch.fired.iter().any(|fire| matches!(fire, Fire::Stopped)) {
                set_heard(&mut state, reflection, id, names.is_playing, Value::Bool(new_playing));
            }
            if !scratch.fired.is_empty() {
                for fire in scratch.fired.drain(..) {
                    match fire {
                        Fire::Keyframe(name) => core::fire_event(&mut state, id, names.keyframe_reached, vec![Value::String(Str::from(name.as_str()))]),
                        Fire::Marker(name, value) => {
                            if let Some(signal) = marker_signal(&state, id, &name) {
                                core::fire(&mut state, signal, vec![Value::String(Str::new(&value))]);
                            }
                        }
                        Fire::DidLoop => core::fire_event(&mut state, id, names.did_loop, Vec::new()),
                        Fire::Stopped => {
                            set(&mut state, reflection, id, names.weight_target, Value::Number(0.0));
                            core::fire_event(&mut state, id, names.stopped, Vec::new());
                            set_heard(&mut state, reflection, id, names.is_playing, Value::Bool(new_playing));
                        }
                        Fire::Ended => core::fire_event(&mut state, id, names.ended, Vec::new()),
                    }
                }
            }
            if finished {
                state.dom.unpin(id);
            } else if !waiting && time.is_finite() && weight.is_finite() {
                let track = animations.tracks.get_mut(&id).expect("active track");
                track.prop_version = state.dom.at(id).version;
                track.prop_cached = true;
                track.cached_looped = looped;
                track.cached_priority_rank = priority_rank_val as u8;
                track.stored_time = time;
                track.stored_weight = weight;
                track.stored_playing = new_playing;
            } else {
                animations.tracks.get_mut(&id).expect("active track").prop_cached = false;
            }
        }
        // Each animator's tracks that are still stepped, gathered in one pass over the active ones (every animator looked through
        // all of them: with 60 enemies of two tracks each 7,000 track lookups and clip clones a step), the animators in
        // creation order, not the map's: a joint two animators pose is written by the later one, and a slot is reused when
        // the collector frees an instance, so slot order differs between two runs of one scene
        for id in animations.active.iter() {
            let track = &animations.tracks[&id];
            if only.is_some_and(|only| track.animator != only) || scratch.held.get(&track.animator) == Some(&true) {
                continue;
            }
            let index = *scratch.animator_at.entry(track.animator).or_insert_with(|| {
                let buf = scratch.track_pool.pop().unwrap_or_default();
                scratch.animators.push((track.animator, buf));
                scratch.animators.len() - 1
            });
            let Some(clip) = track.clip.clone() else { continue };
            // (a weight that is no number poses nothing either, nor does a CurveAnimation at a time that is none)
            if !(track.weight >= POSING_WEIGHT) || clip.curve && track.time.is_nan() {
                continue;
            }
            let rank = if track.prop_cached && state.dom.get(id).is_some_and(|i| i.version == track.prop_version) {
                u32::from(track.cached_priority_rank)
            } else {
                let priority = state.dom.raw_get(id, names.priority).and_then(Value::as_enum).map_or(clip::PRIORITY_ACTION, |item| reflection.enum_item_info(item).value as u32);
                priority_rank(priority)
            };
            scratch.animators[index].1.push((clip, track.time as f32, track.weight, rank));
        }
        if scratch.animators.len() > 1 {
            crate::behaviors::sort::by_key(&mut scratch.animators, |(id, _)| state.dom.get(*id).map_or(0, |instance| instance.serial));
        }
        // Ensure every posing animator has its rig resolved before releasing the `shared` borrow (so hooks running
        // during `pose` never collide with a held borrow on `shared`).
        for &(animator, _) in &scratch.animators {
            scratch.rigs.entry(animator).or_insert_with(|| cached_rig_in(&mut animations.rigs, &mut state, reflection, &names, animator));
        }
        std::mem::take(&mut animations.last_poses)
    };
    let should_cache = engine.loopback.borrow().is_some() || scratch.animators.len() > 1;
    // (Animator:StepAnimations, Studio's edit session, takes sampled rotations through an axis and an angle; a running game's
    // frame step does not: clip::through_angle. A server drives no FaceControls: a 0.747 server's stay where a script put them)
    let posing = Posing { turn: only.is_some(), faces: !engine.options.server() };
    {
        let hooks = engine.hooks.borrow();
        let mut state = engine.state.borrow_mut();
        for &(animator, ref tracks) in &scratch.animators {
            let Some(rig) = scratch.rigs.get(&animator).and_then(|r| r.as_ref()) else { continue };
            pose_rig(&mut state, reflection, &hooks, &names, animator, rig, tracks, should_cache, posing, &mut last_poses, &mut scratch.pose);
        }
    }
    let mut animations = shared.borrow_mut();
    animations.last_poses = last_poses;
    animations.scratch = scratch;
}
