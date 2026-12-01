//! The crate r-engine-services, a part of r-engine's library. Its modules are the files beside this one, and the modules of the
//! crates below it stand here under the same paths, so `crate::a::b` in a file means what it always meant. A new module inside
//! one of these goes into its parent's file, a new one beside them goes here and, for other crates, into theirs (lib.rs: the package's).

// Its tests are in crates of their own. `cargo test <name>` and `--all-targets` build a test program of every library here
// whatever its Cargo.toml says: this leaves it empty.
#![cfg(not(test))]

pub use r_engine_engine::{luau, tags};

pub(crate) use r_engine_engine::boundary;
pub mod cost {
    pub(crate) use r_engine_engine::dispatch::cost::in_services;
    pub(crate) use in_services::*;
}
pub(crate) use r_engine_engine::dom;
pub mod instance {
    pub(crate) use r_engine_engine::instance::*;
    pub(crate) use r_engine_engine::scene::instance::in_world::raw_set;
}
pub mod lua {
    pub(crate) use r_engine_engine::lua::*;
    pub mod arguments {
        pub(crate) use r_engine_engine::runtime::lua::arguments::in_script::cast_name;
    }
    pub mod bindable {
        pub(crate) use r_engine_engine::runtime::lua::bindable::*;

        pub(crate) use r_engine_engine::runtime::lua::bindable::in_script::key_name;
    }
    pub mod convert {
        pub(crate) use r_engine_engine::runtime::lua::convert::in_script::to_lua;
        pub(crate) use r_engine_engine::lua::convert::*;
    }
    pub mod instance {
        pub(crate) use r_engine_engine::dispatch::lua::instance::in_services;
        pub(crate) use crate::lua::instance::in_services::write_source;
        pub(crate) use r_engine_engine::playback::lua::instance::in_sound::set_property;
    }
    pub(crate) use r_engine_engine::runtime::lua::modules;
    pub(crate) use r_engine_engine::runtime::lua::types;
    pub(crate) use r_engine_engine::runtime::lua::users;
}
pub mod project {
    pub mod in_engine;
    use r_engine_engine::{in_engine::{Engine, State}, dom::{InstanceId, flags}, reflection::{ClassId, K, KClass, NameId, Reflection}, value::{Str, Value}};
    use r_engine_project::project::ignore_paths::IgnoreRule;
    use r_engine_engine::dispatch::instance as core;
    use in_engine::*;
    pub use r_engine_kinds::project::in_kinds;
    pub use r_engine_project::project::*;
    pub use r_engine_kinds::project::received;
    pub use r_engine_engine::project::dom_enum_value;
    #[doc(hidden)]
    pub mod in_services;
    #[cfg(feature = "bundles")]
    pub mod model_assets {
        pub use r_engine_project::project::model_assets::*;
        pub use r_engine_engine::project::model_assets::conversion_digest;
        pub use r_engine_engine::members::project::model_assets::in_anim;
        pub use r_engine_engine::project::model_assets::in_engine;
        #[doc(hidden)]
        pub use r_engine_engine::dispatch::project::model_assets::in_services;
        pub use crate::project::model_assets::in_services::before_child;
        pub use crate::project::model_assets::in_services::before_leaving;
        pub use crate::project::model_assets::in_services::before_parent;
        pub use crate::project::model_assets::in_services::import_tagged;
        pub use crate::project::model_assets::in_services::materialize;
        pub use crate::project::model_assets::in_services::mount;
        pub use crate::project::model_assets::in_services::requested;
        pub use crate::project::model_assets::in_services::reveal;
        pub use r_engine_engine::members::project::model_assets::in_anim::fetching_asset;
        pub use r_engine_engine::members::project::model_assets::in_anim::load_asset;
        pub use r_engine_engine::project::model_assets::in_engine::BundleStore;
        pub use r_engine_engine::project::model_assets::in_engine::Decoding;
        pub use r_engine_engine::project::model_assets::in_engine::LoadedPlan;
        pub use r_engine_engine::project::model_assets::in_engine::LoadedPlans;
        pub use r_engine_engine::project::model_assets::in_engine::ModelAssets;
        pub use r_engine_engine::project::model_assets::in_engine::alias_source;
        pub use r_engine_engine::project::model_assets::in_engine::convert_file;
        pub use r_engine_engine::project::model_assets::in_engine::converted_key;
        pub use r_engine_engine::project::model_assets::in_engine::folder;
        pub use r_engine_engine::project::model_assets::in_engine::forget_stale_bundles;
        pub use r_engine_engine::project::model_assets::in_engine::keep;
        pub use r_engine_engine::project::model_assets::in_engine::keep_bundles;
        pub use r_engine_engine::project::model_assets::in_engine::keep_bundles_in;
        pub use r_engine_engine::project::model_assets::in_engine::kept_plan;
        pub use r_engine_engine::project::model_assets::in_engine::loaded_key;
        pub use r_engine_engine::project::model_assets::in_engine::loaded_plan;
        pub use r_engine_engine::project::model_assets::in_engine::place_all;
        pub use r_engine_engine::project::model_assets::in_engine::prepare_ahead;
        pub use r_engine_engine::project::model_assets::in_engine::read_plan;
        pub use r_engine_engine::project::model_assets::in_engine::remember;
        pub use r_engine_engine::project::model_assets::in_engine::share_aliases;
        pub use r_engine_engine::project::model_assets::in_engine::stop;
        pub use r_engine_engine::project::model_assets::in_engine::tags_for;
        pub use r_engine_engine::project::model_assets::in_engine::take_aliases;
        pub use r_engine_engine::project::model_assets::in_engine::warm;
    }
    pub mod plan {
        pub use r_engine_engine::project::plan::*;
        pub mod codec {
            pub use r_engine_engine::project::plan::codec::in_engine;
            pub use r_engine_project::project::plan::codec::*;
        }
    }
    pub use crate::project::in_services::Prescan;
    pub use crate::project::in_services::load_place;
    pub use crate::project::in_services::materialize_deep;
    pub use crate::project::in_services::mount_at;
    pub use crate::project::in_services::mount_at_with_node;
    pub use crate::project::in_services::mount_layout_root;
    pub use crate::project::in_services::mount_place_content;
    pub use crate::project::in_services::mount_subtree;
    pub use in_engine::ProjectState;
    pub use in_engine::SnapshotPlan;
    pub use in_engine::apply_studio_names;
    pub use in_engine::begin_root_listings;
    pub use in_engine::bundle_waits;
    pub use in_engine::convert_model;
    pub use in_engine::end_root_listings;
    pub use in_engine::find_child;
    pub use in_engine::find_module_by_path;
    pub use in_engine::instantiate_snapshot;
    pub use in_engine::load_model;
    pub use in_engine::load_snapshot;
    pub use in_engine::materialize;
    pub use in_engine::mount_children;
    pub use in_engine::mount_stand_in_packages;
    pub use in_engine::placeholder_used;
    pub use in_engine::rename;
    pub use in_engine::repo_path;
    pub use in_engine::resolve_rojo_refs;
    pub use in_engine::share_studio;
    pub use in_engine::snapshot_plan_path;
    pub use in_engine::snapshot_service;
    pub use in_engine::studio_share;
    pub use in_engine::take_studio;
    pub use in_engine::use_studio_hierarchy;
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
    pub use r_engine_kinds::project::in_kinds::SPARE_ROOT_LISTINGS;
}
pub(crate) use r_engine_engine::reflection;
pub(crate) use r_engine_engine::scheduler;
pub mod services {
    use r_engine_engine::lua::values;
    use r_engine_engine::scene::instance::in_world::set_property;
    pub use r_engine_engine::dispatch::services::*;
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::accessories;
    pub mod audio {
        #[doc(hidden)]
        pub use r_engine_engine::services::audio::in_engine;
        #[doc(hidden)]
        pub use r_engine_kinds::services::audio::in_kinds;
        #[doc(hidden)]
        pub use r_engine_engine::dispatch::services::audio::in_services;
    }
    #[doc(hidden)]
    pub use r_engine_engine::scene::services::body_colors;
    pub use r_engine_engine::dispatch::services::clock;
    mod install;
    pub use install::*;
    pub mod encoding;
    #[doc(hidden)]
    pub mod lighting_changed;
    pub mod json;
    pub mod localization {
        #[doc(hidden)]
        pub use r_engine_engine::services::localization::in_engine;
        #[doc(hidden)]
        pub use r_engine_kinds::services::localization::in_kinds;
    }
    pub mod context_actions {
        #[doc(hidden)]
        pub use r_engine_engine::members::services::context_actions::in_anim;
        #[doc(hidden)]
        pub use r_engine_engine::services::context_actions::in_engine;
        #[doc(hidden)]
        pub use r_engine_kinds::services::context_actions::in_kinds;
        #[doc(hidden)]
        pub use r_engine_engine::dispatch::services::context_actions::in_services;
    }
    #[doc(hidden)]
    pub mod documented;
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::spawn_teams;
    pub mod physics {
        #[doc(hidden)]
        pub use r_engine_engine::services::physics::in_engine;
        #[doc(hidden)]
        pub use r_engine_kinds::services::physics::in_kinds;
        #[doc(hidden)]
        pub use r_engine_engine::spatial::services::physics::in_physics;
        #[doc(hidden)]
        pub use r_engine_engine::dispatch::services::physics::in_services;
        #[doc(hidden)]
        pub use r_engine_engine::scene::services::physics::in_world;
    }
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::players;
    pub use r_engine_engine::dispatch::services::query;
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::collections;
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::reflection_data;
    pub mod reflection_service;
    #[doc(hidden)]
    pub mod script_editor;
    pub use r_engine_engine::dispatch::services::settings;
    pub use r_engine_engine::dispatch::services::starting;
    pub use r_engine_engine::dispatch::services::studio_view;
    pub use r_engine_engine::dispatch::services::teams;
    #[doc(hidden)]
    pub use r_engine_engine::dispatch::services::tools;
    #[doc(hidden)]
    pub mod text_filter;
    pub mod tween {
        #[doc(hidden)]
        pub use r_engine_engine::members::services::tween::in_anim;
        #[doc(hidden)]
        pub use r_engine_kinds::services::tween::in_kinds;
    }
    pub mod video_frame;
}
pub(crate) use r_engine_engine::value;
pub mod video_info;
pub(crate) use r_engine_engine::watchdog;
pub mod world {
    pub mod camera {
        pub(crate) use r_engine_engine::runtime::world::camera::in_script::cast_name;
    }
}
pub(crate) use r_engine_engine::dom::in_base::InstanceId;
pub(crate) use r_engine_engine::in_base::RunContext;
pub(crate) use r_engine_engine::in_base::ScriptError;
pub(crate) use r_engine_engine::reflection::ClassId;
pub(crate) use r_engine_engine::reflection::K;
pub(crate) use r_engine_engine::reflection::NameId;
pub(crate) use r_engine_engine::in_engine::Engine;
pub(crate) use r_engine_engine::in_engine::State;

pub mod mount {
    pub use r_engine_engine::mount::in_engine;
    use in_engine::{DomTemplate, Mounting};
    use r_engine_engine::{in_engine::Engine, dispatch::services};
    use r_engine_project::mount::in_project::{Project, ProjectSpec};
    use crate::project;
    pub mod in_services;
}
