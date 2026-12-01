//! An emulated Roblox engine that runs a game's own Luau outside Roblox: instances with
//! reflection-backed properties and defaults, Roblox's datatypes, deferred signals, a virtual-time
//! scheduler with RunService's frame phases, services, `require` over a Rojo project, the 3D world
//! scripts see (CFrame views, spatial queries, emits and sound plays) and a recorder that writes
//! what a script does to the Workspace as a scene and a playback r-object draws. One [`Engine`] per
//! mounted project, with the game's Luau running in an embedded, patched Luau VM.
//!
//! State that never runs Luau code lives in [`State`] behind one `RefCell`; operations that run
//! scripts (resuming threads, immediate signal handlers, requires) borrow it only between script
//! calls. Luau-side caches (instance userdata, method functions) live in [`lua::LuaRefs`].
//!
//! A host adds what it needs on top through [`Layer`]s (behaviours, hooks and frame phases
//! installed at Engine.Start) and [`Extension`]s (per-engine state of its own): r-interface
//! adds GUI layout, text measurement, input and the scene export this way. `docs/engine.md` is the
//! contract; docs/api.md the API in brief.
// Its tests are crates of their own (crates/r-engine-tests-*). `cargo test <name>` and `--all-targets` build a test program of the
// library whatever Cargo.toml says: this leaves it empty, so nothing here is compiled a second time.
#![cfg(not(test))]
// These examples use the public API across crates. Run them here and display them on the items they describe.
#![cfg_attr(doctest, doc = include_str!("../docs/examples/emulator.md"))]
#![cfg_attr(doctest, doc = include_str!("../docs/examples/mount.md"))]
#![cfg_attr(doctest, doc = include_str!("../docs/examples/reflection.md"))]
#![cfg_attr(doctest, doc = include_str!("../docs/examples/query.md"))]

pub use r_engine_vm::alloc;
pub mod animation {
    pub use r_engine_anim::animation::*;
    #[doc(hidden)]
    pub mod curves {
        pub use r_engine_anim::animation::curves::*;
        pub use crate::behaviors::animation::curves::in_services;
        pub use crate::behaviors::animation::curves::in_services::install;
    }
    #[doc(hidden)] pub use crate::behaviors::animation::in_services;
    #[doc(hidden)]
    pub mod members {
        pub use r_engine_anim::animation::members::*;
        pub use crate::behaviors::animation::members::in_services;
    }
    pub mod source {
        pub use r_engine_anim::animation::source::*;
        #[doc(hidden)] pub use crate::behaviors::animation::source::in_services;
        pub use crate::behaviors::animation::source::in_services::animation_clip;
        pub use crate::behaviors::animation::source::in_services::sequence;
    }
    pub use crate::behaviors::animation::in_services::arrivals;
    pub use crate::behaviors::animation::in_services::install;
    pub use crate::behaviors::animation::in_services::step;
}
pub mod boot_pack {
    pub use r_engine_kinds::boot_pack::*;

    /// Cooks a single-file `.r-interface-boot` pack for `options.project_root` and its layout + data roots.
    pub fn cook(options: &CookOptions) -> Result<CookStats, String> {
        cook_with_sources(options, crate::startup::lua::modules::in_motion::engine_luau_sources())
    }
}
pub use r_engine_vm::boundary;
pub mod census {
    pub use r_engine_engine::census::*;
}
pub use r_engine_project::client_profile;
pub use r_engine_vm::content_id;
pub mod cost {
    //! What script work costs in Studio: the seconds os.clock advances by while a script calls the
    //! engine (the work clock, scheduler.rs). Budgeted work (a loop that yields once os.clock moved
    //! a few ms since its slice began) then takes as many frames as in Studio instead of one.
    //!
    //! Measured with os.clock over 200-20,000 calls (two runs each, the mean taken) in a playtest's
    //! client of a game's effect scene ("playtest") and in an edit-mode capture
    //! Studio ("capture"; its Explorer makes instance moves slower than a running game's), then
    //! checked against that playtest's own preparation: its 3,085 grass copies (33 us median a copy,
    //! 0.138 s in all) and 952 mesh slices (docs/engine.md "Work clock"). Scripts' own Luau is
    //! charged from the VM's work counters ([`luau`]); the busy-loop allowance
    //! (scheduler.rs CLOCK_CALL_ALLOWANCE) still ends a loop that only reads the clock.

