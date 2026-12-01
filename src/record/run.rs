//! `r-engine record` / `r-engine run`: runs a harness script against the mounted project frame by frame;
//! `record` also records the 3D world (record/mod.rs) into an output directory:
//!
//!   r-engine record --harness <file.luau> --out <dir> [--seconds 3] [--fps 60]
//!       [--context <json|file>] [--assets-at <Service.Path>] [--assets <prefix>,...]
//!       [--animations <dir>[;<dir>...]] (pre-fetched KeyframeSequences, `<id>.rbxm`, `.rbxmx` or `.rbx`)
//!       [--timing-check] (record again with the in-frame clock moved: does the recording hinge on sub-frame timing?)
//!       [the engine options (launch.rs): --roots / --place (default game) / --project / --mode
//!        (default play) / --mount / --snapshot-dir / --player / --offline / --verbose ...]
//!   r-engine run --harness <file.luau> [the same options but --out]
//!
//! The harness is a ModuleScript (mounted as `ReplicatedStorage.RInterfaceFixtures.<name>`) returning
//! `function(Context)`, or a table with `Run = function(Context)`. It builds what the run needs
//! (requiring the game's modules through services, making the instances a server would replicate,
//! connecting RunService) and may yield. `Context` holds `Seconds`, `Fps`, the `--context` object's
//! fields, `StandIn(Module, Source)`, which gives a ModuleScript another source before anything
//! requires it (a stand-in for a module the run cannot have), `Mount(Path, File)`, which mounts a
//! model file or directory as `--mount Path=File` does, and `Checkpoint()`, which marks where the
//! run's setup ends: a service prepares the next run with the same arguments up to it
//! (record/prepare.rs); to the run itself it does nothing.
//!
//! A harness may also split its setup: `{ Prepare = function(Context), Run = function(Context) }`.
//! Prepare gets a Context without the command's `--context` fields, Seconds and Fps (StandIn, Mount
//! and Checkpoint only): what it does is the same for every run of the harness and project. Its end
//! is the checkpoint; then the same Context gets those fields and Run goes on with it. A service
//! prepares such a run up to there for every job of the harness whose other arguments are the same.
//!
//! Frame 0 is sampled once the harness has started; then the virtual clock runs `--fps` frames a
//! second (a Heartbeat and a render step each, in play mode one Heartbeat per frame) for
//! `--seconds`, and the world is sampled after each. `record` writes `scene.rbxm`, `playback.json`,
//! `events.json`, `camera.json` and `summary.json` (also printed) with a `<host>: record ...` line
//! on stderr; `run` prints the status and every output line as JSON.

use std::{path::PathBuf, rc::Rc};

use crate::luau::prelude::*;
use serde_json::{Value as Json, json};

use super::batch_profile;
use r_engine_engine::record::in_engine::FrameSampler;
use crate::session::{
    Emulator, Engine, K, NameId, instance as core,
    launch::{self, Host},
    lua::{
        self as engine_lua,
        globals::{CallOutcome, call_with_outcome},
        instance_value, modules,
    },
    mount, project, scheduler, services,
    value::{Str, Value},
};

#[doc(hidden)]
pub use r_engine_kinds::record::run::in_kinds;
pub use in_kinds::RUN_STACK;
pub use r_engine_run_api::RecordArgs;
use crate::session::emulator::in_motion::EmulatorInMotion as _;
mod injected;
mod keyboard;

/// `--frame-times`' file: a JSON array of increasing positive seconds (a leading 0 is frame 0's).
fn read_frame_times(path: &str) -> Result<Vec<f64>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("--frame-times {path}: {e}"))?;
    let json: Json = serde_json::from_str(&text).map_err(|e| format!("--frame-times {path}: {e}"))?;
    let mut times: Vec<f64> = json.as_array().ok_or("--frame-times: a JSON array of seconds")?.iter().map(|t| t.as_f64().ok_or("--frame-times: a JSON array of seconds")).collect::<Result<_, _>>()?;
    if times.first() == Some(&0.0) {
        times.remove(0);
    }
    if times.first().is_some_and(|&t| t <= 0.0) || times.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err("--frame-times: the seconds must be positive and increasing".into());
    }
    Ok(times)
}

#[doc(hidden)]
pub struct CliOptions {
    #[doc(hidden)]
    pub watchdog: bool,
    #[doc(hidden)]
    pub cpu_pass: bool,
    #[doc(hidden)]
    pub print: bool,
    #[doc(hidden)]
    pub leak_emulator: bool,
}

/// Runs `command` on a thread with [`RUN_STACK`] and gives what it returned (101 when it panicked, a panicked
/// process's exit code). On a process's first thread, with its 1 MiB, a one-shot run ended with a stack overflow where
/// the same job through the service ran: measured 2026-10-30, GetDescendants, Clone, parenting and Destroy of a
/// 3,000-deep instance tree, each alone of a 20,000-deep one (the engine's recursion follows the tree). Where no thread
/// can be started it runs on the caller's.
///
/// A command that runs no engine needs none of this and stays on the thread it has: the `r-engine` binary starts this
/// thread only for the commands that run one, and a `--service` client only when it runs the command itself.
pub fn on_run_stack<F: FnOnce() -> i32 + Send>(command: F) -> i32 {
    let command = std::sync::Mutex::new(Some(command));
    let run = || command.lock().ok().and_then(|mut command| command.take()).map_or(101, |command| command());
    std::thread::scope(|scope| match std::thread::Builder::new().name("main".into()).stack_size(RUN_STACK).spawn_scoped(scope, run) {
        Ok(thread) => thread.join().unwrap_or(101),
        Err(_) => run(),
    })
}

/// `r-engine run --batch <jobs.json>`: runs multiple independent `run` jobs concurrently in one process
/// while sharing compiled module bytecode, parsed JSON caches, reflection, and directory listings.
///
/// `--batch -` reads the jobs from standard input, and a job's `harness` is its harness's text, given with the job
/// instead of in the file its `--harness` names (which then only names it: [`RecordArgs::harness_text`]): a caller
/// that makes its harnesses up, as tools/parity/run.mjs does, writes no file for a run.
///
/// `profiled` runs the jobs that ask for a profile ([`batch_profile`]): run/in_top.rs `batch_cli` gives it.
#[doc(hidden)]
pub fn batch_cli_with(args: &[String], host: &Host, profiled: batch_profile::Profiled) -> i32 {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[derive(serde::Deserialize)]
    struct BatchSpec<'a> {
        workers: Option<usize>,
        #[serde(borrow)]
        jobs: Vec<GivenJob<'a>>,
    }
    #[derive(serde::Deserialize)]
    struct GivenJob<'a> {
        id: String,
        args: Vec<String>,
        #[serde(default)]
        dependencies: bool,
        /// (its text where it stands in the input: each is decoded and packed in turn, below)
        #[serde(default, borrow)]
        harness: Option<&'a serde_json::value::RawValue>,
    }
    struct BatchJob {
        id: String,
        args: Vec<String>,
        dependencies: bool,
        harness: Option<crate::session::packed::Packed>,
    }
    /// One result as the batch prints it, its members in the order of a JSON value's (sorted)
    #[derive(serde::Serialize)]
    struct Entry<'a> {
        code: i32,
        #[serde(skip_serializing_if = "Option::is_none")]
        dependencies: Option<&'a [String]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        profile: Option<std::borrow::Cow<'a, str>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<&'a Json>,
        #[serde(rename = "wallSeconds")]
        wall_seconds: f64,
    }

    let args = launch::split_equals(args);
    #[cfg(feature = "cli")]
    if args.iter().any(|arg| arg == "--batch-stream") {
        return super::batch_stream::cli(&args, host, profiled);
    }
    if let Err(error) = crate::session::require_standalone_state(&host.repo) {
        eprintln!("{} run --batch: {error}", host.name);
        return 1;
    }
    if !args.iter().any(|arg| arg == "--no-parent-watch") {
        crate::session::watchdog::watch_parent("run --batch");
    }
    let Some(spec_path) = args.iter().position(|arg| arg == "--batch").and_then(|index| args.get(index + 1)) else {
        eprintln!("{} run --batch: --batch <jobs.json> is required", host.name);
        return 2;
    };
    let (spec_path, text) = if spec_path == "-" {
        let mut text = String::new();
        ("standard input", std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut text).map(|_| text))
    } else {
        (spec_path.as_str(), std::fs::read_to_string(spec_path))
    };
    let text = match text {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{} run --batch: {spec_path}: {error}", host.name);
            return 2;
        }
    };
    let spec = serde_json::from_str::<BatchSpec>(&text).and_then(|spec| {
        let mut packer = crate::session::packed::Packer::default();
        let jobs = spec.jobs.into_iter().map(|GivenJob { id, args, dependencies, harness }| {
            let harness = harness.map(|text| serde_json::from_str::<Option<std::borrow::Cow<str>>>(text.get())).transpose()?.flatten();
            Ok(BatchJob { id, args, dependencies, harness: harness.map(|text| packer.pack(&text)) })
        });
        Ok((spec.workers, jobs.collect::<Result<Vec<_>, serde_json::Error>>()?))
    });
    let (given_workers, jobs) = match spec {
        Ok(spec) => spec,
        Err(error) => {
            eprintln!("{} run --batch: {spec_path}: {error}", host.name);
            return 2;
        }
    };
    drop(text);
    // (what a job, or the input, needed goes back to the system once it is done: kept for the next one, the pages of a batch's
    // largest job stood until its end, 230 MB for one probe of a parity set)
    crate::session::packed::hand_back();

    // (a host's jobs each have a wall-clock cap, R_ENGINE_MAX_WALL_SECONDS's when no flag gives one: what is wrong with it is the batch's
    // configuration, which fails the whole batch, exit 2, before any job runs, an empty one too, whatever flags its jobs give)
    if crate::session::hostcall::configured()
        && crate::session::env_track::var_os(crate::session::env_track::Key::R_ENGINE_MAX_WALL_SECONDS).is_some()
        && let Err(error) = crate::session::watchdog::checked_cap_seconds(None, 0.0)
    {
        eprintln!("{} run --batch: {error}", host.name);
        return 2;
    }

    modules::reuse_compiled_modules();
    modules::set_batch_frozen(true);
    modules::store::set_suppress_per_run_flush(true);
    struct BatchStoreFlushGuard;
    impl Drop for BatchStoreFlushGuard {
        fn drop(&mut self) {
            modules::store::set_suppress_per_run_flush(false);
            modules::set_batch_frozen(false);
            modules::flush_module_store();
        }
    }
    let _store_flush = BatchStoreFlushGuard;
    let total = jobs.len();
    if total == 0 {
        println!("{{\"results\":[]}}");
        return 0;
    }
    // (with a host, Context.HostCall's, the jobs run one at a time in their order: the host's conversation is then the same in
    // every run, job by job, where jobs on several workers would ask it in an order of their own)
    let workers = if crate::session::hostcall::configured() {
        1
    } else {
        given_workers.unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |count| count.get())).clamp(1, total)
    };

    // (every job's profile is looked at before any job runs: which of two jobs that name one place gets the error is then the
    // jobs' order, not the workers')
    let profiles: Vec<_> = jobs.iter().map(|job| batch_profile::JobProfile::of(&job.id, &job.args, job.harness.is_some())).collect();

    // (every job's wall clock starts at the hour the batch did, unless R_INTERFACE_EPOCH or a frozen clock sets one: a job that starts
    // later, after a host's wait say, reads the same hour. Pinned on the batch's own worker threads: scheduler.rs pin_hour)
    let batch_started = std::time::Instant::now();
    let batch_hour = crate::session::scheduler::wall_hour_millis();
    let ids: Vec<String> = jobs.iter().map(|job| job.id.clone()).collect();
    let queue = Arc::new(Mutex::new(jobs.into_iter().zip(profiles).enumerate().collect::<VecDeque<_>>()));
    let results: crate::session::vm_assert::Results = Arc::new(Mutex::new(vec![None; total]));
    let mut handles = Vec::with_capacity(workers);
    // (a failed assertion of the VM's writes the results so far before the process stops: vm_assert.rs)
    let assert_results = crate::session::vm_assert::batch_results(&results, &ids);
    let host_name = host.name;
    let host_repo = host.repo.clone();
    for worker_index in 0..workers {
        let queue = queue.clone();
        let results = results.clone();
        let host_repo = host_repo.clone();
        let handle = std::thread::Builder::new()
            .name(format!("r-engine-batch-{worker_index}"))
            .stack_size(64 << 20)
            .spawn(move || {
                let host = Host { name: host_name, repo: host_repo, ..Host::default() };
                let _hour = crate::session::scheduler::pin_hour(batch_hour);
                BATCH_STARTED.set(Some(batch_started));
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some((index, (mut job, profile))) = next else { break };
                    let started = std::time::Instant::now();
                    // (the job a failed assertion of the VM's names: vm_assert.rs)
                    let _job_id = crate::session::vm_assert::Job::enter(&job.id);
                    // (a panic in a job is that job's failure: the batch's other results are printed all the same, and this worker
                    // takes no more jobs, its thread's state being the panicked job's)
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let harness_text = job.harness.take().map(|text| text.text());
                        let run = batch_profile::JobRun { id: &job.id, args: &job.args, harness_text, dependencies: job.dependencies, host: &host, started };
                        batch_profile::run(profile?, run, profiled)
                    }));
                    let panicked = outcome.is_err();
                    let outcome = outcome.unwrap_or_else(|panic| {
                        let message = panic.downcast_ref::<&str>().map(|text| text.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".into());
                        Err(format!("the job panicked (a bug): {message}"))
                    });
                    let wall = started.elapsed().as_secs_f64();
                    let entry = match &outcome {
                        Ok(batch_profile::JobDone { done, dependencies: deps, profile }) => {
                            eprintln!("{}", done.line);
                            Entry {
                                code: done.code,
                                dependencies: deps.as_deref(),
                                error: None,
                                id: &job.id,
                                profile: profile.as_ref().map(|profile| profile.to_string_lossy()),
                                summary: Some(&done.summary),
                                wall_seconds: wall,
                            }
                        }
                        Err(error) => {
                            eprintln!("{} run ({}): {error}", host.name, job.id);
                            Entry { code: 1, dependencies: None, error: Some(error), id: &job.id, profile: None, summary: None, wall_seconds: wall }
                        }
                    };
                    let entry = serde_json::to_string(&entry).ok().map(|text| crate::session::packed::Packed::of(&text));
                    drop(outcome);
                    if let Ok(mut out) = results.lock() {
                        out[index] = entry;
                    }
                    crate::session::packed::hand_back();
                    if panicked {
                        break;
                    }
                }
                // (no job is left for this worker: the pages its jobs freed go back to the system now, not with the process, which
                // the batch's longest job may keep alive for long: 1.1 GB for 15 s in a parity run)
                crate::session::alloc::collect();
            });
        match handle {
            Ok(handle) => handles.push(handle),
            Err(error) => {
                eprintln!("{} run --batch: failed to start worker {worker_index}: {error}", host.name);
                return 1;
            }
        }
    }
    for handle in handles {
        if handle.join().is_err() {
            eprintln!("{} run --batch: a batch worker panicked", host.name);
        }
    }
    drop(assert_results);
    // (a job no worker ran, the workers having stopped at a panic, says so: every job has its result)
    let slots = results.lock().map(|mut slots| std::mem::take(&mut *slots)).unwrap_or_default();
    crate::session::vm_assert::print_results(slots.into_iter().zip(&ids), |id| json!({ "id": id, "code": 1, "error": "not run: a worker stopped at an earlier job's panic" })).expect("failed printing to stdout");
    0
}

/// One `--batch` or `--batch-stream` job (record/batch_stream.rs): `args` run as `r-engine run` runs them, with the harness's text when
/// it came with the job, the wall-clock cap counted from `started` (its setup in it), and the files it read when `dependencies`
#[doc(hidden)]
pub fn batch_job(args: &[String], harness_text: Option<String>, dependencies: bool, host: &Host, started: std::time::Instant) -> Result<(Done, Option<Vec<String>>), String> {
    let job_args = launch::split_equals(args);
    parse(&job_args, false).and_then(|mut parsed| {
        // (its wall-clock cap counts from here: its setup is in it)
        let _job = JobStart::begin(started);
        if let Some(text) = harness_text {
            if parsed.harness.is_empty() {
                return Err("a job's harness text needs --harness <name.luau> to name it".into());
            }
            parsed.harness_text = Some(std::sync::Arc::from(text.into_bytes()));
        }
        // Bound each batch job's in-memory output to 256 MiB (matching one-shot `maxBuffer`) unless explicitly set.
        if parsed.max_output_bytes.is_none() {
            parsed.max_output_bytes = Some(256 * 1024 * 1024);
        }
        // (a job with a host has the wall-clock cap a run has, `--max-wall-seconds`, else R_ENGINE_MAX_WALL_SECONDS, else the
        // default, 0 none: a batch has no process cap, and a call waiting for a silent host ends there)
        if crate::session::hostcall::configured() && parsed.max_wall_seconds.is_none() {
            parsed.max_wall_seconds = Some(crate::session::watchdog::checked_cap_seconds(None, parsed.seconds)?);
        }
        let (done, emulator) = execute_job(&parsed, host, |emulator| run_in(emulator, &parsed, host))?;
        let output_capped = emulator.engine.state.borrow().output.cap_exceeded
            || emulator.engine.peer_server().is_some_and(|(_, s)| s.state.borrow().output.cap_exceeded);
        let deps = if dependencies {
            let mut list: Vec<String> = modules::read_files(&emulator.engine).into_iter().collect();
            crate::session::sort::ord(&mut list);
            Some(list)
        } else {
            None
        };
        #[cfg(feature = "bundles")]
        project::model_assets::stop(&emulator.engine);
        crate::session::animation::source::stop(&emulator.engine);
        drop(emulator);
        if output_capped {
            return Err("job output exceeded per-job output cap".into());
        }
        Ok((done, deps))
    })
}

