//! Tests of r-engine that need nothing but its library, as a crate of their own (split.json).
#![cfg(test)]
#![allow(unused_imports)]

/// Turns `r_engine::testing` on before `main`. It stands in this program's own code, so no linker leaves it out
/// (tests/mode finds a test crate that lacks these lines).
#[used]
#[cfg_attr(windows, unsafe(link_section = ".CRT$XCU"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
static TESTS_ARE_ON: extern "C" fn() = r_engine_test_mode::start;

#[test]
fn the_switch_of_the_tests_is_on() {
    assert!(r_engine::testing::on(), "checks only tests make are silent in this program");
}

pub use r_engine::*;
pub(crate) mod fetches_tests;
pub(crate) mod loading_tests;
pub(crate) mod place_file_tests;
pub(crate) mod rojo_tests;
pub use r_engine_test_help::{test_harness, test_script, test_temp};
pub mod gui {
    pub use r_engine::gui::*;
    pub mod layout {
        pub use r_engine::gui::layout::*;
        pub(crate) mod tests;
        pub mod install {
            pub use crate::luau::prelude::Lua;
            pub use crate::luau::prelude::LuaMultiValue;
            pub use r_engine::Engine;
            pub use r_engine::gui::layout::install::*;
#[allow(unused_imports)] use r_engine::lua::shared_table::EntriesInLualib as _;
#[allow(unused_imports)] use r_engine::lua::stand_ins::StandInInScript as _;
#[allow(unused_imports)] use r_engine::world::physics::terrain::GroundInWorld as _;
#[allow(unused_imports)] use r_engine::world::physics::terrain::RangesInMotion as _;

#[test]
fn part_motion_leaves_an_attached_surface_gui_laid_out() {
    use crate::MotionHooks;
    use crate::Options;
    use crate::RunContext;
    use crate::lua;

    let engine = Engine::new(Options {
        physics: true, mode: "play".into(), run_context: RunContext::Client, local_player: false, ..Options::default()
    }).unwrap();
    let lua = Lua::new().expect("VM");
    lua::start(&lua, &engine).unwrap();
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let setup = lua.load_in("=Test", r#"
        local part = Instance.new("Part")
        part.Name = "Moving"
        part.Position = Vector3.new(0, 100, 0)
        part.Parent = workspace
        local surface = Instance.new("SurfaceGui")
        surface.Parent = part
        local frame = Instance.new("Frame")
        frame.Size = UDim2.fromOffset(42, 17)
        frame.Parent = surface
        assert(frame.AbsoluteSize.X == 42)
    "#, &env).unwrap();
    let call = lua::globals::call(&lua, &engine, setup, LuaMultiValue::new()).unwrap();
    if let lua::globals::CallOutcome::Failed(error, _) = call.outcome().unwrap() { panic!("{error}"); }
    for _ in 0..4 { crate::scheduler::step(&lua, &engine, None).unwrap(); }
    let names = ["CFrame", "Velocity", "RotVelocity", "AssemblyLinearVelocity", "AssemblyAngularVelocity"]
        .map(|name| engine.reflection.name_id(name).unwrap());
    let mut state = engine.state.borrow_mut();
    let part = state.dom.find_child(engine.world().workspace, b"Moving").unwrap();
    assert!(state.dom.part_frame(part, names[0]).translation.y < 100.0);
    let snapshot = || {
        let guard = engine.layout().borrow();
        let layout = guard.as_ref().unwrap();
        (layout.clock, layout.geometry_version, layout.changed.clone(), layout.styled.get())
    };
    let before = snapshot();
    let scene = state.physics.take();
    state.gravity.set_stepping(true);
    state.quiet_write = true;
    let hooks = engine.hooks.borrow();
    assert!(hooks.motion_is_unobserved(&state, names));
    for name in names {
        // Check dispatch runs the skipped observers too. They must leave
        // layout's private invalidation state unchanged as well as the DOM.
        hooks.publish_property(&mut state, part, name, MotionHooks::Check);
        assert_eq!(snapshot(), before);
    }
    state.gravity.set_stepping(false);
    (state.physics, state.quiet_write) = (scene, false);
}
        }
    }
    pub mod hit {
        pub use r_engine::gui::hit::*;
        pub(crate) mod tests;
    }
}
pub mod player_scripts {
    pub use r_engine::player_scripts::*;
    pub mod tests {
pub use r_engine_test_help::player_scripts::tests::*;
    }
}
pub mod fetches {
    pub use r_engine::fetches::*;
    pub mod tests {
pub use r_engine_test_help::fetches::tests::*;
    }
}
pub mod animation {
    pub use r_engine::animation::*;
    pub(crate) mod curve_tests;
    pub(crate) mod tests;
}
pub mod record {
    pub use ::serde_json::json;
    pub use ::glam::Affine3A;
    pub use ::rbx_dom_weak::WeakDom;
    pub use ::rbx_dom_weak::ustr;
    pub use ::std::rc::Rc;
    pub use r_engine::record::*;
    pub use r_engine::record::encode::to_json;
    pub use r_engine::world;
    pub use r_engine::world::frame;
    pub(crate) mod tests;
    pub(crate) mod sound_log_tests;
    pub(crate) mod stream_tests;
    pub mod batch_stream {
        pub use ::sha2::Digest;
        pub use ::sha2::Sha256;
        pub use ::std::collections::BTreeMap;
        pub use ::std::io::Write;
        pub use ::std::sync::Arc;
        pub use ::std::sync::Mutex;
        pub use ::std::time::Instant;
        pub use r_engine::launch::Host;
        pub use r_engine::lua::modules;
        pub use r_engine::record::batch_stream::*;
        pub(crate) mod tests;
    }
}
pub mod styles {
    pub use r_engine::styles::*;
    pub use r_engine::styles::resolve::pass;
    pub use r_engine::styles::rules::conditions;
    pub use r_engine::styles::rules::properties;
    pub use r_engine::styles::rules::transitions;
    pub(crate) mod tests;
}
pub mod text_measure {
    pub use r_engine::text_measure::*;
    pub(crate) mod tests;
}
pub mod sort {
    pub use r_engine::sort::*;
    pub use r_engine::sort::order::by;
}
