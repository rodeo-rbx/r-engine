//! The `services` operations compiled in `r-engine`.

use super::*;
use crate::luau::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use super::super::scheduler::{IdleHook, f32r, in_base::LONGEST_GAME_STEP};

// The frame hook owns the bindings. A loopback join needs them once, before the client's first frame.
struct ClientStepBindings(std::rc::Weak<RefCell<StepBindings>>);

impl crate::Extension for ClientStepBindings {}

pub(crate) fn start_step_bindings(engine: &Engine, now: f64) {
    if let Some(bindings) = engine.extension::<ClientStepBindings>().and_then(|client| client.0.upgrade()) {
        bindings.borrow_mut().steps = steps_due(now);
    }
}

/// Installs the service behaviours (Services.Install) and the RunService frame hooks.
#[inline(never)]
pub fn install(engine: &Rc<Engine>) {
    let reflection = engine.reflection.clone();
    let mut behaviors = engine.behaviors.borrow_mut();
    let options = engine.options.clone();

    install_data_model(&mut behaviors, &reflection, &options);
    install_workspace_and_camera(&mut behaviors, &reflection, &options);
    install_players(engine, &mut behaviors, &reflection, &options);
    install_constrained_values(&mut behaviors, &reflection);
    documented::install(&mut behaviors, &reflection);
    install_run_service(engine, &mut behaviors, &reflection, &options);
    install_topbar(engine);
    crate::startup::lua::actors::install(engine, &mut behaviors);
    crate::startup::scripts::install(engine);
    // Studio 0.751 and 0.752 refuse the call before reading either argument (docs/engine.md, ScriptService).
    if let (Some(service), Some(n)) = (class(&reflection, "ScriptService"), name(&reflection, "ResolveModulePath")) {
        behaviors.add_method(service, n, method(|_, _, _, _| crate::startup::lua::raise_at_caller("ScriptService:ResolveModulePath is not enabled")));
    }

    tween::install(engine, &mut behaviors);
    spawn_teams::install(engine);
    video_frame::install(engine, &mut behaviors);
    reflection_service::install(engine, &mut behaviors);
    physics::install(engine, &mut behaviors);
    teams::install(engine, &mut behaviors);
    localization::install(engine, &mut behaviors);
    settings::install(engine, &mut behaviors);
    crate::startup::animation::install(engine, &mut behaviors);
    crate::startup::meshes::install(engine, &mut behaviors);
    crate::startup::world::csg::install(engine, &mut behaviors);
    input_actions::install(engine, &mut behaviors);
    crate::startup::path2d::install(engine, &mut behaviors);
    crate::startup::styles::install(engine, &mut behaviors);
    query::install(engine, &mut behaviors);
    // (on every side: a playing client answers its members as a server does, measured)
    encoding::install(engine, &mut behaviors);
    pathfinding::install(engine, &mut behaviors);
    // TextService's and Chat's text filter, which filters nothing offline
    text_filter::install(engine, &mut behaviors);
    text_focus::install(engine, &mut behaviors);
    // ScriptEditorService's calls for a script no editor has open (Studio's own code: --identity 4 and 5, edit runs)
    script_editor::install(engine, &mut behaviors);
    context_actions::install(engine, &mut behaviors);
    lighting_changed::install(engine);

    install_collection_service(&mut behaviors, &reflection);
    {
        let mut state = engine.state.borrow_mut();
        if let (Some(collection), Some(added), Some(removed)) = (class(&reflection, "CollectionService"), name(&reflection, "TagAdded"), name(&reflection, "TagRemoved")) {
            state.collection.service_events = Some((collection, added, removed));
        }
        state.collection.run_service_class = class(&reflection, "RunService");
        state.collection.log_service_class = class(&reflection, "LogService");
        state.collection.message_out = name(&reflection, "MessageOut");
        state.collection.message_types = [
            reflection.enum_item("MessageType", "MessageOutput"),
            reflection.enum_item("MessageType", "MessageInfo"),
            reflection.enum_item("MessageType", "MessageWarning"),
            reflection.enum_item("MessageType", "MessageError"),
        ];
    }
    install_gui_and_input(&mut behaviors, &reflection, &options);
    install_starter_debris(&mut behaviors, &reflection, &options);
    install_remotes_and_http(&mut behaviors, &reflection);
    install_read_only_answers(&mut behaviors, &reflection, &options);
    starting::install(&mut behaviors, &reflection);
    drop(behaviors);
    engine.clear_member_cache();
}

/// Studio 0.751 play (docs/engine.md, Frame phase order): the four simulation signals share a batch of whole
/// 240 Hz ticks, except on a Server Authority server which uses the binding steps below. Keep the fractional
/// tick across frames. Counting from absolute time every frame would shift
/// a tick to the next frame once the rounding errors in the game clock add up. After an idle skip, resume
/// with just the fraction at the start of this frame.
fn simulation_event_delta(remainder: &Cell<f64>, length: f64, delta: f64) -> f64 {
    // Use the frame length before float32 rounding unless the work clock changed the simulation step.
    let elapsed = if f32r(length) == delta { length } else { delta };
    let ticks = snap_ticks(remainder.get() + elapsed.clamp(0.0, LONGEST_GAME_STEP) * 240.0);
    remainder.set(ticks.fract());
    f64::from(ticks.floor() as f32 * (1.0 / 240.0))
}