/// A profile's directory when `--profile-out` names none: `<out>/profile` for a recording, else `r-engine-profile` in state
/// for a standalone run or in the current folder for a host.
#[doc(hidden)]
pub fn default_profile_dir(args: &[String], record: bool) -> PathBuf {
    let value = |key: &str| args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned();
    // A standalone recording takes its output folder the way `parse` does. A host keeps the order and aliases it always
    // had here, which `parse` does not share.
    let output_flags: &[&str] = if crate::session::is_standalone_binary() { &["--dir", "--out", "--dump-scene"] } else { &["--out", "--dir"] };
    let recording_out = output_flags.iter().find_map(|flag| value(flag)).filter(|_| record);
    match recording_out {
        Some(out) => PathBuf::from(out).join("profile"),
        None => crate::session::default_output_path("r-engine-profile"),
    }
}

/// The process's own guards for a run of `args` (watchdog.rs), counted from `started`: the wall-clock cap
/// (`--max-wall-seconds <n>`, else `R_ENGINE_MAX_WALL_SECONDS`, else 10 minutes plus 20 s per `--seconds`; 0 turns it off; exit
/// 124) and the exit when the parent process is gone (exit 125; `--no-parent-watch` or `R_ENGINE_PARENT_WATCH=0` keep running).
/// Once per process: a `--service` client that runs the command itself after all has them already.
pub fn guard_process(command: &str, args: &[String], started: std::time::Instant) -> Result<(), String> {
    static GUARDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let value = |key: &str| args.iter().position(|a| a == key).and_then(|i| args.get(i + 1));
    let number = |key: &str| -> Result<Option<f64>, String> {
        value(key).map(|text| text.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| format!("{key}: not a number of seconds"))).transpose()
    };
    let cap = number("--max-wall-seconds")?;
    let seconds = number("--seconds")?.unwrap_or(3.0);
    // (the flag, else R_ENGINE_MAX_WALL_SECONDS, else the default, checked once: what is no cap fails the command before it runs)
    let cap = crate::session::watchdog::checked_cap_seconds(cap, seconds)?;
    if GUARDED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    crate::session::watchdog::cap_run(command, cap, seconds, started);
    if !args.iter().any(|arg| arg == "--no-parent-watch") {
        crate::session::watchdog::watch_parent(command);
    }
    Ok(())
}

/// The options of `r-engine record` (`record`: `--out` is required) or `r-engine run`.
pub fn parse(args: &[String], record: bool) -> Result<RecordArgs, String> {
    let mut engine = launch::parse(args)?;
    if engine.mode.is_none() {
        engine.mode = Some("play".into());
    }
    let value = |key: &str| args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned();
    let loopback = engine.run_context.as_deref() == Some("loopback");
    // (a loopback run without a harness boots both sides from the place's own scripts: an empty path)
    let harness = match value("--harness") {
        Some(harness) => harness,
        None if loopback => String::new(),
        None => return Err("--harness <file.luau> is required".into()),
    };
    let latency = value("--latency")
        .map(|text| text.parse::<u32>().ok().filter(|frames| *frames >= 1).ok_or("--latency: a whole number of frames, 1 or more"))
        .transpose()?;
    if latency.is_some() && !loopback {
        return Err("--latency is a loopback run's (--run-context loopback)".into());
    }
    let receive_buffer = args.iter().any(|a| a == "--receive-buffer");
    if receive_buffer && !loopback {
        return Err("--receive-buffer is a loopback run's (--run-context loopback)".into());
    }
    let host_clock = args.iter().any(|a| a == "--host-clock");
    let mouse = args.iter().any(|a| a == "--mouse");
    if host_clock && record {
        return Err("--host-clock is r-engine run's: a recording is the same each time, and what reads the machine's clock is not".into());
    }
    let (record_server, record_client) = match value("--record-side").as_deref() {
        None | Some("client") => (false, None),
        Some(side) if !(loopback && record) && (side == "server" || side.starts_with("client:")) => return Err("--record-side is a loopback recording's (record --run-context loopback)".into()),
        Some("server") => (true, None),
        // (a client by its player's user id: a whole number, as a profile's identity.userId is)
        Some(side) if side.starts_with("client:") => {
            let id = side["client:".len()..].trim();
            let user = id.parse::<i64>().ok().filter(|user| user.unsigned_abs() <= 9007199254740992).ok_or_else(|| format!("--record-side client:<userId> takes a whole number of a user id, not {id}"))?;
            (false, Some(user as f64))
        }
        Some(other) => return Err(format!("--record-side must be client, client:<userId> or server, not {other}")),
    };
    let out = value("--dir").or_else(|| value("--out")).or_else(|| value("--dump-scene")).map(PathBuf::from);
    if record && out.is_none() {
        return Err("--out <dir> is required".into());
    }
    let number = |key: &str, default: f64| -> Result<f64, String> {
        match value(key) {
            Some(text) => text.parse::<f64>().map_err(|_| format!("{key}: not a number")).and_then(|n| if n > 0.0 && n.is_finite() { Ok(n) } else { Err(format!("{key} must be positive")) }),
            None => Ok(default),
        }
    };
    let seconds = number("--seconds", 3.0)?;
    let fps = number("--fps", 60.0)?;
    let context = match value("--context") {
        Some(spec) => {
            let text = if spec.trim_start().starts_with('{') { spec } else { std::fs::read_to_string(&spec).map_err(|e| format!("--context {spec}: {e}"))? };
            let decoded = crate::session::lune_json::decode(&text).map_err(|e| format!("--context: {e}"))?;
            if !decoded.is_object() {
                return Err("--context must be a JSON object".into());
            }
            Some(decoded)
        }
        None => None,
    };
    // (the scene: which bundles the last run like it imported, decoded ahead the next time; a loopback run's and a plain one's of
    // one harness are scenes apart)
    let scene = json!([if harness.is_empty() { String::new() } else { std::path::absolute(&harness).unwrap_or_else(|_| PathBuf::from(&harness)).to_string_lossy().into_owned() }, engine.place, engine.roots, context, engine.run_context]).to_string();
    let model_assets = project::ModelAssetsOverride {
        mount: value("--assets-at"),
        prefixes: value("--assets").map(|list| list.split(',').map(|p| p.trim().trim_matches('/').to_string()).filter(|p| !p.is_empty()).collect()),
        scene: Some(scene),
    };
    let animations = args
        .iter()
        .enumerate()
        .filter(|(_, arg)| *arg == "--animations")
        .filter_map(|(index, _)| args.get(index + 1))
        .flat_map(|list| list.split(';').filter(|dir| !dir.is_empty()).map(|dir| PathBuf::from(launch::absolute(dir))).collect::<Vec<_>>())
        .collect();
    let frame_times = value("--frame-times").map(|path| read_frame_times(&path)).transpose()?;
    let script_timeout = value("--script-timeout")
        .map(|text| text.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or("--script-timeout: not a number of seconds"))
        .transpose()?;
    let script_timeouts = value("--max-script-timeouts").map(|text| text.parse::<u32>().map_err(|_| "--max-script-timeouts: not a count")).transpose()?;
    let max_wall_seconds = value("--max-wall-seconds")
        .map(|text| text.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or("--max-wall-seconds: not a number of seconds"))
        .transpose()?;
    // (one too long for a deadline is refused here, where a batch job would otherwise reach the watchdog with it)
    let max_wall_seconds = max_wall_seconds.map(|cap| crate::session::watchdog::checked_cap(cap, "--max-wall-seconds")).transpose()?;
    let max_output_bytes = value("--max-output-bytes")
        .map(|text| text.parse::<usize>().ok().filter(|&n| n > 0).ok_or("--max-output-bytes: not a positive byte count"))
        .transpose()?;
    let timing_check = record && (args.iter().any(|arg| arg == "--timing-check") || crate::session::env_track::var(crate::session::env_track::Key::R_ENGINE_TIMING_CHECK).as_deref() == Some("1"));
    Ok(RecordArgs { engine, harness, harness_text: None, out, seconds, fps, context, model_assets, animations, frame_times, script_timeout, script_timeouts, max_wall_seconds, max_output_bytes, timing_check, clock_probe: None, latency, record_server, record_client, receive_buffer, host_clock, mouse })
}

/// The exit code of a run whose status is `error` (its harness or a frame failed), with its summary printed and
/// written as any run's: a caller that checks the exit code first sees the failure (docs/cli.md "Exit codes")
pub const EXIT_RUN_ERROR: i32 = 1;

/// What a command produced: the summary (printed on stdout) and its status line (stderr).
pub struct Done {
    pub summary: Json,
    pub line: String,
    /// The harness called Context.Checkpoint where a run may be prepared up to (record/prepare.rs)
    pub checkpoint: bool,
    /// The harness has Prepare: its checkpoint comes before it sees `--context`, `--seconds`, `--fps`
    pub split: bool,
    /// Its checkpoint came between frames (Context.FrameCheckpoint): a prepared run is for its `--fps`
    pub framed: bool,
    /// The command's exit code: 0, [`EXIT_RUN_ERROR`] when the run's status is `error`, or
    /// [`crate::session::watchdog::EXIT_SCRIPT_TIMEOUTS`] / [`crate::session::watchdog::EXIT_ORPHANED`] when stopped
    pub code: i32,
    /// Why a run prepared up to its checkpoint would fail the same way (it read a mesh, an image... first)
    pub unpreparable: Option<String>,
    /// A run's output lines when they went to a temporary file as they came (the command line's
    /// `r-engine run`): the summary's `output` is empty and [`Done::print`] writes them into it
    pub output: Option<std::fs::File>,
}

impl Done {
    /// Writes the summary as one line of JSON, as `println!` of `serde_json::to_string` does, with
    /// the lines of a spooled `output` in its array: the same bytes as the summary holding them.
    pub fn print(self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        use std::io::Write;
        let text = serde_json::to_string(&self.summary).unwrap_or_default();
        let mut out = std::io::BufWriter::with_capacity(1 << 16, out);
        // (keys and strings are escaped: `"output":[]` is the key and its empty array)
        match (self.output, text.find("\"output\":[]")) {
            (Some(mut lines), Some(at)) => {
                let inside = at + "\"output\":[".len();
                out.write_all(text[..inside].as_bytes())?;
                std::io::copy(&mut lines, &mut out)?;
                out.write_all(text[inside..].as_bytes())?;
            }
            _ => out.write_all(text.as_bytes())?,
        }
        out.write_all(b"\n")?;
        out.flush()
    }
}

/// The same startup, history and profile collection for batch jobs and one-shot commands.
#[doc(hidden)]
pub fn execute_job(args: &RecordArgs, host: &Host, job: impl FnOnce(&Emulator) -> Result<Done, String>) -> Result<(Done, Emulator), String> {
    let (emulator, history) = start(args, host, false)?;
    let done = job(&emulator)?;
    finished(&emulator, &history);
    // (a profile reads the VM while it still runs)
    crate::session::profiler::collect(&emulator.lua);
    Ok((done, emulator))
}

/// The script timeouts a run had, and those host time fired alone, as its summary names them (a profile's two passes are compared
/// by them); nothing where it had none
#[doc(hidden)]
pub fn timeout_counts(engine: &Engine) -> Vec<(&'static str, Json)> {
    let state = engine.state.borrow();
    let timeout = state.sched.timeout.as_ref().filter(|timeout| timeout.timeouts() > 0);
    timeout.map_or(Vec::new(), |timeout| vec![("script_timeouts", json!(timeout.timeouts())), ("host_backstop_timeouts", json!(timeout.host_timeouts()))])
}

/// What a run ends with: the profile's bundle counts, and the history saved.
#[doc(hidden)]
pub fn finished(emulator: &Emulator, history: &History) {
    if crate::session::timing::enabled() {
        let state = emulator.engine.state.borrow();
        let imported: usize = state.project.imports.iter().map(|import| import.len()).sum();
        crate::session::timing::tally("bundles: instances imported", imported as u64);
        crate::session::timing::tally("bundles: instances made", state.project.lazy_made as u64);
    }
    history.save(&emulator.engine);
}

/// The engine of `args` with its project mounted, and the history of the harness's last run. With
/// `listings`, the mount keeps the directory listings it made (record/prepare.rs checks them again).
#[doc(hidden)]
pub fn start(args: &RecordArgs, host: &Host, listings: bool) -> Result<(Emulator, History), String> {
    let prepared = crate::session::timing::time("prepare", || launch::prepare(&args.engine, &host.repo))?;
    // (a loopback run's two sides require the same modules, and a native run may reload modules through debug.loadmodule:
    // each file is compiled once, its bytecode reused)
    if prepared.options.run_context == crate::session::RunContext::Loopback || prepared.options.native {
        modules::share_compiled_modules();
    }
    let history = History::new(host, args, &prepared.place_roots());
    // (a process that keeps compiled modules compiles the ones it lacks into them)
    let prefetch = if modules::is_batch_frozen() {
        None
    } else {
        match &history.modules {
            Some(files) if modules::reusing_compiled_modules() => {
                modules::precompile(&prepared.options.repo, files.clone());
                None
            }
            Some(files) => Some(modules::Prefetch::start_in(&prepared.options.repo, files.clone())),
            None => None,
        }
    };
    let mut options = prepared.options.clone();
    options.clock_probe = args.clock_probe;
    let spec = mount::ProjectSpec {
        roots: prepared.roots.clone(),
        snapshots: args.engine.snapshots.clone(),
        snapshot_dir: prepared.snapshot_dir.clone(),
        mounts: prepared.mounts.clone(),
        model_assets: args.model_assets.clone(),
        rojo: prepared.rojo.clone(),
        place: prepared.place_file.clone(),
    };
    if options.run_context == crate::session::RunContext::Loopback {
        return start_loopback(args, host, &options, &spec, prefetch, listings).map(|emulator| (emulator, history));
    }
    modules::warm_engine_luau(&options.repo, options.server(), false);
    let place_roots = spec.place_roots();
    let prescan = crate::session::project::Prescan::start_early(&spec.roots, &place_roots);
    let engine = crate::session::timing::time("engine (reflection)", || (host.new_engine)(options))?;
    if let Some(prefetch) = prefetch {
        modules::use_prefetch(&engine, prefetch);
    }
    if !engine.options.native {
        modules::interpret_modules(&engine);
    }
    // AnimationTracks play their keyframes: the directories given, the download cache, the asset worker
    crate::session::animation::enable_cold(&engine, crate::session::animation::Loading { directories: args.animations.clone(), download: true });
    if listings {
        engine.state.borrow_mut().project.listings = Some(Vec::new());
    }
    let emulator = Emulator::start_with_prescan(engine, &spec, prescan)?;
    crate::session::luau_profile::install(&emulator.lua);
    // Roblox's script execution timeout (watchdog.rs): a script that never yields errors instead of spinning for good
    let limit = crate::session::watchdog::script_timeout_seconds(args.script_timeout);
    // (the thread's CPU time past a multiple of the limit fires it too: watchdog.rs host_backstop; and wall time past the run's cap)
    let wall_cap = args.max_wall_seconds.filter(|&cap| cap > 0.0).unwrap_or(f64::INFINITY);
    let timeout = crate::session::watchdog::ScriptTimeout::install_with(&emulator.lua, &emulator.engine, limit, crate::session::watchdog::stop_after(args.script_timeouts), crate::session::watchdog::host_backstop(), wall_cap);
    {
        let mut state = emulator.engine.state.borrow_mut();
        state.sched.timeout = timeout;
        if let Some(cap) = args.max_output_bytes {
            state.output.set_byte_cap(cap);
        }
    }
    wall_cap_from(&emulator.engine, Some(job_started().unwrap_or_else(std::time::Instant::now)));
    wall_cap_looked_at(&emulator.engine);
    Ok((emulator, history))
}

/// A loopback run's pair (src/loopback): the server's engine with the project mounted, as a server run mounts it, then the
/// client's engine started (Engine.Start only: its DataModel comes from the server at the join; its engine Luau interpreted,
/// which is not charged, so no output changes, and nothing compiled to native code), each with the script timeout; the
/// client's Emulator, which holds the server.
fn start_loopback(args: &RecordArgs, host: &Host, options: &crate::session::Options, spec: &mount::ProjectSpec, prefetch: Option<std::sync::Arc<modules::Prefetch>>, listings: bool) -> Result<Emulator, String> {
    use crate::session::loopback::{self, Side};
    let limit = crate::session::watchdog::script_timeout_seconds(args.script_timeout);
    let prefetch = std::cell::RefCell::new(prefetch);
    let loopback_spec = loopback::Spec { latency: args.latency.unwrap_or(1), record_server: args.record_server, receive_buffer: args.receive_buffer };
    let client = loopback::start(&*host.new_engine, options, spec, loopback_spec, &|engine, side| {
        if side == Side::Server {
            if let Some(prefetch) = prefetch.borrow_mut().take() {
                modules::use_prefetch(engine, prefetch);
            }
            if listings {
                engine.state.borrow_mut().project.listings = Some(Vec::new());
            }
        }
        crate::session::animation::enable_cold(engine, crate::session::animation::Loading { directories: args.animations.clone(), download: true });
    })?;
    crate::session::luau_profile::install(&client.lua);
    let (server_lua, server) = client.engine.peer_server().ok_or("not a loopback client")?;
    // (`--record-side client:<userId>`: a client of the run's, by its player; the first's is the client's own recording)
    if let Some(user) = args.record_client {
        let first = client.engine.options.profile.identity.user_id();
        let others = client.engine.other_clients();
        if user != first && !others.iter().any(|(_, engine)| engine.options.profile.identity.user_id() == user) {
            let ids: Vec<String> = std::iter::once(first).chain(others.iter().map(|(_, engine)| engine.options.profile.identity.user_id())).map(|id| format!("{id}")).collect();
            return Err(format!("--record-side client:{user}: no client of the run is user {user} (its clients: {})", ids.join(", ")));
        }
        if user != first
            && let Some(link) = client.engine.peer.borrow().as_ref()
        {
            link.record.set(Some(user));
        }
    }
    // (the thread's CPU time past a multiple of the limit fires it too: watchdog.rs host_backstop; and wall time past the run's cap)
    let wall_cap = args.max_wall_seconds.filter(|&cap| cap > 0.0).unwrap_or(f64::INFINITY);
    let others = client.engine.other_clients();
    for (lua, engine) in [(&server_lua, &server), (&*client.lua, &client.engine)].into_iter().chain(others.iter().map(|(lua, engine)| (lua, engine))) {
        let timeout = crate::session::watchdog::ScriptTimeout::install_with(lua, engine, limit, crate::session::watchdog::stop_after(args.script_timeouts), crate::session::watchdog::host_backstop(), wall_cap);
        let mut state = engine.state.borrow_mut();
        state.sched.timeout = timeout;
        if let Some(cap) = args.max_output_bytes {
            state.output.set_byte_cap(cap);
        }
    }
    // (the client's watch and, through its link, the server's)
    wall_cap_from(&client.engine, Some(job_started().unwrap_or_else(std::time::Instant::now)));
    wall_cap_looked_at(&client.engine);
    Ok(client)
}