    pub use r_engine_engine::members::cost::in_anim::*;
    pub use r_engine_vm::cost::*;
    pub use r_engine_engine::cost::in_engine::*;
    pub use r_engine_engine::gui_state::cost::in_gui::*;
    pub use r_engine_physics::cost::in_guiserv::*;
    pub use r_engine_kinds::cost::in_kinds::*;
    pub use r_engine_luacore::cost::in_luacore::*;
    pub use r_engine_lualib::cost::in_lualib::*;
    pub use r_engine_motion::cost::in_motion::*;
    pub use r_engine_engine::spatial::cost::in_physics::*;
    pub use r_engine_engine::runtime::cost::in_script::*;
    pub use r_engine_engine::dispatch::cost::in_services::*;
    pub use r_engine_engine::playback::cost::in_sound::*;
    pub use r_engine_engine::scene::cost::in_world::*;
}
pub mod derived {
    #[doc(hidden)] pub use r_engine_engine::members::derived::in_anim;
    pub use r_engine_engine::members::derived::in_anim::add_view;
    pub use r_engine_engine::derived::*;
    #[doc(hidden)]
    pub mod in_base {
        pub use r_engine_vm::derived::in_base::*;
        pub use r_engine_lualib::derived::in_lualib::nearest_brick_color;
    }
    #[doc(hidden)] pub use r_engine_lualib::derived::in_lualib;
    pub use r_engine_lualib::derived::in_lualib::install;
    #[doc(hidden)] pub use r_engine_engine::scene::derived::in_world;
}
pub mod dom {
    pub use r_engine_engine::dom::*;
    #[doc(hidden)] pub use r_engine_engine::scene::dom::in_world;
}
#[doc(hidden)]
pub mod editable {
    pub use r_engine_engine::editable::*;
}
pub mod emulator {
    pub use r_engine_engine::emulator::*;
    #[doc(hidden)] pub use crate::startup::emulator::in_motion;
    #[doc(hidden)] pub use crate::startup::emulator::in_motion::EmulatorInMotion;
    #[doc(hidden)] pub use crate::behaviors::emulator::in_services;
    #[doc(hidden)] pub use crate::behaviors::emulator::in_services::EmulatorInServices;
    #[doc(hidden)] pub use crate::session::emulator::in_sync;
    #[doc(hidden)] pub use crate::session::emulator::in_sync::EmulatorInSync;
}
pub use r_engine_vm::env_track;
pub mod fetches {
    #[doc(hidden)] pub use r_engine_engine::fetches::in_kinds;
    pub use r_engine_engine::fetches::{Arrival, Download, Fetch, Fetchers, Fetches, Have, Known, Live, Mode, Wanted, asked, begin, have, live, prepare, prepared};
    #[doc(hidden)] pub use crate::behaviors::fetches::in_services;
    pub use crate::behaviors::fetches::in_services::give;
    pub use crate::behaviors::fetches::in_services::take;
}
pub use r_engine_project::files;
pub mod gui {
    pub use r_engine_gui::gui::*;
    #[doc(hidden)] pub use crate::behaviors::gui::in_services;
    pub mod layout {
        pub use r_engine_engine::gui::layout::*;
        #[doc(hidden)] pub use r_engine_gui::gui::layout::in_gui;
        #[doc(hidden)]
        pub mod install {
            pub use r_engine_gui::gui::layout::install::*;
            pub use crate::behaviors::gui::layout::install::in_services;
            pub use crate::behaviors::gui::layout::install::in_services::install;
            pub use crate::behaviors::gui::layout::install::in_services::install_server;
        }
        #[doc(hidden)]
        pub mod pages {
            pub use r_engine_gui::gui::layout::pages::*;
            pub use crate::behaviors::gui::layout::pages::in_services;
        }
        #[doc(hidden)]
        pub mod pass {
            pub use r_engine_gui::gui::layout::pass::*;
        }
        pub mod record {
            #[doc(hidden)] pub use r_engine_gui::gui::layout::record::in_gui;
            pub use r_engine_gui::gui::layout::record::in_gui::absolute_position;
            pub use r_engine_gui::gui::layout::record::in_gui::compose;
            pub use r_engine_gui::gui::layout::record::in_gui::rotation_about;
            pub use r_engine_kinds::gui::layout::record::*;
        }
        pub use r_engine_gui::gui::layout::in_gui::profile_time;
        pub use r_engine_gui::gui::layout::install::displayed_roots;
        pub use r_engine_gui::gui::layout::install::ensure;
        pub use r_engine_gui::gui::layout::install::ensure_uncharged;
        pub use r_engine_gui::gui::layout::install::ensure_with_state;
        pub use r_engine_gui::gui::layout::install::invalidate;
        pub use r_engine_gui::gui::layout::install::mark_changed;
        pub use r_engine_gui::gui::layout::install::page_layout;
        pub use r_engine_gui::gui::layout::install::pages;
        pub use r_engine_gui::gui::layout::install::resize_screen;
        pub use r_engine_gui::gui::layout::install::set_focused_box;
        pub use r_engine_gui::gui::layout::install::start;
        pub use r_engine_gui::gui::layout::install::stats_snapshot;
        pub use r_engine_gui::gui::layout::install::topbar_moved;
        pub use r_engine_gui::gui::layout::install::turn_page;
        pub use r_engine_gui::gui::layout::install::turn_page_by;
        pub use r_engine_gui::gui::layout::install::update_all;
        pub use r_engine_gui::gui::layout::record::in_gui::absolute_position;
        pub use crate::behaviors::gui::layout::install::in_services::install;
        pub use crate::behaviors::gui::layout::install::in_services::install_server;
    }
    pub mod styled {
        pub use r_engine_engine::gui::styled::*;
        #[doc(hidden)] pub use r_engine_gui::gui::styled::in_gui;
        pub use r_engine_gui::gui::styled::in_gui::PartRef;
        pub use r_engine_gui::gui::styled::in_gui::part_get;
        pub use r_engine_gui::gui::styled::in_gui::seen_ref_get;
    }
    pub mod text {
        #[doc(hidden)] pub use r_engine_engine::gui::text::in_engine;
        pub use r_engine_engine::gui::text::in_engine::StudioText;
        pub use r_engine_engine::gui::text::in_engine::TextLayouter;
        pub use r_engine_kinds::gui::text::*;
    }
    pub use crate::behaviors::gui::in_services::install;
}
pub use r_engine_assets::images;
pub use r_engine_project::hostcall;
pub mod instance {
    pub use r_engine_engine::instance::*;
    #[doc(hidden)] pub use r_engine_engine::gui_state::instance::in_gui;
    pub use r_engine_engine::gui_state::instance::in_gui::property_signal;
    #[doc(hidden)] pub use r_engine_engine::dispatch::instance::in_services;
    pub use r_engine_engine::dispatch::instance::in_services::add_tag;
    pub use r_engine_engine::dispatch::instance::in_services::begin_destroy;
    pub use r_engine_engine::dispatch::instance::in_services::finish_destroy;
    pub use r_engine_engine::dispatch::instance::in_services::new_instance;
    pub use r_engine_engine::dispatch::instance::in_services::remove_tag;
    pub use r_engine_engine::dispatch::instance::in_services::set_attribute;
    pub use r_engine_engine::dispatch::instance::in_services::set_parent;
    #[doc(hidden)] pub use r_engine_engine::playback::instance::in_sound;
    #[doc(hidden)] pub use r_engine_engine::scene::instance::in_world;
    pub use r_engine_engine::scene::instance::in_world::notify_changed;
    pub use r_engine_engine::scene::instance::in_world::raw_set;
}
pub mod launch {
    pub use crate::startup::launch::*;
}
pub mod lua {
    pub use r_engine_engine::lua::*;
    pub mod actors {
        #[doc(hidden)] pub use r_engine_engine::members::lua::actors::in_anim;
        pub use r_engine_engine::members::lua::actors::in_anim::install;
        pub use r_engine_engine::runtime::lua::actors::*;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::actors::in_services;
        pub use r_engine_engine::dispatch::lua::actors::in_services::parallel_point;
    }
    #[doc(hidden)]
    pub mod arguments {
        pub use r_engine_engine::members::lua::arguments::in_anim;
        pub use r_engine_engine::lua::arguments::in_engine;
        pub use r_engine_engine::lua::arguments::in_engine::is_datatype;
        pub use r_engine_kinds::lua::arguments::in_kinds;
        pub use r_engine_luacore::lua::arguments::*;
        pub use r_engine_engine::runtime::lua::arguments::in_script;
        pub use r_engine_engine::runtime::lua::arguments::in_script::Signature;
        pub use r_engine_engine::runtime::lua::arguments::in_script::signature;
    }
    pub mod bindable {
        pub use r_engine_engine::runtime::lua::bindable::*;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::bindable::in_services;
    }
    pub mod builtins {
        pub use r_engine_engine::runtime::lua::builtins::*;
        #[doc(hidden)] pub use r_engine_script::lua::builtins::in_services;
        pub use r_engine_script::lua::builtins::in_services::coroutine_function;
        pub use r_engine_script::lua::builtins::in_services::output_function;
    }
    pub mod cfunction {
        pub use r_engine_engine::dispatch::lua::cfunction::*;
    }
    pub mod convert {
        #[doc(hidden)] pub use r_engine_engine::runtime::lua::convert::in_script as in_anim;
        pub use r_engine_engine::runtime::lua::convert::in_script::to_lua;
        pub use r_engine_engine::lua::convert::*;
    }
    pub mod curve_keys {
        pub use r_engine_engine::dispatch::lua::curve_keys::*;
    }
    pub mod float_mode {
        pub use r_engine_engine::runtime::lua::float_mode::*;
    }
    pub mod globals {
        pub use crate::rigs::lua::globals::*;
        #[doc(hidden)] pub use crate::startup::lua::globals::in_motion;
        pub use crate::startup::lua::globals::in_motion::start;
        #[doc(hidden)] pub use crate::session::lua::globals::in_sync;
        #[doc(hidden)] pub use crate::session::lua::globals::in_sync::CallInSync;
    }
    #[doc(hidden)] pub use r_engine_engine::dispatch::lua::in_services;
    pub mod instance {
        pub use r_engine_lualib::lua::instance::*;
        #[doc(hidden)] pub use r_engine_guiserv::lua::instance::in_guiserv;
        #[doc(hidden)] pub use crate::startup::lua::instance::in_motion;
        #[doc(hidden)]
        pub mod write_flags {
            pub use r_engine_lualib::lua::instance::write_flags::in_lualib;
            pub use r_engine_lualib::lua::instance::write_flags::in_lualib::PRE_STORE;
            pub use r_engine_engine::dispatch::lua::instance::write_flags::*;
        }
        pub use crate::startup::lua::instance::in_motion::assign;
        pub use crate::startup::lua::instance::in_motion::register;
        pub use crate::startup::lua::instance::in_motion::script_set_property;
        #[doc(hidden)] pub use crate::startup::lua::instance::in_motion::script_set_property_planned;
    }
    pub use r_engine_engine::runtime::lua::leaks;
    pub use r_engine_engine::runtime::lua::light_keys;
    #[doc(hidden)]
    pub mod listed_members {
        pub use r_engine_engine::dispatch::lua::listed_members::*;
    }
    pub mod loading {
        pub use r_engine_engine::runtime::lua::loading::*;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::loading::in_services;
        pub use r_engine_engine::dispatch::lua::loading::in_services::loadmodule;
    }
    pub mod modules {
        pub use r_engine_engine::runtime::lua::modules::*;
        #[doc(hidden)] pub use crate::startup::lua::modules::in_motion::warm_engine_luau;
        #[doc(hidden)]
        pub mod in_kinds {
            pub use r_engine_kinds::lua::modules::in_kinds::*;
            pub use crate::startup::lua::modules::in_motion::engine_luau_sources;
        }
        #[doc(hidden)]
        pub mod aliases {
            pub use r_engine_engine::runtime::lua::modules::aliases::*;
            pub use r_engine_engine::dispatch::lua::modules::aliases::in_services;
        }
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::modules::in_services;
        #[doc(hidden)]
        pub mod store {
            pub use r_engine_kinds::lua::modules::store::*;
            pub use r_engine_engine::runtime::lua::modules::store::in_script;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::bjson_to_json;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::bjson_to_lua;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::derived_store;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::flush_all_now;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::for_engine;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::set_deferred_flush;
            pub use r_engine_engine::runtime::lua::modules::store::in_script::set_suppress_per_run_flush;
        }
        pub use r_engine_engine::dispatch::lua::modules::in_services::compile_for_loadmodule;
        pub use r_engine_engine::dispatch::lua::modules::in_services::compile_in;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::modules::in_services::compile_named;
        pub use r_engine_engine::dispatch::lua::modules::in_services::environment;
        pub use r_engine_engine::dispatch::lua::modules::in_services::environment_in;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::modules::in_services::environment_with;
        pub use r_engine_engine::dispatch::lua::modules::in_services::require_begin;
    }
    pub use r_engine_engine::runtime::lua::normalize;
    pub mod raw {
        pub use r_engine_engine::lua::raw::*;
        #[doc(hidden)] pub use r_engine_lualib::lua::raw::in_lualib;
        #[doc(hidden)] pub use crate::startup::lua::raw::in_motion;
        pub use crate::startup::lua::raw::in_motion::install;
        pub use crate::startup::lua::raw::in_motion::set_metatable;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::raw::in_services;
        pub use r_engine_engine::dispatch::lua::raw::in_services::instance_new_function;
        pub use r_engine_engine::dispatch::lua::raw::in_services::remember_index_function;
        pub use r_engine_engine::dispatch::lua::raw::in_services::set_table_namecall;
    }
    pub mod refs {
        #[doc(hidden)] pub use r_engine_engine::lua::refs::in_engine;
        pub use r_engine_engine::lua::refs::in_engine::{admit, at_capacity};
        pub use r_engine_luacore::lua::refs::*;
    }
    pub mod secret {
        pub use r_engine_engine::runtime::lua::secret::*;
        #[doc(hidden)] pub use r_engine_script::lua::secret::in_services;
        pub use r_engine_script::lua::secret::in_services::register;
    }
    pub mod shared_table {
        pub use r_engine_lualib::lua::shared_table::*;
    }
    #[doc(hidden)] pub use r_engine_engine::runtime::lua::sides;
    #[doc(hidden)]
    pub mod stand_ins {
        pub use r_engine_engine::members::lua::stand_ins::in_anim;
        pub use r_engine_engine::members::lua::stand_ins::in_anim::StandInInAnim;
        pub use r_engine_engine::lua::stand_ins::*;
        pub use r_engine_engine::runtime::lua::stand_ins::in_script;
        pub use r_engine_engine::runtime::lua::stand_ins::in_script::AT_ONCE;
        pub use r_engine_engine::runtime::lua::stand_ins::in_script::SWITCHED_OFF;
        pub use r_engine_engine::runtime::lua::stand_ins::in_script::StandInInScript;
    }
    pub mod stubs {
        pub use crate::startup::lua::stubs::*;
        #[doc(hidden)]
        pub mod in_kinds {
            pub use r_engine_kinds::lua::stubs::in_kinds::*;
            pub use crate::startup::lua::stubs::{RIGS_SOURCE, SERVER, SERVICES};
        }
    }
    #[doc(hidden)] pub use r_engine_engine::runtime::lua::thread_safety;
    pub mod types {
        #[doc(hidden)] pub use crate::startup::lua::types::in_motion;
        pub use crate::startup::lua::types::in_motion::register;
        pub use r_engine_engine::runtime::lua::types::*;
        #[doc(hidden)] pub use r_engine_script::lua::types::in_services;
    }
    pub mod users {
        pub use r_engine_engine::runtime::lua::users::*;
        #[doc(hidden)] pub use r_engine_script::lua::users::in_services;
        pub use r_engine_script::lua::users::in_services::register;
    }
    pub use r_engine_engine::runtime::lua::vector_methods;
    pub mod vms {
        #[doc(hidden)] pub use r_engine_engine::members::lua::vms::in_anim;
        pub use r_engine_engine::runtime::lua::vms::*;
        #[doc(hidden)] pub use r_engine_engine::dispatch::lua::vms::in_services;
        pub use r_engine_engine::dispatch::lua::vms::in_services::studio_globals;
    }
    pub use crate::startup::lua::globals::in_motion::start;
    pub use r_engine_engine::dispatch::lua::cfunction::named;
    pub use r_engine_engine::dispatch::lua::in_services::library_function;
    pub use r_engine_engine::dispatch::lua::in_services::wrapped;
}
#[cfg(feature = "cli")] pub use r_engine_top::lune_run;
pub mod luau_profile {
    pub use r_engine_vm::luau_profile::*;
    #[doc(hidden)] pub use r_engine_engine::luau_profile::in_engine;
    pub use r_engine_engine::luau_profile::in_engine::ApiCall;
    pub use r_engine_engine::luau_profile::in_engine::engine_step;
    pub use r_engine_engine::luau_profile::in_engine::install;
    #[doc(hidden)] pub use r_engine_engine::luau_profile::in_engine::install_server;
    pub use r_engine_engine::luau_profile::in_engine::mark_frames;
    pub use r_engine_engine::luau_profile::in_engine::set_phase;
}
pub mod loopback {
    pub use crate::session::loopback::*;
    pub mod bridge {
        pub use r_engine_engine::loopback::bridge::*;
        #[doc(hidden)] pub use crate::session::loopback::bridge::in_sync;
    }
    pub mod copier {
        pub use r_engine_sync::loopback::copier::*;
    }
    pub mod lazy {
        #[doc(hidden)] pub use r_engine_sync::loopback::lazy::in_motion;
        pub use r_engine_sync::loopback::lazy::in_motion::pair_sent;
        pub use r_engine_engine::dispatch::loopback::lazy::*;
        #[doc(hidden)] pub use crate::session::loopback::lazy::in_sync;
    }
    #[doc(hidden)]
    pub mod sendable {
        pub use r_engine_engine::loopback::sendable::in_engine;
        pub use r_engine_engine::loopback::sendable::in_engine::Making;
        pub use r_engine_kinds::loopback::sendable::*;
        pub use crate::session::loopback::sendable::in_sync;
    }
    pub mod thread {
        pub use r_engine_engine::loopback::thread::*;
    }
    pub mod wire {
        pub use r_engine_sync::loopback::wire::*;
        #[doc(hidden)] pub use r_engine_sync::loopback::wire::in_sync;
        pub use r_engine_sync::loopback::wire::in_sync::UNRELIABLE_LIMIT;
        pub use r_engine_sync::loopback::wire::in_sync::buffer_size;
        pub use r_engine_sync::loopback::wire::in_sync::delivered;
        pub use r_engine_sync::loopback::wire::in_sync::encoded_size;
    }
}
pub mod meshes {
    pub use r_engine_engine::members::meshes::*;
}
#[doc(hidden)]
pub mod meshes_collision {
    pub use r_engine_engine::members::meshes_collision::in_anim;
    pub use r_engine_engine::meshes_collision::in_engine;
    pub use r_engine_kinds::meshes_collision::*;
    pub use r_engine_engine::spatial::meshes_collision::in_physics;
    pub use r_engine_engine::spatial::meshes_collision::query;
    pub mod ray {
        pub use r_engine_engine::spatial::meshes_collision::ray::*;
    }
    pub mod saved {
        pub use r_engine_engine::spatial::meshes_collision::saved::*;
    }
    pub use r_engine_engine::meshes_collision::in_engine::Meshes;
    pub use r_engine_engine::meshes_collision::in_engine::mass;
    pub use r_engine_engine::meshes_collision::in_engine::receive;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::apply;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::binding;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::colliders;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::fidelity_name;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::geometry;
    pub use r_engine_engine::spatial::meshes_collision::in_physics::ray_geometry;
}
pub use r_engine_project::lune_json;
pub use r_engine_vm::microprofile;
pub mod mount {
    pub use crate::startup::mount::*;
}
pub mod output {
    pub use r_engine_vm::output::*;
    #[doc(hidden)] pub use r_engine_engine::output::in_engine;
    pub use r_engine_engine::output::in_engine::Output;
}
pub mod path2d {
    pub use r_engine_gui::path2d::*;
}
pub mod player_scripts {
    pub use crate::behaviors::player_scripts::*;
}
pub use r_engine_vm::profile;
pub mod profiler {
    pub use r_engine_engine::profiler::*;
    pub mod attribution {
        pub use r_engine_vm::profiler::attribution::*;
        #[doc(hidden)] pub use r_engine_engine::profiler::attribution::in_engine;
    }
    #[doc(hidden)] pub use r_engine_profiler::profiler::json_writer;
    pub use r_engine_top::profiler::diff;
    #[doc(hidden)] pub use r_engine_top::profiler::in_top;
    pub mod memory {
        pub use r_engine_vm::profiler::memory::*;
        #[doc(hidden)] pub use r_engine_engine::profiler::memory::in_engine;
        pub use r_engine_engine::profiler::memory::in_engine::resolver;
    }
    pub mod report {
        pub use r_engine_top::profiler::report::*;
    }
    pub use r_engine_top::profiler::in_top::Session;
    pub use r_engine_top::profiler::whatif;
}
pub mod project {
    #[doc(hidden)] pub use r_engine_services::project::in_engine;
    #[doc(hidden)] pub use r_engine_kinds::project::in_kinds;
    pub use r_engine_project::project::*;
    pub use r_engine_kinds::project::received;
    pub use r_engine_engine::project::dom_enum_value;
    #[doc(hidden)] pub use r_engine_services::project::in_services;
    #[cfg(feature = "bundles")]
    pub mod model_assets {
        pub use r_engine_project::project::model_assets::*;
        #[doc(hidden)]
        pub mod conversion_digest {
            pub use r_engine_engine::project::model_assets::conversion_digest::*;
        }
        #[doc(hidden)] pub use r_engine_engine::members::project::model_assets::in_anim;
        pub use r_engine_engine::members::project::model_assets::in_anim::fetching_asset;
        pub use r_engine_engine::members::project::model_assets::in_anim::load_asset;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine;
        pub use r_engine_engine::project::model_assets::in_engine::BundleStore;
        pub use r_engine_engine::project::model_assets::in_engine::Decoding;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::LoadedPlan;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::LoadedPlans;
        pub use r_engine_engine::project::model_assets::in_engine::ModelAssets;
        pub use r_engine_engine::project::model_assets::in_engine::alias_source;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::conversion_digest;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::convert_file;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::converted_key;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::folder;
        pub use r_engine_engine::project::model_assets::in_engine::forget_stale_bundles;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::keep;
        pub use r_engine_engine::project::model_assets::in_engine::keep_bundles;
        pub use r_engine_engine::project::model_assets::in_engine::keep_bundles_in;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::kept_plan;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::loaded_key;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::loaded_plan;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::place_all;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::never_unwinding;
        pub use r_engine_engine::project::model_assets::in_engine::prepare_ahead;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::read_plan;
        pub use r_engine_engine::project::model_assets::in_engine::remember;
        pub use r_engine_engine::project::model_assets::in_engine::share_aliases;
        pub use r_engine_engine::project::model_assets::in_engine::stop;
        #[doc(hidden)] pub use r_engine_engine::project::model_assets::in_engine::tags_for;
        pub use r_engine_engine::project::model_assets::in_engine::take_aliases;
        pub use r_engine_engine::project::model_assets::in_engine::warm;
        #[doc(hidden)] pub use r_engine_engine::dispatch::project::model_assets::in_services;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::before_child;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::before_leaving;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::before_parent;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::import_tagged;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::materialize;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::mount;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::requested;
        pub use r_engine_engine::dispatch::project::model_assets::in_services::reveal;
    }
    pub mod plan {
        pub use r_engine_engine::project::plan::*;
        #[doc(hidden)]
        pub mod codec {
            pub use r_engine_engine::project::plan::codec::in_engine;
            pub use r_engine_project::project::plan::codec::*;
        }
    }
    pub use r_engine_services::project::in_engine::ProjectState;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::SnapshotPlan;
    pub use r_engine_services::project::in_engine::apply_studio_names;
    pub use r_engine_services::project::in_engine::begin_root_listings;
    pub use r_engine_services::project::in_engine::bundle_waits;
    pub use r_engine_services::project::in_engine::convert_model;
    pub use r_engine_services::project::in_engine::end_root_listings;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::find_child;
    pub use r_engine_services::project::in_engine::find_module_by_path;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::instantiate_snapshot;
    pub use r_engine_services::project::in_engine::load_model;
    pub use r_engine_services::project::in_engine::load_snapshot;
    pub use r_engine_services::project::in_engine::materialize;
    pub use r_engine_services::project::in_engine::mount_children;
    pub use r_engine_services::project::in_engine::mount_stand_in_packages;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::mounted_plan;
    pub use r_engine_services::project::in_engine::placeholder_used;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::rename;
    pub use r_engine_services::project::in_engine::repo_path;
    pub use r_engine_services::project::in_engine::resolve_rojo_refs;
    pub use r_engine_services::project::in_engine::share_studio;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::snapshot_plan_path;
    #[doc(hidden)] pub use r_engine_services::project::in_engine::snapshot_service;
    pub use r_engine_services::project::in_engine::studio_share;
    pub use r_engine_services::project::in_engine::take_studio;
    pub use r_engine_services::project::in_engine::use_studio_hierarchy;
    pub use r_engine_engine::project::plan::LazyImport;
    pub use r_engine_engine::project::plan::ModelPlan;
    pub use r_engine_engine::project::plan::PlanProps;
    pub use r_engine_engine::project::plan::PlanPropsIter;
    pub use r_engine_engine::project::plan::before_method;
    pub use r_engine_engine::project::plan::convert_instances;
    pub use r_engine_engine::project::plan::find_unmade;
    pub use r_engine_engine::project::plan::materialize_lazy;
    pub use r_engine_engine::project::plan::materialize_lazy_subtree;
    pub use r_engine_engine::project::plan::materialize_region;
    #[doc(hidden)] pub use r_engine_kinds::project::in_kinds::SPARE_ROOT_LISTINGS;
    pub use r_engine_services::project::in_services::Prescan;
    pub use r_engine_services::project::in_services::load_place;
    pub use r_engine_services::project::in_services::materialize_deep;
    pub use r_engine_services::project::in_services::mount_at;
    #[doc(hidden)] pub use r_engine_services::project::in_services::mount_at_with_node;
    pub use r_engine_services::project::in_services::mount_layout_root;
    pub use r_engine_services::project::in_services::mount_place_content;
    pub use r_engine_services::project::in_services::mount_subtree;
}
pub mod record {
    pub use r_engine_record::record::*;
    #[doc(hidden)] pub use crate::session::record::batch_profile;
    #[cfg(feature = "cli")]
    pub use crate::session::record::batch_stream;
    pub mod prepare;
    pub mod run {
        pub use r_engine_run_api::{FrameSchedule, RecordArgs};
        pub use crate::session::record::run::{
            CliOptions, Done, EXIT_RUN_ERROR, JobStart, RUN_STACK, Ran, SessionCalls, batch_cli_with, batch_job,
            begin_server, begin_session, default_profile_dir, guard_process, harness_layout, in_kinds, on_run_stack, parse, players_context,
            project_module_lists, release, server_entry_kept, warm,
        };
        pub(crate) use crate::session::record::run::{
            Begun, History, Late, advance_to_frame_checkpoint, begin_run, finish_run, finished, run_done, start, wall_cap_from,
        };
        #[doc(hidden)] pub mod in_top;
        pub use in_top::{batch_cli, cli, cli_in_process, execute, execute_with, record, run, run_only, timing_checked};
        pub(crate) use in_top::{install_recorder, record_done};
    }
}
pub mod reflection {
    pub use r_engine_vm::reflection::*;
    #[doc(hidden)] pub use r_engine_engine::reflection::in_engine;
}
pub use r_engine_project::rojo;
pub mod scheduler {
    #[doc(hidden)] pub use r_engine_engine::members::scheduler::in_anim;
    pub use r_engine_engine::scheduler::*;
    #[doc(hidden)] pub use r_engine_gui::scheduler::in_gui;
    #[doc(hidden)] pub use r_engine_gui::scheduler::in_gui::frame_idle;
    #[doc(hidden)] pub use r_engine_engine::spatial::scheduler::in_physics;
    #[doc(hidden)] pub use r_engine_engine::runtime::scheduler::in_script;
    pub use r_engine_engine::runtime::scheduler::in_script::use_recorded_clock;
    #[doc(hidden)]
    pub mod in_services {
        pub use r_engine_engine::dispatch::scheduler::in_services::*;
        pub use r_engine_gui::scheduler::frame::*;
        #[doc(hidden)]
        pub use super::in_sync::heartbeat_handlers;
    }
    pub use r_engine_gui::scheduler::frame::deliver_log;
    pub use r_engine_engine::dispatch::scheduler::in_services::flush_deferred;
    pub use r_engine_engine::dispatch::scheduler::in_services::flush_deferred_once;
    pub use r_engine_gui::scheduler::frame::skip_idle;
    #[doc(hidden)] pub use crate::session::scheduler::in_sync;
    pub use crate::session::scheduler::in_sync::run_until;
    pub use crate::session::scheduler::in_sync::step;
    pub use crate::session::scheduler::in_sync::step_display;
    pub use crate::session::scheduler::in_sync::step_display_duration;
    pub use crate::session::scheduler::in_sync::step_one;
}
pub mod scripts {
    pub use r_engine_engine::scripts::*;
    #[doc(hidden)] pub use r_engine_engine::dispatch::scripts::in_services;
    pub use r_engine_engine::dispatch::scripts::in_services::run_start;
    pub use r_engine_engine::dispatch::scripts::in_services::start_now;
}
#[cfg(feature = "cli")] pub mod serve;
pub mod services {
    pub use crate::behaviors::services::*;
    pub mod audio {
        pub use r_engine_engine::audio::services::audio::*;
    }
    pub mod context_actions {
        pub use crate::input::services::context_actions::*;
    }
    #[doc(hidden)] pub use crate::input::services::in_guiserv;
    pub use r_engine_guiserv::services::input_actions;
    #[doc(hidden)] pub use crate::startup::services::in_motion;
    pub mod localization {
        pub use r_engine_guiserv::services::localization::*;
    }
    pub mod physics {
        pub use r_engine_physics::services::physics::*;
    }
    #[doc(hidden)]
    pub mod players {
        pub use crate::rigs::services::players::in_lualib;
        pub use crate::rigs::services::players::in_lualib::join;
        pub use crate::startup::services::players::in_motion;
        pub use r_engine_engine::dispatch::services::players::*;
        pub use crate::session::services::players::in_sync;
    }
    #[doc(hidden)] pub use crate::input::services::text_focus;
    #[doc(hidden)]
    pub mod tools {
        pub use crate::input::services::tools::in_guiserv;
        pub use r_engine_engine::dispatch::services::tools::*;
    }
    pub mod tween {
        pub use r_engine_guiserv::services::tween::*;
        #[doc(hidden)] pub use crate::startup::services::tween::in_motion;
        pub use crate::startup::services::tween::in_motion::install;
    }
    pub use crate::input::services::in_guiserv::install_gui_behaviors;
    pub use crate::startup::services::in_motion::install;
}
pub mod signal {
    pub use r_engine_engine::signal::*;
}
pub use r_engine_engine::playback::sound_length;
pub use r_engine_engine::sound_wave;
pub use r_engine_services::video_info;
pub mod styles {
    pub use r_engine_gui::styles::*;
    #[doc(hidden)] pub use crate::behaviors::styles::in_services;
    #[doc(hidden)]
    pub mod lists {
        pub use r_engine_engine::gui_state::styles::lists::*;
        pub use crate::behaviors::styles::lists::in_services;
    }
    #[doc(hidden)]
    pub mod query {
        pub use r_engine_engine::styles::query::*;
        pub use r_engine_gui::styles::query::in_gui;
    }
    #[doc(hidden)]
    pub mod transition {
        pub use r_engine_engine::styles::transition::*;
        pub use r_engine_gui::styles::transition::in_gui;
    }
}
#[doc(hidden)] pub use r_engine_vm::sort;
pub mod text_measure {
    pub use r_engine_kinds::text_measure::*;
    #[doc(hidden)]
    pub mod cloud {
        pub use r_engine_gui::text_measure::cloud::in_gui;
        pub use r_engine_gui::text_measure::cloud::in_gui::family_faces;
        pub use r_engine_kinds::text_measure::cloud::*;
    }
    #[doc(hidden)] pub use r_engine_gui::text_measure::in_gui;
    pub use r_engine_gui::text_measure::in_gui::face;
    pub use r_engine_gui::text_measure::in_gui::install;
    pub use r_engine_gui::text_measure::in_gui::laid_out_loading;
    pub use r_engine_gui::text_measure::in_gui::measure;
    pub use r_engine_gui::text_measure::in_gui::prepare_cloud;
    pub use r_engine_gui::text_measure::in_gui::prepare_cloud_numeric;
    #[doc(hidden)] pub use r_engine_gui::text_measure::rich;
}
#[doc(hidden)] pub use r_engine_vm::testing;
pub use r_engine_vm::timing;
pub mod trace {
    pub use r_engine_engine::trace::*;
}
pub use r_engine_vm::value;
pub use r_engine_vm::packed;
#[cfg(all(windows, target_pointer_width = "64"))]
#[doc(hidden)]
pub use r_engine_vm::script_pages;
pub use r_engine_vm::vm_assert;
pub mod watchdog {
    pub use r_engine_vm::watchdog::*;
    #[doc(hidden)] pub use r_engine_engine::watchdog::in_engine;
    pub use r_engine_engine::watchdog::in_engine::ScriptTimeout;
    pub use r_engine_engine::watchdog::in_engine::enter;
    pub use r_engine_engine::watchdog::in_engine::point;
}
pub mod world {
    pub use r_engine_world::world::*;
    pub mod broadphase {
        pub use r_engine_engine::spatial::world::broadphase::*;
    }
    pub mod camera {
        #[doc(hidden)] pub use r_engine_world::views::world::camera::in_anim;
        #[doc(hidden)] pub use crate::behaviors::world::camera::in_services;
        pub use crate::behaviors::world::camera::in_services::install;
        pub use r_engine_engine::scene::world::camera::*;
    }
    #[doc(hidden)]
    pub mod camera_moves {
        pub use r_engine_world::views::world::camera_moves::in_anim;
        pub use r_engine_world::world::camera_moves::*;
    }
    #[doc(hidden)]
    pub mod character_mood {
        pub use crate::behaviors::world::character_mood::*;
    }
    #[doc(hidden)]
    pub mod character_sounds {
        pub use r_engine_engine::dispatch::world::character_sounds::in_services;
        pub use r_engine_engine::playback::world::character_sounds::*;
    }
    #[doc(hidden)]
    pub mod convex {
        pub use r_engine_kinds::world::convex::in_kinds;
        pub use r_engine_kinds::world::convex::in_kinds::sweep_sphere_triangle;
        pub use r_engine_solver::world::convex::*;
    }
    #[doc(hidden)]
    pub mod csg {
        pub use crate::behaviors::world::csg::in_services as in_anim;
        pub use r_engine_world::geometry::world::csg::*;
    }
    #[doc(hidden)]
    pub mod default_listener {
        pub use crate::behaviors::world::default_listener::*;
    }
    pub mod gravity {
        pub use r_engine_motion::world::gravity::*;
    }
    pub mod humanoid {
        pub use r_engine_motion::world::humanoid::*;
    }
    #[doc(hidden)] pub use r_engine_engine::members::world::in_anim;
    #[doc(hidden)] pub use crate::startup::world::in_motion;
    pub mod interact {
        #[doc(hidden)] pub use crate::behaviors::world::interact::in_services;
        pub use crate::behaviors::world::interact::in_services::key;
        pub use r_engine_world::geometry::world::interact::*;
    }
    pub mod joints {
        pub use r_engine_engine::spatial::world::joints::*;
        pub use r_engine_physics::world::joints::step::{step_motors, step_transforms};
        #[doc(hidden)] pub use crate::behaviors::world::joints::in_services;
        pub use r_engine_physics::world::joints::check_index;
        #[doc(hidden)]
        pub mod in_world {
            pub use r_engine_engine::scene::world::joints::in_world::*;
            pub use r_engine_physics::world::joints::install;
        }
        #[doc(hidden)]
        pub mod listed {
            pub use r_engine_engine::world::joints::listed::*;
            pub use r_engine_engine::spatial::world::joints::listed::in_physics;
        }
        pub use crate::behaviors::world::joints::in_services::join_to_outsiders;
        pub use crate::behaviors::world::joints::in_services::make_joints;
        pub use crate::behaviors::world::joints::in_services::make_model_joints;
        pub use crate::behaviors::world::joints::in_services::unjoin_from_outsiders;
        pub use r_engine_physics::world::joints::install;
        pub use r_engine_engine::scene::world::joints::in_world::move_alone;
        pub use r_engine_engine::scene::world::joints::in_world::property_changed;
        pub use r_engine_engine::scene::world::joints::in_world::reparented;
    }
    #[doc(hidden)]
    pub mod model_bounds {
        pub use crate::behaviors::world::model_bounds::in_services;
        pub use r_engine_engine::scene::world::model_bounds::*;
    }
    pub mod mouse {
        #[doc(hidden)] pub use r_engine_world::views::world::mouse::in_anim;
        pub use r_engine_world::views::world::mouse::in_anim::install;
        pub use r_engine_engine::scene::world::mouse::*;
    }
    #[doc(hidden)]
    pub mod navigation {
        pub use r_engine_world::geometry::world::navigation::*;
    }
    #[doc(hidden)]
    pub mod ownership {
        pub use r_engine_motion::world::ownership::*;
    }
    #[doc(hidden)]
    pub mod part_sensor {
        pub use r_engine_motion::world::part_sensor::in_anim;
        pub use r_engine_motion::world::part_sensor::*;
    }
    #[doc(hidden)]
    pub mod parts {
        pub use r_engine_world::views::world::parts::in_anim;
        pub use crate::startup::world::parts::in_motion;
        pub use crate::startup::world::parts::in_motion::install;
        pub use r_engine_engine::dispatch::world::parts::in_services;
        pub use r_engine_engine::scene::world::parts::*;
    }
    pub mod physics {
        pub use r_engine_engine::world::physics::*;
        #[doc(hidden)]
        pub mod body {
            pub use r_engine_engine::world::physics::body::in_engine;
            pub use r_engine_engine::world::physics::body::in_engine::BodiesInEngine;
            pub use r_engine_engine::world::physics::body::in_engine::MeshFloorInEngine;
            pub use r_engine_solver::world::physics::body::*;
        }
        #[doc(hidden)]
        pub mod constraints {
            pub use r_engine_motion::bindings::world::physics::constraints::*;
            pub mod animation {
                pub use r_engine_engine::world::physics::constraints::animation::*;
            }
            pub mod articulated {
                pub use r_engine_engine::world::physics::constraints::articulated::*;
                pub use r_engine_engine::scene::world::physics::constraints::articulated::in_world;
            }
            pub mod cylindrical {
                pub use r_engine_engine::world::physics::constraints::cylindrical::*;
            }
            pub mod distance {
                pub use r_engine_engine::world::physics::constraints::distance::*;
                pub use r_engine_engine::scene::world::physics::constraints::distance::in_world;
            }
            pub mod drive {
                pub use r_engine_engine::world::physics::constraints::drive::*;
            }
            pub mod geometry {
                pub use r_engine_engine::world::physics::constraints::geometry::*;
            }
            pub mod inputs {
                pub use r_engine_engine::world::physics::constraints::inputs::*;
            }
            pub mod torsion {
                pub use r_engine_engine::world::physics::constraints::torsion::*;
            }
        }
        #[doc(hidden)]
        pub mod controllers {
            pub use r_engine_motion::world::physics::controllers::*;
        }
        #[doc(hidden)]
        pub mod endpoint {
            pub use r_engine_engine::world::physics::endpoint::in_engine;
            pub use r_engine_solver::world::physics::endpoint::*;
        }
        #[doc(hidden)]
        pub mod events {
            pub use r_engine_motion::world::physics::events::*;
        }
        #[doc(hidden)]
        pub mod fallen {
            pub use r_engine_engine::world::physics::fallen::*;
            pub use r_engine_motion::world::physics::fallen::in_motion;
            pub use r_engine_motion::world::physics::fallen::in_motion::below_height;
        }
        #[doc(hidden)]
        pub mod humanoid {
            pub use r_engine_motion::world::physics::humanoid::*;
            pub mod activity {
                pub use r_engine_engine::world::physics::humanoid::activity::*;
            }
            pub mod climb {
                pub use r_engine_motion::movement::world::physics::humanoid::climb::*;
            }
            pub mod floor {
                pub use r_engine_motion::movement::world::physics::humanoid::floor::*;
            }
            pub mod motion {
                pub use r_engine_kinds::world::physics::humanoid::motion::*;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::AIR_ACCELERATION;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::clearance;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::drive_speed;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::launch_falls_short;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::launch_speed;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::pushed_change;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::touchdown_speed;
                pub use r_engine_motion::world::physics::humanoid::motion::in_motion::walk_velocity;
                pub use r_engine_motion::movement::world::physics::humanoid::motion::in_services;
            }
            pub mod steady {
                pub use r_engine_kinds::world::physics::humanoid::steady::*;
                pub use r_engine_motion::world::physics::humanoid::steady::in_motion;
                pub use r_engine_motion::movement::world::physics::humanoid::steady::in_services;
            }
            pub mod translation {
                pub use r_engine_engine::world::physics::humanoid::translation::*;
                pub use r_engine_motion::world::physics::humanoid::translation::in_motion;
                pub use r_engine_motion::movement::world::physics::humanoid::translation::in_services;
                pub use r_engine_motion::movement::world::physics::humanoid::translation::in_services::GroupsInServices;
            }
        }
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion;
        #[doc(hidden)] pub use r_engine_engine::spatial::world::physics::in_physics;
        #[doc(hidden)] pub use r_engine_motion::movement::world::physics::in_services;
        #[doc(hidden)]
        pub mod movers {
            pub use r_engine_engine::world::physics::movers::*;
            pub mod axes {
                pub use r_engine_engine::world::physics::movers::axes::in_engine;
                pub use r_engine_kinds::world::physics::movers::axes::*;
            }
            pub use r_engine_motion::world::physics::movers::in_motion;
            pub mod properties {
                pub use r_engine_engine::world::physics::movers::properties::in_engine;
                pub use r_engine_kinds::world::physics::movers::properties::*;
            }
            pub mod registry {
                pub use r_engine_engine::world::physics::movers::registry::*;
                pub use r_engine_motion::world::physics::movers::registry::in_motion;
            }
        }
        pub mod rows {
            #[doc(hidden)] pub use r_engine_engine::world::physics::rows::in_engine;
            pub use r_engine_engine::world::physics::rows::in_engine::Source;
            #[doc(hidden)] pub use r_engine_engine::world::physics::rows::in_engine::Sources;
            pub use r_engine_engine::world::physics::rows::in_engine::Step;
            pub use r_engine_engine::world::physics::rows::in_engine::register;
            pub use r_engine_engine::world::physics::rows::in_engine::release_endpoint;
            pub use r_engine_engine::world::physics::rows::in_engine::retain_endpoint;
            pub use r_engine_engine::world::physics::rows::in_engine::retained_parts_at_root;
            pub use r_engine_engine::world::physics::rows::in_engine::wake;
            pub use r_engine_solver::world::physics::rows::*;
        }
        #[doc(hidden)]
        pub mod skateboard {
            pub use r_engine_engine::world::physics::skateboard::in_engine;
            pub use r_engine_engine::world::physics::skateboard::in_engine::BoardInEngine;
            pub use r_engine_kinds::world::physics::skateboard::in_kinds;
            pub use r_engine_kinds::world::physics::skateboard::in_kinds::Names;
            pub use r_engine_solver::world::physics::skateboard::*;
        }
        #[doc(hidden)]
        pub mod summaries {
            pub use r_engine_motion::world::physics::summaries::*;
        }
        #[doc(hidden)]
        pub mod terrain {
            pub use r_engine_engine::world::physics::terrain::*;
            pub use r_engine_motion::world::physics::terrain::in_motion;
            pub use r_engine_motion::world::physics::terrain::in_motion::GRASS;
            pub use r_engine_motion::world::physics::terrain::in_motion::GroundInMotion;
            pub use r_engine_motion::world::physics::terrain::in_motion::REACH;
            pub use r_engine_motion::world::physics::terrain::in_motion::RangesInMotion;
            pub use r_engine_motion::world::physics::terrain::in_motion::UNIT;
            pub use r_engine_motion::world::physics::terrain::in_motion::UNITS;
            pub use r_engine_motion::world::physics::terrain::in_motion::rectangles;
            pub use r_engine_motion::world::physics::terrain::in_motion::unit;
            pub use r_engine_engine::scene::world::physics::terrain::in_world;
            pub use r_engine_engine::scene::world::physics::terrain::in_world::GroundInWorld;
        }
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion::angular_stride;
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion::birth_ticks;
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion::on_mobile_support;
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion::set_test_clock;
        #[doc(hidden)] pub use r_engine_motion::world::physics::in_motion::step;
    }
    pub mod query {
        pub use r_engine_engine::spatial::world::query::*;
    }
    #[doc(hidden)] pub use r_engine_world::geometry::world::region;
    pub mod sound {
        #[doc(hidden)] pub use r_engine_engine::playback::world::sound::playback as in_anim;
        #[doc(hidden)] pub use r_engine_sound::world::sound::in_guiserv;
        #[doc(hidden)] pub use crate::behaviors::world::sound::in_services;
        pub use r_engine_engine::playback::world::sound::*;
    }
    pub mod terrain {
        #[doc(hidden)] pub use crate::behaviors::world::terrain::in_services as in_anim;
        pub use crate::behaviors::world::terrain::in_services::install;
        pub use r_engine_kinds::world::terrain::*;
        #[doc(hidden)] pub use r_engine_engine::spatial::world::terrain::in_physics;
        #[doc(hidden)] pub use r_engine_engine::spatial::world::terrain::in_physics::MATERIALS;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::GRASS;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::MOST_READ;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::VoxelsInSound;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::channel_occupancy;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::channel_steps;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::checked_region;
        pub use r_engine_engine::playback::world::terrain::in_sound::crater;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::fill_guard;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::version;
        #[doc(hidden)] pub use r_engine_engine::playback::world::terrain::in_sound::written_steps;
    }
    #[doc(hidden)]
    pub mod terrain_cells {
        pub use r_engine_world::views::world::terrain_cells::in_anim;
        pub use r_engine_world::views::world::terrain_cells::in_anim::install;
        pub use r_engine_world::world::terrain_cells::*;
    }
    #[doc(hidden)]
    pub mod terrain_colors {
        pub use r_engine_world::views::world::terrain_colors::in_anim;
        pub use r_engine_world::views::world::terrain_colors::in_anim::install;
        pub use r_engine_world::world::terrain_colors::*;
    }
    #[doc(hidden)]
    pub mod terrain_saved {
        pub use r_engine_world::geometry::world::terrain_saved::in_sound;
        pub use r_engine_engine::scene::world::terrain_saved::*;
    }
    #[doc(hidden)]
    pub mod terrain_surface {
        pub use r_engine_engine::spatial::world::terrain_surface::*;
        pub use r_engine_engine::scene::world::terrain_surface::in_world;
        pub use r_engine_engine::scene::world::terrain_surface::in_world::centre;
        pub use r_engine_engine::scene::world::terrain_surface::in_world::faces;
    }
    pub mod wireframe {
        pub use r_engine_kinds::world::wireframe::*;
        #[doc(hidden)] pub use r_engine_engine::scene::world::wireframe::in_world;
        pub use r_engine_engine::scene::world::wireframe::in_world::encoded;
    }
    pub use crate::startup::world::in_motion::install;
}