pub(super) fn post_simulation(lua: &Lua, engine: &Rc<Engine>, event_delta: f64) -> LuaResult<()> {
    // (the flush the hook's caller would run next, here so it shares PostSimulation's resumption point)
    let _point = super::super::scheduler::resumption_point(engine);
    if event_delta > 0.0 {
        fire_frame_event(lua, engine, K::PostSimulation as NameId, &[Value::Number(event_delta)])?;
    }
    let parallel = super::super::lua::actors::parallel_waiting(engine);
    super::super::scheduler::flush_deferred(lua, engine)?;
    if parallel {
        super::super::lua::actors::parallel_point(lua, engine)?;
    }
    Ok(())
}

// Snap both sides of a whole tick after summing frame lengths such as three frames at 144 Hz.
fn snap_ticks(ticks: f64) -> f64 {
    let nearest = ticks.round();
    if (ticks - nearest).abs() < 1e-6 { nearest } else { ticks }
}

#[inline(never)]
fn install_run_service(engine: &Rc<Engine>, behaviors: &mut Behaviors, reflection: &Reflection, options: &crate::startup::Options) {
    // RunService: frame events (measured in Studio). Edit mode: Heartbeat ~240 Hz;
    // per render step the BindToRenderStep callbacks, the tween step, then RenderStepped before
    // PreRender. PreAnimation / Stepped / PreSimulation / PostSimulation never fire in edit mode.
    // A server (--run-context server) answers as Roblox's RunService documentation's table gives a Play-mode
    // server: IsServer, IsStudio and IsRunning true, IsClient and IsRunMode false (IsEdit is refused to game scripts:
    // below). It renders nothing: BindToRenderStep callbacks and PreRender never run, and RenderStepped refuses a
    // connection (measured in a server's game script, Studio 0.744: tools/parity/probes/run_service_sides.luau).
    // `--studio false` answers IsStudio as a live game does (false), on either side.
    if let Some(run_service) = class(reflection, "RunService") {
        let mode_edit = options.edit_mode();
        let server = options.server();
        // (Studio's edit DataModel, `--run-context edit`, is both sides: the same documentation's table, not measured)
        let both = options.run_context == crate::startup::RunContext::Edit;
        let studio = options.studio;
        behaviors.add_method(run_service, K::IsStudio as NameId, constant(move |_| Ok(LuaValue::Boolean(studio))));
        behaviors.add_method(run_service, K::IsClient as NameId, constant(move |_| Ok(LuaValue::Boolean(!server))));
        behaviors.add_method(run_service, K::IsServer as NameId, constant(move |_| Ok(LuaValue::Boolean(server || both))));
        behaviors.add_method(run_service, K::IsRunning as NameId, constant(move |_| Ok(LuaValue::Boolean(!mode_edit))));
        behaviors.add_method(run_service, K::IsRunMode as NameId, constant(|_| Ok(LuaValue::Boolean(false))));
        // (a game script may not ask (lua/capabilities.rs; a playing client and a server, Studio 0.744:
        // tools/parity/probes/run_service_sides.luau); edit mode, where a plugin's story runs, answers)
        behaviors.add_method(run_service, K::IsEdit as NameId, constant(move |_| Ok(LuaValue::Boolean(mode_edit))));
        // Ordinary places: a Studio 0.751 client reads None for its anchored part, a server Authoritative
        // (tools/parity/probes/studio_run_service_context.luau). Edit keeps the latter answer.
        if let Some(n) = name(reflection, "GetPredictionStatus") {
            let status = if server || mode_edit || both { "Authoritative" } else { "None" };
            let default = reflection.enum_item("PredictionStatus", status);
            let predicted = reflection.enum_item("PredictionStatus", "Predicted");
            behaviors.add_method(run_service, n, method(move |lua, engine, _, args| {
                let item = if prediction::check(lua, engine)? && args.instance(1).is_some_and(|id| prediction::predicts(engine, id)) {
                    predicted
                } else {
                    default
                };
                match item {
                    Some(item) => Ok(values([crate::startup::lua::enum_item_value(lua, engine, item)?])),
                    None => Ok(none()),
                }
            }));
            behaviors.check_arguments(run_service, n);
        }
        if let Some(n) = name(reflection, "SetPredictionMode") {
            behaviors.add_method(run_service, n, method(move |lua, engine, _, args| {
                // Ordinary places accept the call on both sides (studio_close_run_service).
                if !prediction::enabled(engine) {
                    return Ok(none());
                }
                if engine.loopback().is_none_or(|end| end.bridge.split()) {
                    engine.missing(lua, "RunService", "SetPredictionMode")?;
                } else if prediction::check(lua, engine)? && !server && let Some(id) = args.instance(1) {
                    let mode = enum_param(lua, engine, args.get(2), 2, "PredictionMode")?;
                    prediction::set_mode(engine, id, mode)?;
                }
                Ok(none())
            }));
            behaviors.check_arguments(run_service, n);
        }

        let steps: Rc<RefCell<RenderSteps>> = Rc::default();
        let bind_steps = steps.clone();
        behaviors.add_method(run_service, K::BindToRenderStep as NameId, method(move |lua, engine, _, args| {
            let LuaValue::Function(callback) = args.get(3).clone() else {
                return raise("Argument 3 missing or nil");
            };
            // ("3" is 3, true is 1, "high" raises "Unable to cast string to int": tools/parity/probes/render_step_priority.luau,
            // step_binding_priority.luau, frame_phases.luau)
            let level = context_actions::int_argument(lua, engine, args.get(2), 2)?;
            // (the name last, as a client casts the arguments from the last: services::cast_strings)
            let name = match args.get(1) {
                LuaValue::Nil => return raise("Argument 1 missing or nil"),
                value => String::from_utf8_lossy(&convert::string_param(lua, engine, value, 1, true)?).into_owned(),
            };
            bind_steps.borrow_mut().bind(name, level, callback, Some(lua.current_thread()?));
            Ok(none())
        }));
        // BindToSimulation / BindToAnimation(callback, frequency = Hz60, priority = 2000): a connection; the arguments cast from the
        // last ("Unable to cast string to StepFrequency", "Unable to cast double to Function", "Argument 1 missing or nil"); the
        // Parallel ones refuse outside an Actor as ConnectParallel does, in its words ("Function RunService:BindToSimulationParallel
        // can only be used inside scripts" where no script calls)
        let step_bindings: Rc<RefCell<StepBindings>> = Rc::new(RefCell::new(StepBindings { idle: steps.borrow().idle.clone(), ..StepBindings::default() }));
        if !server && !mode_edit {
            engine.extension_or_insert_with(|| ClientStepBindings(Rc::downgrade(&step_bindings)));
        }
        for (member, animation, parallel) in [
            ("BindToSimulation", false, false),
            ("BindToAnimation", true, false),
            ("BindToSimulationParallel", false, true),
            ("BindToAnimationParallel", true, true),
        ] {
            let Some(n) = name(reflection, member) else { continue };
            let bindings = step_bindings.clone();
            behaviors.add_method(run_service, n, method(move |lua, engine, _, args| {
                let priority = match args.get(3) {
                    LuaValue::Nil => 2000,
                    // (as BindToRenderStep's: step_binding_priority.luau, a client and a server alike)
                    value => context_actions::int_argument(lua, engine, value, 3)?,
                };
                // (no frequency is Hz60, as ReflectionService's DefaultValue and the reference give it; a 0.751.630 client ran it less often)
                let every = match args.get(2) {
                    LuaValue::Nil => 1,
                    value => {
                        let Some(item) = engine.reflection.enum_id("StepFrequency").and_then(|id| convert::coerce_enum_arg(lua, engine, id, value)) else {
                            return raise(format!("Unable to cast {} to StepFrequency", cast_name(engine, value)));
                        };
                        match engine.reflection.enum_item_info(item).name.as_ref() {
                            "Hz60" => 1,
                            "Hz30" => 2,
                            "Hz15" => 4,
                            "Hz10" => 6,
                            "Hz5" => 12,
                            _ => 60,
                        }
                    }
                };
                let callback = match args.get(1) {
                    LuaValue::Function(callback) => callback.clone(),
                    LuaValue::Nil => return raise("Argument 1 missing or nil"),
                    value => return raise(format!("Unable to cast {} to Function", cast_name(engine, value))),
                };
                if parallel && !crate::startup::lua::actors::caller_in_actor(lua) {
                    // SAFETY: the running thread's state, valid while the callback runs
                    return raise(if unsafe { crate::startup::lua::script_of_thread(lua.state()) }.is_some() {
                        format!("RunService:{member}: The calling script must be rooted under an Actor.")
                    } else {
                        format!("Function RunService:{member} can only be used inside scripts")
                    });
                }
                prediction::check(lua, engine)?;
                let signal = crate::startup::lua::types::new_signal(engine, member);
                let connection = engine.state.borrow_mut().signals.connect_with(signal, callback.clone(), false, parallel);
                if parallel {
                    crate::startup::scripts::connected(lua, &mut engine.state.borrow_mut(), connection);
                }
                {
                    let mut guard = bindings.borrow_mut();
                    let all = &mut *guard;
                    let binding = Rc::new(StepBinding { connection, callback, every, priority, binder: Some(lua.current_thread()?) });
                    let (list, snap) = if animation {
                        (&mut all.animation, &mut all.animation_snapshot)
                    } else {
                        (&mut all.simulation, &mut all.simulation_snapshot)
                    };
                    list.push(binding);
                    // Each phase has a serial part followed by an Actor part, each in priority order.
                    let state = engine.state.borrow();
                    crate::startup::sort::by_key(list, |step| (state.signals.is_parallel(step.connection), step.priority));
                    *snap = Rc::from(list.as_slice());
                }
                let userdata = lua.create_userdata(crate::tags::CONNECTION, crate::startup::lua::types::LConnection(connection))?;
                Ok(values([LuaValue::UserData(userdata)]))
            }));
        }
        if let Some(n) = name(reflection, "IsResimulating") {
            behaviors.add_method(run_service, n, method(move |lua, engine, _, _| {
                let replay = prediction::check(lua, engine)? && prediction::replaying(engine);
                Ok(values([LuaValue::Boolean(replay)]))
            }));
        }
        let unbind_steps = steps.clone();
        // (every binding of the name goes; when it took more than one, a client and a server warn "RunService:UnbindFromRenderStep
        // removed different functions with same reference name <name> <n> times.", without a stack: measured, 0.747,
        // tools/parity/probes/service_answers.luau)
        behaviors.add_method(run_service, K::UnbindFromRenderStep as NameId, strings(FIRST, method(move |_, engine, _, args| {
            let Some(name) = args.string(1).map(|s| s.to_string_lossy()) else {
                return Ok(none());
            };
            let removed = unbind_steps.borrow_mut().unbind(&name);
            if removed > 1 {
                engine.output("warn", format!("RunService:UnbindFromRenderStep removed different functions with same reference name {name} {removed} times."), None);
            }
            Ok(none())
        })));
        let mut state = engine.state.borrow_mut();
        let hook_steps = steps;
        // (a server's render step does nothing, and a client's frames are never skipped)
        let server_idle = || IdleHook { idle: Rc::new(move |_| server), skipped: None };
        state.sched.add_idle_hook(Phase::RenderStep, Rc::new(move |lua, engine, delta| {
            if server {
                return Ok(());
            }
            // Camera:Interpolate's step: at the start of the render step, before the bindings (world/camera_moves.rs)
            crate::startup::world::camera_moves::step(engine, delta);
            let Some((snapshot, idle)) = ({
                let mut held = hook_steps.borrow_mut();
                held.snapshot().map(|snapshot| (snapshot, held.idle.clone()))
            }) else {
                return Ok(());
            };
            // The playing client's camera reads the world at RenderPriority.Camera.
            // A Scriptable camera leaves placements unread (weld_places_bindings.luau).
            let mut camera_pending = !engine.options.edit_mode();
            for step in snapshot.iter() {
                if camera_pending && step.priority >= 200 {
                    camera_pending = false;
                    if !engine.state.borrow().joints.unread.is_clear()
                        && crate::startup::world::camera::current(engine).is_some_and(|id| !crate::startup::world::camera::scriptable(engine, id))
                    {
                        crate::startup::world::joints::unread::all_read(engine);
                    }
                }
                // Unbound by an earlier callback of this render step: skipped
                if step.live.get() {
                    // (a binding's call, booked to it: cost.rs RENDER_STEP_DISPATCH)
                    let thread = binding_thread(lua, &idle, &step.callback, step.binder.as_ref())?;
                    super::super::scheduler::charge_dispatch_to(lua, engine, &thread, crate::startup::cost::RENDER_STEP_DISPATCH, 0);
                    super::super::scheduler::resume(lua, engine, &thread, LuaMultiValue::from_iter([LuaValue::Number(delta)]));
                    binding_ran(&idle, thread);
                }
            }
            Ok(())
        }), server_idle());
        state.sched.add_idle_hook(Phase::RenderEvents, Rc::new(move |lua, engine, delta| {
            if server {
                return Ok(());
            }
            // (PreRender's handlers are those it has as RenderStepped fires: one a RenderStepped handler connects runs from the next
            // frame; Studio 0.751, a client: tools/parity/probes/gui_layout_read_points.luau)
            // (a playing client's are taken earlier when the bindings deferred work: freeze_render_events)
            if !frame_event_frozen(engine, K::PreRender as NameId) {
                freeze_frame_event(engine, K::PreRender as NameId);
            }
            fire_frame_event(lua, engine, K::RenderStepped as NameId, &[Value::Number(delta)])?;
            fire_frame_event(lua, engine, K::PreRender as NameId, &[Value::Number(delta)])
        }), server_idle());
        let fixed = reflection.name_id("UseFixedSimulation").zip(reflection.enum_item("RolloutState", "Enabled"));
        let fixed_enabled = move |engine: &Engine| fixed.is_some_and(|(property, enabled)| {
            matches!(engine.state.borrow().dom.raw_get(engine.world().workspace, property), Some(Value::EnumItem(item)) if *item == enabled)
        });
        let sim_bindings = step_bindings;
        let event_remainder = Rc::new(Cell::new(0.0));
        let skipped_remainder = event_remainder.clone();
        let (idle_bindings, skipped_bindings) = (sim_bindings.clone(), sim_bindings.clone());
        let simulation_hook_idle = IdleHook {
            idle: Rc::new(move |engine| {
                let bindings = idle_bindings.borrow();
                bindings.animation.is_empty() && bindings.simulation.is_empty() && !prediction::enabled(engine) && simulation_idle(engine)
            }),
            // (the step bindings count the simulation steps, and DistributedGameTime takes each one's time())
            skipped: Some(Rc::new(move |engine, _| {
                let now = engine.state.borrow().sched.time();
                let ticks = fixed_enabled(engine).then(|| snap_ticks(now * 240.0).floor() as u64);
                let mut state = engine.state.borrow_mut();
                state.sched.fixed_ticks = ticks;
                state.terrain.step_surface();
                skipped_bindings.borrow_mut().steps = steps_due(now);
                skipped_remainder.set(snap_ticks(now * 240.0).fract());
                state.sched.game_time = Some(now);
            })),
        };
        state.sched.add_idle_hook(Phase::Simulation, Rc::new(move |lua, engine, delta| {
            let active = prediction::enabled(engine);
            let (now, event_delta, event_time) = {
                let mut state = engine.state.borrow_mut();
                let now = state.sched.time();
                // A Server Authority server waits for a complete binding step. The client can
                // still render and receive simulation events between two such steps.
                let batch = if active && server {
                    let count = steps_due(now).saturating_sub(sim_bindings.borrow().steps);
                    f64::from(count.min(steps_due(LONGEST_GAME_STEP)) as f32 * (1.0 / 60.0))
                } else {
                    simulation_event_delta(&event_remainder, state.sched.frame_length, delta)
                };
                let end = if active {
                    let previous = state.sched.game_time.get_or_insert_with(|| (now - delta).max(0.0));
                    *previous + batch
                } else {
                    now
                };
                (now, batch, end)
            };
            // The sound step: loads due, natural ends and loops, their events at a resumption point of their own before PreAnimation's
            // handlers (measured, a 0.747 headless client: Ended and DidLoop after the PreRender handlers, before PreAnimation's; a
            // server: after the last frame's PostSimulation handlers; world/sound.rs)
            // (the audio graph's step beside it: what waited for it, AudioPlayers' loads and ends, where emitters and listeners are:
            // services/audio.rs)
            let sounds = crate::startup::world::sound::due(engine) && crate::startup::luau_profile::engine_step("sounds", || crate::startup::world::sound::step(engine));
            let audio = audio::due(engine) && crate::startup::luau_profile::engine_step("audio", || audio::step(engine));
            // With fixed simulation, time() holds the previous endpoint through PreSimulation. Each 60 Hz
            // binding pair and its deferred work read the start of that step (docs/engine.md, fixed simulation).
            let end = fixed_enabled(engine).then(|| {
                let mut state = engine.state.borrow_mut();
                let start = state.sched.fixed_ticks.get_or_insert_with(|| snap_ticks((now - delta) * 240.0).floor() as u64);
                *start + (event_delta * 240.0).round() as u64
            });
            if sounds || audio {
                let point = super::super::scheduler::resumption_point(engine);
                super::super::scheduler::flush_deferred(lua, engine)?;
                drop(point);
            }
            // (each engine event's handlers and the flush after them share the script timeout's timer; Stepped and PreSimulation
            // share one: measured, a 0.747 headless client and a server, tools/parity/probes/timeout_points.luau)
            let point = if event_delta == 0.0 || frame_events_idle(engine, &[K::PreAnimation as NameId]) {
                super::super::scheduler::quiet_point(engine)
            } else {
                super::super::scheduler::resumption_point(engine)
            };
            crate::startup::animation::registered_arrivals(engine);
            if event_delta > 0.0 {
                fire_frame_event(lua, engine, K::PreAnimation as NameId, &[Value::Number(event_delta)])?;
            }
            // The Animator step: AnimationTracks pose their rigs' joints (crate::startup::animation)
            crate::startup::luau_profile::engine_step("animation", || crate::startup::animation::step(engine, delta));
            // (the Humanoids' state machines, their events in the same flush: crate::startup::world::humanoid)
            crate::startup::luau_profile::engine_step("humanoids", || crate::startup::world::humanoid::step(lua, engine, delta))?;
            // (a client's character sounds take the states it changed, before their handlers run: world/character_sounds.rs)
            crate::startup::world::character_sounds::take_moves(engine, true);
            super::super::scheduler::flush_deferred(lua, engine)?;
            // (each frame event's parallel point follows the flush of its handlers' deferred work: lua/actors.rs)
            super::super::lua::actors::parallel_point(lua, engine)?;
            drop(point);
            // (a client has placed every part by Stepped, a server not: weld_places_changed.luau)
            if !engine.options.server() {
                crate::startup::world::joints::unread::all_read(engine);
            }
            let point = super::super::scheduler::quiet_point(engine);
            // (a client's character sounds' frame, before Stepped's handlers: world/character_sounds.rs)
            crate::startup::world::character_sounds::step(engine, delta);
            // A play-mode terrain edit is visible to casts by PreSimulation, even with physics disabled.
            engine.state.borrow_mut().terrain.step_surface();
            // (PreSimulation's handlers are those it has as Stepped fires: one a Stepped handler connects runs from the next frame; Roblox
            // 0.751, a client and a server: tools/parity/probes/frame_event_connects.luau)
            if event_delta > 0.0 {
                if !frame_events_idle(engine, &[K::Stepped as NameId]) {
                    freeze_frame_event(engine, K::PreSimulation as NameId);
                }
                fire_frame_event(lua, engine, K::Stepped as NameId, &[Value::Number(f32r(event_time)), Value::Number(event_delta)])?;
                fire_frame_event(lua, engine, K::PreSimulation as NameId, &[Value::Number(event_delta)])?;
            }
            // The deferred handlers of what Stepped and PreSimulation handlers did (a Changed or ChildAdded handler of a write)
            // run here, before the engine's step and PostSimulation: Studio's client orders a PreSimulation write's Changed,
            // AttributeChanged and ChildAdded handlers between PreSimulation and PostSimulation, and a Motor6D.Transform one of
            // them writes is applied by the batch below the same frame (a deferred_phase probe)
            super::super::scheduler::flush_deferred(lua, engine)?;
            super::super::lua::actors::parallel_point(lua, engine)?;
            drop(point);
            // (the step bindings, for each simulation step this frame reaches: StepBindings)
            {
                let due = steps_due(now);
                if active {
                    if event_delta > 0.0 {
                        set_game_time(engine, engine.world().workspace, event_time, server);
                    }
                    prediction::reconcile(lua, engine, &sim_bindings)?;
                }
                let mut all = sim_bindings.borrow_mut();
                if !active && all.animation.is_empty() && all.simulation.is_empty() {
                    all.steps = due;
                } else {
                    drop(all);
                    // Render frames can already have consumed part of a predicted step. Both peers
                    // must read its start tick, including when a client reaches it over several frames.
                    let mut next = engine.state.borrow().sched.fixed_ticks.map(|ticks| {
                        if active && !server { sim_bindings.borrow().steps * 4 } else { ticks.div_ceil(4) * 4 }
                    });
                    while sim_bindings.borrow().steps < due {
                        if let (Some(tick), Some(end)) = (&mut next, end) {
                            engine.state.borrow_mut().sched.fixed_ticks = Some((*tick).min(end));
                            *tick += 4;
                        }
                        let delivered = active && r_engine_guiserv::InputSnapshot::advance(engine, sim_bindings.borrow().steps + 1);
                        let inputs = active.then(|| prediction::before_step(engine));
                        run_step_bindings(lua, engine, &sim_bindings, true)?;
                        // Input signals run between the fixed phases, even without animation bindings.
                        if delivered {
                            super::super::scheduler::flush_deferred(lua, engine)?;
                        }
                        run_step_bindings(lua, engine, &sim_bindings, false)?;
                        sim_bindings.borrow_mut().steps += 1;
                        if let Some(inputs) = inputs {
                            prediction::after_step(lua, engine, &sim_bindings, inputs)?;
                        }
                    }
                }
            }
            engine.state.borrow_mut().sched.fixed_ticks = end;
            // Motor6D.Transform: applied in a batch after PreSimulation (Roblox's Motor6D docs)
            crate::startup::luau_profile::engine_step("joints", || crate::startup::world::joints::step_transforms(engine));
            // (the legacy motors turn toward their DesiredAngle: world/joints.rs step_motors)
            crate::startup::luau_profile::engine_step("joints", || crate::startup::world::joints::step_motors(engine, now, delta));
            let physics_signals = crate::startup::luau_profile::engine_step("physics", || {
                if engine.options.physics {
                    crate::startup::world::physics::step(engine, delta)
                } else {
                    crate::startup::world::gravity::step(engine, delta);
                    false
                }
            });
            crate::startup::world::joints::unread::all_read(engine);
            crate::startup::world::broadphase::index_parts(engine);
            // BindToCollisionSummaries: "Once per frame, after the simulation has stepped" (Roblox's BasePart reference)
            let summaries = engine.options.physics && crate::startup::world::physics::summaries::deliver(lua, engine)?;
            // Both the touch and removal phase probes in Studio 0.747 delivered callbacks before PostSimulation.
            if physics_signals || summaries {
                super::super::scheduler::flush_deferred(lua, engine)?;
                super::super::lua::actors::parallel_point(lua, engine)?;
            }
            // Outside Server Authority, DistributedGameTime takes the frame's time before PostSimulation. A server fires its
            // Changed for it every frame, a playing client none (Studio 0.747, tools/parity/probes/distributed_game_time.luau)
            if !active {
                set_game_time(engine, engine.world().workspace, now, server);
            }
            post_simulation(lua, engine, event_delta)
        }), simulation_hook_idle);
        let heartbeat_idle = IdleHook { idle: Rc::new(|engine| !engine.options.physics && frame_events_idle(engine, &[K::Heartbeat as NameId])), skipped: None };
        state.sched.add_idle_hook(Phase::Heartbeat, Rc::new(|lua, engine, delta| {
            let _point = super::super::scheduler::resumption_point(engine);
            fire_frame_event(lua, engine, K::Heartbeat as NameId, &[Value::Number(delta)])?;
            if engine.options.physics { crate::startup::world::physics::events::heartbeat(engine); }
            super::super::scheduler::flush_deferred(lua, engine)
        }), heartbeat_idle);
    }
}