/// Ends an emulator in a process that exits next: the bundle worker is stopped and the rest is
/// left to the operating system, which frees it at once (a recording's teardown took ~0.3 s).
pub fn release(emulator: Emulator) {
    #[cfg(feature = "bundles")]
    project::model_assets::stop(&emulator.engine);
    crate::session::animation::source::stop(&emulator.engine);
    std::mem::forget(emulator);
}

#[doc(hidden)]
pub fn run_in(emulator: &Emulator, args: &RecordArgs, host: &Host) -> Result<Done, String> {
    let ran = run(&emulator.lua, &emulator.engine, args, None)?;
    run_done(emulator, args, host, ran, emulator.project.started)
}

/// A run's summary once its frames ran; its status line counts from `started`.
#[doc(hidden)]
pub fn run_done(emulator: &Emulator, args: &RecordArgs, host: &Host, ran: Ran, started: std::time::Instant) -> Result<Done, String> {
    let engine = &emulator.engine;
    let spooled = engine.state.borrow_mut().output.take_spool();
    let state = engine.state.borrow();
    let output: Vec<Json> = state.output.lines().map(|(entry, label)| entry.json_with_label(label)).collect();
    let mut errors = output.iter().filter(|line| line["kind"] == "error").count();
    let mut lines = output.len();
    if let Some(spool) = &spooled {
        // (none are kept beside a spool: `output` is empty)
        errors += spool.errors();
        lines += spool.lines();
    }
    let unemulated = unemulated(engine);
    let used = unemulated_count(&unemulated);
    let line = format!("{}: run {}; {} frames; {lines} output lines; {errors} errors{used}; {:.2}s", host.name, ran.status, ran.frames + 1, started.elapsed().as_secs_f64());
    let mut summary = json!({
        "status": ran.status,
        "harness": ran.harness.to_string_lossy(),
        "mode": engine.options.mode,
        "frames": ran.frames + 1,
        "fps": args.fps,
        "duration": args.seconds,
        "errors": errors,
        "output": output,
    });
    if let Some(scene) = &state.physics {
        summary["physicsClock"] = scene.clock_summary(&state, engine.world().workspace);
    }
    if let Some(timing) = state.physics.as_ref().and_then(|scene| scene.timing_summary()) {
        if let Some((_, server)) = engine.peer_server()
            && let Some(server_timing) = server.state.borrow().physics.as_ref().and_then(|scene| scene.timing_summary())
        {
            summary["physicsTimingBySide"] = json!({ "server": server_timing, "client": &timing });
        }
        summary["physicsTiming"] = timing;
    }
    if let Some(failure) = ran.failure {
        summary["failure"] = json!(failure);
    }
    for (key, count) in timeout_counts(engine) {
        summary[key] = count;
    }
    // (the client profile the run started with, where a profile layer gave one: client_profile.rs)
    if !engine.options.profile.sources.is_empty() {
        summary["clientProfile"] = engine.options.profile.summary();
    }
    if let Some(list) = unemulated {
        summary["unemulated"] = list;
    }
    if ran.done {
        summary["done"] = json!(true);
    }
    if engine.options.server() {
        summary["runContext"] = json!("server");
    }
    if let Some(loopback) = crate::session::loopback::summary(engine) {
        summary["runContext"] = json!("loopback");
        summary["loopback"] = loopback;
    }
    let output = spooled.map(|spool| spool.finish()).transpose()?;
    Ok(Done { summary, line, checkpoint: ran.checkpoint, split: ran.split, framed: ran.framed, code: ran.code, unpreparable: ran.unchecked.clone(), output })
}

/// A summary's `unemulated` list (crate::session::output::unemulated): the members the run's scripts used that the engine does not
/// emulate, a loopback client's beside its server's (and a session's other clients'). None (the key left out) when they used none.
#[doc(hidden)]
pub fn unemulated(engine: &Rc<crate::session::Engine>) -> Option<Json> {
    let mut sides = vec![engine.state.borrow().output.unemulated()];
    if let Some((_, server)) = engine.peer_server() {
        sides.push(server.state.borrow().output.unemulated());
    }
    for (_, other) in engine.other_clients() {
        sides.push(other.state.borrow().output.unemulated());
    }
    crate::session::output::unemulated(&sides)
}

/// The status line's count of [`unemulated`] members (`; 2 unemulated`), empty when there are none.
#[doc(hidden)]
pub fn unemulated_count(list: &Option<Json>) -> String {
    match list.as_ref().and_then(Json::as_array) {
        Some(list) => format!("; {} unemulated", list.len()),
        None => String::new(),
    }
}

/// `r-engine serve --warm [engine options, --assets-at, --assets]`: what a first recording of the project
/// reads, made ready in the service that runs it, recording nothing: every harness's last module
/// list (`record/*.txt`) read and compiled into the kept modules, the plans of the bundles the last
/// recordings of this mount imported read into the kept store, and a mount of the project (the
/// scan, the Studio hierarchy, the catalog, Engine.Start) that is dropped. The summary: how many
/// modules and bundles are ready (`modules`, `bundles`), how many of them it read now (`modulesRead`,
/// `bundlesRead`; the rest the service kept already) and how long it took.
pub fn warm(args: &[String], host: &Host) -> Result<Json, String> {
    let started = std::time::Instant::now();
    let args = launch::split_equals(args);
    let mut engine_args = launch::parse(&args)?;
    if engine_args.mode.is_none() {
        engine_args.mode = Some("play".into());
    }
    let value = |key: &str| args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned();
    let model_assets = project::ModelAssetsOverride {
        mount: value("--assets-at"),
        prefixes: value("--assets").map(|list| list.split(',').map(|p| p.trim().trim_matches('/').to_string()).filter(|p| !p.is_empty()).collect()),
        scene: None,
    };
    let prepared = launch::prepare(&engine_args, &host.repo)?;
    let files = project_module_lists(&crate::session::state_dir(&host.repo).join("record"), &prepared.place_roots());
    let files: Vec<String> = files.into_iter().filter(|file| crate::session::files::is_file(std::path::Path::new(file))).collect();
    let modules_read = modules::precompile_now(&prepared.options.repo, &files);
    let engine = (host.new_engine)(prepared.options.clone())?;
    #[cfg(feature = "bundles")]
    let (bundles, bundles_read) = project::model_assets::warm(&host.repo, &prepared.place_roots(), &model_assets, &engine.reflection);
    #[cfg(not(feature = "bundles"))]
    let (bundles, bundles_read) = (0, 0);
    let spec = mount::ProjectSpec { roots: prepared.roots.clone(), snapshots: engine_args.snapshots.clone(), snapshot_dir: prepared.snapshot_dir.clone(), mounts: prepared.mounts.clone(), model_assets, rojo: prepared.rojo.clone(), place: prepared.place_file.clone() };
    let emulator = Emulator::start(engine, &spec)?;
    #[cfg(feature = "bundles")]
    project::model_assets::stop(&emulator.engine);
    drop(emulator);
    Ok(json!({ "warm": true, "modules": files.len(), "modulesRead": modules_read, "bundles": bundles, "bundlesRead": bundles_read, "seconds": started.elapsed().as_secs_f64() }))
}