pub use dom::Dom;
pub use dom::InstanceId;
pub use emulator::Emulator;
pub use lune_roblox;
pub use r_engine_vm::luau;
pub use r_engine_engine::tags;
pub use reflection::ClassId;
pub use reflection::K;
pub use reflection::KClass;
pub use reflection::NameId;
pub use reflection::Reflection;
pub use value::Str;
pub use value::Value;

#[doc(hidden)] pub use in_anim::EngineInAnim;
pub use in_base::BEFORE_EXIT;
pub use in_base::ClockTapeStart;
#[doc(hidden)] pub use in_base::EMPTY_PROPERTY_NAME;
pub use in_base::Extension;
pub use in_base::LOG_HISTORY_CAP;
pub use in_base::LogEntry;
pub use in_base::LogLine;
#[doc(hidden)] pub use in_base::MotionHooks;
pub use in_base::Options;
pub use in_base::RunContext;
pub use in_base::ScriptError;
pub use in_base::ScriptResult;
pub use in_base::UnemulatedMode;
#[doc(hidden)] pub use in_base::Watch;
pub use in_base::World;
#[doc(hidden)] pub use in_base::absolute_state_dir;
pub use in_base::checkout_of;
#[doc(hidden)] pub use in_base::clean_path;
pub use in_base::default_repo;
pub use in_base::init_binary;
pub use in_base::init_binary_exe;
pub use in_base::is_standalone;
#[doc(hidden)] pub use in_base::r_engine_checkout_of;
#[doc(hidden)] pub use in_base::resolve_standalone_state;
#[doc(hidden)] pub use in_base::service_source_from;
pub use in_base::set_default_repo;
pub use in_base::shared_state_path;
#[doc(hidden)] pub use in_base::source_candidates;
#[doc(hidden)] pub use in_base::standalone_state_dir;
pub use in_base::state_dir;
#[doc(hidden)] pub use in_base::strip_verbatim;
#[doc(hidden)] pub use in_base::unresolved_exe_from;
pub use in_engine::Engine;
pub use in_engine::Hooks;
pub use in_engine::Layer;
#[doc(hidden)] pub use in_engine::PropertyHook;
pub use in_engine::State;
#[doc(hidden)] pub use r_engine_engine::members::in_anim;
#[doc(hidden)] pub use r_engine_kinds::in_base;
use in_base::require_standalone_state;
#[cfg(feature = "cli")]
use in_base::{is_standalone_binary, service_source, try_state_dir};
#[doc(hidden)] pub use r_engine_engine::in_engine;

/// The engine's data, compiled in: Studio's ReflectionService dump (`data/reflection.json`,
/// tools/dump-reflection.luau writes it), what a game script's ReflectionService adds to it for a Security filter
/// (`data/reflection-security.json`, tools/reflection-security.mjs writes it) and the Enum.Font faces (`data/font-enums.json`,
/// tools/font-enums.mjs writes it from a Studio recording of Font.fromEnum).
pub use r_engine_vm::data;

#[doc(hidden)]
#[path = "lib_behaviors.rs"]
mod behaviors;

#[doc(hidden)]
#[path = "lib_input.rs"]
mod input;

#[doc(hidden)]
#[path = "lib_rigs.rs"]
mod rigs;

#[doc(hidden)]
#[path = "lib_startup.rs"]
mod startup;

#[doc(hidden)]
#[path = "lib_session.rs"]
mod session;