/// Whether RunService's simulation step would do nothing but count its step and take DistributedGameTime's value, with physics off
/// (scheduler.rs skip_idle): no sound, audio, animation, Humanoid, joint or falling part to step, no handler of its events or of
/// DistributedGameTime's change, no BulkMoveTo held for it. The step bindings are its hook's to check.
fn simulation_idle(engine: &Engine) -> bool {
    if engine.options.physics || crate::startup::world::sound::due(engine) || audio::due(engine) || !crate::startup::animation::idle(engine) {
        return false;
    }
    let frame_events = [K::PreAnimation as NameId, K::Stepped as NameId, K::PreSimulation as NameId, K::PostSimulation as NameId];
    if !frame_events_idle(engine, &frame_events) {
        return false;
    }
    let state = engine.state.borrow();
    let workspace = engine.world().workspace;
    let game_time_heard = state.dom.at(workspace).cold().signals.as_deref().is_some_and(|signals| {
        [signals.event(K::Changed as NameId), signals.property(K::DistributedGameTime as NameId)].into_iter().flatten().any(|signal| state.signals.has_handlers(signal))
    });
    !game_time_heard
        && crate::startup::world::humanoid::idle(&state)
        && crate::startup::world::joints::idle(&state)
        && crate::startup::world::gravity::idle(&state)
}