/// The files in the [`History`] lists of `roots`' project, for a warm-up; lists of removed checkouts are deleted
#[doc(hidden)]
pub fn project_module_lists(directory: &std::path::Path, roots: &[String]) -> Vec<String> {
    use std::io::BufRead;
    // (compared as the lists write them, with forward slashes; Windows paths ignore case)
    let key = |path: &str| {
        let path = path.replace('\\', "/");
        let path = path.trim_end_matches('/');
        if cfg!(windows) { path.to_ascii_lowercase() } else { path.to_string() }
    };
    let mut prefixes: Vec<String> = roots.iter().map(|root| format!("{}/", key(root))).collect();
    prefixes.extend(roots.iter().filter_map(|root| std::path::Path::new(root).parent()).map(|project| format!("{}/external/", key(&project.to_string_lossy()))));
    let ours = |line: &str| {
        let line = key(line);
        prefixes.iter().any(|prefix| line.starts_with(prefix.as_str()))
    };
    let mut files = rustc_hash::FxHashSet::default();
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    for entry in entries.flatten().filter(|entry| entry.path().extension().is_some_and(|extension| extension == "txt")) {
        let Ok(file) = std::fs::File::open(entry.path()) else { continue };
        let mut lines = std::io::BufReader::new(file).lines().map_while(Result::ok).filter(|line| !line.is_empty());
        let Some(first) = lines.next() else { continue };
        if ours(&first) {
            files.extend(std::iter::once(first).chain(lines).filter(|line| ours(line)));
        } else if std::path::Path::new(&first).parent().is_some_and(|folder| !folder.is_dir()) {
            drop(lines);
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let mut list: Vec<String> = files.into_iter().collect();
    crate::session::sort::ord(&mut list);
    list
}

/// What the last run of a harness against a project read, kept in the state dir
/// (`record/<key>.txt`, one module file a line): the next run reads and compiles those files
/// ahead. A guess only (a file read differently is read as usual).
#[doc(hidden)]
pub struct History {
    path: PathBuf,
    modules: Option<Vec<String>>,
}

impl History {
    fn new(host: &Host, args: &RecordArgs, roots: &[String]) -> History {
        use std::hash::{Hash, Hasher};
        let mut hasher = rustc_hash::FxHasher::default();
        std::path::absolute(&args.harness).unwrap_or_else(|_| PathBuf::from(&args.harness)).hash(&mut hasher);
        roots.hash(&mut hasher);
        let path = crate::session::state_dir(&host.repo).join("record").join(format!("{:016x}.txt", hasher.finish()));
        let modules = std::fs::read_to_string(&path).ok().map(|text| text.lines().filter(|line| !line.is_empty()).map(str::to_string).collect());
        History { path, modules }
    }

    fn save(&self, engine: &Engine) {
        #[cfg(feature = "bundles")]
        {
            project::model_assets::remember(engine);
            // (a loopback run's bundles are its server's: their imports and tags)
            if let Some((_, server)) = engine.peer_server() {
                project::model_assets::remember(&server);
            }
        }
        let mut files = modules::required_files(engine);
        // (and the sources the run read without requiring them, a harness's Context.ReadSource or a Source read: the next
        // run reads them ahead too, instead of opening each on the script's thread)
        files.extend(sources_read(engine));
        // (a loopback run's server requires most of what both sides do)
        if let Some((_, server)) = engine.peer_server() {
            files.extend(modules::required_files(&server));
            files.extend(sources_read(&server));
        }
        crate::session::sort::ord(&mut files);
        files.dedup();
        if self.modules.as_ref() == Some(&files) || files.is_empty() {
            return;
        }
        if let Some(directory) = self.path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let _ = crate::session::files::write_atomic(&self.path, files.join("\n").as_bytes());
    }
}

/// The Luau sources `engine` read ([`modules::read_files`]: required, or read as text), which a run's prefetch can read ahead
fn sources_read(engine: &Engine) -> impl Iterator<Item = String> {
    modules::read_files(engine).into_iter().filter(|path| path.ends_with(".luau") || path.ends_with(".lua"))
}

/// How a harness run went.
pub struct Ran {
    pub status: String,
    pub failure: Option<String>,
    /// Frames stepped after frame 0
    pub frames: u32,
    pub harness: PathBuf,
    /// The harness called Context.Checkpoint on its own thread before it first yielded
    pub checkpoint: bool,
    /// The harness has Prepare (its Context got the command's fields after its checkpoint)
    pub split: bool,
    /// Its checkpoint came between frames (Context.FrameCheckpoint): a run prepared up to it is for `--fps`
    pub framed: bool,
    /// The command's exit code ([`Done::code`])
    pub code: i32,
    /// A script printed `@done`: the frames ended there, before `--seconds`
    pub done: bool,
    /// What it read before its checkpoint that a prepared run cannot check ([`Done::unpreparable`])
    pub unchecked: Option<String>,
}

/// What a harness with Prepare sees only after its checkpoint: the `--context` fields, Seconds and
/// Fps. A prepared run's job puts its own in before the run goes on (record/prepare.rs).
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Late {
    context: Option<Json>,
    seconds: f64,
    fps: f64,
}

impl Late {
    pub fn of(args: &RecordArgs) -> Late {
        Late { context: args.context.clone(), seconds: args.seconds, fps: args.fps }
    }
}

/// What Context.Checkpoint and the run share: whether this run parks there (record/prepare.rs), the
/// harness's thread, whether its first resumption is still running, and what happened.
#[derive(Default)]
pub(crate) struct Checkpoint {
    park: std::cell::Cell<bool>,
    armed: std::cell::Cell<bool>,
    harness: std::cell::RefCell<Option<LuaThread>>,
    reached: std::cell::Cell<bool>,
    parked: std::cell::Cell<bool>,
    /// The harness has Prepare
    split: std::cell::Cell<bool>,
    /// The harness's Context has HostElapsedSeconds ([`RecordArgs::host_clock`])
    host_clock: std::cell::Cell<bool>,
    /// The harness's Context has Pointer and Button ([`RecordArgs::mouse`])
    mouse: std::cell::Cell<bool>,
    /// The members the Context of a harness with Prepare was made with: r-engine's own, which none of the command's fields replaces
    members: std::cell::RefCell<std::collections::BTreeSet<String>>,
    /// The command's fields, Seconds and Fps, as the harness's Context gets them
    late: std::cell::RefCell<Late>,
    /// The harness waits at Context.FrameCheckpoint for the run to resume it before the next frame
    between: std::cell::Cell<bool>,
    /// Its checkpoint was Context.FrameCheckpoint after frames
    framed: std::cell::Cell<bool>,
    /// What the run read before its checkpoint that a prepared run cannot check (crate::session::files::unchecked)
    unchecked: std::cell::RefCell<Option<String>>,
}

/// A harness started: its call, its path, and its checkpoint (parked there or not).
#[doc(hidden)]
pub struct Begun {
    harness_call: crate::session::lua::globals::Call,
    harness: PathBuf,
    checkpoint: Rc<Checkpoint>,
    starting: crate::session::timing::Timer,
    /// Parked between frames: where the frames prepared ahead stopped
    framed: Option<Steps>,
}

impl Begun {
    /// Whether the harness waits at its checkpoint ([`finish_run`] goes on from there).
    pub fn parked(&self) -> bool {
        self.checkpoint.parked.get()
    }

    /// Whether the harness has Prepare: what ran up to its checkpoint saw nothing of [`Late`].
    pub fn split(&self) -> bool {
        self.checkpoint.split.get()
    }

    /// Whether it parked between frames (its frames ran at `--fps`), and how many it stepped
    pub fn framed(&self) -> Option<u32> {
        self.framed.as_ref().map(|steps| steps.stepped)
    }

    /// What the harness's Context gets after the checkpoint (a prepared run's job's own).
    pub fn set_late(&self, late: Late) {
        *self.checkpoint.late.borrow_mut() = late;
    }
}

/// The harness, frame 0, then the frames (each sampled by `recorder`).
pub fn run(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, recorder: Option<&dyn FrameSampler>) -> Result<Ran, String> {
    // (a cap its setup used up ends the run here, before any entry of its harness, either side's, or a place's script runs)
    if let Some(cap) = cap_spent_in_setup(engine, args) {
        let failure = format!("reached its wall-clock cap ({cap} s) in its setup: none of its harness ran");
        engine.output("error", failure.clone(), None);
        if let Some(recorder) = recorder {
            recorder.sample(&crate::session::loopback::recorded(engine), 0);
        }
        let harness = if args.harness.is_empty() { PathBuf::new() } else { std::path::absolute(&args.harness).unwrap_or_default() };
        return Ok(Ran { status: "error".into(), failure: Some(failure), frames: 0, harness, checkpoint: false, split: false, framed: false, code: crate::session::watchdog::EXIT_CAP, done: false, unchecked: None });
    }
    if engine.peer.borrow().is_some() {
        return run_loopback(lua, engine, args, recorder);
    }
    let begun = begin_run(lua, engine, args, false)?;
    finish_run(lua, engine, args, recorder, begun)
}

/// A loopback run (src/loopback): the server's harness starts (its `Server`) and runs to its first yield, the player joins,
/// then the client's harness starts (its `Client`) and the frames run, the pair stepped together. When the server's
/// harness held the join (Context.HoldJoin), the server steps alone until it calls Context.Join, and the player joins at
/// that frame's end. The run fails when either side's harness does. A session of several clients (a roster) joins them
/// together and starts each client's `Client` in roster order, the first's last (its frames run the session); it fails when
/// any client's harness does.
fn run_loopback(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, recorder: Option<&dyn FrameSampler>) -> Result<Ran, String> {
    use crate::session::loopback::{self, Side};
    let (server_lua, server) = engine.peer_server().ok_or("not a loopback client")?;
    let endpoint = engine.loopback().ok_or("not a loopback client")?;
    let bridge = endpoint.bridge.clone();
    // (the server's side of the link, where its harness holds the join: a split pair's server has a bridge of its own)
    let server_bridge = server.loopback().ok_or("not a loopback server")?.bridge.clone();
    // (a run with no harness on either side is a play session's pair: it gets Roblox's default player scripts unless its profile
    // says not: player_scripts.rs)
    let session = args.harness.is_empty();
    let server_begun = begin_side(&server_lua, &server, args, Side::Server, session)?;
    let mut held = Steps::default();
    let schedule = args.frame_schedule();
    // (the server's frames alone before the join: before the run's frame 0, so --seconds and the frames counted are the client's)
    let over = || engine.state.borrow().output.done || engine.state.borrow().output.cap_exceeded || wall_cap_exceeded(engine, args, held.started).is_some();
    let start = loopback::lead(&server_lua, &server, &server_bridge, 1.0 / args.fps, &over)?;
    loopback::start_clocks(lua, engine, start);
    if server_bridge.hold_join.get() && !server_bridge.join_asked.get() {
        // the server alone, until its harness lets the player in
        scheduler::flush_deferred(&server_lua, &server).map_err(|error| error.to_string())?;
        while held.next < schedule.len() && !server_bridge.join_asked.get() && !engine.state.borrow().output.done {
            if wall_cap_exceeded(engine, args, held.started).is_some() || engine.state.borrow().output.cap_exceeded {
                break;
            }
            let at = schedule.at(held.next);
            let delta = at - held.previous;
            held.previous = at;
            held.next += 1;
            scheduler::step_one(&server_lua, &server, Some(delta)).map_err(|error| error.to_string())?;
            loopback::replicate::flush(&server, &server_bridge);
            held.stepped = held.next as u32;
        }
    }
    let ahead = held.next > 0;
    if !ahead || server_bridge.join_asked.get() {
        crate::session::timing::time("loopback: join", || loopback::join(lua, engine))?;
    }
    // (a session's other clients: each one's harness started as the first's is, its deferred flush after it; a harness that
    // failed before its first yield fails the run)
    let others = engine.other_clients();
    let others_begun = begin_others(&others, args, bridge.joined.get(), session)?;
    let late = late_starts(engine, args, session);
    // (a join held to the run's end: the client never joined, and nothing of it runs)
    let mut client_begun = if bridge.joined.get() { begin_side(lua, engine, args, Side::Client, session)? } else { idle_begun(lua, engine)? };
    if ahead {
        client_begun.framed = Some(held);
    }
    let finished = finish_run(lua, engine, args, recorder, client_begun);
    loopback::set_late_start(engine, None);
    let mut ran = finished?;
    // (a loopback run is not prepared ahead by a service: v1 runs its jobs cold, so its checkpoint is not reported)
    ran.checkpoint = false;
    let failed = |ran: &mut Ran, side: &Rc<Engine>, call: &crate::session::lua::globals::Call| -> Result<(), String> {
        if let Some(message) = entry_failure(side, call)? {
            if ran.status == "ok" || ran.status == "yielded" {
                ran.status = "error".into();
            }
            // (the run failed as a failed run does, unless a guard already gave its own code)
            if ran.code == 0 {
                ran.code = EXIT_RUN_ERROR;
            }
            ran.failure.get_or_insert(message);
        }
        Ok(())
    };
    for ((_, other), begun) in others.iter().zip(&others_begun) {
        failed(&mut ran, other, &begun.harness_call)?;
    }
    for (other, call) in late.borrow().iter() {
        failed(&mut ran, other, call)?;
    }
    failed(&mut ran, &server, &server_begun.harness_call)?;
    // (a recorded client that never joined: its recording holds no frame of the session)
    if let Some(user) = args.record_client.filter(|_| !bridge.joined.get()) {
        engine.output("warn", format!("--record-side client:{user}: user {user} never joined (the server held the join to the run's end): the recording holds no frame of the session"), None);
    }
    warn_never_joined(engine, &others, &server);
    Ok(ran)
}

/// The harness entries of a session's clients that join it in progress (a roster entry's `joinAt`), in the order they joined: each
/// starts as the clients' that joined at the start did ([`begin_side`], its deferred flush after it), when it joins
/// (loopback/mod.rs `join_late`), and is checked at the run's end as theirs are
type LateCalls = Rc<std::cell::RefCell<Vec<(Rc<Engine>, crate::session::lua::globals::Call)>>>;

/// Sets what starts the session's clients that join it in progress ([`LateCalls`]); none in a session without one
fn late_starts(first: &Rc<Engine>, args: &RecordArgs, session: bool) -> LateCalls {
    let calls = LateCalls::default();
    let late = first.other_clients().iter().any(|(_, other)| other.options.profile.join_at > 0.0);
    if late {
        let (kept, args) = (calls.clone(), args.clone());
        crate::session::loopback::set_late_start(
            first,
            Some(Box::new(move |lua, engine| {
                let begun = begin_side(lua, engine, &args, crate::session::loopback::Side::Client, session)?;
                scheduler::flush_deferred(lua, engine).map_err(|error| error.to_string())?;
                kept.borrow_mut().push((engine.clone(), begun.harness_call));
                Ok(())
            })),
        );
    }
    calls
}

/// A warning for each of the session's clients whose join time the run did not reach (it ended first): it never joined, and nothing
/// of it ran
fn warn_never_joined(first: &Engine, others: &[(Lua, Rc<Engine>)], server: &Engine) {
    let now = server.state.borrow().sched.now;
    for (index, (_, other)) in others.iter().enumerate() {
        let profile = &other.options.profile;
        if profile.join_at > 0.0 && !other.loopback().is_some_and(|endpoint| endpoint.bridge.joined.get()) {
            let user = profile.identity.user_id();
            first.output("warn", format!("roster entry {} (user {user}) never joined: its joinAt {}s is past the run's end at {now:.3}s of the server's time (or the server held the join to the end)", index + 2, profile.join_at), None);
        }
    }
}

/// A host's own loopback client (r-interface's stories, which mount on the client themselves) after [`loopback::link`]: the server's
/// part of the loopback `harness` (`{ Server = ... }`; none: the place's own server scripts) starts on the pair's server
/// as `r-engine run` starts it, then the player joins, at once or, when that harness held the join (Context.HoldJoin), once it
/// calls Context.Join (the server steps alone meanwhile, `frame` seconds a step, `max_frames` at most). An error the
/// harness raises before its first yield is returned; later ones are output lines, as in a run.
///
/// [`loopback::link`]: crate::session::loopback::link
pub fn begin_server(client_lua: &Lua, client: &Rc<Engine>, harness: Option<&std::path::Path>, frame: f64, max_frames: u32) -> Result<(), String> {
    begin_server_entry(client_lua, client, harness, frame, max_frames)?;
    // (the host's client starts none of the place's scripts: when its profile asks for Roblox's default player scripts, the copies
    // it was sent start now, before the host's story, as a harness's client starts them: player_scripts.rs)
    let joined = client.loopback().is_some_and(|endpoint| endpoint.bridge.joined.get());
    if joined && crate::session::player_scripts::wanted(client, false) {
        crate::session::player_scripts::start_on_client(client_lua, client).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The harness entries of a host's loopback session of several clients ([`begin_session`]), which the host keeps to the run's
/// last frame: an entry that fails after a yield (a late assertion on another client's screen) fails the run too
pub struct SessionCalls {
    /// The clients' entries, in roster order (the first's first)
    clients: Vec<(Rc<Engine>, crate::session::lua::globals::Call)>,
    /// The entries of the clients that joined the session in progress, in the order they joined ([`late_starts`])
    late: LateCalls,
    /// The session's first client, which holds what starts the late ones
    first: Rc<Engine>,
    server: ServerEntry,
}

/// The server's harness entry of a host's loopback run: here, or kept on the server's own thread ([`SERVER_ENTRY`]), reached through
/// its client
enum ServerEntry {
    Here(Rc<Engine>, crate::session::lua::globals::Call),
    Thread(ThreadEntry),
}

/// The entry kept in [`SERVER_ENTRY`] on the server's thread of this client's pair. It is kept there as long as this is held, as the
/// one a server on this thread has is: the entry's thread and function left there for a host that drops the entry ([`begin_server`])
/// were two values more in the server's VM than on one thread, so its list of them grew, and its collector stepped, at other points.
struct ThreadEntry(Rc<Engine>);

impl Drop for ThreadEntry {
    fn drop(&mut self) {
        // (unwinding: the server's thread may have ended, and takes its entry with it)
        if !std::thread::panicking() {
            self.0.with_server(|_, _| drop(SERVER_ENTRY.with(|entry| entry.borrow_mut().take())));
        }
    }
}

/// Whether the server of `client`'s pair, on a thread of its own, keeps its entry there
#[doc(hidden)]
pub fn server_entry_kept(client: &Engine) -> bool {
    client.with_server(|_, _| SERVER_ENTRY.with(|entry| entry.borrow().is_some())).unwrap_or(false)
}

thread_local! {
    /// A loopback server on a thread of its own: its harness entry, kept there for [`SessionCalls::finish`]
    static SERVER_ENTRY: std::cell::RefCell<Option<crate::session::lua::globals::Call>> = const { std::cell::RefCell::new(None) };
}

impl SessionCalls {
    /// The first failure in roster order, then late joins, then the server's, or None. Each entry already wrote its own
    /// error to the run's output when it failed.
    pub fn finish(self) -> Result<Option<String>, String> {
        crate::session::loopback::set_late_start(&self.first, None);
        let mut failure = None;
        for (side, call) in self.clients.iter().chain(self.late.borrow().iter()) {
            if let Some(message) = entry_failure(side, call)? {
                failure.get_or_insert(message);
            }
        }
        let server = match &self.server {
            ServerEntry::Here(side, call) => entry_failure(side, call)?,
            ServerEntry::Thread(ThreadEntry(client)) => client
                .with_server(|_, server| match SERVER_ENTRY.with(|entry| entry.borrow_mut().take()) {
                    Some(call) => entry_failure(server, &call),
                    None => Ok(None),
                })
                .ok_or("not a loopback client")??,
        };
        if let Some(message) = server {
            failure.get_or_insert(message);
        }
        Ok(failure)
    }
}

/// A host's own loopback session of several clients (r-interface's stories, which mount on the first client themselves) after
/// [`loopback::link`] and [`loopback::start_others`]: the server's part of `harness` and the join as [`begin_server`] starts them,
/// then each client's part (`{ Client = ... }`; none: the place's own client scripts, loopback.rs `boot`) as a loopback run starts
/// them: the other clients' in roster order, then the first's, each followed by its deferred flush. A join the server's harness
/// still holds after `max_frames` fails it, as an error a harness entry raises before its first yield on the server does. The
/// entries' calls, for the host to check after its last frame ([`SessionCalls::finish`]).
///
/// [`loopback::link`]: crate::session::loopback::link
/// [`loopback::start_others`]: crate::session::loopback::start_others
pub fn begin_session(client_lua: &Lua, client: &Rc<Engine>, harness: Option<&std::path::Path>, frame: f64, max_frames: u32) -> Result<SessionCalls, String> {
    use crate::session::loopback::Side;
    let (args, server) = begin_server_entry(client_lua, client, harness, frame, max_frames)?;
    let bridge = client.loopback().ok_or("not a loopback client")?.bridge.clone();
    if !bridge.joined.get() {
        return Err(format!("the server's harness held the join (Context.HoldJoin) for {max_frames} frames without calling Context.Join: the players never joined"));
    }
    let others = client.other_clients();
    let others_begun = begin_others(&others, &args, true, false)?;
    let late = late_starts(client, &args, false);
    let first = begin_side(client_lua, client, &args, Side::Client, false)?;
    scheduler::flush_deferred(client_lua, client).map_err(|error| error.to_string())?;
    let clients = std::iter::once((client.clone(), first.harness_call)).chain(others.into_iter().zip(others_begun).map(|((_, engine), begun)| (engine, begun.harness_call))).collect();
    Ok(SessionCalls { clients, late, first: client.clone(), server })
}

/// A loopback session's other clients' harness entries ([`begin_side`]: their part of the harness, or the place's client scripts;
/// none when the join was held to the run's end), started as the first client's is, in roster order, each followed by its
/// deferred flush
fn begin_others(others: &[(Lua, Rc<Engine>)], args: &RecordArgs, joined: bool, session: bool) -> Result<Vec<Begun>, String> {
    let mut begun = Vec::with_capacity(others.len());
    for (other_lua, other) in others {
        // (one that joins the session in progress starts when it joins: [`late_starts`])
        let joined = joined && other.loopback().is_some_and(|endpoint| endpoint.bridge.joined.get());
        let entry = if joined { begin_side(other_lua, other, args, crate::session::loopback::Side::Client, session)? } else { idle_begun(other_lua, other)? };
        scheduler::flush_deferred(other_lua, other).map_err(|error| error.to_string())?;
        begun.push(entry);
    }
    Ok(begun)
}

/// Check this side's harness entry at the end of the run. Only LogService still needs its error.
fn entry_failure(side: &Rc<Engine>, call: &crate::session::lua::globals::Call) -> Result<Option<String>, String> {
    match call.outcome().map_err(|error| error.to_string())? {
        CallOutcome::Failed(message, trace) => {
            side.log_harness_error(&message, trace);
            Ok(Some(message))
        }
        _ => Ok(None),
    }
}

/// [`begin_server`]: the arguments it ran the server's entry with, and that entry
fn begin_server_entry(client_lua: &Lua, client: &Rc<Engine>, harness: Option<&std::path::Path>, frame: f64, max_frames: u32) -> Result<(RecordArgs, ServerEntry), String> {
    use crate::session::loopback::{self, Side};
    let mut words: Vec<String> = vec!["--run-context".into(), "loopback".into(), "--roots".into(), String::new()];
    if let Some(harness) = harness {
        words.extend(["--harness".into(), harness.to_string_lossy().into_owned()]);
    }
    let args = parse(&words, false)?;
    // (a server on a thread of its own: its entry and its steps alone while its harness holds the join, in one call there; the entry
    // stays there)
    if client.server_threaded() {
        let server_args = args.clone();
        let (joins, start) = client
            .with_server(move |server_lua, server| -> Result<(bool, Option<scheduler::ClockStart>), String> {
                let bridge = server.loopback().ok_or("not a loopback server")?.bridge.clone();
                let begun = begin_side(server_lua, server, &server_args, Side::Server, false)?;
                if let CallOutcome::Failed(message, _) = begun.harness_call.outcome().map_err(|error| error.to_string())? {
                    return Err(message);
                }
                SERVER_ENTRY.with(|entry| *entry.borrow_mut() = Some(begun.harness_call));
                let start = loopback::lead(server_lua, server, &bridge, frame, &|| false)?;
                if bridge.hold_join.get() && !bridge.join_asked.get() {
                    scheduler::flush_deferred(server_lua, server).map_err(|error| error.to_string())?;
                    let mut stepped = 0;
                    while stepped < max_frames && !bridge.join_asked.get() {
                        scheduler::step_one(server_lua, server, Some(frame)).map_err(|error| error.to_string())?;
                        loopback::replicate::flush(server, &bridge);
                        stepped += 1;
                    }
                }
                Ok((!bridge.hold_join.get() || bridge.join_asked.get(), start))
            })
            .ok_or("not a loopback client")??;
        loopback::start_clocks(client_lua, client, start);
        if joins {
            crate::session::timing::time("loopback: join", || loopback::join(client_lua, client))?;
        }
        return Ok((args, ServerEntry::Thread(ThreadEntry(client.clone()))));
    }
    let (server_lua, server) = client.peer_server().ok_or("not a loopback client")?;
    // (the server's side of the link, where its harness holds the join: a split pair's server has a bridge of its own)
    let bridge = server.loopback().ok_or("not a loopback server")?.bridge.clone();
    let begun = begin_side(&server_lua, &server, &args, Side::Server, false)?;
    if let CallOutcome::Failed(message, _) = begun.harness_call.outcome().map_err(|error| error.to_string())? {
        return Err(message);
    }
    let start = loopback::lead(&server_lua, &server, &bridge, frame, &|| false)?;
    loopback::start_clocks(client_lua, client, start);
    if bridge.hold_join.get() && !bridge.join_asked.get() {
        scheduler::flush_deferred(&server_lua, &server).map_err(|error| error.to_string())?;
        let mut stepped = 0;
        while stepped < max_frames && !bridge.join_asked.get() {
            scheduler::step_one(&server_lua, &server, Some(frame)).map_err(|error| error.to_string())?;
            loopback::replicate::flush(&server, &bridge);
            stepped += 1;
        }
    }
    if !bridge.hold_join.get() || bridge.join_asked.get() {
        crate::session::timing::time("loopback: join", || loopback::join(client_lua, client))?;
    }
    Ok((args, ServerEntry::Here(server, begun.harness_call)))
}

/// A loopback run's side's harness started: its part of a `{ Server, Client }` harness, or the place's own scripts with no
/// harness (loopback.rs `boot`). `session`: the run is a play session's pair (r-engine's own run with no harness), which gets Roblox's
/// default player scripts unless its profile says not; any other gets them when its profile asks (player_scripts.rs).
fn begin_side(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, side: crate::session::loopback::Side, session: bool) -> Result<Begun, String> {
    use crate::session::loopback::Side;
    let boots = args.harness.is_empty();
    // (a harness's client gets its copies of StarterPlayerScripts' children before its harness runs, as any joining client does, but starts
    // none of the place's scripts among them: tools/parity/probes/loopback/player_join.luau. It starts Roblox's default ones, as a
    // client's own scripts start before a job runs on it. A client that boots the place's own scripts copies and starts them with the rest)
    if side == Side::Client && !boots {
        let quiet = crate::session::scripts::Quiet::enter(&mut engine.state.borrow_mut());
        crate::session::loopback::copy_player_scripts(engine);
        quiet.leave(&mut engine.state.borrow_mut());
        if crate::session::player_scripts::wanted(engine, session) {
            crate::session::player_scripts::start_on_client(lua, engine).map_err(|error| error.to_string())?;
        }
    }
    let defaults = side == Side::Server && crate::session::player_scripts::wanted(engine, session);
    if defaults {
        crate::session::player_scripts::prepare(engine);
    }
    let begun = if boots {
        crate::session::loopback::boot(lua, engine, side)?;
        idle_begun(lua, engine)?
    } else {
        begin_run_as(lua, engine, args, false, Some(side))?
    };
    // (a server puts them into StarterPlayerScripts after its scripts' first resumption and the deferred work it left)
    if defaults && crate::session::player_scripts::insert(engine) {
        scheduler::flush_deferred(lua, engine).map_err(|error| error.to_string())?;
    }
    Ok(begun)
}

/// A side with no harness of its own: a call that has finished
fn idle_begun(lua: &Lua, engine: &Rc<Engine>) -> Result<Begun, String> {
    let function = lua.create_action(c"", |_, _| Ok(())).map_err(|error| error.to_string())?;
    let call = crate::session::lua::globals::call(lua, engine, function, LuaMultiValue::new()).map_err(|error| error.to_string())?;
    Ok(Begun { harness_call: call, harness: PathBuf::new(), checkpoint: Rc::new(Checkpoint::default()), starting: crate::session::timing::start("harness start"), framed: None })
}

/// The harness mounted and started, up to its first yield, or, when `park`, up to its checkpoint
/// (Context.Checkpoint) when it calls it before that: then nothing after the call has run, not even
/// the deferred flush that follows a harness's first resumption.
#[doc(hidden)]
pub fn begin_run(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, park: bool) -> Result<Begun, String> {
    begin_run_as(lua, engine, args, park, None)
}

/// [`begin_run`] of a loopback run's `side` (its part of the harness), or of a plain run (None)
fn begin_run_as(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, park: bool, side: Option<crate::session::loopback::Side>) -> Result<Begun, String> {
    let lua_error = |error: LuaError| error.to_string();
    let starting = crate::session::timing::start("harness start");
    let harness = std::path::absolute(&args.harness).map_err(|e| format!("{}: {e}", args.harness))?;
    let module = mount_harness(lua, engine, &harness, args.harness_text.as_deref())?;
    // (the harness's own modules: their records are its own, lua/modules.rs private_realm)
    modules::mark_harness_tree(engine, module);
    // The harness and its containers belong to the initial tree. Server setup starts with the script's own writes.
    if side == Some(crate::session::loopback::Side::Server) && let Some(server) = engine.loopback() {
        server.bridge.ranks.borrow_mut().start_setup();
    }
    let checkpoint = Rc::new(Checkpoint::default());
    checkpoint.park.set(park);
    checkpoint.host_clock.set(args.host_clock);
    checkpoint.mouse.set(args.mouse);
    *checkpoint.late.borrow_mut() = Late::of(args);
    let shared = engine.lua.borrow().shared.clone().ok_or("no shared globals")?;
    // (one line, as it was: error positions name its line 1; Arm notes the harness's thread. The
    // Context is made once the harness says which it gets: with Prepare, one without the command's
    // fields until Prepare has returned and the checkpoint passed, when Fill gives it them)
    let runner: LuaFunction = lua
        .load("=r-interface.record",
            "local Require, Module, MakeContext, Fill, Arm, Side, Adopt, Vm = ... \
             Arm() \
             local Harness = Require(Module, nil, Vm) \
             if Side ~= nil then \
             assert(type(Harness) == 'table' and (Harness.Server ~= nil or Harness.Client ~= nil), 'a loopback harness returns { Server = function(Context) or { Prepare, Run }, Client = function(Context) or { Prepare, Run } } (either may be left out)') \
             Harness = Harness[Side] \
             if Harness == nil then return end \
             end \
             if type(Harness) == 'table' and Harness.Prepare ~= nil then \
             local Prepare, Run = Harness.Prepare, Harness.Run \
             assert(type(Prepare) == 'function' and type(Run) == 'function', 'a record harness with Prepare returns { Prepare = function(Context), Run = function(Context) }') \
             local Context = MakeContext(true) \
             local Checkpoint = Context.Checkpoint \
             Adopt(Prepare) \
             Prepare(Context) \
             Checkpoint() \
             Fill(Context) \
             Adopt(Run) \
             return Run(Context) \
             end \
             if type(Harness) == 'table' then Harness = Harness.Run end \
             assert(type(Harness) == 'function', 'a record harness returns function(Context) or { Run = function(Context) }') \
             Adopt(Harness) \
             return Harness(MakeContext(false))",
        )
        .map_err(lua_error)?;
    runner.set_environment(&shared).map_err(lua_error)?;
    let make_context = {
        let (engine, checkpoint) = (engine.clone(), checkpoint.clone());
        lua.create_scalar(c"", move |lua, input| {
            let split = LuaValue::argument::<bool>(input, 0)?;
            checkpoint.split.set(split);
            let context = context_table(lua, &engine, &checkpoint, split)?;
            if split {
                // (HostCall is r-engine's without a host too, where it is nil)
                let host_call = std::iter::once(Ok("HostCall".to_string()));
                *checkpoint.members.borrow_mut() = context.pairs()?.into_iter().map(|(name, _)| name.to_str()).chain(host_call).collect::<LuaResult<_>>()?;
            }
            Ok(context)
        })
        .map_err(lua_error)?
    };
    let fill = {
        let checkpoint = checkpoint.clone();
        lua.create_action(c"", move |lua, input| {
            let context = LuaValue::argument::<LuaTable>(input, 0)?;
            fill_context(lua, &context, &checkpoint.late.borrow(), &checkpoint.members.borrow())
        }).map_err(lua_error)?
    };
    let require: LuaFunction = engine.prelude().exports.read("Require").map_err(lua_error)?;
    let module_value = instance_value(lua, engine, module).map_err(lua_error)?;
    // (the VM the harness runs in and the context its thread carries, from before its module is required: at `--identity 4` in
    // play the Studio VM and identity 4 from the chunk's first line, as the command bar runs its code; lua/vms.rs)
    let owner = crate::session::lua::vms::harness_owner(engine);
    // (Studio's own code finds what a playtest's DataModel holds for it from the start: services/studio_view.rs)
    crate::session::services::studio_view::make_start(engine);
    // (in the game's VM, the harness's own realm: its module and those of its tree are its alone, lua/modules.rs private_realm)
    let vm = match crate::session::lua::vms::harness_vm(engine) {
        crate::session::lua::vms::Vm::Game => crate::session::lua::modules::private_realm_value(),
        vm => crate::session::lua::vms::to_lua(lua, vm).map_err(lua_error)?,
    };
    // (the harness's thread is the harness's from its first line: its globals an environment of the mounted harness module in its
    // realm, before anything of the harness's export is looked up, so what a metatable of it runs while the runner selects the entry
    // (an __index for a side, Prepare or Run) runs as the harness's, its scheduled requires included. Adopt then gives each entry's
    // call that entry's own environment)
    let harness_vm = crate::session::lua::vms::harness_vm(engine);
    let arm = {
        let (checkpoint, engine) = (checkpoint.clone(), engine.clone());
        lua.create_action(c"", move |lua, _| {
            let thread = lua.current_thread()?;
            let globals = modules::environment_with(lua, &engine, module, harness_vm, harness_vm == crate::session::lua::vms::Vm::Game)?;
            crate::session::scripts::set_thread(lua, &thread, Some(&globals), owner);
            *checkpoint.harness.borrow_mut() = Some(thread);
            Ok(())
        })
        .map_err(lua_error)?
    };
    checkpoint.armed.set(true);
    let parked = checkpoint.clone();
    let side_value = match side {
        Some(crate::session::loopback::Side::Server) => LuaValue::String(lua.create_string("Server").map_err(lua_error)?),
        Some(crate::session::loopback::Side::Client) => LuaValue::String(lua.create_string("Client").map_err(lua_error)?),
        None => LuaValue::Nil,
    };
    // (the harness's thread reads the environment of the entry it runs as its globals, as a client's job reads its own: scripts.rs.
    // The entry the run selected, whatever the harness's shape (a function, { Prepare, Run }, a loopback side's either), just before
    // it runs, so the thread and those it makes are the harness's own: their scheduled requires (lua/builtins.rs push_requiring_env)
    // are its. At `--identity 4` it carries the harness's owner tag, so it and what it
    // makes hold identity 4's capabilities: scripts.rs HARNESS, in a play run in the Studio VM: lua/vms.rs)
    let adopt = lua.create_action(c"", move |lua, input| {
        let entry = LuaValue::argument::<LuaFunction>(input, 0)?;
        let globals = entry.environment().ok();
        if globals.is_some() || owner != 0 {
            crate::session::scripts::set_thread(lua, &lua.current_thread()?, globals.as_ref(), owner);
        }
        Ok(())
    })
    .map_err(lua_error)?;
    let arguments = LuaMultiValue::from_iter([
        LuaValue::Function(require),
        module_value,
        LuaValue::Function(make_context),
        LuaValue::Function(fill),
        LuaValue::Function(arm),
        side_value,
        LuaValue::Function(adopt),
        vm,
    ]);
    // Output may already be streaming. Write the line on the failing side's clock, in order with the scripts' lines.
    // LogService still gets it when the runner checks the outcome, so running scripts see no new messages.
    let outcome = lua.create_table().map_err(lua_error)?;
    let side = engine.clone();
    let report = lua.create_action(c"", move |_, input| {
        let message = LuaValue::argument::<String>(input, 0)?;
        let trace = LuaValue::argument::<Option<String>>(input, 1)?;
        Engine::write_output(&mut side.state.borrow_mut(), "error", message, trace);
        Ok(())
    })
    .map_err(lua_error)?;
    outcome.put("Report", report).map_err(lua_error)?;
    let harness_call = call_with_outcome(lua, engine, runner, arguments, outcome, || !parked.parked.get()).map_err(lua_error)?;
    if !checkpoint.parked.get() {
        checkpoint.armed.set(false);
    }
    Ok(Begun { harness_call, harness, checkpoint, starting, framed: None })
}

/// The rest of a run [`begin_run`] started: the harness goes on from its checkpoint when it was
/// parked there (then the deferred flush its first resumption ends with), then frame 0 and the frames.
#[doc(hidden)]
pub fn finish_run(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, recorder: Option<&dyn FrameSampler>, begun: Begun) -> Result<Ran, String> {
    let lua_error = |error: LuaError| error.to_string();
    let Begun { harness_call, harness, checkpoint, starting, framed } = begun;
    // (a prepared run's start is timed from here: what it ran ahead is not this command's)
    let starting = if checkpoint.parked.get() { crate::session::timing::start("harness start") } else { starting };
    // (frames before the harness's start, a loopback server's while it held the join, ran nothing of the harness: what it deferred
    // and the recording's first sample are still to come. A client that never joined has no frame to sample)
    let ahead = framed.is_some() && (checkpoint.parked.get() || engine.loopback().is_some_and(|endpoint| !endpoint.bridge.joined.get()));
    let mut steps = Steps::default();
    if let Some(framed) = framed {
        // (parked between frames: frame 0 and the frames up to the checkpoint ran ahead; the harness
        // goes on before the next frame, as in a run from the start. Reset the wall-clock cap so a
        // prepared run that sat parked before this job arrived gets the job's full cap.)
        let was_parked = checkpoint.parked.replace(false);
        steps = framed;
        if was_parked {
            steps.started = std::time::Instant::now();
            wall_cap_from(engine, Some(steps.started));
        }
    } else if checkpoint.parked.get() {
        checkpoint.parked.set(false);
        wall_cap_from(engine, Some(steps.started));
        let thread = checkpoint.harness.borrow().clone().ok_or("no harness thread")?;
        scheduler::resume(lua, engine, &thread, LuaMultiValue::new());
        checkpoint.armed.set(false);
        scheduler::flush_deferred(lua, engine).map_err(lua_error)?;
    }
    if !ahead {
        if let CallOutcome::Failed(message, trace) = harness_call.outcome().map_err(lua_error)? {
            engine.log_harness_error(&message, trace);
            // (an error the harness raised once the run's wall-clock cap had come, a capped Context.HostCall's or a VM's the cap
            // stopped, is the cap ending the run: its failure is the cap's, recorded where the frames look at the cap, not the error
            // it raised in the script. Taken as the failure, the run's summary named the call's error while the process's cap
            // thread, at the same deadline, names the cap: which of the two came first was the scheduler's choice.)
            if wall_cap_exceeded(engine, args, steps.started).is_none() {
                steps.fail(message);
            }
        }
        scheduler::flush_deferred(lua, engine).map_err(lua_error)?;
        if let Some(recorder) = recorder {
            let sampled = crate::session::loopback::recorded(engine);
            crate::session::timing::time("recorder: first walk", || crate::session::luau_profile::engine_step("recorder", || recorder.sample(&sampled, steps.stepped)));
        }
    }
    starting.stop();
    crate::session::luau_profile::mark_frames();
    step_frames(lua, engine, args, recorder, &checkpoint, &mut steps, false)?;
    if steps.code == 0 {
        // (the last frame's work may have passed one too)
        guard_stops(engine, args, &mut steps);
    }
    if steps.status == "ok" {
        match harness_call.outcome().map_err(lua_error)? {
            CallOutcome::Pending => steps.status = "yielded".into(),
            CallOutcome::Failed(message, trace) => {
                engine.log_harness_error(&message, trace);
                steps.fail(message);
            }
            _ => {}
        }
    }
    let done = engine.state.borrow().output.done;
    let Steps { status, failure, stepped, code, .. } = steps;
    // (a failed run exits as a failed command does; a guard that stopped it keeps its own code)
    let code = if code == 0 && status == "error" { EXIT_RUN_ERROR } else { code };
    Ok(Ran { status, failure, frames: stepped, harness, checkpoint: checkpoint.reached.get(), split: checkpoint.split.get(), framed: checkpoint.framed.get(), code, done, unchecked: checkpoint.unchecked.borrow().clone() })
}

/// Where a run's frames are: the frames stepped, the next one's index in the schedule and the moment
/// of the last, and how it is going.
#[derive(Clone)]
pub(crate) struct Steps {
    stepped: u32,
    next: usize,
    previous: f64,
    started: std::time::Instant,
    status: String,
    failure: Option<String>,
    code: i32,
}

impl Default for Steps {
    fn default() -> Steps {
        Steps { stepped: 0, next: 0, previous: 0.0, started: std::time::Instant::now(), status: "ok".into(), failure: None, code: 0 }
    }
}

impl Steps {
    fn fail(&mut self, message: String) {
        self.status = "error".into();
        self.failure.get_or_insert(message);
    }
}

/// The harness parked between frames at Context.FrameCheckpoint goes on: before the next frame, in a
/// run from the start and in a prepared run's job alike.
fn resume_between(lua: &Lua, engine: &Rc<Engine>, checkpoint: &Checkpoint) -> Result<(), String> {
    checkpoint.between.set(false);
    let thread = checkpoint.harness.borrow().clone().ok_or("no harness thread")?;
    scheduler::resume(lua, engine, &thread, LuaMultiValue::new());
    scheduler::flush_deferred(lua, engine).map_err(|error| error.to_string())
}

/// Whether one of the run's own guards stops it after frame `steps.stepped`, which then failed with that guard's exit code: looked
/// at before every frame and once more after the last, so that no run that passed one ends as if it had not
fn guard_stops(engine: &Rc<Engine>, args: &RecordArgs, steps: &mut Steps) -> bool {
    // a per-run wall-clock cap (used by `--batch` so one hung job fails alone without hanging the batch)
    if let Some(cap) = wall_cap_exceeded(engine, args, steps.started) {
        let message = format!("after frame {}: reached wall-clock cap ({cap:.1} s)", steps.stepped);
        engine.output("error", message.clone(), None);
        steps.fail(message);
        steps.code = crate::session::watchdog::EXIT_CAP;
        return true;
    }
    // per-run output byte cap (used by `--batch` so a runaway printing job stops early)
    if engine.state.borrow().output.cap_exceeded
        || engine.peer_server().is_some_and(|(_, s)| s.state.borrow().output.cap_exceeded)
        || engine.peer.borrow().as_ref().is_some_and(|link| link.others.iter().any(|other| other.engine.state.borrow().output.cap_exceeded))
    {
        steps.fail("output exceeded per-job output cap".into());
        steps.code = crate::session::watchdog::EXIT_CAP;
        return true;
    }
    // script timeouts that stop the run (watchdog.rs)
    if let Some(message) = timeouts_stop(engine, steps.stepped) {
        engine.output("error", message.clone(), None);
        steps.fail(message);
        steps.code = crate::session::watchdog::EXIT_SCRIPT_TIMEOUTS;
        return true;
    }
    false
}

/// The frames of `args`' schedule from `steps.next`, each sampled by `recorder`, until the schedule
/// ends, a script prints `@done`, a frame fails or script timeouts stop the run; with `stop_between`
/// (a run prepared ahead) also where the harness parks between frames: then true.
fn step_frames(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, recorder: Option<&dyn FrameSampler>, checkpoint: &Checkpoint, steps: &mut Steps, stop_between: bool) -> Result<bool, String> {
    let schedule = args.frame_schedule();
    let mut ended = true;
    // (whether the last frame stepped wrote no property and moved no instance: what the engine's steps catch up on each frame, a
    // part's place in its index or a held assembly, is then where the next frame would leave it)
    let versions = |engine: &Rc<Engine>| {
        let state = engine.state.borrow();
        (state.dom.write_version, state.dom.structure_version)
    };
    let mut quiet = false;
    while steps.next < schedule.len() {
        if checkpoint.between.get() {
            if stop_between {
                return Ok(true);
            }
            resume_between(lua, engine, checkpoint)?;
            // (the harness ran between frames: what it wrote is for the next frame to take in)
            quiet = false;
        }
        // a script printed `@done` (crate::session::output::DONE): the run ends with the frame it was printed in
        if engine.state.borrow().output.done {
            ended = false;
            break;
        }
        // Context.Advance: the frames of its wait that would do nothing are skipped (scheduler.rs skip_idle), but a recording samples each
        if recorder.is_none() && quiet {
            let deltas = schedule.moments_from(steps.next).scan(steps.previous, |previous, at| Some(at - std::mem::replace(previous, at)));
            let skipped = scheduler::skip_idle(lua, engine, deltas) as usize;
            if skipped > 0 {
                steps.next += skipped;
                steps.previous = schedule.at(steps.next - 1);
                steps.stepped = steps.next as u32;
                continue;
            }
        }
        let at = schedule.at(steps.next);
        let frame = steps.next as u32 + 1;
        let delta = at - steps.previous;
        steps.previous = at;
        steps.next += 1;
        if guard_stops(engine, args, steps) {
            return Ok(false);
        }
        // a service's job whose client has gone: nobody waits for the rest of it
        if crate::session::watchdog::caller_gone() {
            let message = format!("after frame {}: {}", steps.stepped, crate::session::watchdog::CALLER_GONE);
            engine.output("error", message.clone(), None);
            steps.fail(message);
            steps.code = crate::session::watchdog::EXIT_ORPHANED;
            return Ok(false);
        }
        let before = versions(engine);
        if let Err(error) = crate::session::timing::time("frames: step", || scheduler::step(lua, engine, Some(delta))) {
            let message = format!("frame {frame}: {}", scheduler::error_message(&error));
            engine.output("error", message.clone(), None);
            steps.fail(message);
            return Ok(false);
        }
        quiet = versions(engine) == before;
        if let Some(recorder) = recorder {
            let sampled = crate::session::loopback::recorded(engine);
            // (a session's client its harness let go: its recording ends at its last frame)
            if !quit_session(engine, &sampled) {
                crate::session::timing::time("frames: sample", || crate::session::luau_profile::engine_step("recorder", || recorder.sample(&sampled, frame)));
            }
        }
        steps.stepped = frame;
    }
    if ended && checkpoint.between.get() {
        if stop_between {
            return Ok(true);
        }
        resume_between(lua, engine, checkpoint)?;
    }
    Ok(false)
}

/// Whether `sampled`, the client a session of several clients records, has left it (Context.Leave): it steps no more
fn quit_session(engine: &Rc<Engine>, sampled: &Rc<Engine>) -> bool {
    let session = engine.peer.borrow().as_ref().is_some_and(|link| !link.others.is_empty());
    session && sampled.loopback().is_some_and(|endpoint| endpoint.side == crate::session::loopback::Side::Client && endpoint.bridge.left.get())
}

/// A run being prepared ahead (record/prepare.rs) whose harness yielded before any checkpoint: frame 0
/// and its frames until it parks between frames at Context.FrameCheckpoint (Err: it did not, or the
/// run failed first). A recording does not park between frames.
#[doc(hidden)]
pub fn advance_to_frame_checkpoint(lua: &Lua, engine: &Rc<Engine>, args: &RecordArgs, begun: &mut Begun) -> Result<(), String> {
    let lua_error = |error: LuaError| error.to_string();
    match begun.harness_call.outcome().map_err(lua_error)? {
        CallOutcome::Pending => {}
        _ => return Err("the harness ended before a checkpoint".into()),
    }
    scheduler::flush_deferred(lua, engine).map_err(lua_error)?;
    let mut steps = Steps::default();
    let parked = step_frames(lua, engine, args, None, &begun.checkpoint, &mut steps, true)?;
    if !parked || steps.status != "ok" {
        return Err("the harness has no checkpoint before its run ends".into());
    }
    if !matches!(begun.harness_call.outcome().map_err(lua_error)?, CallOutcome::Pending) {
        return Err("the harness ended at its frame checkpoint".into());
    }
    begun.checkpoint.parked.set(true);
    begun.framed = Some(steps);
    Ok(())
}

/// The run's wall-clock cap (`--max-wall-seconds`) counts from `started` in its VMs' watches (a loopback run's server's
/// too), or, with None, not at all while the run is parked for a job to come (record/prepare.rs): a parked run that
/// kept the deadline of its start would be stopped by its own idle time.
#[doc(hidden)]
pub fn wall_cap_from(engine: &Rc<Engine>, started: Option<std::time::Instant>) {
    let set = |timeout: Option<crate::session::watchdog::ScriptTimeout>| {
        if let Some(timeout) = timeout {
            match started {
                Some(started) => timeout.run_started(started),
                None => timeout.run_parked(),
            }
        }
    };
    set(engine.state.borrow().sched.timeout.clone());
    if let Some((_, server)) = engine.peer_server() {
        set(server.state.borrow().sched.timeout.clone());
    }
    for (_, other) in engine.other_clients() {
        set(other.state.borrow().sched.timeout.clone());
    }
}

thread_local! {
    /// Only on a dedicated `--batch` worker, for its entire lifetime. All workers share the same host clock origin.
    static BATCH_STARTED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    /// When the runs this thread starts count their wall-clock cap from ([`JobStart`])
    static JOB_STARTED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// While it lives, the runs this thread starts count their wall-clock cap (watchdog.rs, a VM's deadline) from `started`: a `--batch`
/// job's, when its worker took it, a command's, its start (setup included); without one, from when the engine has started
#[doc(hidden)]
pub struct JobStart(#[doc(hidden)] pub Option<std::time::Instant>);

impl JobStart {
    #[doc(hidden)]
    pub fn begin(started: std::time::Instant) -> JobStart {
        JobStart(JOB_STARTED.with(|cell| cell.replace(Some(started))))
    }
}

impl Drop for JobStart {
    fn drop(&mut self) {
        JOB_STARTED.with(|cell| cell.set(self.0));
    }
}

/// The start [`JobStart`] gives this thread's runs
fn job_started() -> Option<std::time::Instant> {
    JOB_STARTED.with(std::cell::Cell::get)
}

/// The run's setup is done: a wall-clock cap that came during it stops the run now (its watches stop: every script safepoint
/// raises, and the run ends with the cap's code, watchdog.rs), not a setup later
fn wall_cap_looked_at(engine: &Rc<Engine>) {
    let look = |timeout: Option<crate::session::watchdog::ScriptTimeout>| {
        if let Some(timeout) = timeout {
            let _ = timeout.wall_exceeded();
        }
    };
    look(engine.state.borrow().sched.timeout.clone());
    if let Some((_, server)) = engine.peer_server() {
        look(server.state.borrow().sched.timeout.clone());
    }
    for (_, other) in engine.other_clients() {
        look(other.state.borrow().sched.timeout.clone());
    }
}

/// The run's cap when its setup took all of it (its watches, either side's and every client's, past their deadline: [`wall_cap_looked_at`])
fn cap_spent_in_setup(engine: &Rc<Engine>, args: &RecordArgs) -> Option<f64> {
    let cap = args.max_wall_seconds.filter(|&seconds| seconds > 0.0)?;
    let spent = |timeout: Option<crate::session::watchdog::ScriptTimeout>| timeout.is_some_and(|timeout| timeout.wall_exceeded());
    let spent = spent(engine.state.borrow().sched.timeout.clone())
        || engine.peer_server().is_some_and(|(_, server)| spent(server.state.borrow().sched.timeout.clone()))
        || engine.other_clients().iter().any(|(_, other)| spent(other.state.borrow().sched.timeout.clone()));
    spent.then_some(cap)
}

/// Whether this run (or either side of a loopback run) hit its per-run wall-clock cap (`--max-wall-seconds`).
fn wall_cap_exceeded(engine: &Rc<Engine>, args: &RecordArgs, started: std::time::Instant) -> Option<f64> {
    let cap = args.max_wall_seconds.filter(|&seconds| seconds > 0.0)?;
    let exceeded = started.elapsed().as_secs_f64() >= cap
        || engine.state.borrow().sched.timeout.as_ref().is_some_and(|t| t.wall_exceeded())
        || engine.peer_server().is_some_and(|(_, s)| s.state.borrow().sched.timeout.as_ref().is_some_and(|t| t.wall_exceeded()))
        || engine.peer.borrow().as_ref().is_some_and(|link| link.others.iter().any(|other| other.engine.state.borrow().sched.timeout.as_ref().is_some_and(|t| t.wall_exceeded())));
    exceeded.then_some(cap)
}

/// The failure of a run its script timeouts stop after frame `stepped` (watchdog.rs `ScriptTimeout::stopped`)
fn timeouts_stop(engine: &Rc<Engine>, stepped: u32) -> Option<String> {
    // (a loopback run stops at the third timeout of either side's VM)
    if let Some((_, server)) = engine.peer_server()
        && let Some(why) = server
            .state
            .borrow()
            .sched
            .timeout
            .clone()
            .filter(|t| !t.wall_exceeded() && !t.output_capped())
            .and_then(|timeout| timeout.stopped())
    {
        return Some(format!("after frame {stepped}: the server: {why}"));
    }
    // (a session's other clients: the third timeout of any of their VMs, named by its player's user id)
    if let Some(link) = engine.peer.borrow().as_ref() {
        for other in &link.others {
            let stopped = other.engine.state.borrow().sched.timeout.clone().filter(|t| !t.wall_exceeded() && !t.output_capped()).and_then(|timeout| timeout.stopped());
            if let Some(why) = stopped {
                return Some(format!("after frame {stepped}: client {}: {why}", other.engine.options.profile.identity.user_id()));
            }
        }
    }
    let timeout = engine.state.borrow().sched.timeout.clone()?;
    if timeout.wall_exceeded() || timeout.output_capped() {
        return None;
    }
    timeout.stopped().map(|why| format!("after frame {stepped}: {why}"))
}

/// The harness's module name and the directory holding its own modules: `Foo.luau` is `Foo` with
/// the `Foo/` directory beside it (when there is one), `Foo/init.luau` is `Foo` with `Foo/`.
pub fn harness_layout(path: &std::path::Path) -> (String, Option<PathBuf>) {
    let (stem, parent) = harness_stem(path);
    if stem.eq_ignore_ascii_case("init") {
        return (harness_name(path), Some(parent));
    }
    let beside = parent.join(&stem);
    crate::session::files::note(&beside);
    let children = beside.is_dir().then_some(beside);
    (stem, children)
}

/// A harness path's file name without `.luau` or `.lua`, and its directory
fn harness_stem(path: &std::path::Path) -> (String, PathBuf) {
    let stem = path.file_name().map(|n| n.to_string_lossy().trim_end_matches(".luau").trim_end_matches(".lua").to_string()).unwrap_or_else(|| "Harness".into());
    (stem, path.parent().map(std::path::Path::to_path_buf).unwrap_or_default())
}

/// The harness's module name alone ([`harness_layout`]'s, with nothing looked for on disk)
fn harness_name(path: &std::path::Path) -> String {
    let (stem, parent) = harness_stem(path);
    if stem.eq_ignore_ascii_case("init") { parent.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Harness".into()) } else { stem }
}

/// The harness as a ModuleScript under `ReplicatedStorage.RInterfaceFixtures` (requires reach the
/// project through services, as a fixture's do), with its own modules as children
/// ([`harness_layout`]), so it can require them through `script`.
///
/// With `text` (a `--batch` job's `harness`) the module holds that text and `path` only names it, as the file of that
/// text would: no file is read or looked for beside it, and the module is no file's (it has no source path, so its
/// bytecode is kept by its text alone and the run's history lists no file for it).
fn mount_harness(lua: &Lua, engine: &Rc<Engine>, path: &std::path::Path, text: Option<&[u8]>) -> Result<crate::session::InstanceId, String> {
    let (source, name, children) = match text {
        Some(text) => (text.to_vec(), harness_name(path), None),
        None => {
            crate::session::files::note(path);
            // (a loopback run's two sides load the one compile of it)
            let source = if engine.loopback().is_some() { modules::read_kept(&path.to_string_lossy()) } else { std::fs::read(path) };
            let source = source.map_err(|e| format!("{}: {e}", path.display()))?;
            let (name, children) = harness_layout(path);
            (source, name, children)
        }
    };
    injected::planned(lua, &source, &engine.reflection).map_err(|error| error.to_string())?;
    let game = engine.world().game;
    let storage = services::get_service(engine, game, "ReplicatedStorage").map_err(|_| "ReplicatedStorage")?;
    let module = {
        let reflection = &engine.reflection;
        let hooks = engine.hooks.borrow();
        let mut state = engine.state.borrow_mut();
        let folder = match state.dom.find_child(storage, b"RInterfaceFixtures") {
            Some(folder) => folder,
            None => {
                let folder = core::create_named(&mut state, reflection, reflection.class_id("Folder").expect("Folder"), "RInterfaceFixtures");
                core::set_parent(&mut state, reflection, &hooks, folder, Some(storage)).map_err(|e| e.message)?;
                folder
            }
        };
        let module = core::create(&mut state, reflection, reflection.class_id("ModuleScript").expect("ModuleScript"));
        core::raw_set_silent(&mut state, reflection, module, K::Name as NameId, Value::String(Str::from(name)));
        state.dom.at_mut(module).set_source(Some(Rc::from(source.as_slice())));
        core::set_parent(&mut state, reflection, &hooks, module, Some(folder)).map_err(|e| e.message)?;
        if text.is_none() {
            state.dom.at_mut(module).set_source_path(Some(Rc::from(path.to_string_lossy().as_ref())));
        }
        module
    };
    if let Some(directory) = children {
        project::mount_children(engine, &directory.to_string_lossy(), module);
    }
    Ok(module)
}

/// The harness's `Context`: the command's fields, Seconds, Fps (all but in a harness's Prepare,
/// `split`: [`fill_context`] adds them after it), StandIn, ReadSource, Checkpoint and Mount.
fn context_table(lua: &Lua, engine: &Rc<Engine>, checkpoint: &Rc<Checkpoint>, split: bool) -> LuaResult<LuaTable> {
    let context = if split {
        lua.create_table()?
    } else {
        let late = checkpoint.late.borrow();
        let context = match &late.context {
            Some(fields) => match lua.from_json_plain(fields)? {
                LuaValue::Table(table) => table,
                _ => lua.create_table()?,
            },
            None => lua.create_table()?,
        };
        context.put("Seconds", late.seconds)?;
        context.put("Fps", late.fps)?;
        context
    };
    context.put("Label", lua.create_action(c"Label", |lua, args| crate::session::lua::globals::in_engine::Labels::set(lua, LuaValue::argument(args, 0)?))?)?;
    let e = engine.clone();
    context.put(
        "StandIn",
        lua.create_action(c"", move |_, input| {
            let module = input.first().cloned().unwrap_or_default();
            let source = LuaValue::argument::<LuaString>(input, 1)?;
            let Some(module) = engine_lua::instance_id(&module) else { return Err(LuaError::message("StandIn: a ModuleScript expected")) };
            if !e.reflection.is_a(e.state.borrow().dom.at(module).class, "ModuleScript") {
                return Err(LuaError::message("StandIn: a ModuleScript expected"));
            }
            engine_lua::modules::replace_source(&e, module, &source.bytes().expect("live string")).map_err(LuaError::message)
        })?,
    )?;
    // Context.ReadSource(Script): a Script's, LocalScript's or ModuleScript's source text, the bytes and errors of a read of its
    // Source by code allowed to make one (lua/modules.rs read_source), whatever the harness's identity: a client refuses a game
    // script's (identity 2's) Source, and this is how a harness passes what it reads to code it calls. The Rust answers the text
    // or what went wrong; the engine Luau around it raises that at the harness's line, as the property's read does.
    let (e, container) = (engine.clone(), engine.reflection.class_id("LuaSourceContainer"));
    let read = lua.create_function(c"", move |lua, input| {
        use crate::luau::Scalar;
        let (v0, v1) = (|| -> LuaResult<_> {
            let script = input.first().cloned().unwrap_or_default();
            let script = engine_lua::instance_id(&script).filter(|&id| container.is_some_and(|container| e.reflection.class(e.state.borrow().dom.at(id).class).is_a(container)));
            let Some(script) = script else { return Ok((LuaValue::Nil, Some("Context.ReadSource: a Script, LocalScript or ModuleScript expected".to_string()))) };
            match modules::read_source(&e, script) {
                Ok(text) => Ok((LuaValue::String(lua.create_string(text.as_deref().unwrap_or_default())?), None)),
                Err(problem) => Ok((LuaValue::Nil, Some(problem))),
            }
        })()?;
        Ok(LuaMultiValue::from([v0.value(lua)?, v1.value(lua)?]))
    })?;
    let chunk = modules::load_tiny_engine_luau(
        lua,
        engine,
        "local Read = ... return function(Script) local Text, Problem = Read(Script) if Problem then error(Problem, 2) end return Text end",
        "=r-engine.readsource",
        None,
    )?;
    context.put("ReadSource", crate::session::cost::engine_luau(lua, chunk)?.call_one(&[read.into()])?)?;
    // Context.Checkpoint(): what the harness did so far is the same for every run with these
    // arguments, so a service may run it ahead of the job and go on from here (record/prepare.rs).
    // Anywhere but on the harness's own thread before it first yields it does nothing.
    let check = {
        let checkpoint = checkpoint.clone();
        lua.create_scalar(c"", move |lua, _| {
            let own = checkpoint.harness.borrow().as_ref().is_some_and(|thread| thread.state() == lua.state());
            if !checkpoint.armed.get() || !own {
                return Ok(false);
            }
            // (the first call only)
            if checkpoint.reached.replace(true) {
                return Ok(false);
            }
            *checkpoint.unchecked.borrow_mut() = crate::session::files::unchecked();
            checkpoint.parked.set(checkpoint.park.get());
            Ok(checkpoint.park.get())
        })?
    };
    // (parked or not, the call is the same Lua calls: a yield where the harness parks, a function that
    // returns where it does not; a yield the harness cannot make there, inside a metamethod say, leaves
    // the run unparked)
    let raw_yield: LuaFunction = lua.globals()?.read::<LuaTable>("coroutine")?.read("yield")?;
    let pass = lua.create_action(c"", |_, _| Ok(()))?;
    let missed = {
        let checkpoint = checkpoint.clone();
        lua.create_action(c"", move |_, _| {
            checkpoint.parked.set(false);
            Ok(())
        })?
    };
    let chunk = modules::load_tiny_engine_luau(
        lua,
        engine,
        "local Check, Yield, Pass, Missed = ... return function() if not pcall(if Check() then Yield else Pass) then Missed() end end",
        "=r-engine.checkpoint",
        None,
    )?;
    let function: LuaFunction = crate::session::cost::engine_luau(lua, chunk)?.call_one(&[check.into(), raw_yield.clone().into(), pass.into(), missed.into()])?.read()?;
    context.put("Checkpoint", function.clone())?;
    // Context.FrameCheckpoint(): Checkpoint for a setup that runs frames (a server's boot): on the
    // harness's own thread after it first yielded, the harness waits here and the run resumes it before
    // the next frame, in every run alike; a service may run it ahead up to there for the jobs with the
    // same `--fps` (record/prepare.rs). Before the first yield it is Checkpoint; elsewhere, and after
    // the first checkpoint, it does nothing.
    let between = {
        let checkpoint = checkpoint.clone();
        lua.create_scalar(c"", move |lua, _| {
            let own = checkpoint.harness.borrow().as_ref().is_some_and(|thread| thread.state() == lua.state());
            if !own || checkpoint.armed.get() || checkpoint.reached.replace(true) {
                return Ok(false);
            }
            *checkpoint.unchecked.borrow_mut() = crate::session::files::unchecked();
            checkpoint.between.set(true);
            checkpoint.framed.set(true);
            Ok(true)
        })?
    };
    let unparked = {
        let checkpoint = checkpoint.clone();
        lua.create_action(c"", move |_, _| {
            checkpoint.between.set(false);
            Ok(())
        })?
    };
    let framed = modules::load_tiny_engine_luau(
        lua,
        engine,
        "local Armed, Before, Between, Yield, Unparked = ... \
         return function() if Armed() then return Before() end if Between() and not pcall(Yield) then Unparked() end end",
        "=r-engine.framecheckpoint",
        None,
    )?;
    let armed = {
        let checkpoint = checkpoint.clone();
        lua.create_scalar(c"", move |lua, _| Ok(checkpoint.armed.get() && checkpoint.harness.borrow().as_ref().is_some_and(|thread| thread.state() == lua.state())))?
    };
    let function: LuaFunction = crate::session::cost::engine_luau(lua, framed)?.call_one(&[armed.into(), function.into(), between.into(), raw_yield.into(), unparked.into()])?.read()?;
    context.put("FrameCheckpoint", function)?;
    // Context.TraceWrites(Properties?, Depth?, Root?): the Luau call site of every hierarchy change and of
    // writes to the listed properties, read through the returned Drain() (trace.rs)
    let e = engine.clone();
    context.put(
        "TraceWrites",
        lua.create_scalar(c"", move |lua, input| {
            let properties = LuaValue::argument::<Option<Vec<String>>>(input, 0)?;
            let depth = LuaValue::argument::<Option<usize>>(input, 1)?;
            let root = LuaValue::argument::<Option<LuaValue>>(input, 2)?;
            let root = root.as_ref().and_then(engine_lua::instance_id);
            crate::session::trace::install(lua, &e, properties.unwrap_or_default(), depth.unwrap_or(3), root)
        })?,
    )?;
    // Context.Census(Depth?): live threads, connections, handler runs, pending resumptions and instances by
    // where they came from, read through the returned Take(Collect?) (census.rs)
    let e = engine.clone();
    context.put(
        "Census",
        lua.create_scalar(c"", move |lua, input| {
            let depth = LuaValue::argument::<Option<usize>>(input, 0)?;
            crate::session::census::install(lua, &e, depth.unwrap_or(2))
        })?,
    )?;
    // Context.ProfilePhase(Name): names the phase of the Luau profiles (R_INTERFACE_LUAU_PROFILE, R_INTERFACE_LUAU_ALLOC_PROFILE)
    // from here on, the first segment of each stack: `startup` before the first reply, `frames` after it
    context.put(
        "ProfilePhase",
        lua.create_action(c"", |_, input| {
            let name = LuaValue::argument::<String>(input, 0)?;
            crate::session::luau_profile::set_phase(&name);
            Ok(())
        })?,
    )?;
    // Context.SetRandomSeed(Seed): the run's random seed from here on, as R_ENGINE_RANDOM_SEED sets it for the
    // whole run: math.random is reseeded with it and the next unseeded Random.new() starts its sequence
    // from it. A harness varies its runs by seed this way without a service per seed (the variable keys
    // a service); its Run calls it before the code that draws (a Prepare's draws are every run's).
    let e = engine.clone();
    context.put(
        "SetRandomSeed",
        lua.create_action(c"", move |_, input| {
            let seed = LuaValue::argument::<f64>(input, 0)?;
            if !seed.is_finite() {
                return Err(LuaError::message("Context.SetRandomSeed: a finite number expected"));
            }
            {
                let mut state = e.state.borrow_mut();
                state.sched.random_seed = seed;
                state.sched.unseeded_random = None;
                state.sched.studio_unseeded_random = None;
            }
            crate::session::lua::globals::randomseed(&e)
        })?,
    )?;
    // Context.Advance(Seconds): task.wait(Seconds) on the harness's own thread, inside a pcall too. Any other thread's call raises.
    // The run skips the frames of the wait that would do nothing, the clocks moved as if they had run (scheduler.rs skip_idle).
    let own = checkpoint.clone();
    let advance = crate::session::lua::globals::advance(lua, engine, move |lua| own.harness.borrow().as_ref().is_some_and(|thread| thread.state() == lua.state()))?;
    context.put("Advance", advance)?;
    // Context.WorkSeconds(): the script work charged so far, in seconds of Studio's time (the work clock's
    // charges, cost.rs), counted whether or not a frozen clock shows them: a run's own measure of how much
    // a frame did that is the same however fast the host is
    let e = engine.clone();
    context.put("WorkSeconds", lua.create_scalar(c"", move |_, _| Ok(e.state.borrow().sched.work_total()))?)?;
    // Context.HostElapsedSeconds(), in a run with `--host-clock` alone: the machine's own monotonic clock, in seconds from
    // the batch or process origin ([`host_start`]). Two reads give the real time between them, also before the first frame, where every clock
    // of the run's stands still. A read moves none of those clocks: it is charged as any call of the Context's, however much time
    // passed. A run whose clocks are kept or given back for a replay refuses it, so that both come out the same. Without the flag
    // nothing is made for it, not even its name: the string and the objects would be priced as the harness's work and move the
    // collector, and the run would no longer read what it did.
    if checkpoint.host_clock.get() {
        let e = engine.clone();
        let start = host_start();
        context.put(
            "HostElapsedSeconds",
            lua.create_scalar(c"", move |_, _| {
                if e.state.borrow().sched.clocks_replayed() {
                    return Err(LuaError::message("Context.HostElapsedSeconds: a run whose clocks are kept for a replay, or replayed, never reads the machine's clock"));
                }
                // (a run prepared ahead read it long before its job came: one that did before its checkpoint is not kept)
                crate::session::files::note_unchecked("Context.HostElapsedSeconds was called");
                Ok(start.elapsed().as_secs_f64())
            })?,
        )?;
    }
    // Context.Pointer(X, Y) and Context.Button(Name, Down), in a run with `--mouse` alone (a parity probe whose line says `mouse`): the
    // player's mouse moves to (X, Y) of the viewport, GetMouseLocation's pixels (nil: off the world), and MouseButton1 or MouseButton2
    // goes down or up there, as a host replaying a person's input gives them (world/interact.rs `pointer`, `button`): ClickDetectors
    // hear them. With player scripts, keyboard keys go through the client's controls too (keyboard.rs).
    // Context.Key(KeyCode, Down), Context.Stick(KeyCode, X, Y), Context.Wheel(Notches) and
    // Context.GuiButton(Button, Down) are what InputActions hear of a keyboard, a gamepad, the wheel and a pressed GuiButton
    // (services/input_actions.rs `deliver` and the rest). Without the flag nothing is made for them, as for HostElapsedSeconds.
    if checkpoint.mouse.get() {
        let e = engine.clone();
        context.put(
            "Pointer",
            lua.create_action(c"", move |_, input| {
                let x = LuaValue::argument::<Option<f32>>(input, 0)?;
                let y = LuaValue::argument::<Option<f32>>(input, 1)?;
                crate::session::world::interact::pointer(&e, x.zip(y));
                Ok(())
            })?,
        )?;
        let e = engine.clone();
        context.put(
            "Button",
            lua.create_action(c"", move |_, input| {
                let name = LuaValue::argument::<String>(input, 0)?;
                let down = LuaValue::argument::<bool>(input, 1)?;
                let right = match name.as_str() {
                    "MouseButton1" => false,
                    "MouseButton2" => true,
                    _ => return Err(LuaError::message(format!("Context.Button: MouseButton1 or MouseButton2 expected, got {name}"))),
                };
                crate::session::world::interact::button(&e, right, down, false);
                Ok(())
            })?,
        )?;
        use crate::session::services::input_actions;
        let key_code = |engine: &Engine, name: &str, value: &LuaValue| {
            crate::session::lua::types::enum_item_of(value)
                .filter(|&item| engine.reflection.enum_id("KeyCode") == Some(engine.reflection.enum_item_info(item).enum_type))
                .ok_or_else(|| LuaError::message(format!("Context.{name}: a KeyCode expected")))
        };
        let e = engine.clone();
        let keyboard = keyboard::Keyboard::new(engine);
        context.put(
            "Key",
            lua.create_action(c"", move |lua, input| {
                let key = input.first().cloned().unwrap_or_default();
                let down = LuaValue::argument::<bool>(input, 1)?;
                let code = key_code(&e, "Key", &key)?;
                if let Some(keys) = &keyboard && !keys.gamepad(code) {
                    return keys.deliver(lua, &e, code, down);
                }
                input_actions::deliver(&e, code, down);
                Ok(())
            })?,
        )?;
        let e = engine.clone();
        context.put(
            "Stick",
            lua.create_action(c"", move |_, input| {
                let stick = input.first().cloned().unwrap_or_default();
                let x = LuaValue::argument::<f32>(input, 1)?;
                let y = LuaValue::argument::<f32>(input, 2)?;
                input_actions::deliver_stick(&e, key_code(&e, "Stick", &stick)?, [x, y]);
                Ok(())
            })?,
        )?;
        let e = engine.clone();
        context.put(
            "Wheel",
            lua.create_action(c"", move |_, input| {
                let notches = LuaValue::argument::<f64>(input, 0)?;
                input_actions::deliver_wheel(&e, notches);
                Ok(())
            })?,
        )?;
        let e = engine.clone();
        context.put(
            "GuiButton",
            lua.create_action(c"", move |_, input| {
                let button = input.first().cloned().unwrap_or_default();
                let down = LuaValue::argument::<bool>(input, 1)?;
                let button = crate::session::lua::raw::instance_id(&button).ok_or_else(|| LuaError::message("Context.GuiButton: a GuiButton expected"))?;
                input_actions::deliver_button(&e, button, down);
                Ok(())
            })?,
        )?;
    }
    // Context.ClientProfile(): the run's client profile as it is now (client_profile.rs), its set fields as tables in the
    // profile's JSON format, a new copy each call. Context.SetClientProfile(Patch): Patch (a table, or JSON text) merged over
    // it as a JSON Merge Patch for what this side's engine reads at call time from then on: policy, ownership, social and
    // localization.countryRegion, and on a server data: the keys it names are written to their stores (server.luau R.DataChanged).
    // What the run set up from the profile when it started (the player, the device, the game) is refused, naming the field. In a
    // table, an empty table is an empty object (or an empty list where the format has a list) and Context.Null removes a field,
    // as JSON's null does.
    let e = engine.clone();
    context.put(
        "ClientProfile",
        lua.create_scalar(c"", move |lua, _| lua.from_json_plain(&e.profile().to_json()))?,
    )?;
    // (the change in Rust, which answers what went wrong; the engine Luau around it raises that as a plain error)
    let e = engine.clone();
    let set_profile = lua.create_scalar(c"", move |lua, input| {
        let patch = input.first().cloned().unwrap_or_default();
        let patch: Result<Json, String> = match &patch {
            LuaValue::String(text) => serde_json::from_slice(&text.bytes().expect("live string")).map_err(|error| error.to_string()),
            LuaValue::Table(_) => lua.to_json(&patch).map(crate::session::client_profile::empty_lists).map_err(|error| error.to_string()),
            _ => Err("a table or JSON text expected".into()),
        };
        let current = e.profile();
        let patch = patch.and_then(|patch| crate::session::client_profile::live_patch(&patch, &current.to_json(), e.options.server()));
        let data = patch.as_ref().ok().and_then(|patch| patch.get("data").cloned());
        match patch.and_then(|patch| current.patched(&patch)) {
            Ok(profile) => {
                crate::session::lua::stubs::set_profile(lua, &e, profile)?;
                if let Some(data) = data {
                    crate::session::lua::stubs::data_changed(lua, &data)?;
                }
                Ok(None)
            }
            Err(problem) => Ok(Some(format!("Context.SetClientProfile: {problem}"))),
        }
    })?;
    let chunk = modules::load_tiny_engine_luau(
        lua,
        engine,
        "local Set = ... return function(Patch) local Problem = Set(Patch) if Problem then error(Problem, 0) end end",
        "=r-engine.setclientprofile",
        None,
    )?;
    context.put("SetClientProfile", crate::session::cost::engine_luau(lua, chunk)?.call_one(&[set_profile.into()])?)?;
    context.put("Null", LuaValue::LightUserData(std::ptr::null_mut()))?;
    // Context.FireEvent(Instance, Event, ...): fires an engine event the emulator does not raise itself, to the
    // connections made to it (Humanoid.Running while a harness walks a character, which nothing simulates here;
    // TeleportService.TeleportInitFailed of a teleport that failed after it was taken); nil, booleans, numbers, strings,
    // enum items, instances and buffers, as a remote carries them (a buffer arrives as a copy, as a remote's does)
    let e = engine.clone();
    context.put(
        "FireEvent",
        lua.create_action(c"", move |lua, input| {
            let target = input.first().cloned().unwrap_or_default();
            let event = LuaValue::argument::<String>(input, 1)?;
            let rest = input.iter().skip(2).cloned().collect::<LuaMultiValue>();
            let id = engine_lua::instance_id(&target).ok_or_else(|| LuaError::message("Context.FireEvent: an Instance first"))?;
            let name = e.reflection.name_id(&event).ok_or_else(|| LuaError::message(format!("Context.FireEvent: no event named {event}")))?;
            let mut arguments = Vec::with_capacity(rest.len());
            for value in rest {
                arguments.push(match value {
                    LuaValue::Nil => Value::Nil,
                    LuaValue::Boolean(flag) => Value::Bool(flag),
                    LuaValue::Number(number) => Value::Number(number),
                    LuaValue::String(text) => Value::String(Str::new(&text.bytes().expect("live string"))),
                    LuaValue::Buffer(buffer) => Value::Lua(Box::new(LuaValue::Buffer(lua.create_buffer(buffer.to_bytes()?)?))),
                    other => match engine_lua::convert::from_lua(&other) {
                        value @ (Value::Instance(_) | Value::EnumItem(_)) => value,
                        _ => return Err(LuaError::message("Context.FireEvent: arguments are nil, booleans, numbers, strings, enum items, buffers or instances")),
                    },
                });
            }
            injected::note(lua, &event)?;
            core::fire_event(&mut e.state.borrow_mut(), id, name, arguments);
            Ok(())
        })?,
    )?;
    // Context.Replace(Target, Method, Handler?): Target's method runs Handler, or with none the engine's own method, for every
    // caller and every way of reaching it on Target, each call recorded in the returned spy's Calls (lua/raw.rs replace). The Rust
    // answers the spy or what is wrong with the arguments, and the engine Luau around it raises that at the harness's line.
    let e = engine.clone();
    let replace = lua.create_function(c"", move |lua, input| {
        use crate::luau::Scalar;
        let (v0, v1) = (|| -> LuaResult<_> {
            let target = input.first().cloned().unwrap_or_default();
            let method = input.get(1).cloned().unwrap_or_default();
            let handler = input.get(2).cloned().unwrap_or_default();
            match replace_method(lua, &e, &target, &method, handler)? {
            Ok(spy) => Ok((LuaValue::Table(spy), None)),
            Err(problem) => Ok((LuaValue::Nil, Some(format!("Context.Replace: {problem}")))),
        }
        })()?;
        Ok(LuaMultiValue::from([v0.value(lua)?, v1.value(lua)?]))
    })?;
    let chunk = modules::load_tiny_engine_luau(
        lua,
        engine,
        "local Replace = ... return function(Target, Method, Handler) local Spy, Problem = Replace(Target, Method, Handler) if Problem then error(Problem, 2) end return Spy end",
        "=r-engine.replace",
        None,
    )?;
    context.put("Replace", crate::session::cost::engine_luau(lua, chunk)?.call_one(&[replace.into()])?)?;
    // Context.SetJoinData(Player, JoinData): a server run's (`--run-context server`) fake player arrives
    // with the join data a teleport would have given it, which Player:GetJoinData returns (lua/server.luau),
    // so a game that reads its TeleportData there joins the player as live servers do
    if let Ok(LuaValue::Function(set_join_data)) = lua.named()?.raw_read::<LuaValue>(crate::session::lua::stubs::SET_JOIN_DATA) {
        context.put("SetJoinData", set_join_data)?;
    }
    // Context.OnRequest(Handler?): a server run's harness answers the requests its scripts make of Roblox's services (data stores,
    // memory stores, MessagingService, TeleportService). Handler(Request) is called as each is made, on the thread that makes it; the
    // time it takes (it may yield) is the request's, and a string it returns is the error the request fails with (lua/server.luau)
    if let Some(on_request) = crate::session::lua::stubs::on_request(lua) {
        context.put("OnRequest", on_request)?;
    }
    // Context.Secret(Name, Value, Domain): the Secret HttpService:GetSecret would return for that secret, the domain a host,
    // `*.` and a host, or `*` for any. A server's GetSecret(Name) returns a new one from then on. Context.RevealSecret(Secret):
    // what a request sends for one (lua/secret.rs)
    context.put("Secret", crate::session::lua::secret::make_function(lua)?)?;
    context.put("RevealSecret", crate::session::lua::secret::reveal_function(lua, engine)?)?;
    // Context.HostCall(Request): the request (a string, any bytes) sent to the program that started r-engine, its reply's bytes the
    // string returned, when the launcher set R_ENGINE_HOST_CALL and R_ENGINE_HOST_TOKEN (hostcall.rs). The run's thread waits for it: no
    // thread resumes, no frame steps and the virtual clock stands, and the wait is no script work (the watchdog is given it back).
    // A failure raises at the harness's call, the Rust answering what went wrong, as ReadSource does; one the run's wall-clock cap
    // ended stops the run as the cap does. The name is r-engine's: a `--context` field of it never reaches the harness (without a host
    // Context.HostCall is nil, in Prepare and Run alike).
    context.put("HostCall", LuaValue::Nil)?;
    if crate::session::hostcall::configured() {
        let e = engine.clone();
        let call = lua.create_function(c"", move |lua, input| {
            use crate::luau::Scalar;
            let (v0, v1) = (|| -> LuaResult<_> {
                let request = input.first().cloned().unwrap_or_default();
                let LuaValue::String(request) = request else {
                    let kind = if matches!(request, LuaValue::Number(_)) { "number" } else { request.type_name() };
                    return Ok((LuaValue::Nil, Some(format!("Context.HostCall: a string expected, got {kind}"))));
                };
                // (a run prepared ahead cannot know what the host answers: one that called it before its checkpoint is not kept)
                crate::session::files::note_unchecked("Context.HostCall was called");
                let timeout = e.state.borrow().sched.timeout.clone();
                // (the watchdog is given back the time the call was blocked, less the CPU time it took: watchdog.rs refund)
                let cpu = crate::session::watchdog::thread_cpu_seconds();
                let called = crate::session::timing::time("harness: Context.HostCall", || crate::session::hostcall::call(&request.bytes().expect("live string"), timeout.as_ref().and_then(|timeout| timeout.wall_deadline())));
                let cpu = cpu.zip(crate::session::watchdog::thread_cpu_seconds()).map(|(before, after)| after - before);
                crate::session::watchdog::waited(crate::session::watchdog::refund(called.blocked, cpu));
                match called.result {
                    Ok(reply) => Ok((LuaValue::String(lua.create_string(reply)?), None)),
                    Err(failure) => {
                        if failure.capped
                            && let Some(timeout) = &timeout
                        {
                            timeout.wall_exceeded();
                        }
                        Ok((LuaValue::Nil, Some(format!("Context.HostCall: {}", failure.message))))
                    }
                }
            })()?;
            Ok(LuaMultiValue::from([v0.value(lua)?, v1.value(lua)?]))
        })?;
        let chunk = modules::load_tiny_engine_luau(
            lua,
            engine,
            "local Call = ... return function(Request) local Reply, Problem = Call(Request) if Problem then error(Problem, 2) end return Reply end",
            "=r-interface.hostcall",
            None,
        )?;
        context.put("HostCall", crate::session::cost::engine_luau(lua, chunk)?.call_one(&[call.into()])?)?;
    }
    // Context.ReseedRandoms(Seed): every Random alive now (made with or without a seed, a Prepare's
    // included) restarts from Seed and the order it was made in, so a setup that made them before the
    // run had its seed (a frame checkpoint's) still draws by the run's seed; how many it restarted
    let e = engine.clone();
    context.put(
        "ReseedRandoms",
        lua.create_scalar(c"", move |_, input| {
            let seed = LuaValue::argument::<f64>(input, 0)?;
            if !seed.is_finite() {
                return Err(LuaError::message("Context.ReseedRandoms: a finite number expected"));
            }
            Ok(e.state.borrow_mut().sched.randoms.reseed(seed))
        })?,
    )?;
    // Context.Holders(Filters, Examples?): what keeps the trees outside the DataModel whose root reads
    // "Class Name" starting with a filter alive, as a JSON string (lua/holders.rs)
    let e = engine.clone();
    context.put(
        "Holders",
        lua.create_scalar(c"", move |lua, input| {
            let filters = LuaValue::argument::<Vec<String>>(input, 0)?;
            let examples = LuaValue::argument::<Option<usize>>(input, 1)?;
            let requeue = LuaValue::argument::<Option<bool>>(input, 2)?;
            let report = crate::session::lua::holders::report(lua, &e, filters, examples.unwrap_or(2), requeue.unwrap_or(false))?;
            Ok(serde_json::to_string(&report).unwrap_or_default())
        })?,
    )?;
    // A loopback run's sides (src/loopback): Context.Side is "server" or "client"; the server's harness also gets the player
    // that is to join (Context.Player, a Player not in Players yet: Context.SetJoinData works on it) and HoldJoin() (the player
    // joins when the harness calls Join(), at that frame's end, not before frame 1)
    let loopback = engine.loopback();
    if let Some(endpoint) = &loopback {
        context.put("Side", endpoint.side.name())?;
        if endpoint.side == crate::session::loopback::Side::Server {
            if let Some((player, _)) = endpoint.bridge.player.get() {
                context.put("Player", instance_value(lua, engine, player)?)?;
            }
            let bridge = endpoint.bridge.clone();
            context.put("HoldJoin", lua.create_action(c"", move |_, _| {
                if !bridge.joined.get() {
                    bridge.hold_join.set(true);
                }
                Ok(())
            })?)?;
        }
    }
    // A play run's players (a client's, a server's, a loopback pair's server): Context.Join(Profile?) lets a player in and returns
    // it, Context.Leave(Player?) lets one go (services/players.rs join, leave_soon); a game script cannot make a Player
    if !engine.options.edit_mode() && loopback.as_ref().is_none_or(|endpoint| endpoint.side == crate::session::loopback::Side::Server) {
        install_players(lua, engine, &context, loopback)?;
    }
    // Context.Mount(Path, File): `--mount Path=File` from the harness (what a run varies, a bundle
    // say, mounted after its checkpoint); the instance at Path, nil when the mount made none there
    let e = engine.clone();
    context.put(
        "Mount",
        lua.create_scalar(c"", move |lua, input| {
            let path = LuaValue::argument::<String>(input, 0)?;
            let file = LuaValue::argument::<String>(input, 1)?;
            let segments: Vec<String> = path.split(['/', '\\']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            if segments.is_empty() {
                return Err(LuaError::message("Context.Mount: an instance path (Service/Name) expected"));
            }
            if !std::path::Path::new(&file).is_absolute() {
                return Err(LuaError::message(format!("Context.Mount: {file} is not an absolute path")));
            }
            let mount = project::Mount { segments: segments.clone(), target: project::MountTarget::Path(file), ignored: Vec::new(), emit_legacy_scripts: true, node: project::RojoNode::default() };
            crate::session::timing::time("harness: Context.Mount", || project::mount_later(&e, &mount)).map_err(|error| LuaError::message(format!("Context.Mount: {error}")))?;
            let game = e.world().game;
            let mut found = services::find_service(&e, game, &segments[0]);
            for segment in &segments[1..] {
                found = found.and_then(|parent| e.state.borrow().dom.find_child(parent, segment.as_bytes()));
            }
            found.map(|id| instance_value(lua, &e, id)).transpose()
        })?,
    )?;
    Ok(context)
}

/// Context.Replace's work: replaces `target`'s method and answers the spy (`Calls`, `Restore`), or what is wrong with the arguments.
/// Refused while the harness runs in the Studio VM: the handler runs on the calling game thread, where game code could reach it.
fn replace_method(lua: &Lua, engine: &Rc<Engine>, target: &LuaValue, method: &LuaValue, handler: LuaValue) -> LuaResult<Result<LuaTable, String>> {
    if crate::session::lua::vms::harness_vm(engine) == crate::session::lua::vms::Vm::Studio {
        return Ok(Err("refused while the harness runs in the Studio VM (a play run at --identity 4 or 5)".into()));
    }
    let Some(id) = engine_lua::instance_id(target) else { return Ok(Err(format!("an Instance expected, got {}", engine_lua::typeof_value(engine, target)))) };
    let handler = match handler {
        LuaValue::Nil => None,
        LuaValue::Function(handler) => Some(handler),
        other => return Ok(Err(format!("a function or nil expected for the handler, got {}", engine_lua::typeof_value(engine, &other)))),
    };
    let LuaValue::String(method) = method else { return Ok(Err(format!("a method name expected, got {}", engine_lua::typeof_value(engine, method)))) };
    // (a bundle's placeholder becomes the bundle's instance first, as a script's call of the method makes it: raw.rs namecall_fast)
    if engine.state.borrow().dom.at(id).has(crate::session::dom::flags::BUNDLE_ROOT) {
        engine_lua::instance::reveal_bundle(engine, id);
    }
    let class = engine.state.borrow().dom.at(id).class;
    let name = engine.reflection.name_id_bytes(&method.bytes().expect("live string")).filter(|&name| matches!(engine.resolve_member(class, name), core::Member::Method { .. }));
    let Some(name) = name else { return Ok(Err(format!("{} has no method {}", engine.reflection.class(class).name, method.to_string_lossy()))) };
    let name = engine_lua::raw::replaced_name(engine, class, name);
    let original: LuaFunction = engine_lua::instance::method_function(lua, engine, class, name)?.read()?;
    let calls = engine_lua::raw::replace(lua, engine, target, id, name, original, handler)?;
    let spy = lua.create_table()?;
    spy.raw_put("Calls", calls.clone())?;
    let e = engine.clone();
    spy.raw_put("Restore", lua.create_action(c"", move |_, _input| engine_lua::raw::restore(&e, id, name, &calls))?)?;
    Ok(Ok(spy))
}

/// Context.Join(Profile?) and Context.Leave(Player?) in a play run (not an edit run's, nor a loopback client's: its server's harness
/// adds the players).
///
/// Join lets a player in and returns its Player. Profile (a client profile's player fields, a table or JSON text, unset fields the
/// format's defaults: client_profile.rs player_profile) makes a new player of that identity, whose answers (policy, ownership,
/// social, country) are its own. Without one it is the run's own player, the run's client profile's: a client's local player, a
/// loopback pair's client (let in at the end of the frame when the harness held its join, HoldJoin), or on a server a Player made
/// the first time and again after it left. A user in the game already is refused, as is a loopback client's while it is connected;
/// once that client left, its user may join again with a profile, as a player with no client (services/players.rs join).
///
/// Leave lets the player go as its client leaving does, at the next frame's network step (services/players.rs leave_soon), the
/// engine's own step no script pays for; a loopback pair's client leaves at the next frame boundary (its client steps no more, the
/// InvokeClient calls waiting on it raise: loopback::leave). Without a Player it is the run's own player; a client's stays.
fn install_players(lua: &Lua, engine: &Rc<Engine>, context: &LuaTable, loopback: Option<Rc<crate::session::loopback::Endpoint>>) -> LuaResult<()> {
    // (a server run's own player once it joined)
    let own = Rc::new(std::cell::Cell::new(None));
    let (e, joined, bridge) = (engine.clone(), own.clone(), loopback.as_ref().map(|endpoint| endpoint.bridge.clone()));
    context.put(
        "Join",
        lua.create_scalar(c"", move |lua, input| {
            let profile = input.first().cloned().unwrap_or_default();
            let failed = |problem: String| LuaError::message(format!("Context.Join: {problem}"));
            let player = if !profile.is_nil() {
                let json: Json = match &profile {
                    LuaValue::String(text) => serde_json::from_slice(&text.bytes().expect("live string")).map_err(|error| failed(error.to_string()))?,
                    LuaValue::Table(_) => lua.to_json(&profile).map(crate::session::client_profile::empty_lists).map_err(|error| failed(error.to_string()))?,
                    _ => return Err(failed("a client profile (a table or JSON text) expected".into())),
                };
                let profile = crate::session::client_profile::player_profile(&json).map_err(failed)?;
                services::players::join(lua, &e, Rc::new(profile), false).map_err(failed)?
            } else if let Some(bridge) = &bridge {
                if bridge.left.get() {
                    return Err(failed("the run's player left; a loopback pair's client does not come back".into()));
                }
                bridge.join_asked.set(true);
                bridge.player.get().map(|(player, _)| player).ok_or_else(|| failed("no loopback player".into()))?
            } else if let Some(local) = e.world().local_player {
                local
            } else if let Some(player) = joined.get().filter(|&player| services::players::in_players(&e.state.borrow(), player)) {
                player
            } else {
                let player = services::players::join(lua, &e, e.profile(), true).map_err(failed)?;
                joined.set(Some(player));
                player
            };
            instance_value(lua, &e, player)
        })?,
    )?;
    let e = engine.clone();
    context.put(
        "Leave",
        lua.create_action(c"", move |_, input| {
            let player = input.first().cloned().unwrap_or_default();
            let failed = |problem: String| LuaError::message(format!("Context.Leave: {problem}"));
            let given = match &player {
                LuaValue::Nil => None,
                other => Some(engine_lua::instance_id(other).filter(|&id| e.reflection.is_a(e.state.borrow().dom.at(id).class, "Player")).ok_or_else(|| failed("a Player expected".into()))?),
            };
            if let Some(endpoint) = &loopback
                && let Some((client_player, _)) = endpoint.bridge.player.get()
                && given.is_none_or(|given| given == client_player)
            {
                endpoint.bridge.leave_asked.set(true);
                return Ok(());
            }
            // (a session's other client's player: that client leaves at the next frame boundary)
            if let (Some(endpoint), Some(given)) = (&loopback, given)
                && let Some(link) = endpoint.links.borrow().iter().find(|link| link.player.get().is_some_and(|(held, _)| held == given))
            {
                link.leave_asked.set(true);
                return Ok(());
            }
            let local = e.world().local_player;
            let player = match given {
                Some(player) if Some(player) != local => player,
                Some(_) => return Err(failed("a client run's own player stays (pass another player)".into())),
                None if local.is_some() => return Err(failed("a client run's own player stays (pass another player)".into())),
                None => own.get().ok_or_else(|| failed("the run's player has not joined (Context.Join)".into()))?,
            };
            if !services::players::leave_soon(&mut e.state.borrow_mut(), player) {
                let name = String::from_utf8_lossy(e.state.borrow().dom.at(player).name.as_bytes()).into_owned();
                return Err(failed(format!("{name} is not in the game")));
            }
            Ok(())
        })?,
    )?;
    Ok(())
}

/// A `Context` with Join and Leave alone ([`install_players`]), for a test that runs a script of `engine` without a harness
#[doc(hidden)]
pub fn players_context(lua: &Lua, engine: &Rc<Engine>) -> LuaTable {
    let context = lua.create_table().expect("table");
    install_players(lua, engine, &context, engine.loopback()).expect("Context.Join");
    context
}

/// Both sides of a loopback run share the batch's start, or outside a batch the process's first request for the clock.
fn host_start() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BATCH_STARTED.get().unwrap_or_else(|| *START.get_or_init(std::time::Instant::now))
}

/// What a harness's Run gets that its Prepare did not: the command's `--context` fields, Seconds and Fps. The
/// `members` the Context was made with stay r-engine's, as in a Context made with the fields ([`context_table`]).
fn fill_context(lua: &Lua, context: &LuaTable, late: &Late, members: &std::collections::BTreeSet<String>) -> LuaResult<()> {
    if let Some(Json::Object(fields)) = &late.context {
        for (key, value) in fields.iter().filter(|(key, _)| !members.contains(*key)) {
            context.put(key.as_str(), lua.from_json_plain(value)?)?;
        }
    }
    context.put("Seconds", late.seconds)?;
    context.put("Fps", late.fps)
}