#[inline(never)]
fn install_remotes_and_http(behaviors: &mut Behaviors, reflection: &Reflection) {
    // Scripts' Source reads their text, as Studio's command bar and plugins read it (the mounted
    // file of a project script, else the stored property: lua/modules.rs read_source, which a harness's
    // Context.ReadSource reads through too)
    if let Some(container) = class(reflection, "LuaSourceContainer") {
        behaviors.add_getter(container, K::Source as NameId, getter(|lua, engine, id| match super::super::lua::modules::read_source(engine, id) {
            Ok(text) => Ok(LuaValue::String(lua.create_string(text.as_deref().unwrap_or_default())?)),
            Err(problem) => Err(Flow::Error(crate::startup::ScriptError::at_caller(problem))),
        }));
    }

    // A client run's remote events (a server run's and a loopback run's are their own): a call converts its arguments first (a
    // table holding itself raises `tables cannot be cyclic`), then a parentless remote does nothing, FireServer reports itself (no
    // server answers offline) and FireClient and FireAllClients raise that they are the server's (measured, Studio 0.747, a
    // playing client: tools/parity/probes/remote_call_order.luau); Bindables fire locally
    for remote in ["RemoteEvent", "UnreliableRemoteEvent"] {
        let Some(c) = class(reflection, remote) else { continue };
        for (member, skip, refusal) in [("FireServer", 1, None), ("FireClient", 2, Some("FireClient can only be called from the server")), ("FireAllClients", 1, Some("FireAllClients can only be called from the server"))] {
            let Some(n) = name(reflection, member) else { continue };
            behaviors.add_method(c, n, method(move |lua, engine, id, args| {
                let arguments: Vec<LuaValue> = args.0.iter().skip(skip).cloned().collect();
                if let Err(refused) = crate::startup::loopback::copier::capture_iter(lua, engine, arguments.iter(), args.0.len()) {
                    return refused.raise();
                }
                // (FireClient's player is cast next, a parentless remote's too: no argument at all "Argument 1 missing or nil", a value
                // no Instance "Unable to cast value to Object"; measured, a 0.747 playing client: argument_checks_emulated.luau)
                if skip == 2 {
                    if args.len() < 2 {
                        return super::super::lua::raise("Argument 1 missing or nil");
                    }
                    super::super::lua::arguments::object_cast(engine, args.get(1))?;
                }
                if engine.state.borrow().dom.at(id).parent.is_none() {
                    return Ok(none());
                }
                match refusal {
                    Some(text) => super::super::lua::raise(text),
                    None => {
                        engine.missing(lua, remote, member)?;
                        Ok(none())
                    }
                }
            }));
        }
    }
    if let Some(bindable) = class(reflection, "BindableEvent") {
        behaviors.add_method(bindable, K::Fire as NameId, method(|lua, engine, id, args| {
            // (raw.rs fires one without table, function or thread arguments, which hold nothing for later; tables and
            // buffers are copied as Roblox copies them, threads arrive as nil: lua/bindable.rs)
            super::super::lua::refs::admit(engine, super::super::lua::refs::Hold::Work, "Fire")?;
            let mut arguments: Vec<Value> = Vec::with_capacity(args.0.len().saturating_sub(1));
            // (a table's copy starts above the call's frame, `self` and the arguments: lua/bindable.rs)
            let height = args.0.len();
            let mut tally = super::super::lua::bindable::Tally::default();
            let mut has_function = false;
            for argument in args.0.iter().skip(1) {
                match super::super::lua::bindable::sent_value_checked(lua, engine, argument, height, &mut tally, &mut has_function) {
                    Ok(value) => arguments.push(value),
                    Err(refused) => return refused.raise(),
                }
            }
            // (what the arguments' copy costs: lua/bindable.rs fire_price)
            let price = super::super::lua::bindable::fire_price(&arguments);
            if price > 0.0 {
                engine.state.borrow().sched.charge(price);
                crate::startup::boundary::add_cost(price);
            }
            // (a function reaches a receiver in another VM as one that raises: carry the sender's VM on the queued jobs; lua/vms.rs)
            let sender_vm = (has_function && super::super::lua::vms::split(engine)).then(|| super::super::lua::vms::running_vm_for(engine, lua));
            core::fire_event_measured_from(&mut engine.state.borrow_mut(), id, K::Event as NameId, arguments, crate::startup::cost::SignalKind::Bindable, sender_vm);
            Ok(none())
        }));
    }
    // HttpService
    if let Some(http) = class(reflection, "HttpService") {
        let counter = Rc::new(std::cell::Cell::new(0u32));
        if let Some(n) = name(reflection, "GenerateGUID") {
            behaviors.add_method(http, n, method(move |lua, _, _, args| {
                counter.set(counter.get() + 1);
                let hex = format!("{:08X}", counter.get());
                let guid = format!("{hex}-0000-4000-8000-00000000{}", &hex[4..8]);
                let text = if matches!(args.get(1), LuaValue::Boolean(false)) { guid } else { format!("{{{guid}}}") };
                Ok(values([string_value(lua, &text)?]))
            }));
        }
        // JSONEncode / JSONDecode as a playing client runs them (json.rs), and the disabled requests; their errors carry
        // no position, as Roblox raises them
        if let Some(n) = name(reflection, "JSONEncode") {
            // (no argument at all raises "Argument 1 missing or nil", where nil itself encodes: measured, a 0.747 playing client and a
            // server, tools/parity/probes/argument_checks_emulated.luau)
            behaviors.add_method(http, n, method(|lua, engine, _, args| {
                if args.len() < 2 {
                    return super::super::lua::raise("Argument 1 missing or nil");
                }
                match json::encode_counted(lua, engine, args.get(1)) {
                    Ok(encoded) => {
                        // (priced by what it wrote: cost.rs json)
                        engine.state.borrow().sched.charge(json::priced(encoded.result.len(), encoded.values, false));
                        Ok(values([string_value(lua, &encoded.result)?]))
                    }
                    Err(refused) => refused.raise(),
                }
            }));
        }
        if let Some(n) = name(reflection, "JSONDecode") {
            // (any other value is read as its text, as a client reads a string parameter: 12.5 and true parse, a table is "{}" and
            // decodes to a new empty table, an Instance is "Instance", which does not parse; measured, json_limits.luau and
            // string_parameter_methods.luau)
            behaviors.add_method(http, n, strings(FIRST, method(|lua, engine, _, args| {
                let text = args.string(1).map(|text| text.bytes().expect("live string").to_vec()).unwrap_or_default();
                match json::decode_counted(lua, &text) {
                    Ok(decoded) => {
                        // (priced by the text it parsed and the values it made: cost.rs json)
                        engine.state.borrow().sched.charge(json::priced(text.len(), decoded.values, true));
                        Ok(values([decoded.result]))
                    }
                    Err(message) => raise(message),
                }
            })));
        }
        // No request leaves a run: r-engine has no network. With HttpEnabled off a request raises Roblox's refusal; with it on (a place
        // that allows HTTP, as the game's do) it raises what a Roblox server raises for a host that does not resolve, as on a
        // machine with no network. Measured in a Studio 0.747 play server with HttpEnabled on (2026-11-30, two sessions alike):
        // GetAsync, PostAsync and RequestAsync raise "HttpError: DnsResolve" for an unresolvable host, "HttpError: ConnectFail"
        // for a closed local port (after about 2 s), "HttpService is not allowed to access that Roblox resource" for a Roblox
        // domain; the last two are not emulated (every host is an unreachable one here, and the request does not yield).
        // A client's are refused at once, before anything else and whatever HttpEnabled says, as a Studio play test's client refused
        // them (0.751.0.7511587, tools/parity/probes/studio_http_client_requests.luau, recording
        // parity/studio_http_client_requests/2026-12-19-130234-0ec2f9): GetAsync and RequestAsync with "Http requests can only be
        // executed by game server", PostAsync with "API Disabled in RCC Channel". No request is attempted.
        let enabled = name(reflection, "HttpEnabled");
        for member in ["GetAsync", "PostAsync", "RequestAsync"] {
            if let Some(n) = name(reflection, member) {
                behaviors.add_method(http, n, method(move |_, engine, id, _| {
                    if crate::startup::lua::sides::side(engine) == Some(crate::startup::lua::sides::Side::Client) {
                        return raise(client_http_refusal(member));
                    }
                    let on = enabled.is_some_and(|enabled| engine.state.borrow().dom.boolean(id, enabled) == Some(true));
                    raise(if on { "HttpError: DnsResolve" } else { "Http requests are not enabled. Enable via game settings" })
                }));
            }
        }
        // A run has no secrets, as a place with none set (measured, Studio 0.748, a playing server and client and the edit DataModel
        // alike, 2026-12-01): every key raises, the empty one and a number's text too, so a game that reads one in pcall goes on
        // without it; nil raises "Argument 1 missing or nil" ([`strings`])
        if let Some(n) = name(reflection, "GetSecret") {
            behaviors.add_method(http, n, strings(FIRST, method(|_, _, _, _| raise("Can't find secret with given key"))));
        }
        if let Some(n) = name(reflection, "UrlEncode") {
            behaviors.add_method(http, n, strings(FIRST, method(|lua, _, _, args| {
                let text = args.string(1).map(|s| s.bytes().expect("live string").to_vec()).unwrap_or_default();
                let mut encoded = String::new();
                for byte in text {
                    // (every byte but a letter or a digit, "-", "_", "." and "~" too: "0.1-0" is "0%2E1%2D0"; measured, a 0.747 client
                    // and server, tools/parity/probes/service_answers.luau)
                    if byte.is_ascii_alphanumeric() {
                        encoded.push(byte as char);
                    } else {
                        encoded.push_str(&format!("%{byte:02X}"));
                    }
                }
                Ok(values([string_value(lua, &encoded)?]))
            })));
        }
    }
}
