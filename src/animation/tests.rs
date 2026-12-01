//! AnimationTracks: sampling, easing and blending (Rust), and the script API in a running game:
//! playback, fades, priorities, looping, markers, Stopped / Ended, loading from files.

#[allow(unused_imports)]
use r_engine::lua::shared_table::EntriesInLualib as _;
#[allow(unused_imports)]
use r_engine::lua::shared_table::TrieInLualib as _;
#[allow(unused_imports)]
use r_engine::lua::stand_ins::StandInInScript as _;
#[allow(unused_imports)]
use r_engine::world::physics::terrain::GroundInWorld as _;
use std::rc::Rc;

use glam::{Quat, Vec3A};
use crate::luau::prelude::*;

use super::clip::{self, Key, sample};
use super::{AnimationExtension, Loading, blend, enable};
use crate::{
    Engine, Options,
    lua::{self as engine_lua, globals::CallOutcome},
    test_script,
};

fn key(time: f32, x: f32, style: u32, direction: u32) -> Key {
    Key { time, translation: Vec3A::new(x, 0.0, 0.0), rotation: Quat::IDENTITY, style, direction }
}

#[test]
fn sampling_holds_and_interpolates() {
    let keys = [key(0.5, 1.0, 0, 0), key(1.5, 3.0, 0, 0)];
    // (one key at the first time is held before it: studio_anim_sequence_edges, first. Two Keyframes at that time, recorded with none after
    // them, leave the joint at rest: Clip::drives)
    assert_eq!(sample(&keys, 0.0, false, false).1.x, 1.0);
    assert_eq!(sample(&keys, 1.0, false, false).1.x, 2.0);
    assert_eq!(sample(&keys, 9.0, false, false).1.x, 3.0);
    // (at a time that is no number the last key, for a joint and for a FaceControls value alike)
    let values = [clip::ValueKey { time: 0.5, value: 0.25, style: 0, direction: 0 }, clip::ValueKey { time: 1.5, value: 0.75, style: 0, direction: 0 }];
    assert_eq!((sample(&keys, f32::NAN, false, false).1.x, clip::sample_value(&values, f32::NAN, false)), (3.0, 0.75));
    assert_eq!((clip::sample_value(&values, 0.0, false), clip::sample_value(&values, 9.0, false)), (0.25, 0.75));
    // (Constant with Out holds the earlier key, with In the later one)
    let constant = [key(0.0, 0.0, 1, 1), key(1.0, 5.0, 0, 0)];
    assert_eq!(sample(&constant, 0.99, false, false).1.x, 0.0);
    assert_eq!(sample(&constant, 1.0, false, false).1.x, 5.0);
    let early = [key(0.0, 0.0, 1, 0), key(1.0, 5.0, 0, 0)];
    assert_eq!((sample(&early, 0.0, false, false).1.x, sample(&early, 0.01, false, false).1.x), (0.0, 5.0));
    // (a key that is not packed holds its axis times its angle)
    let rotated = [
        Key { rotation: Quat::from_xyzw(0.0, 0.0, 0.0, 0.0), ..key(0.0, 0.0, 0, 0) },
        Key { rotation: Quat::from_xyzw(1.0, 0.0, 0.0, 0.0), ..key(1.0, 0.0, 0, 0) },
    ];
    // (the short way round at an even rate; Animator:StepAnimations then takes it through Studio's angle, 1 rad reading
    // 1.0000431 rad, where a running game's step leaves it as it is)
    assert!((sample(&rotated, 0.5, false, true).0.angle_between(Quat::from_rotation_x(0.5))).abs() < 1e-4);
    let whole = sample(&rotated, 1.0, false, true).0;
    assert!((2.0 * whole.x.atan2(whole.w) - 1.000_043_1).abs() < 2e-6, "{whole:?}");
    let plain = sample(&rotated, 1.0, false, false).0;
    assert!((2.0 * plain.x.atan2(plain.w) - 1.0).abs() < 2e-7, "{plain:?}");
    // a packed clip mixes the two quaternions instead: a quarter of 2 rad reads 0.46675 rad
    let packed = [
        Key { rotation: Quat::IDENTITY, ..key(0.0, 0.0, clip::PACKED, 0) },
        Key { rotation: Quat::from_rotation_x(2.0), ..key(1.0, 0.0, clip::PACKED, 0) },
    ];
    let quarter = sample(&packed, 0.25, true, true).0;
    assert!((2.0 * quarter.x.atan2(quarter.w) - 0.46675).abs() < 1e-4, "{quarter:?}");
}

#[test]
fn blending_by_priority_then_weight() {
    let x = |angle: f32| Quat::from_rotation_x(angle);
    let angle = |(q, _): (Quat, Vec3A)| q.angle_between(Quat::IDENTITY) * q.x.signum();
    // a higher priority at full weight overrides
    assert!((angle(blend(&mut [(1, 1.0, x(1.0), Vec3A::ZERO), (3, 1.0, x(0.2), Vec3A::ZERO)])) - 0.2).abs() < 1e-5);
    // one priority blends by weight
    let (q, t) = blend(&mut [(3, 1.0, x(0.0), Vec3A::X), (3, 3.0, x(0.8), Vec3A::ZERO)]);
    assert!((q.angle_between(Quat::IDENTITY) - 0.6).abs() < 2e-2, "{q:?}");
    assert!((t.x - 0.25).abs() < 1e-5);
    // a fading higher priority leaves the rest to the lower one
    assert!((angle(blend(&mut [(1, 1.0, x(1.0), Vec3A::ZERO), (3, 0.5, x(0.0), Vec3A::ZERO)])) - 0.5).abs() < 2e-2);
    // weight below 1 with nothing under it blends toward the rest pose
    let (_, t) = blend(&mut [(2, 0.25, Quat::IDENTITY, Vec3A::new(4.0, 0.0, 0.0))]);
    assert!((t.x - 1.0).abs() < 1e-5);
    assert_eq!(clip::priority_rank(1000), 0);
    assert!(clip::priority_rank(0) < clip::priority_rank(5));
}

/// Turns that point apart, as `anim_blend_turns` records them (Roblox 0.751, client and server): the first two rows of the joint's
/// Transform under tracks of (priority rank, weight, quaternion).
#[test]
fn turns_that_point_apart_mix_the_short_way_round() {
    type Mix<'a> = (&'a [(u32, f32, [f32; 4])], [f32; 6]);
    let mixes: [Mix; 6] = [
        // two alike 2
        (&[(2, 1.0, [0.491_258_6, 0.052_699_592, 0.811_203_7, -0.312_787_83]), (2, 1.0, [0.681_730_33, 0.291_164_16, -0.137_813_09, 0.656_867_4])], [0.446_563_66, 0.166_165_71, 0.879_187_1, 0.614_763_9, -0.770_925_5, -0.166_551_46]),
        // three alike 1
        (&[(2, 1.0, [-0.445_033_16, 0.512_536_94, 0.654_829_5, -0.332_339_76]), (2, 1.0, [-0.290_085_14, 0.642_538_1, -0.567_480_9, 0.425_394_9]), (2, 1.0, [0.409_252_67, 0.534_678_6, 0.545_411_17, 0.499_157_04])], [-0.923_083_3, 0.327_474_98, 0.201_687_43, -0.207_115_64, -0.865_136_5, 0.456_773_88]),
        // half over one 1
        (&[(0, 1.0, [0.743_661_4, 0.177_348_58, 0.548_619_57, -0.338_425_46]), (2, 0.5, [0.550_087_03, 0.630_972_1, 0.472_656_2, 0.275_453_54])], [-0.005_523_324, 0.657_990_63, 0.753_005_9, 0.581_749_86, -0.610_361_1, 0.537_611_96]),
        // three priorities 1
        (&[(0, 1.0, [0.335_361_06, 0.583_440_66, -0.575_508_95, -0.464_671_46]), (1, 0.4, [0.491_733_43, 0.711_323_14, 0.411_238_13, -0.288_272_4]), (2, 0.3, [-0.444_817_33, 0.730_685, -0.500_667_7, 0.132_547_45])], [-0.738_569, 0.276_215_97, -0.614_996_97, 0.519_846_5, 0.814_168_8, -0.258_628_8]),
        // two over two 1
        (&[(0, 0.5, [-0.456_600_3, 0.308_817, 0.654_819_1, -0.517_068_86]), (0, 0.5, [-0.482_108_44, -0.370_580_4, 0.654_763_04, 0.448_917_63]), (2, 0.2, [0.378_694_74, 0.780_200_84, 0.024_731_262, 0.497_258_04]), (2, 0.3, [0.642_106_3, 0.196_253_1, 0.687_385_6, 0.276_921_03])], [0.629_583_95, 0.773_813_37, -0.069_547_534, 0.515_689, -0.483_162_4, -0.707_544_3]),
        // over one, a rest left 1
        (&[(0, 0.3, [0.465_016_75, 0.663_268_4, -0.402_390_12, -0.426_517_13]), (2, 0.3, [0.496_265_26, 0.617_100_9, 0.462_858_65, 0.398_332_95])], [0.128_230_4, 0.688_235_1, -0.714_065_5, 0.617_874_9, 0.507_756, 0.600_345_25]),
    ];
    for (tracks, expected) in mixes {
        let mut layers: Vec<_> = tracks.iter().map(|&(rank, weight, q)| (rank, weight, Quat::from_array(q), Vec3A::ZERO)).collect();
        let (rotation, offset) = blend(&mut layers);
        let rows = super::transform(rotation, offset, false).matrix3.transpose();
        for (got, want) in rows.x_axis.to_array().into_iter().chain(rows.y_axis.to_array()).zip(expected) {
            assert!((got - want).abs() < 1e-6, "{tracks:?}: {rows:?}");
        }
    }
}

#[inline(never)]
pub(super) fn start(mode: &str) -> (Lua, Rc<Engine>) {
    let engine = Engine::new(Options { mode: mode.into(), ..Options::default() }).expect("engine");
    let lua = Lua::new().expect("VM");
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` for `seconds` of play; panics with the script's error. Returns the output lines.
#[inline(never)]
pub(crate) fn run(lua: &Lua, engine: &Rc<Engine>, source: &str, seconds: f64) -> Vec<String> {
    let function = test_script::compile(lua, &format!("{RIG}\n{source}"), test_script::environment(lua, engine));
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    crate::scheduler::run_until(lua, engine, seconds).expect("run");
    match call.outcome().unwrap() {
        CallOutcome::Failed(message, trace) => panic!("test script failed: {message}\n{}", trace.unwrap_or_default()),
        CallOutcome::Pending => panic!("test script did not finish"),
        CallOutcome::Finished(_) => {}
    }
    engine.state.borrow().output.entries.iter().map(|line| format!("{}: {}", line.kind, line.message)).collect()
}

#[inline(never)]
pub(super) fn check(source: &str, seconds: f64) {
    let (lua, engine) = start("play");
    run(&lua, &engine, source, seconds);
}

/// A rig (root, torso, arm joined by Motor6Ds), and a sequence builder registered with
/// KeyframeSequenceProvider: `Sequence({ {Time, ArmAngle, Name?, Markers?} ... }, Loop, Priority)`.
const RIG: &str = r#"
local function near(a, b, tolerance) return math.abs(a - b) < (tolerance or 1e-3) end
local function angle(cframe) local x = cframe:ToEulerAnglesXYZ() return x end
local Provider = game:GetService("KeyframeSequenceProvider")
local function Rig()
	local Model = Instance.new("Model")
	local Root = Instance.new("Part")
	Root.Name = "HumanoidRootPart"
	Root.Anchored = true
	Root.CFrame = CFrame.new(0, 3, 0)
	Root.Parent = Model
	local Torso = Instance.new("Part")
	Torso.Name = "Torso"
	Torso.Parent = Model
	local Arm = Instance.new("Part")
	Arm.Name = "Right Arm"
	Arm.Size = Vector3.new(1, 2, 1)
	Arm.Parent = Model
	local RootJoint = Instance.new("Motor6D")
	RootJoint.Name = "RootJoint"
	RootJoint.Part0, RootJoint.Part1 = Root, Torso
	RootJoint.Parent = Root
	local Shoulder = Instance.new("Motor6D")
	Shoulder.Name = "Right Shoulder"
	Shoulder.Part0, Shoulder.Part1 = Torso, Arm
	Shoulder.C0 = CFrame.new(1.5, 0.5, 0)
	Shoulder.C1 = CFrame.new(0, 0.5, 0)
	Shoulder.Parent = Torso
	local Humanoid = Instance.new("Humanoid")
	Humanoid.Parent = Model
	local Animator = Instance.new("Animator")
	Animator.Parent = Humanoid
	Model.Parent = workspace
	return Model, Animator, Shoulder, Arm
end
local function Sequence(Keys, Loop, Priority)
	local Sequence = Instance.new("KeyframeSequence")
	Sequence.Loop = Loop == true
	Sequence.Priority = Priority or Enum.AnimationPriority.Action
	for _, Entry in Keys do
		local Keyframe = Instance.new("Keyframe")
		Keyframe.Time = Entry[1]
		if Entry[3] then Keyframe.Name = Entry[3] end
		local Root = Instance.new("Pose")
		Root.Name = "HumanoidRootPart"
		Root.Weight = 0
		Root.Parent = Keyframe
		local Torso = Instance.new("Pose")
		Torso.Name = "Torso"
		Torso.Weight = 0
		Torso.Parent = Root
		local Arm = Instance.new("Pose")
		Arm.Name = "Right Arm"
		Arm.CFrame = CFrame.Angles(Entry[2], 0, 0)
		Arm.Parent = Torso
		for Name, Value in Entry[4] or {} do
			local Marker = Instance.new("KeyframeMarker")
			Marker.Name = Name
			Marker.Value = Value
			Marker.Parent = Keyframe
		end
		Keyframe.Parent = Sequence
	end
	local Animation = Instance.new("Animation")
	Animation.Name = "Swing"
	Animation.AnimationId = Provider:RegisterKeyframeSequence(Sequence)
	return Animation
end
"#;

#[test]
fn a_track_poses_its_rig_over_time() {
    check(
        r#"
        local Model, Animator, Shoulder, Arm = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        task.wait() -- its first track has the clip a frame later
        assert(Track:IsA("AnimationTrack") and Track.Name == "Swing", "a track named after its animation")
        assert(near(Track.Length, 1) and not Track.IsPlaying and Track.Looped == false, "Length / IsPlaying / Looped")
        assert(Track.Priority == Enum.AnimationPriority.Action, tostring(Track.Priority))
        assert(Track.Animation and Track.Speed == 1 and Track.WeightTarget == 0 and Track.WeightCurrent == 0, "WeightTarget is 0 until the track is played")
        local Rest = Arm.CFrame
        Track:Play(0)
        assert(Track.IsPlaying and Track.TimePosition == 0)
        assert(#Animator:GetPlayingAnimationTracks() == 1 and Model.Humanoid:GetPlayingAnimationTracks()[1] == Track)
        task.wait(0.5)
        assert(near(Track.TimePosition, 0.5, 0.03), "TimePosition " .. Track.TimePosition)
        assert(near(angle(Shoulder.Transform), Track.TimePosition, 0.02), "Transform " .. angle(Shoulder.Transform) .. " at " .. Track.TimePosition)
        local Posed = Model.Torso.CFrame * Shoulder.C0 * Shoulder.Transform * Shoulder.C1:Inverse()
        assert((Arm.Position - Posed.Position).Magnitude < 1e-3, "the arm follows its Transform")
        assert((Arm.Position - Rest.Position).Magnitude > 0.1, "the arm moved")
        -- frozen, then a jump
        Track:AdjustSpeed(0)
        local Held = Track.TimePosition
        task.wait(0.2)
        assert(Track.TimePosition == Held and Track.Speed == 0, "AdjustSpeed(0) holds")
        Track.TimePosition = 0.9
        task.wait()
        assert(near(angle(Shoulder.Transform), 0.9, 0.02), "TimePosition jumps")
        Track:AdjustSpeed(1)
        "#,
        2.0,
    );
}

#[test]
fn play_replaces_an_earlier_seek_but_keeps_a_later_one() {
    check(
        r#"
        local Run = game:GetService("RunService")
        local _, Animator = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        task.wait()
        assert(Track.Length == 1)
        Track:Play(0)
        task.wait()
        for _, Speed in {1, -1, 0} do
            for _, Stop in {false, true} do
                for _, Seek in {false, true} do
                    local Dt = Run.PreAnimation:Wait()
                    Track.TimePosition = 0.375
                    if Stop then Track:Stop(0) end
                    Track:Play(0, 1, Speed)
                    local Start = if Speed < 0 then Track.Length else 0
                    assert(Track.TimePosition == Start)
                    if Seek then
                        Start = 0.625
                        Track.TimePosition = Start
                    end
                    Run.PreSimulation:Wait()
                    local Expected = Start + Speed * Dt
                    assert(Track.IsPlaying and near(Track.TimePosition, Expected, 1e-6),
                        `speed {Speed}, stop {Stop}, seek {Seek}: {Track.TimePosition} instead of {Expected}`)
                end
            end
        end
        "#,
        1.0,
    );
}

/// A rig joined by AnimationConstraints alone plays (a rig of no Motor6D and no Bone does not): its time moves, the constraints are
/// posed by their attachments' parts' names, and each one's Transform is its Motor6D twin's turned once more through its axis and
/// angle (Studio 0.747, a playing client and its server: tools/parity/probes/animation_constraints.luau). One that is not kinematic
/// is posed too, its parts left where they are.
#[test]
fn a_rig_joined_by_animation_constraints_plays() {
    check(
        r#"
        local function Most(A, B)
            local X, Y = { A:GetComponents() }, { B:GetComponents() }
            local W = 0
            for I = 1, 12 do W = math.max(W, math.abs(X[I] - Y[I])) end
            return W
        end
        local function Turned(C)
            local X, Y, Z, R00, R01, R02, R10, R11, R12, R20, R21, R22 = C:GetComponents()
            assert(R00 + R11 + R22 > 0, "a turn this test does not read")
            local S = math.sqrt(R00 + R11 + R22 + 1) * 2
            local QX, QY, QZ, QW = (R21 - R12) / S, (R02 - R20) / S, (R10 - R01) / S, S / 4
            local Sine = math.sqrt(1 - QW * QW)
            local Half = (((-0.0187293 * QW + 0.0742610) * QW - 0.2121144) * QW + 1.5707288) * math.sqrt(1 - QW)
            local K = math.sin(Half) / Sine
            return CFrame.new(X, Y, Z, QX * K, QY * K, QZ * K, math.cos(Half))
        end
        local Animation = Sequence({ {0, 0}, {1, 2} })
        local Model, Animator, Shoulder, Arm = Rig()
        local Twin, TwinAnimator, TwinShoulder = Rig()
        Twin:PivotTo(CFrame.new(10, 3, 0))
        -- the first rig's Motor6Ds become kinematic AnimationConstraints between attachments at their C0 and C1
        local Constraints = {}
        for _, Motor in Model:GetDescendants() do
            if Motor:IsA("Motor6D") then
                local A0 = Instance.new("Attachment")
                A0.CFrame = Motor.C0
                A0.Parent = Motor.Part0
                local A1 = Instance.new("Attachment")
                A1.CFrame = Motor.C1
                A1.Parent = Motor.Part1
                local J = Instance.new("AnimationConstraint")
                J.Name = Motor.Name
                J.Attachment0, J.Attachment1, J.IsKinematic = A0, A1, true
                J.Parent = Motor.Parent
                Constraints[Motor.Name] = J
                Motor:Destroy()
            end
        end
        local Constraint = Constraints["Right Shoulder"]
        local Track, TwinTrack = Animator:LoadAnimation(Animation), TwinAnimator:LoadAnimation(Animation)
        Track:Play(0)
        TwinTrack:Play(0)
        task.wait(0.5)
        assert(Track.TimePosition > 0.4 and Track.TimePosition == TwinTrack.TimePosition, "the time did not move: " .. Track.TimePosition)
        assert(Most(Constraint.Transform, CFrame.identity) > 0.1, "the constraint was not posed")
        assert(Most(Constraint.Transform, TwinShoulder.Transform) > 1e-6, "the constraint's turn is the Motor6D's")
        assert(Most(Constraint.Transform, Turned(TwinShoulder.Transform)) < 1e-6, "the constraint's turn is not the Motor6D's turned")
        local Torso = Model.Torso
        local A0, A1 = Constraint.Attachment0, Constraint.Attachment1
        assert(Most(Arm.CFrame, Torso.CFrame * A0.CFrame * Constraint.Transform * A1.CFrame:Inverse()) < 1e-4, "the arm is not where its joint puts it")
        -- not kinematic: posed, the arm left where it is
        Constraint.IsKinematic = false
        local Left = Arm.CFrame
        task.wait(0.2)
        assert(Most(Arm.CFrame, Left) < 1e-6 and Arm.AssemblyRootPart == Arm, "a constraint that is not kinematic moved its arm")
        assert(Most(Constraint.Transform, Turned(TwinShoulder.Transform)) < 1e-6, "a constraint that is not kinematic was not posed")
        "#,
        2.0,
    );
}

/// A model can carry other rigs inside it, each with its own Humanoid or AnimationController and joints named like the
/// outer rig's. A track poses the joints of the rig its animator belongs to, even when a carried rig comes first in the tree.
#[test]
fn a_track_poses_its_own_rig_and_not_a_rig_carried_inside_it() {
    check(
        r#"
        local Carried, _, CarriedShoulder = Rig()
        Carried.Name = "Carried"
        Carried.Humanoid:Destroy()
        local Controller = Instance.new("AnimationController")
        Controller.Parent = Carried
        local CarriedAnimator = Instance.new("Animator")
        CarriedAnimator.Parent = Controller
        local Model, Animator, Shoulder = Rig()
        Carried.Parent = Model
        for _, Child in Model:GetChildren() do
            if Child ~= Carried then
                Child.Parent = nil
                Child.Parent = Model
            end
        end
        assert(Model:GetChildren()[1] == Carried, "the carried rig comes first")
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        Track:Play(0)
        task.wait(0.5)
        assert(near(angle(Shoulder.Transform), Track.TimePosition, 0.02), "the outer rig's shoulder " .. angle(Shoulder.Transform))
        assert(near(angle(CarriedShoulder.Transform), 0), "the carried rig's shoulder " .. angle(CarriedShoulder.Transform))
        Track:Stop(0)
        local CarriedTrack = CarriedAnimator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        CarriedTrack:Play(0)
        task.wait(0.5)
        assert(near(angle(CarriedShoulder.Transform), CarriedTrack.TimePosition, 0.02), "its own track poses the carried rig " .. angle(CarriedShoulder.Transform))
        "#,
        2.0,
    );
}

/// `pose` rebuilt each posed rig's joint maps (a walk over every descendant of the model) every step: 0.046 host ms a frame for 60
/// enemies in r-engine's `(r-engine engine step: animation)` row. They are kept per animator while nothing inside the model
/// changed, and rebuilt when a Name, Part0, Part1 or Scale is written inside it or a child is added or removed: renaming the arm's
/// part stops the track posing the shoulder, naming it back poses it again.
#[test]
fn a_rigs_joint_maps_are_built_once_and_follow_changes_inside_it() {
    let (lua, engine) = start("play");
    super::RIG_BUILDS.with(|builds| builds.set(0));
    run(
        &lua,
        &engine,
        r#"
        local Model, Animator, Shoulder, Arm = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }, true))
        Track:Play(0)
        task.wait(0.5)
        assert(angle(Shoulder.Transform) > 0.3, "posed " .. angle(Shoulder.Transform))
        Arm.Name = "Left Arm"
        task.wait(0.1)
        assert(near(angle(Shoulder.Transform), 0, 1e-3), "a part the animation does not name is not posed: " .. angle(Shoulder.Transform))
        Arm.Name = "Right Arm"
        task.wait(0.2)
        assert(angle(Shoulder.Transform) > 0.05, "named back, posed again: " .. angle(Shoulder.Transform))
        print("follows")
        "#,
        1.5,
    );
    let builds = super::RIG_BUILDS.with(|builds| builds.get());
    assert!((3..=5).contains(&builds), "{builds} rig builds over 50 posed frames and two renames (about 50 without the cache)");
}

/// A Pose moves a Bone only when the bone's parent has the parent Pose's name, as a Motor6D needs both names. Measured in the
/// real engine (docs/engine.md, Log 2026-11-09): a clip's root bone keyed under its part's Pose stayed at rest once the part
/// was renamed, while the bones under it, whose parent Pose is that root bone, still played.
#[test]
fn a_bone_is_posed_only_under_its_parent_poses_name() {
    check(
        r#"
        local function BoneRig(PartName)
            local Model = Instance.new("Model")
            local Body = Instance.new("Part")
            Body.Name = PartName
            Body.Anchored = true
            Body.Parent = Model
            local Root = Instance.new("Bone")
            Root.Name = "Root"
            Root.Parent = Body
            local Tip = Instance.new("Bone")
            Tip.Name = "Tip"
            Tip.Position = Vector3.new(0, 1, 0)
            Tip.Parent = Root
            local Controller = Instance.new("AnimationController")
            Controller.Parent = Model
            local Animator = Instance.new("Animator")
            Animator.Parent = Controller
            Model.Parent = workspace
            return Animator, Body, Root, Tip
        end
        local Sequence = Instance.new("KeyframeSequence")
        Sequence.Loop = true
        for _, Time in { 0, 1 } do
            local Keyframe = Instance.new("Keyframe")
            Keyframe.Time = Time
            local Part = Instance.new("Pose")
            Part.Name = "Body"
            Part.Weight = 0
            Part.Parent = Keyframe
            local Root = Instance.new("Pose")
            Root.Name = "Root"
            Root.CFrame = CFrame.Angles(0.6, 0, 0)
            Root.Parent = Part
            local Tip = Instance.new("Pose")
            Tip.Name = "Tip"
            Tip.CFrame = CFrame.Angles(0.3, 0, 0)
            Tip.Parent = Root
            Keyframe.Parent = Sequence
        end
        local Animation = Instance.new("Animation")
        Animation.AnimationId = Provider:RegisterKeyframeSequence(Sequence)
        local Named, _, NamedRoot, NamedTip = BoneRig("Body")
        local Renamed, RenamedBody, RenamedRoot, RenamedTip = BoneRig("Mesh")
        Named:LoadAnimation(Animation):Play(0)
        Renamed:LoadAnimation(Animation):Play(0)
        task.wait(0.2)
        assert(near(angle(NamedRoot.Transform), 0.6) and near(angle(NamedTip.Transform), 0.3), "under the Pose's part both bones play")
        assert(near(angle(RenamedRoot.Transform), 0), "a bone under a part the Pose does not name stays at rest: " .. angle(RenamedRoot.Transform))
        assert(near(angle(RenamedTip.Transform), 0.3), "its child bone, under the named root bone, still plays: " .. angle(RenamedTip.Transform))
        RenamedBody.Name = "Body"
        task.wait(0.2)
        assert(near(angle(RenamedRoot.Transform), 0.6), "named back, the root bone plays again: " .. angle(RenamedRoot.Transform))
        "#,
        1.0,
    );
}

/// The first track of a registered clip has it from the next frame on: until then it reads as an asset's on its way, and played
/// backwards it starts from 0, so one that is not looped ends (tools/parity/probes/animation_registered_arrival.luau). A track of a
/// clip loaded before has it at once.
#[test]
fn a_registered_clips_first_track_takes_it_a_frame_later() {
    check(
        r#"
        local Provider = game:GetService("KeyframeSequenceProvider")
        local Model, Base, Arm, Joint = Instance.new("Model"), Instance.new("Part"), Instance.new("Part"), Instance.new("Motor6D")
        Base.Name, Arm.Name, Base.Anchored, Joint.Part0, Joint.Part1 = "Base", "Arm", true, Base, Arm
        local Animator, Controller = Instance.new("Animator"), Instance.new("AnimationController")
        Base.Parent, Arm.Parent, Joint.Parent, Animator.Parent, Controller.Parent, Model.Parent = Model, Model, Base, Controller, Model, workspace
        local Made = 0
        local function Clip(Loop)
            Made += 1
            local Sequence, Animation = Instance.new("KeyframeSequence"), Instance.new("Animation")
            Sequence.Loop, Sequence.Priority = Loop, Enum.AnimationPriority.Movement
            for I = 0, 1 do
                local Key, Of, On = Instance.new("Keyframe"), Instance.new("Pose"), Instance.new("Pose")
                Key.Time, Of.Name, On.Name = I * Made, "Base", "Arm"
                On.Parent, Of.Parent, Key.Parent = Of, Key, Sequence
            end
            Animation.AnimationId = Provider:RegisterKeyframeSequence(Sequence)
            return Animation
        end
        local Once = Clip(false)
        local Track, Stopped = Animator:LoadAnimation(Once), 0
        Track.Stopped:Connect(function() Stopped += 1 end)
        assert(Track.Length == 0 and Track.Priority == Enum.AnimationPriority.Action, "to come")
        Track:Play(0, 1, -1)
        assert(Track.TimePosition == 0 and Track.IsPlaying, "played from 0")
        task.wait() task.wait()
        assert(Track.Length == 1 and Track.Priority == Enum.AnimationPriority.Movement, "arrived")
        assert(Stopped == 1 and not Track.IsPlaying, "ended")
        local Second = Animator:LoadAnimation(Once)
        assert(Second.Length == 1, "loaded before")
        Second:Play(0, 1, -1)
        assert(Second.TimePosition == 1, "from its end")
        local Looped = Animator:LoadAnimation(Clip(true))
        Looped.Priority = Enum.AnimationPriority.Idle
        Looped:Play(0, 1, -1)
        assert(not Looped.Looped, "to come")
        task.wait() task.wait()
        assert(Looped.Looped and Looped.IsPlaying and Looped.TimePosition > 1, "round")
        assert(Looped.Priority == Enum.AnimationPriority.Idle, "a written Priority stays")
        "#,
        1.0,
    );
}

#[test]
fn a_loaded_registered_curve_gives_its_first_provider_copy_without_yielding() {
    check(
        r#"
        local Clips = game:GetService("AnimationClipProvider")
        local _, Animator = Rig()
        local Original, Position = Instance.new("CurveAnimation"), Instance.new("Vector3Curve")
        local Root, Torso, Arm = Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder")
        Root.Name, Torso.Name, Arm.Name, Position.Name = "HumanoidRootPart", "Torso", "Right Arm", "Position"
        Position.Parent, Arm.Parent, Torso.Parent, Root.Parent = Arm, Torso, Root, Original
        for _, Time in { 0, 2 } do Position:X():InsertKey(FloatCurveKey.new(Time, 1, Enum.KeyInterpolationMode.Linear)) end
        local Curve = Instance.new("Animation")
        Curve.AnimationId = Clips:RegisterAnimationClip(Original)
        local Keys = Sequence({ { 0, 0 }, { 1, 1 } })
        local A, B = Animator:LoadAnimation(Curve), Animator:LoadAnimation(Keys)
        task.wait() task.wait()
        assert(A.Length == 2 and B.Length == 1, `loaded curve {A.Length}, sequence {B.Length}`)
        local function Get(Animation, ShouldYield)
            local Yielded = false
            task.defer(function() Yielded = true end)
            local Copy = Clips:GetAnimationClipAsync(Animation.AnimationId)
            assert(Yielded == ShouldYield, Copy.ClassName)
            return Copy
        end
        local First = Get(Curve, false)
        assert(First ~= Original and First:IsA("CurveAnimation") and Get(Curve, false) == First)
        assert(Get(Keys, true) == Get(Keys, false))
        "#,
        1.0,
    );
}

/// A track of a rig outside the DataModel loads its registered clip as the rig comes in: at once when the clip is loaded, or when
/// AnimationClipProvider has given a copy out, which it then plays with its edits; else at the next PreAnimation
/// (tools/parity/probes/animation_registered_unplaced.luau).
#[test]
fn a_registered_clip_waits_for_a_rig_outside_the_datamodel() {
    check(
        r#"
        local Clips, Made = game:GetService("AnimationClipProvider"), 0
        local function Curve()
            Made += 1
            local Clip, Root, Torso, Arm, Position = Instance.new("CurveAnimation"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Vector3Curve")
            Root.Name, Torso.Name, Arm.Name, Position.Name, Clip.Name = "HumanoidRootPart", "Torso", "Right Arm", "Position", `Clip{Made}`
            for _, Time in { 0, 2 } do Position:X():InsertKey(FloatCurveKey.new(Time, 1, Enum.KeyInterpolationMode.Linear)) end
            Position.Parent, Arm.Parent, Torso.Parent, Root.Parent = Arm, Torso, Root, Clip
            return Clips:RegisterAnimationClip(Clip)
        end
        local function Loaded(Id, Parent)
            local Model, Animator, Shoulder = Rig()
            Model.Parent = Parent
            local Animation = Instance.new("Animation")
            Animation.AnimationId = Id
            local Track = Animator:LoadAnimation(Animation)
            Track:Play(0)
            task.wait() task.wait()
            assert(Track.Length == 0 and Track.IsPlaying and Track.TimePosition == 0, "outside the DataModel")
            return Model, Track, Shoulder, Animator
        end
        local Id = Curve()
        local Model, Track, Shoulder = Loaded(Id)
        Model.Parent = workspace
        assert(Track.Length == 0, "a new clip, to come")
        task.wait() task.wait()
        assert(Track.Length == 2 and near(Shoulder.Transform.X, 1), "a new clip, here")
        local Second, Again = Loaded(Id)
        Second.Parent = game:GetService("ReplicatedStorage")
        assert(Again.Length == 2, "a loaded clip, at once")
        -- (a WorldModel without a parent is outside too)
        local World = Instance.new("WorldModel")
        local Inside, Waits, Bone = Loaded(Id, World)
        World.Parent = workspace
        assert(Waits.Length == 2, "a WorldModel's rig, at once")
        task.wait() task.wait()
        assert(near(Bone.Transform.X, 1), "and posed")
        local Third = Curve()
        local Edited, Follows, Joint = Loaded(Third)
        local function Edit(Id)
            local X = Clips:GetAnimationClipAsync(Id).HumanoidRootPart.Torso["Right Arm"].Position:X()
            X:RemoveKeyAtIndex(1) X:RemoveKeyAtIndex(1)
            for _, Time in { 0, 5 } do X:InsertKey(FloatCurveKey.new(Time, 3, Enum.KeyInterpolationMode.Linear)) end
        end
        Edit(Third)
        Edited.Parent = workspace
        assert(Follows.Length == 5, `the copy given out, at once: {Follows.Length}`)
        task.wait() task.wait()
        assert(near(Joint.Transform.X, 3), `and its edits: {Joint.Transform.X}`)
        -- a copy given out, and edited, while a rig's track in the DataModel still waits
        local Fourth, _, Animator, Bend = Curve(), Rig()
        local Animation, While = Instance.new("Animation"), nil
        Animation.AnimationId = Fourth
        task.spawn(Edit, Fourth)
        game:GetService("RunService").PreSimulation:Once(function()
            While = Animator:LoadAnimation(Animation)
            While:Play(0)
        end)
        for _ = 1, 4 do task.wait() end
        assert(While.Length == 5 and near(Bend.Transform.X, 3), `edited while it waits: {While.Length} {Bend.Transform.X}`)
        "#,
        1.0,
    );
}

/// A registered clip comes to a rig that was taken out of the DataModel in the frame of the load, and nothing plays there until the rig is
/// back (tools/parity/probes/animation_late_clips.luau, animation_load_then_out.luau).
#[test]
fn a_registered_clip_comes_to_a_rig_taken_out_right_after_the_load() {
    check(
        r#"
        local Model, Animator = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }, true))
        Track:Play(0)
        Model.Parent = nil
        assert(Track.Length == 0, "not in the frame of the load")
        task.wait()
        task.wait()
        assert(Track.Length > 0 and Track.IsPlaying and Track.TimePosition == 0, `outside: {Track.Length} at {Track.TimePosition}`)
        Model.Parent = workspace
        task.wait()
        task.wait()
        assert(Track.TimePosition > 0, "back")
        "#,
        1.0,
    );
}

/// A copy AnimationClipProvider gives out and a script writes to while a track still waits for the clip changes nothing the track reads
/// until the clip arrives, which is then the copy as it is.
#[test]
fn a_waiting_tracks_length_stays_0_while_its_copy_is_written_to() {
    check(
        r#"
        local Clips = game:GetService("AnimationClipProvider")
        local Clip, Root, Torso, Arm, Position = Instance.new("CurveAnimation"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Vector3Curve")
        Root.Name, Torso.Name, Arm.Name, Position.Name, Clip.Loop = "HumanoidRootPart", "Torso", "Right Arm", "Position", true
        Position:X():InsertKey(FloatCurveKey.new(2, 1, Enum.KeyInterpolationMode.Linear))
        Position.Parent, Arm.Parent, Torso.Parent, Root.Parent = Arm, Torso, Root, Clip
        local Animation = Instance.new("Animation")
        Animation.AnimationId = Clips:RegisterAnimationClip(Clip)
        local _, Animator = Rig()
        local Track, Written
        task.spawn(function()
            local Copy = Clips:GetAnimationClipAsync(Animation.AnimationId)
            Copy.HumanoidRootPart.Torso["Right Arm"].Position:X():InsertKey(FloatCurveKey.new(5, 3, Enum.KeyInterpolationMode.Linear))
            Written = `{Track.Length} {Track.Looped} {Track.Priority.Name}`
        end)
        game:GetService("RunService").PreSimulation:Once(function() Track = Animator:LoadAnimation(Animation) end)
        for _ = 1, 4 do task.wait() end
        assert(Written == "0 false Action", Written)
        assert(Track.Length == 5 and Track.Looped, `here: {Track.Length}`)
        "#,
        1.0,
    );
}

/// What a script does to a track before its registered clip is there counts as it comes, and one loaded in a PreAnimation handler
/// poses the rig a frame after one whose clip was loaded before (tools/parity/probes/animation_registered_arrival.luau).
#[test]
fn a_registered_clips_first_track_keeps_what_a_script_did_before_it_came() {
    check(
        r#"
        local Made = 0
        local function Clip(Loop)
            Made += 1
            local Animation = Sequence({ { 0, 0.5, "K0" }, { 1, 0.5, "K1" }, { 2, 0.5 + Made / 64, "K2" } }, Loop)
            return Animation
        end
        local function Case(Loop, Do, Off)
            local Model, Animator, Shoulder = Rig()
            local Hip = Model.HumanoidRootPart.RootJoint
            Shoulder.Enabled, Hip.Enabled = not Off, not Off
            local Track, Log = Animator:LoadAnimation(Clip(Loop)), {}
            for _, Name in { "Stopped", "DidLoop" } do Track[Name]:Connect(function() table.insert(Log, Name) end) end
            Track.KeyframeReached:Connect(function(Name) table.insert(Log, Name) end)
            Do(Track)
            for _ = 1, 4 do task.wait() end
            assert(Track.Length == 2, "here")
            if Off then
                table.insert(Log, `{Track.TimePosition} on`)
                Hip.Enabled = true
                for _ = 1, 4 do task.wait() end
            end
            return Track, table.concat(Log, " "), angle(Shoulder.Transform) ~= 0
        end
        local function Time(At, Speed) return function(Track) Track:Play(0, 1, Speed or 0) Track.TimePosition = At end end
        local Track, Log, Posed = Case(true, function(Track) Track:Play(0) Track:Stop(0) end)
        assert(not Track.IsPlaying and not Posed, "stopped")
        Track, Log, Posed = Case(true, function(Track) Track:Play(0) Track:AdjustSpeed(0) end)
        assert(Track.IsPlaying and Track.TimePosition == 0 and Posed, "at speed 0")
        Track, Log = Case(true, Time(5))
        assert(Track.TimePosition == 1 and Log == "K0 DidLoop", `5 of 2 s, looped: {Track.TimePosition} {Log}`)
        Track, Log = Case(true, Time(-0.5))
        assert(Track.TimePosition == 1.5 and Log == "K0 K1 DidLoop", `-0.5, looped: {Track.TimePosition} {Log}`)
        Track, Log = Case(false, Time(5))
        assert(Track.TimePosition == 2 and not Track.IsPlaying and Log == "K0 K1 K2 Stopped DidLoop", `5 of 2 s, once: {Track.TimePosition} {Log}`)
        Track, Log = Case(false, Time(1.5))
        assert(Track.TimePosition == 1.5 and Track.IsPlaying and Log == "", `1.5 of 2 s: {Track.TimePosition} {Log}`)
        -- (a rig whose joints are all off: as one comes on)
        Track, Log = Case(true, Time(5), true)
        assert(Track.TimePosition == 1 and Log == "5 on K0 DidLoop", `5 of 2 s, looped, the joint off: {Track.TimePosition} {Log}`)
        -- (loaded and played in PreAnimation: the frame whose PreSimulation shows the pose)
        local Run = game:GetService("RunService")
        local function Late(Animation)
            local _, Animator, Shoulder = Rig()
            local Frame, Seen
            Run.PreAnimation:Once(function() Frame = 0 Animator:LoadAnimation(Animation):Play(0) end)
            local Heard = Run.PreSimulation:Connect(function()
                if not Frame then return end
                if not Seen and angle(Shoulder.Transform) ~= 0 then Seen = Frame end
                Frame += 1
            end)
            for _ = 1, 5 do task.wait() end
            Heard:Disconnect()
            return Seen
        end
        local Animation = Clip(true)
        assert(Late(Animation) == 1, "a new clip poses the frame after")
        assert(Late(Animation) == 0, "a loaded one that frame")
        "#,
        2.0,
    );
}

/// An Animator posing a skinned body's Bones carries the parts held on them by RigidConstraints (an outfit's pieces), each where
/// its Bone's animation puts it (joints.rs attached_parts): the pieces move as the clip plays, and stay at rest with no clip.
#[test]
fn an_animator_carries_parts_held_on_its_bones() {
    check(
        r#"
        local Model = Instance.new("Model")
        local Root = Instance.new("Part")
        Root.Name = "Root"
        Root.Anchored = true
        Root.CFrame = CFrame.new(0, 3, 0)
        Root.Parent = Model
        local Body = Instance.new("MeshPart")
        Body.Name = "Body"
        Body.CFrame = Root.CFrame * CFrame.new(0, -1, 0)
        Body.Parent = Model
        local Weld = Instance.new("WeldConstraint")
        Weld.Part0, Weld.Part1 = Root, Body
        Weld.Parent = Body
        local Hip = Instance.new("Bone")
        Hip.Name = "Hip"
        Hip.CFrame = CFrame.new(0, 1, 0)
        Hip.Parent = Body
        local Arm = Instance.new("Bone")
        Arm.Name = "Arm"
        Arm.CFrame = CFrame.new(1.5, 0.5, 0)
        Arm.Parent = Hip
        local Anchor = Instance.new("Attachment")
        Anchor.CFrame = CFrame.new(0, -1, 0)
        Anchor.Parent = Arm
        local Sleeve = Instance.new("Part")
        Sleeve.Name = "Sleeve"
        Sleeve.Parent = Model
        local Bind = Instance.new("Attachment")
        Bind.Parent = Sleeve
        local Hold = Instance.new("RigidConstraint")
        Hold.Attachment0, Hold.Attachment1 = Anchor, Bind
        Hold.Parent = Bind
        local Controller = Instance.new("AnimationController")
        Controller.Parent = Model
        local Animator = Instance.new("Animator")
        Animator.Parent = Controller
        Model.Parent = workspace
        local Rest = Sleeve.CFrame
        task.wait(0.1)
        assert((Sleeve.Position - Rest.Position).Magnitude < 1e-3, "the sleeve moved with no clip")
        local Sequence = Instance.new("KeyframeSequence")
        Sequence.Loop = true
        for _, Time in { 0, 1 } do
            local Keyframe = Instance.new("Keyframe")
            Keyframe.Time = Time
            local Part = Instance.new("Pose")
            Part.Name = "Body"
            Part.Weight = 0
            Part.Parent = Keyframe
            local HipPose = Instance.new("Pose")
            HipPose.Name = "Hip"
            HipPose.Weight = 0
            HipPose.Parent = Part
            local ArmPose = Instance.new("Pose")
            ArmPose.Name = "Arm"
            ArmPose.CFrame = CFrame.Angles(math.rad(-80), 0, 0)
            ArmPose.Parent = HipPose
            Keyframe.Parent = Sequence
        end
        local Animation = Instance.new("Animation")
        Animation.AnimationId = Provider:RegisterKeyframeSequence(Sequence)
        Animator:LoadAnimation(Animation):Play(0)
        task.wait(0.2)
        assert(near(angle(Arm.Transform), math.rad(-80)), "the clip did not pose the Bone: " .. angle(Arm.Transform))
        local function close(a, b)
            return (a.Position - b.Position).Magnitude < 1e-3 and (a.LookVector - b.LookVector).Magnitude < 1e-3 and (a.UpVector - b.UpVector).Magnitude < 1e-3
        end
        local Held = Arm.TransformedWorldCFrame * Anchor.CFrame * Bind.CFrame:Inverse()
        assert(close(Sleeve.CFrame, Held), "the sleeve did not follow its Bone")
        assert((Sleeve.Position - Rest.Position).Magnitude > 1, "the sleeve stayed at rest")
        "#,
        1.0,
    );
}

/// Two Animators on one model pose its joints, and the one stepped later leaves its pose (a character's cape bones had
/// two). The order is the Animators' creation, not their slots: a slot is reused when the collector frees an instance, which differs
/// between two runs of one scene, and the map of posed Animators visited them by slot hash. Both engines make 300 instances before the
/// scene; the second lets them go, so the scene's Animators take other slots (the serials stay equal).
#[test]
fn animators_pose_in_creation_order_whatever_their_slots() {
    const SCENE: &str = r#"
        local Shoulders = {}
        for Index = 1, 24 do
            local Model, First, Shoulder = Rig()
            local Controller = Instance.new("AnimationController")
            Controller.Parent = Model
            local Second = Instance.new("Animator")
            Second.Parent = Controller
            First:LoadAnimation(Sequence({ {0, 0.3}, {1, 0.3} }, true)):Play(0)
            Second:LoadAnimation(Sequence({ {0, 0.6}, {1, 0.6} }, true)):Play(0)
            Shoulders[Index] = Shoulder
        end
        task.wait(0.3)
        local Winners = {}
        for Index, Shoulder in Shoulders do table.insert(Winners, near(angle(Shoulder.Transform), 0.6, 0.02) and "second" or "first") end
        print("winners " .. table.concat(Winners, ","))
    "#;
    let outputs: Vec<Vec<String>> = [false, true]
        .into_iter()
        .map(|release| {
            let (lua, engine) = start("play");
            run(&lua, &engine, r#"_G.Held = {} for _ = 1, 300 do table.insert(_G.Held, Instance.new("Folder")) end"#, 0.1);
            if release {
                run(&lua, &engine, "_G.Held = nil", 0.2);
            }
            lua.gc_collect().unwrap();
            lua.gc_collect().unwrap();
            let freed = engine_lua::raw::collect(&lua, &engine).unwrap();
            assert_eq!(freed >= 300, release, "freed {freed}");
            run(&lua, &engine, SCENE, 1.0).into_iter().filter(|line| line.starts_with("print: winners")).collect()
        })
        .collect();
    let expected = vec![format!("print: winners {}", vec!["second"; 24].join(","))];
    assert_eq!(outputs[0], expected, "the later Animator of each model leaves its pose");
    assert_eq!(outputs[1], expected, "the scene's Animators took other slots and were stepped in another order");
}

#[test]
fn a_script_made_rig_takes_its_poses_translation() {
    check(
        r#"
        local Model, Animator = Rig()
        assert(Model:GetScale() == 1, "a new model reports scale 1")
        local Sequence = Instance.new("KeyframeSequence")
        for _, Time in { 0, 1 } do
            local Keyframe = Instance.new("Keyframe")
            Keyframe.Time = Time
            local Root = Instance.new("Pose")
            Root.Name = "HumanoidRootPart"
            Root.Weight = 0
            Root.Parent = Keyframe
            local Torso = Instance.new("Pose")
            Torso.Name = "Torso"
            Torso.CFrame = CFrame.new(0, 0, 2)
            Torso.Parent = Root
            Keyframe.Parent = Sequence
        end
        local Animation = Instance.new("Animation")
        Animation.AnimationId = Provider:RegisterKeyframeSequence(Sequence)
        local Track = Animator:LoadAnimation(Animation)
        Track:Play(0)
        task.wait(0.5)
        local Joint = Model.HumanoidRootPart.RootJoint
        assert(near(Joint.Transform.Position.Z, 2, 1e-3), "the pose's translation reaches the Transform: " .. tostring(Joint.Transform.Position))
        assert(near((Model.Torso.Position - Model.HumanoidRootPart.Position).Magnitude, 2, 1e-3), "the torso moves with it")
        "#,
        1.0,
    );
}

#[test]
fn fades_stops_and_ends() {
    check(
        r#"
        local Model, Animator, Shoulder = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 1}, {0.5, 1} }, true))
        local Events = {}
        Track.Stopped:Connect(function() table.insert(Events, "Stopped " .. tostring(Track.IsPlaying)) end)
        Track.Ended:Connect(function() table.insert(Events, "Ended " .. Track.WeightCurrent) end)
        Track:Play(0.4)
        task.wait(0.2)
        assert(near(Track.WeightCurrent, 0.5, 0.06), "fade in " .. Track.WeightCurrent)
        assert(near(angle(Shoulder.Transform), 0.5, 0.06), "half way to the pose " .. angle(Shoulder.Transform))
        task.wait(0.4)
        assert(near(Track.WeightCurrent, 1) and near(angle(Shoulder.Transform), 1, 0.01))
        Track:Stop(0.2)
        assert(not Track.IsPlaying and Track.WeightTarget == 0, "Stop: IsPlaying false at once")
        assert(#Animator:GetPlayingAnimationTracks() == 1, "a fading track is still listed")
        task.wait(0.1)
        assert(Events[1] == "Stopped false" and Events[2] == nil, table.concat(Events, ","))
        assert(near(angle(Shoulder.Transform), 0.5, 0.1), "fading out " .. angle(Shoulder.Transform))
        task.wait(0.2)
        assert(Events[2] == "Ended 0", table.concat(Events, ","))
        assert(#Animator:GetPlayingAnimationTracks() == 0)
        assert(near(angle(Shoulder.Transform), 0), "back at rest")
        -- a track that is not looped ends by itself, holding its last pose while it fades
        local Once = Animator:LoadAnimation(Sequence({ {0, 0}, {0.3, 1} }))
        local Order = {}
        Once.Stopped:Connect(function() table.insert(Order, "Stopped") end)
        Once.Ended:Connect(function() table.insert(Order, "Ended") end)
        Once.DidLoop:Connect(function() table.insert(Order, "DidLoop") end)
        Once:Play(0)
        task.wait(0.35)
        assert(not Once.IsPlaying and near(Once.TimePosition, 0.3), "ended at its length")
        -- (it passed its end: DidLoop, and it fades out over 0.3 s before Ended)
        assert(table.concat(Order, ",") == "Stopped,DidLoop", table.concat(Order, ","))
        task.wait(0.2)
        assert(table.concat(Order, ",") == "Stopped,DidLoop", "still fading: " .. table.concat(Order, ","))
        task.wait(0.2)
        assert(table.concat(Order, ",") == "Stopped,DidLoop,Ended", table.concat(Order, ","))
        "#,
        2.0,
    );
}

#[test]
fn looping_markers_and_keyframes() {
    check(
        r#"
        local Model, Animator, Shoulder = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0, "Start"}, {0.25, 0.5, "Hit", { Impact = "big" }}, {0.5, 0} }, true))
        task.wait() -- its first track has the clip a frame later
        assert(Track.Looped, "Looped comes from the sequence")
        assert(Track:GetTimeOfKeyframe("Hit") == 0.25)
        local Found, Message = pcall(Track.GetTimeOfKeyframe, Track, "Nope")
        assert(not Found and Message == "Could not find a keyframe by that name!", Message)
        local Seen = {}
        Track.KeyframeReached:Connect(function(Name) table.insert(Seen, Name) end)
        Track:GetMarkerReachedSignal("Impact"):Connect(function(Value) table.insert(Seen, "Impact=" .. Value) end)
        local Loops = 0
        Track.DidLoop:Connect(function() Loops += 1 end)
        Track:Play(0)
        task.wait(1.1)
        assert(Loops == 2, "DidLoop " .. Loops)
        assert(Track.IsPlaying and Track.TimePosition < 0.5)
        -- (a keyframe's markers fire before its name)
        assert(table.concat(Seen, ","):sub(1, 23) == "Start,Impact=big,Hit,St", table.concat(Seen, ","))
        local Hits = 0
        for _, Name in Seen do if Name == "Hit" then Hits += 1 end end
        assert(Hits == 2, "Hit fired each loop: " .. table.concat(Seen, ","))
        -- Looped off from a script: it ends at the next end
        Track.Looped = false
        task.wait(0.6)
        assert(not Track.IsPlaying, "ended once Looped was turned off")
        "#,
        2.0,
    );
}

#[test]
fn higher_priorities_override_and_equal_ones_blend() {
    check(
        r#"
        local Model, Animator, Shoulder = Rig()
        local Idle = Animator:LoadAnimation(Sequence({ {0, 0.2}, {1, 0.2} }, true, Enum.AnimationPriority.Idle))
        local Action = Animator:LoadAnimation(Sequence({ {0, 1}, {1, 1} }, true, Enum.AnimationPriority.Action))
        Idle:Play(0)
        Action:Play(0)
        task.wait(0.1)
        assert(near(angle(Shoulder.Transform), 1, 0.01), "Action over Idle " .. angle(Shoulder.Transform))
        Action.Priority = Enum.AnimationPriority.Idle
        Action:AdjustWeight(1, 0)
        task.wait()
        assert(near(angle(Shoulder.Transform), 0.6, 0.02), "equal priorities blend " .. angle(Shoulder.Transform))
        Action:AdjustWeight(3, 0)
        task.wait()
        assert(near(angle(Shoulder.Transform), 0.8, 0.02), "by weight " .. angle(Shoulder.Transform))
        Action:Stop(0)
        Idle:Stop(0)
        task.wait()
        -- (a track stopped at once writes no pose again: the joint keeps the last one)
        assert(near(angle(Shoulder.Transform), 0.8, 0.02), "the pose stays once nothing plays " .. angle(Shoulder.Transform))
        assert(near(Action.WeightCurrent, 3) and not Action.IsPlaying, "and the weight " .. Action.WeightCurrent)
        "#,
        1.0,
    );
}

#[test]
fn humanoids_make_their_animator_and_bad_arguments_raise() {
    check(
        r#"
        local Model, Animator = Rig()
        Animator:Destroy()
        local Track = Model.Humanoid:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        assert(Model.Humanoid:FindFirstChildOfClass("Animator"), "Humanoid:LoadAnimation made an Animator")
        local Ok, Message = pcall(function() Model.Humanoid.Animator:LoadAnimation(nil) end)
        assert(not Ok and Message:find("LoadAnimation requires an Animation object"), Message)
        local Played
        Model.Humanoid.Animator.AnimationPlayed:Connect(function(Playing) Played = Playing end)
        Track:Play()
        task.wait()
        assert(Played == Track, "AnimationPlayed")
        -- a destroyed rig's tracks stay as they are (tools/parity/probes/studio_animator_destroyed.luau)
        local Stopped = false
        Track.Stopped:Connect(function() Stopped = true end)
        Model:Destroy()
        local Time = Track.TimePosition
        task.wait()
        task.wait()
        assert(Track.IsPlaying and not Stopped and Track.TimePosition == Time, "the track went on or stopped with its rig")
        Track:Stop(0)
        task.wait()
        assert(not Track.IsPlaying and Stopped)
        "#,
        0.5,
    );
}

#[test]
fn edit_mode_does_not_animate() {
    let (lua, engine) = start("edit");
    run(
        &lua,
        &engine,
        r#"
        local Model, Animator, Shoulder = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 1}, {1, 1} }))
        Track:Play(0)
        task.wait(0.3)
        assert(Track.TimePosition == 0 and near(angle(Shoulder.Transform), 0), "an Animator does not run in edit mode")
        "#,
        0.5,
    );
}

/// A KeyframeSequence file holding a two-key arm swing.
#[inline(never)]
pub(crate) fn write_sequence(path: &std::path::Path) {
    use rbx_dom_weak::{InstanceBuilder, WeakDom, types::{CFrame, Enum, Matrix3, Variant, Vector3}};
    let pose = |name: &str, angle: f32, weight: f32| {
        let (s, c) = angle.sin_cos();
        let rotation = Matrix3::new(Vector3::new(1.0, 0.0, 0.0), Vector3::new(0.0, c, -s), Vector3::new(0.0, s, c));
        InstanceBuilder::new("Pose")
            .with_name(name)
            .with_property("Weight", Variant::Float32(weight))
            .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 0.0, 0.0), rotation)))
            .with_property("EasingStyle", Variant::Enum(Enum::from_u32(0)))
            .with_property("EasingDirection", Variant::Enum(Enum::from_u32(0)))
    };
    let keyframe = |time: f32, angle: f32| {
        InstanceBuilder::new("Keyframe")
            .with_name("Keyframe")
            .with_property("Time", Variant::Float32(time))
            .with_child(pose("HumanoidRootPart", 0.0, 0.0).with_child(pose("Torso", 0.0, 0.0).with_child(pose("Right Arm", angle, 1.0))))
    };
    let sequence = InstanceBuilder::new("KeyframeSequence")
        .with_name("Swing")
        .with_property("Loop", Variant::Bool(false))
        .with_property("Priority", Variant::Enum(Enum::from_u32(4)))
        .with_child(keyframe(0.0, 0.0))
        .with_child(keyframe(0.8, 1.0));
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let id = dom.insert(root, sequence);
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[id]).expect("write");
    std::fs::write(path, bytes).expect("write file");
}

/// A file's decoded clip kept in the clip store: what a process decodes it into is stored, and another process (another cache,
/// the same store) reads that back instead of decoding the file, field for field the clip the decode made (but its id, a new
/// one, as a decode gives); bytes the store's layout does not hold whole read as nothing.
#[test]
fn a_files_decoded_clip_is_kept_for_the_next_process() {
    let directory = crate::test_temp::Temp::new("kept-clips");
    let file = directory.join("4343.rbxm");
    write_sequence(&file);
    let (_lua, engine) = start("play");
    let store = || crate::lua::modules::store::derived_store(&directory.join("state"), "clip-store", "test").expect("a store");
    let decoded = super::source::clip_from_file_stored(&engine, &file, store(), |dom| clip::Clip::find(&clip::FileTree(dom), dom.root_ref())).expect("decoded");
    store().flush();
    // (another process: a store opened on the same folder, which reads what the first published)
    let versioned = std::fs::read_dir(directory.join("state").join("clip-store")).unwrap().next().unwrap().unwrap().path();
    let other = crate::lua::modules::store::Store::open_at(versioned, crate::lua::modules::store::sha256(b"test"));
    let read = super::source::clip_from_file_stored(&engine, &file, other, |_| panic!("the stored clip is read, not decoded again")).expect("read");
    let fields = |clip: &clip::Clip| format!("{:?}", clip::Clip { id: 0, ..clip.clone() });
    assert_ne!(decoded.id, read.id, "a read clip has an id of its own");
    assert_eq!(fields(&decoded), fields(&read));
    assert!(decoded.length > 0.0 && !decoded.joints.is_empty(), "the file's keyframes");
    // the layout, every field: written, read back the same; cut short or added to, not read
    let mut full = (*decoded).clone();
    full.keyframes.push((0.25, "Hit".into()));
    full.markers.push(clip::Marker { time: 0.5, name: "Spark".into(), value: vec![0, 1, 2], curve: 1 });
    full.face.push(clip::ValueTrack { name: "JawDrop".into(), keys: vec![clip::ValueKey { time: 0.1, value: f64::NAN, style: 2, direction: 1 }] });
    full.uniform_times = true;
    full.even = true;
    full.curve = true;
    let bytes = super::kept_clip::write(&full);
    assert_eq!(fields(&super::kept_clip::read(&bytes).expect("read back")), fields(&full));
    assert!(super::kept_clip::read(&bytes[..bytes.len() - 1]).is_none());
    assert!(super::kept_clip::read(&[bytes.as_slice(), &[0]].concat()).is_none());
}

#[test]
fn sequences_load_from_mounted_files_and_missing_ids_warn_once() {
    let directory = crate::test_temp::Temp::new("animations");
    write_sequence(&directory.join("4242.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    // (the state dir's cache is the checkout's; nothing is cached under 999999999 there)
    let lines = run(
        &lua,
        &engine,
        r#"
        local Model, Animator, Shoulder = Rig()
        local Animation = Instance.new("Animation")
        Animation.AnimationId = "rbxassetid://4242"
        local Track = Animator:LoadAnimation(Animation)
        repeat task.wait() until Track.Length > 0
        assert(near(Track.Length, 0.8) and Track.Looped == false, "from the file: " .. Track.Length)
        assert(Track.Priority == Enum.AnimationPriority.Action3, tostring(Track.Priority))
        Track:Play(0)
        task.wait(0.4)
        assert(near(angle(Shoulder.Transform), 0.5, 0.05), "posed from the file " .. angle(Shoulder.Transform))
        local Missing = Instance.new("Animation")
        Missing.AnimationId = "rbxassetid://999999999"
        local A = Animator:LoadAnimation(Missing)
        local B = Animator:LoadAnimation(Missing)
        assert(A.Length == 0 and B.Length == 0)
        A:Play()
        task.wait(0.1)
        assert(A.IsPlaying, "a track without keyframes plays on")
        "#,
        1.0,
    );
    let warnings: Vec<&String> = lines.iter().filter(|line| line.contains("999999999")).collect();
    assert_eq!(warnings.len(), 1, "{lines:?}");
}

#[test]
fn local_models_and_shared_cache_supply_the_exact_selected_clip() {
    use rbx_dom_weak::{InstanceBuilder, WeakDom, types::Variant};
    let directory = crate::test_temp::Temp::new("animation-library");
    let shard = directory.join("12");
    std::fs::create_dir_all(&shard).unwrap();
    let bytes = shard.join("12f0aa457981bc73b8cd8a9992864138.bin");
    let metadata = bytes.with_extension("json");
    write_sequence(&bytes);
    let length = std::fs::metadata(&bytes).unwrap().len();
    let sidecar = |id, size| std::fs::write(&metadata, format!(r#"{{"uri":"rbxassetid://{id}","size":{size},"kind":"rbxm"}}"#)).unwrap();
    let file = directory.join("library.rbxm");
    let map = directory.join("bindings.json");
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let timed = |name: &str, time| InstanceBuilder::new("KeyframeSequence").with_name(name)
        .with_child(InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(time)));
    let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder").with_name("Moves")
        .with_child(timed("Unused", 1.0))
        .with_child(timed("Pick", 2.0))
        .with_child(InstanceBuilder::new("Animation").with_property("AnimationId", Variant::ContentId("rbxassetid://4848".into()))
            .with_child(timed("Linked", 3.0))));
    let mut data = Vec::new();
    rbx_binary::to_writer(&mut data, &dom, &[root]).unwrap();
    std::fs::write(&file, data).unwrap();
    std::fs::write(&map, r#"{"4747":{"file":"library.rbxm","path":["Moves","Pick"]},"4949":{"file":"library.rbxm","path":["Moves","Wrong"]}}"#).unwrap();
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![map, file, directory.clone()], download: false });
    let shared = || super::source::resolve(&engine, "rbxassetid://4646", false);
    sidecar(999, length);
    assert!(shared().is_err(), "different id");
    sidecar(4646, length + 1);
    assert!(shared().is_err(), "truncated file");
    sidecar(4646, length);
    run(
        &lua,
        &engine,
        r#"
        local _, Animator = Rig()
        local Provider = game:GetService("ContentProvider")
        for _, Case in { {4646, 0.8, "Swing"}, {4747, 2, "Pick"}, {4848, 3, "Linked"} } do
            local A = Instance.new("Animation")
            A.AnimationId = "rbxassetid://" .. Case[1]
            Provider:PreloadAsync({ A })
            assert(near(Animator:LoadAnimation(A).Length, Case[2]), A.AnimationId)
            local Clip = game:GetService("AnimationClipProvider"):GetAnimationClipAsync(A.AnimationId)
            local Sequence = game:GetService("KeyframeSequenceProvider"):GetKeyframeSequenceAsync(A.AnimationId)
            assert(Clip.Name == Case[3] and Sequence.Name == "KeyframeSequence", Clip.Name .. "/" .. Sequence.Name)
            local Last = 0
            for _, Key in Sequence:GetKeyframes() do Last = math.max(Last, Key.Time) end
            assert(near(Last, Case[2]), A.AnimationId)
        end
        local Wrong = Instance.new("Animation")
        Wrong.AnimationId = "rbxassetid://4949"
        Provider:PreloadAsync({ Wrong })
        assert(Provider:GetAssetFetchStatus(Wrong.AnimationId) == Enum.AssetFetchStatus.Failure)
        "#,
        5.0,
    );
}

#[test]
fn preload_does_not_wait_for_a_registered_animation_callback_to_finish() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Caller = coroutine.running()
        for _ = 1, 2 do
            local Started, Finished = false, false
            Content:PreloadAsync({A}, function(Id, Status)
                Started = coroutine.running() ~= Caller and Id == A.AnimationId and Status == Enum.AssetFetchStatus.Success
                task.wait(0.05)
                Finished = true
            end)
            assert(Started and not Finished)
            task.wait(0.1)
            assert(Finished)
        end
        "#,
        1.0,
    );
}

#[test]
fn preload_reports_ready_clips_before_the_next_task_step() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 1}, {1, 0} })
        local function Check(Items, Ready)
            task.wait()
            local Start, Deferred, Reports = os.clock(), false, 0
            task.defer(function() Deferred = true end)
            Content:PreloadAsync(Items, function(Id, Status)
                assert(Deferred and Status == Enum.AssetFetchStatus.Success)
                assert((os.clock() - Start < 0.005) == (Ready[Id] == true), "callback phase")
                Reports += 1
            end)
            assert(os.clock() - Start > 0.005 and Reports == #Items, "return phase")
        end
        Check({A, A}, {})
        Check({A, A}, {[A.AnimationId] = true})
        Check({B, A, B}, {[A.AnimationId] = true})
        Check({A, B}, {[A.AnimationId] = true, [B.AnimationId] = true})
        "#,
        1.0,
    );
}

#[test]
fn preload_of_registered_animations_yields_even_when_already_loaded() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Twin = A:Clone()
        local Blank = Instance.new("Animation")
        for _, Items in { {}, {Blank}, {A}, {A, Twin}, {A, A} } do
            local Fetch = Items[1] == A
            local Deferred, Reports = false, 0
            task.defer(function() Deferred = true end)
            Content:PreloadAsync(Items, function(Id, Status)
                assert(Id == A.AnimationId and Status == Enum.AssetFetchStatus.Success)
                assert(Content:GetAssetFetchStatus(Id) == Status)
                Reports += 1
            end)
            assert(Deferred == Fetch, "only calls with a clip yield")
            assert(Reports == (if Fetch then #Items else 0))
        end
        local Deferred = false
        task.defer(function() Deferred = true end)
        Content:PreloadAsync({ Twin })
        assert(Deferred, "the wait does not require a callback")
        "#,
        1.0,
    );
}

#[test]
fn a_registered_preload_returns_between_render_and_animation_outside_the_wait_batch() {
    check(
        r#"
        local Run = game:GetService("RunService")
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Render, Anim = 0, 0
        Run.PreRender:Connect(function() Render += 1 end)
        Run.PreAnimation:Connect(function() Anim += 1 end)
        for _, Signal in { Run.PreRender, Run.Heartbeat } do
            Signal:Wait()
            local AtRender, AtAnim, Order = Render, Anim, ""
            local function Queue(Tag)
                task.spawn(function() task.wait() Order ..= Tag end)
            end
            Queue("1")
            local DoneRender, DoneAnim, Status, Reused
            local Thread = task.spawn(function()
                Content:PreloadAsync({ A })
                DoneRender, DoneAnim = Render, Anim
                Status = Content:GetAssetFetchStatus(A.AnimationId)
                Order ..= "P"
                task.wait()
                Reused = true
            end)
            Queue("2")
            assert(Order == "" and not pcall(task.spawn, Thread), "parked until the response point")
            task.wait(0.05)
            assert(Order == "P12" and DoneRender == AtRender + 1 and DoneAnim == AtAnim, Order)
            assert(Status == Enum.AssetFetchStatus.Success and Reused, "status published and thread released")
        end
        "#,
        1.0,
    );
}

#[test]
fn callback_reports_can_arrive_early_but_the_call_returns_after_render() {
    check(
        r#"
        local Run = game:GetService("RunService")
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Render, Anim = 0, 0
        Run.PreRender:Connect(function() Render += 1 end)
        Run.PreAnimation:Connect(function() Anim += 1 end)
        for _, Fresh in { true, false } do
            Run.Heartbeat:Wait()
            local AtRender, AtAnim, Report = Render, Anim, nil
            Content:PreloadAsync({ A }, function(Id, Status)
                assert(Id == A.AnimationId and Status == Enum.AssetFetchStatus.Success)
                assert(Content:GetAssetFetchStatus(Id) == Status)
                Report = Render - AtRender
            end)
            assert(Report == (if Fresh then 1 else 0))
            assert(Render == AtRender + 1 and Anim == AtAnim)
        end
        "#,
        1.0,
    );
}

#[test]
fn pending_registered_preload_defers_the_track_header_but_prepares_only_once() {
    check(
        r#"
        task.wait()
        local _, Animator = Rig()
        local Content = game:GetService("ContentProvider")
        for i, Cancel in {false, true} do
            local A = Sequence({ {0, 0}, {i, 1} })
            local B = A:Clone()
            local Resumed = false
            local Thread = task.spawn(function()
                Content:PreloadAsync({A})
                Resumed = true
                assert(Animator:LoadAnimation(B).Length == i)
            end)
            if Cancel then task.cancel(Thread) end
            local T = os.clock()
            local First, Second = Animator:LoadAnimation(A), Animator:LoadAnimation(B)
            assert((os.clock() - T) * 1e6 < 100)
            assert(not Resumed and First.Length == 0 and Second.Length == 0)
            task.wait(0.06)
            assert(Resumed ~= Cancel and First.Length == i and Second.Length == i)
            assert(Animator:LoadAnimation(A).Length == i)
        end
        "#,
        1.0,
    );
}

#[test]
fn overlapping_registered_preloads_deliver_callbacks_by_asset_before_callers_return() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        local Log = {}
        for I, Item in {A, B, A:Clone()} do
            task.spawn(function()
                Content:PreloadAsync({Item}, function(Key)
                    assert(Key == Item.AnimationId)
                    table.insert(Log, "C" .. I)
                    if I == 1 then
                        task.wait(0.04)
                        table.insert(Log, "Done")
                    end
                end)
                table.insert(Log, "R" .. I)
            end)
        end
        assert(#Log == 0)
        task.wait(0.12)
        assert(table.concat(Log, " ") == "C1 C3 C2 R1 R3 R2 Done", table.concat(Log, " "))
        "#,
        1.0,
    );
}

#[test]
fn a_registered_preload_batch_reports_every_item_before_the_overlapping_callers_return() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        for I = 1, 2 do
            local A = Sequence({ {0, 0}, {I, 1} })
            local B = if I == 1 then A:Clone() else Sequence({ {0, 0}, {3, 1} })
            local Log = {}
            for Index, Items in {{A, B}, {B:Clone()}} do
                task.spawn(function()
                    Content:PreloadAsync(Items, function(Id)
                        table.insert(Log, "C" .. Index .. (Id == A.AnimationId and "A" or "B"))
                    end)
                    table.insert(Log, "R" .. Index)
                end)
            end
            task.wait(0.06)
            local Expected = if I == 1 then "C1A C1A C2A R1 R2" else "C1A C1B C2B R1 R2"
            assert(table.concat(Log, " ") == Expected, table.concat(Log, " "))
        end
        "#,
        1.0,
    );
}

#[test]
fn shared_registered_items_notify_by_clip_and_resume_after_the_last_required_clip() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        local Log = {}
        for Index, Items in {{A, B}, {A:Clone()}, {B:Clone(), A:Clone()}} do
            task.spawn(function()
                Content:PreloadAsync(Items, function(Id)
                    table.insert(Log, "C" .. Index .. (Id == A.AnimationId and "A" or "B"))
                end)
                table.insert(Log, "R" .. Index)
            end)
        end
        task.wait(0.06)
        local Expected = "C1A C2A C3A C1B C3B R2 R1 R3"
        assert(table.concat(Log, " ") == Expected, table.concat(Log, " "))
        "#,
        1.0,
    );
}

#[test]
fn an_early_registered_callback_keeps_its_place_among_pending_callers() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        Content:PreloadAsync({B})
        local Log = {}
        for Index, Item in {A, B} do
            task.spawn(function()
                Content:PreloadAsync({Item}, function()
                    table.insert(Log, "C" .. Index)
                end)
                table.insert(Log, "R" .. Index)
            end)
        end
        assert(#Log == 0)
        task.wait(0.06)
        assert(table.concat(Log, " ") == "C2 C1 R2 R1", table.concat(Log, " "))
        "#,
        1.0,
    );
}

#[test]
fn a_registered_preload_issued_after_provider_arrival_waits_for_the_next_batch() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        local C = Sequence({ {0, 0}, {3, 1} })
        local Run = game:GetService("RunService")
        local Started, Received
        local Beats = 0
        Run.Heartbeat:Connect(function() Beats += 1 end)
        task.spawn(function()
            Provider:GetKeyframeSequenceAsync(C.AnimationId)
            Started = Beats
            Content:PreloadAsync({B}, function()
                Received = Beats
            end)
        end)
        Content:PreloadAsync({A})
        assert(Started ~= nil)
        task.wait(0.06)
        assert(Received == Started + 1, `{Started} -> {Received}`)
        "#,
        1.0,
    );
}

#[test]
fn a_partly_ready_registered_list_keeps_priority_over_a_later_request_for_its_last_item() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        Content:PreloadAsync({A})
        local Log = {}
        for Index, Items in {{A, B}, {B:Clone()}} do
            task.spawn(function()
                Content:PreloadAsync(Items, function(Id)
                    table.insert(Log, "C" .. Index .. (Id == A.AnimationId and "A" or "B"))
                end)
                table.insert(Log, "R" .. Index)
            end)
        end
        task.wait(0.06)
        assert(table.concat(Log, " ") == "C1A C1B C2B R1 R2", table.concat(Log, " "))
        "#,
        1.0,
    );
}

#[test]
fn shared_registered_preloads_report_success_before_the_last_occurrence() {
    let (lua, engine) = start("play");
    // The test place runs handlers immediately. A bare test engine defaults to Deferred.
    engine.state.borrow_mut().sched.signal_mode = crate::scheduler::in_base::SignalMode::Immediate;
    run(
        &lua, &engine,
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Id = A.AnimationId
        local Events = {}
        local function Record(Event)
            table.insert(Events, Event .. Content:GetAssetFetchStatus(Id).Name:sub(1, 1))
        end
        local Changed = Content:GetAssetFetchStatusChangedSignal(Id)
        Changed:Connect(function(Status) Record(Status.Name:sub(1, 1)) end)
        local function Callback(Key, Status)
            assert(Key == Id and Status == Enum.AssetFetchStatus.Success)
            Record("C")
        end
        Content:PreloadAsync({ A, A, A }, Callback)
        assert(table.concat(Events, " ") == "LL CS CS SS CS", table.concat(Events, " "))
        table.clear(Events)
        Content:PreloadAsync({ A, A }, Callback)
        assert(table.concat(Events, " ") == "LS SS CS LS SS CS", table.concat(Events, " "))
        table.clear(Events)
        Content:PreloadAsync({ A })
        assert(table.concat(Events, " ") == "LS SS", table.concat(Events, " "))
        "#,
        1.0,
    );
}

#[test]
fn a_plain_registered_request_counts_as_the_last_waiter() {
    let (lua, engine) = start("play");
    engine.state.borrow_mut().sched.signal_mode = crate::scheduler::in_base::SignalMode::Immediate;
    run(
        &lua, &engine,
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Events = {}
        local function Log(Value) table.insert(Events, Value) end
        Content:GetAssetFetchStatusChangedSignal(A.AnimationId):Connect(function(Value) Log(Value.Name) end)
        task.spawn(function()
            Content:PreloadAsync({ A }, function() Log("Callback") end)
            Log("First")
        end)
        Content:PreloadAsync({ A })
        Log("Second")
        assert(table.concat(Events, " ") == "Loading Callback Success First Second", table.concat(Events, " "))
        "#,
        1.0,
    );
}

#[test]
fn mixed_registered_reports_survive_cancellation_and_a_reentrant_listener() {
    let (lua, engine) = start("play");
    engine.state.borrow_mut().sched.signal_mode = crate::scheduler::in_base::SignalMode::Immediate;
    run(
        &lua, &engine,
        r#"
        local Content = game:GetService("ContentProvider")
        for Index = 1, 2 do
            local A = Sequence({ {0, 0}, {1, Index} })
            local B = Sequence({ {0, 0}, {1, Index + 10} })
            Content:PreloadAsync({ A })
            local Events = {}
            local Warm, Fresh, Nested, Outer, Resumed = 0, 0, 0, false, false
            Content:GetAssetFetchStatusChangedSignal(B.AnimationId):Connect(function(Value)
                table.insert(Events, Value.Name)
            end)
            Content:GetAssetFetchStatusChangedSignal(A.AnimationId):Connect(function(Value)
                if Value ~= Enum.AssetFetchStatus.Success then return end
                assert(Content:GetAssetFetchStatus(B.AnimationId) == Enum.AssetFetchStatus.Loading)
                Content:PreloadAsync({ B }, function() Nested += 1 end)
                Resumed = true
            end)
            local Caller = task.spawn(function()
                Content:PreloadAsync(if Index == 1 then { A, B } else { B, A }, function(Id)
                    if Id == A.AnimationId then Warm += 1 else Fresh += 1 end
                end)
                Outer = true
            end)
            task.cancel(Caller)
            task.wait(0.1)
            assert(Warm == 1 and Fresh == 1 and Nested == 1 and not Outer and Resumed)
            assert(table.concat(Events, " ") == "Loading Success", table.concat(Events, " "))
        end
        "#,
        1.0,
    );
}

#[test]
fn mixed_registered_loading_waits_for_the_earlier_warm_item_only_on_eligible_lists() {
    let (lua, engine) = start("play");
    engine.state.borrow_mut().sched.signal_mode = crate::scheduler::in_base::SignalMode::Immediate;
    run(
        &lua, &engine,
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        Content:PreloadAsync({ A })
        for Index = 1, 2 do
            local B = Sequence({ {0, 0}, {1, Index + 1} })
            local Events = {}
            local Items = { A, B }
            if Index == 2 then table.insert(Items, "rbxasset://textures/face.png") end
            Content:GetAssetFetchStatusChangedSignal(B.AnimationId):Connect(function(Value)
                table.insert(Events, Value.Name)
            end)
            Content:PreloadAsync(Items, function(Id)
                if Id == A.AnimationId then table.insert(Events, "Warm") end
            end)
            task.wait()
            -- A mixed asset list takes the ordinary task.wait path. The provider can finish
            -- the registered clip before that caller wakes and runs its callbacks.
            local Expected = if Index == 1 then "Warm Loading Success" else "Loading Success Warm"
            assert(table.concat(Events, " ") == Expected, table.concat(Events, " "))
        end
        "#,
        1.0,
    );
}

#[test]
fn mixed_registered_notifications_do_not_force_deferred_handlers_to_run() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {1, 2} })
        Content:PreloadAsync({ A })
        local Events = {}
        Content:GetAssetFetchStatusChangedSignal(B.AnimationId):Connect(function(Value)
            table.insert(Events, Value.Name)
        end)
        Content:PreloadAsync({ A, B }, function(Id)
            table.insert(Events, if Id == A.AnimationId then "Warm" else "Fresh")
        end)
        task.wait(0.06)
        assert(table.concat(Events, " ") == "Warm Loading Fresh Success", table.concat(Events, " "))
        "#,
        1.0,
    );
}

#[test]
fn a_registered_response_respects_deferred_listeners() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Events = {}
        Content:GetAssetFetchStatusChangedSignal(A.AnimationId):Connect(function(Value)
            table.insert(Events, Value.Name)
        end)
        Content:PreloadAsync({ A }, function()
            table.insert(Events, "Callback")
        end)
        task.wait(0.06)
        assert(table.concat(Events, " ") == "Loading Callback Success", table.concat(Events, " "))
        "#,
        1.0,
    );
}

#[test]
fn cancelling_a_pending_registered_preload_keeps_the_callback_and_status_change() {
    check(
        r#"
        task.wait()
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Id = A.AnimationId
        local Reported, Returned = 0, false
        local Thread = task.spawn(function()
            Content:PreloadAsync({A}, function(Key, Status)
                assert(Key == Id and Status == Enum.AssetFetchStatus.Success)
                assert(Content:GetAssetFetchStatus(Key) == Status)
                Reported += 1
            end)
            Returned = true
        end)
        assert(Content:GetAssetFetchStatus(Id) == Enum.AssetFetchStatus.Loading)
        task.cancel(Thread)
        task.wait(0.06)
        assert(Reported == 1 and not Returned)
        assert(Content:GetAssetFetchStatus(Id) == Enum.AssetFetchStatus.Success)
        "#,
        1.0,
    );
}

#[test]
fn a_cancelled_registered_preload_stays_cancelled_and_empty_lists_do_not_wait() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local A = Sequence({ {0, 0}, {1, 1} })
        local Resumed, Deferred = false, false
        task.defer(function() Deferred = true end)
        Content:PreloadAsync({})
        assert(not Deferred)
        local Thread = task.spawn(function()
            Content:PreloadAsync({ A })
            Resumed = true
        end)
        task.cancel(Thread)
        task.wait(0.05)
        assert(Deferred and not Resumed)
        "#,
        1.0,
    );
}

#[test]
fn preload_and_playback_share_asset_status() {
    let directory = crate::test_temp::Temp::new("fetch-status");
    write_sequence(&directory.join("3434.rbxm"));
    write_sequence(&directory.join("3535.rbxm"));
    std::fs::write(directory.join("3636.rbxm"), b"not a clip").unwrap();
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    run(
        &lua,
        &engine,
        r#"
        local _, Animator = Rig()
        local Provider = game:GetService("ContentProvider")
        local Status = Enum.AssetFetchStatus
        local function Animation(Id)
            local A = Instance.new("Animation")
            A.AnimationId = "rbxassetid://" .. Id
            return A
        end
        local A = Animation(3434)
        local Events = {}
        local Changed = Provider:GetAssetFetchStatusChangedSignal(A.AnimationId)
        assert(Changed == Provider:GetAssetFetchStatusChangedSignal(A.AnimationId))
        Changed:Connect(function(After) table.insert(Events, After.Name) end)
        assert(Provider:GetAssetFetchStatus(A.AnimationId) == Status.None)
        local Track = Animator:LoadAnimation(A)
        assert(Provider:GetAssetFetchStatus(A.AnimationId) == Status.Loading)
        assert(Provider.RequestQueueSize == 1)
        task.wait(0.6)
        assert(Provider.RequestQueueSize == 0)
        assert(near(Track.Length, 0.8) and Provider:GetAssetFetchStatus(A.AnimationId) == Status.Success)
        Provider:PreloadAsync({ A })
        task.wait()
        assert(table.concat(Events, ",") == "Loading,Success", table.concat(Events, ","))

        local B = Animation(3535)
        Provider:PreloadAsync({ B.AnimationId })
        assert(Provider:GetAssetFetchStatus(B.AnimationId) == Status.Success)
        assert(near(Animator:LoadAnimation(B).Length, 0.8), "a preloaded URI should be ready")
        local Folder = Instance.new("Folder")
        local Broken, Missing = Animation(3636), Animation(3737)
        Broken.Parent, Missing.Parent = Folder, Folder
        local Sound = Instance.new("Sound")
        Sound.SoundId = "rbxasset://sounds/uuhhh.mp3"
        Sound.Parent = Folder
        local Silent = Instance.new("Sound")
        Silent.SoundId = "rbxassetid://3838"
        Silent.Parent = Folder
        local Results = {}
        Provider:PreloadAsync({ Folder, "rbxassetid://3939" }, function(Id, Final)
            assert(Provider:GetAssetFetchStatus(Id) == Final)
            Results[Id] = Final
        end)
        assert(Results[Sound.SoundId] == Status.Success and Results[Silent.SoundId] == Status.Failure)
        assert(Results[Broken.AnimationId] == Status.Failure and Results[Missing.AnimationId] == Status.Failure)
        assert(Results["rbxassetid://3939"] == Status.Failure)
        assert(Animator:LoadAnimation(Broken).Length == 0)
        "#,
        3.0,
    );
}

/// PreloadAsync of Roblox's own content files as a Studio 0.751 play test's client and server end them (studio_preload_files.luau,
/// studio_preload_no_asset.luau and studio_preload_logs.luau): a text id is fetched as an image, a Sound's file and a video's read
/// Success, there or not, a missing mesh or video logs, and on a server an image never ends: no callback, no status, and the call waits.
#[test]
fn preloaded_content_files_end_as_on_a_client_and_an_image_never_ends_on_a_server() {
    let install = crate::test_temp::Temp::new("preload-install");
    for (folder, file) in [("textures", "there.png"), ("sounds", "there.wav"), ("fonts", "there.mesh")] {
        let folder = install.join("content").join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(file), b"-").unwrap();
    }
    let script = r#"
        local Provider = game:GetService("ContentProvider")
        local function Preload(Label, Id, Item)
            local Seen, Outcome = {}, "waits"
            local Thread = task.spawn(function()
                Provider:PreloadAsync({ Item }, function(Given, Final)
                    assert(Given == Id, Given)
                    table.insert(Seen, Final.Name)
                end)
                Outcome = "returned"
            end)
            for _ = 1, 5 do
                task.wait()
            end
            if Outcome == "waits" then
                task.cancel(Thread)
            end
            print(Label, Outcome, table.concat(Seen, ","), Provider:GetAssetFetchStatus(Id).Name)
        end
        local function Through(Class, Property, Id)
            local Item = Instance.new(Class)
            Item[Property] = Id
            Preload(Class .. " " .. string.match(Id, "[^/]+$"), Id, Item)
        end
        for _, Id in { "rbxasset://textures/there.png", "rbxasset://textures/gone.png", "rbxasset://sounds/there.wav", "rbxasset://fonts/there.mesh", "no id" } do
            Preload("text " .. string.match(Id, "[^/]+$"), Id, Id)
        end
        Preload("empty text", "", "")
        -- (a file of its own each: a status stays)
        Through("Decal", "Texture", "RBXASSET://textures/there.png")
        Through("ImageLabel", "Image", "rbxasset://textures/gone too.png")
        Through("Sound", "SoundId", "rbxasset://sounds/gone.wav")
        Through("SpecialMesh", "MeshId", "RBXASSET://fonts/there.mesh")
        Through("SpecialMesh", "MeshId", "rbxasset://fonts/gone.mesh")
        Through("Animation", "AnimationId", "rbxasset://gone")
        Through("VideoFrame", "Video", "rbxasset://videos/gone.webm")
    "#;
    let lines = |run_context: crate::RunContext| {
        let engine = Engine::new(Options { mode: "play".into(), run_context, local_player: false, ..Options::default() }).expect("engine");
        let lua = Lua::new().expect("VM");
        engine_lua::start(&lua, &engine).expect("start");
        let lines = crate::player_scripts::tests::with_install(Some(install.clone()), || run(&lua, &engine, script, 3.0));
        let logged: Vec<_> = lines.iter().filter(|line| line.starts_with("warn: ") || line.starts_with("error: ")).cloned().collect();
        assert_eq!(
            logged,
            [
                "error: MeshContentProvider failed to process rbxasset://fonts/gone.mesh because 'could not fetch'",
                "warn: Asset rbxasset://videos/gone.webm is only supported in Studio",
                "error: Failed to load video rbxasset://videos/gone.webm: Request failed",
            ],
        );
        lines.into_iter().filter(|line| line.starts_with("print: ")).collect::<Vec<_>>()
    };
    let both = [
        "Sound gone.wav returned Success Success",
        "SpecialMesh there.mesh returned Success Success",
        "SpecialMesh gone.mesh returned Failure Failure",
        "Animation gone returned Failure Failure",
        "VideoFrame gone.webm returned Success Success",
    ];
    let expected = |images: [&str; 8]| -> Vec<String> { images.iter().chain(&both).map(|line| format!("print: {line}")).collect() };
    assert_eq!(
        lines(crate::RunContext::Client),
        expected([
            "text there.png returned Success Success",
            "text gone.png returned Failure Failure",
            "text there.wav returned Failure Failure",
            "text there.mesh returned Failure Failure",
            "text no id returned Failure Failure",
            "empty text returned  Failure",
            "Decal there.png returned Success Success",
            "ImageLabel gone too.png returned Failure Failure",
        ]),
    );
    assert_eq!(
        lines(crate::RunContext::Server),
        expected([
            "text there.png waits  None",
            "text gone.png waits  None",
            "text there.wav waits  None",
            "text there.mesh waits  None",
            "text no id waits  None",
            "empty text returned  Failure",
            "Decal there.png waits  None",
            "ImageLabel gone too.png waits  None",
        ]),
    );
}

#[test]
fn preload_without_an_install_needs_more_than_a_matching_extension() {
    let (lua, engine) = start("play");
    let lines = run(
        &lua,
        &engine,
        r#"
        local Provider = game:GetService("ContentProvider")
        local Image = Instance.new("ImageLabel")
        Image.Image = "rbxasset://textures/ui/Other.png"
        local Mesh = Instance.new("SpecialMesh")
        Mesh.MeshId = "rbxasset://fonts/other.mesh"
        local function Report(Id, Final)
            assert(Provider:GetAssetFetchStatus(Id) == Final)
            print(Id, Final.Name)
        end
        Provider:PreloadAsync({ "RBXASSET://Textures/Face.PNG", Image, Mesh }, Report)
        Provider:PreloadAsync({ Image.Image, Image.Image }, Report)
        "#,
        3.0,
    );
    assert_eq!(
        lines,
        [
            "error: MeshContentProvider failed to process rbxasset://fonts/other.mesh because 'could not fetch'",
            "print: RBXASSET://Textures/Face.PNG Success",
            "print: rbxasset://textures/ui/Other.png Failure",
            "print: rbxasset://fonts/other.mesh Failure",
            "print: rbxasset://textures/ui/Other.png Failure",
            "print: rbxasset://textures/ui/Other.png Failure",
        ],
    );
}

#[test]
fn an_asset_arrives_after_its_first_fetch() {
    let directory = crate::test_temp::Temp::new("animation-fetch");
    write_sequence(&directory.join("4444.rbxm"));
    write_sequence(&directory.join("4545.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    run(
        &lua,
        &engine,
        r#"
        local Model, Animator, Shoulder = Rig()
        local function Animation(Id)
            local Animation = Instance.new("Animation")
            Animation.AnimationId = Id
            return Animation
        end
        -- on its way: Length 0, the defaults, IsPlaying when played, no pose, TimePosition as set
        local Track = Animator:LoadAnimation(Animation("rbxassetid://4444"))
        assert(Track.Length == 0 and Track.Looped == false and Track.Priority == Enum.AnimationPriority.Action, "on its way")
        Track:Play()
        local Held = Animator:LoadAnimation(Animation("http://www.roblox.com/asset/?id=4444"))
        Held.Priority = Enum.AnimationPriority.Movement
        Held.Looped = false
        Held:Play(0)
        Held.TimePosition = 0.4
        local Waited = task.wait(0.2)
        assert(Track.IsPlaying and Track.TimePosition == 0 and Track.WeightCurrent == 0, "it waits")
        -- stopped on its way: with no fade it leaves the list at the next steps, with one not before its asset is here
        local Other = Animator:LoadAnimation(Animation("rbxassetid://4444"))
        local Ends = 0
        Other.Ended:Connect(function() Ends += 1 end)
        Other:Play(0)
        Other:Stop(0.1)
        Waited += task.wait(0.15)
        assert(#Animator:GetPlayingAnimationTracks() == 3 and Ends == 0, "a fade waits for the asset")
        Other:Play(0)
        Other:Stop(0)
        Waited += task.wait(0.03)
        assert(#Animator:GetPlayingAnimationTracks() == 2 and Ends == 1 and Other.Length == 0, "no fade to wait for")
        assert(near(Held.TimePosition, 0.4, 1e-6) and angle(Shoulder.Transform) == 0, "no pose before it arrives")
        -- (Studio 0.751, a client and a server, 22 of Roblox's own animations: one set past the asset is taken into it as it comes, with a
        -- DidLoop; on an asset that is here, none)
        local Loops = 0
        local function Past()
            local _, Animator = Rig()
            local Past = Animator:LoadAnimation(Animation("rbxassetid://4444"))
            Past.DidLoop:Connect(function() Loops += 1 end)
            Past:Play(0, 1, 0)
            Past.TimePosition = 2.1
        end
        Past()
        repeat Waited += task.wait() until Track.Length > 0
        assert(near(Waited, 0.45, 0.04), "the first fetch " .. Waited)
        assert(near(Track.Length, 0.8) and Track.Priority == Enum.AnimationPriority.Action3, "the asset's own")
        assert(near(Held.Length, 0.8) and Held.Priority == Enum.AnimationPriority.Movement, "a track of the same asset shares its fetch; what a script set holds")
        -- a playing track starts there: its time from where it was, its fade from 0
        task.wait(0.05)
        assert(Track.TimePosition > 0 and Track.TimePosition < 0.1 and Track.WeightCurrent > 0 and Track.WeightCurrent < 1, "from its start " .. Track.TimePosition .. " " .. Track.WeightCurrent)
        assert(Held.TimePosition > 0.4 and Held.TimePosition < 0.5, "from the TimePosition set " .. Held.TimePosition)
        assert(Loops == 1, "past the asset on its way " .. Loops)
        Past()
        task.wait(0.05)
        assert(Loops == 1, "past the asset that is here " .. Loops)
        -- fetched: at once, under any spelling of the asset (a pinned version is its latest to a client)
        assert(near(Animator:LoadAnimation(Animation("rbxassetid://4444&version=3")).Length, 0.8), "an asset fetched before loads at once")
        -- PreloadAsync waits for the animations among its items and their descendants
        local Folder = Instance.new("Folder")
        Animation("rbxassetid://4545").Parent = Folder
        local Start = os.clock()
        game:GetService("ContentProvider"):PreloadAsync({ Folder, "rbxassetid://4545" })
        assert(near(os.clock() - Start, 0.45, 0.05), "PreloadAsync waits " .. os.clock() - Start)
        assert(near(Animator:LoadAnimation(Animation("rbxassetid://4545")).Length, 0.8), "preloaded: at once")
        Start = os.clock()
        game:GetService("ContentProvider"):PreloadAsync({ Folder })
        assert(os.clock() - Start < 0.05, "a fetched asset's preload is one frame")
        "#,
        2.0,
    );
}

/// An asset asked for by a rig in the DataModel comes although the rig was taken out since, and nothing plays there until the rig is back; a
/// rig outside asks for none (tools/parity/probes/animation_load_then_out.luau, animation_late_clips.luau).
#[test]
fn an_asset_comes_to_a_rig_taken_out_since_the_load() {
    let directory = crate::test_temp::Temp::new("animation-out");
    write_sequence(&directory.join("4646.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    run(
        &lua,
        &engine,
        r#"
        local Animation = Instance.new("Animation")
        Animation.AnimationId = "rbxassetid://4646"
        local function Loaded(Parent)
            local Model, Animator = Rig()
            Model.Parent = Parent
            local Track = Animator:LoadAnimation(Animation)
            Track:Play(0)
            return Model, Track
        end
        local Model, Track = Loaded(workspace)
        local Outside, Waits = Loaded(nil)
        Model.Parent = nil
        assert(Track.Length == 0, "on its way")
        task.wait(0.6)
        assert(near(Track.Length, 0.8) and Track.IsPlaying and Track.TimePosition == 0, `outside: {Track.Length} at {Track.TimePosition}`)
        assert(Waits.Length == 0, "never asked for")
        Model.Parent, Outside.Parent = workspace, workspace
        task.wait(0.1)
        assert(Track.TimePosition > 0, "back")
        assert(near(Waits.Length, 0.8) and Waits.TimePosition > 0, "asked for as its rig came in")
        "#,
        1.0,
    );
}

/// An AnimationId read as Studio 0.747's client reads it (2026-11-24; crate::content_id::animation): the digits after
/// `rbxassetid://` name the asset and what follows them is never read, so `&version=V` (Roblox's pinned spelling),
/// `?version=V`, `/` or `#` all load its latest version; an id the client cannot read raises from LoadAnimation in its
/// words; and PreloadAsync calls back with each Animation's id and whether it loads.
#[test]
fn pinned_animation_ids_load_the_assets_latest_version() {
    let directory = crate::test_temp::Temp::new("animation-pinned");
    write_sequence(&directory.join("4848.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    let lines = run(
        &lua,
        &engine,
        r#"
        local Model, Animator = Rig()
        local function Animation(Id)
            local Animation = Instance.new("Animation")
            Animation.AnimationId = Id
            return Animation
        end
        for _, Id in {
            "rbxassetid://4848&version=1", "rbxassetid://4848&version=999", "rbxassetid://4848?version=1", "rbxassetid://4848&id=1",
            "rbxassetid://4848/&version=1", "rbxassetid://4848#x", "rbxassetid://04848abc", "http://www.roblox.com/asset/?id=4848#x",
        } do
            local A = Animation(Id)
            assert(A.AnimationId == Id and A.AnimationContent.Uri == Id, "kept as written: " .. A.AnimationId)
            local Track = Animator:LoadAnimation(A)
            local Waited = 0
            while Track.Length == 0 and Waited < 1 do Waited += task.wait() end
            assert(near(Track.Length, 0.8), Id .. ": " .. Track.Length)
        end
        for Id, Expected in {
            ["4848"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            [" rbxassetid://4848"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            ["RBXASSETID://4848"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            ["www.roblox.com/asset/?id=4848"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            ["rbxassetid:///4848&version=1"] = "Invalid animation id '<error:  assetid does not start with a number>': ",
            ["http://www.roblox.com/asset/?id=4848&foo=bar"] = "Invalid animation id 'rbxassetid://4848': ",
            ["rbxtemp://12"] = "Invalid animation id '<error: rbxtemp:// not allowed>': ",
            [""] = "LoadAnimation requires the asset id to not be empty",
        } do
            local Ok, Message = pcall(Animator.LoadAnimation, Animator, Animation(Id))
            assert(not Ok and Message == Expected, `{Id}: {Message}`)
        end
        -- a web URL's last value is the asset a client asks for: ?id=N&version=V is asset V
        local Other = Animator:LoadAnimation(Animation("http://www.roblox.com/asset/?id=4848&version=7"))
        task.wait(0.6)
        assert(Other.Length == 0, "asset 7 is not here")
        local Folder = Instance.new("Folder")
        for _, Id in { "rbxassetid://4848&version=2", "", "4848", "rbxassetid://4848#x", "rbxassetid://7" } do
            Animation(Id).Parent = Folder
        end
        local Seen = {}
        game:GetService("ContentProvider"):PreloadAsync({ Folder, Instance.new("Part") }, function(Id, Status)
            table.insert(Seen, `{Id} {Status.Name}`)
        end)
        local Text = table.concat(Seen, ", ")
        assert(Text == "rbxassetid://4848&version=2 Success, 4848 Failure, rbxassetid://4848#x Failure, rbxassetid://7 Failure", Text)
        "#,
        3.0,
    );
    // (an id no client can read raises; it is never a load that failed)
    assert!(!lines.iter().any(|line| line.contains("Failed to load animation 4848") || line.contains("Failed to load animation  rbxassetid")), "{lines:?}");
}

/// An Animator outside the DataModel reads no id (measured, Studio 0.748, a playing client and a server alike, 2026-12-01): one
/// no client can read loads a track of no length that plays, with no warning, under no parent or under a Humanoid or an
/// AnimationController in a parentless model or one taken out of the Workspace, and the track still plays once its Animator is
/// moved in; the same id raises from an Animator in the DataModel, under any service
#[test]
fn an_animator_outside_the_data_model_reads_no_id() {
    let (lua, engine) = start("play");
    let lines = run(
        &lua,
        &engine,
        r#"
        local function holder(Class, Parent)
            local Model = Instance.new("Model")
            local Holder = Instance.new(Class)
            Holder.Parent = Model
            Model.Parent = Parent
            return Holder
        end
        local function load(Parent, Id)
            local Animator = Instance.new("Animator")
            Animator.Parent = Parent
            local Animation = Instance.new("Animation")
            Animation.AnimationId = Id
            return pcall(Animator.LoadAnimation, Animator, Animation)
        end
        local TakenOut = holder("AnimationController", workspace)
        TakenOut.Parent.Parent = nil
        for _, Parent in { false, holder("Humanoid", nil), holder("AnimationController", nil), TakenOut } do
            for _, Id in { "SoundId", "4848" } do
                local Ok, Track = load(Parent or nil, Id)
                assert(Ok and typeof(Track) == "Instance" and Track.ClassName == "AnimationTrack" and Track.Length == 0, `{Id}: {Track}`)
                assert(pcall(Track.Play, Track), Id)
            end
        end
        for _, Parent in { holder("Humanoid", workspace), holder("AnimationController", workspace), holder("AnimationController", game:GetService("ReplicatedStorage")) } do
            local Ok, Message = load(Parent, "SoundId")
            assert(not Ok and Message == "Invalid animation id '<error: unknown AssetId protocol>': ", Message)
        end
        local Animator = Instance.new("Animator")
        local Animation = Instance.new("Animation")
        Animation.AnimationId = "SoundId"
        local Track = Animator:LoadAnimation(Animation)
        Animator.Parent = holder("AnimationController", workspace)
        assert(pcall(Track.Play, Track), "moved in")
        "#,
        0.5,
    );
    assert!(!lines.iter().any(|line| line.contains("Failed to load animation")), "{lines:?}");
}

/// `Describe(Sequence)`: a KeyframeSequence's tree as text (classes, names, nesting, the values a
/// clip reads), for comparing copies.
const DESCRIBE: &str = r#"
local function Describe(Sequence)
	local Lines = { `{Sequence.ClassName} {Sequence.Name} Loop={Sequence.Loop} {Sequence.Priority.Name}` }
	local function Visit(Node, Depth)
		for _, Child in Node:GetChildren() do
			local Line = `{string.rep(" ", Depth)}{Child.ClassName} {Child.Name}`
			if Child:IsA("Keyframe") then
				Line ..= ` Time={Child.Time}`
			elseif Child:IsA("Pose") then
				Line ..= ` Weight={Child.Weight} X={string.format("%.4f", angle(Child.CFrame))} {Child.EasingStyle.Name} {Child.EasingDirection.Name}`
			elseif Child:IsA("KeyframeMarker") then
				Line ..= ` Value={Child.Value}`
			end
			table.insert(Lines, Line)
			Visit(Child, Depth + 1)
		end
	end
	Visit(Sequence, 1)
	return table.concat(Lines, "\n")
end
"#;

#[test]
fn first_registered_provider_copies_return_before_animation_and_repeats_are_immediate() {
    check(
        r#"
        local Run = game:GetService("RunService")
        local Content = game:GetService("ContentProvider")
        local Clips = game:GetService("AnimationClipProvider")
        local Render, Anim = 0, 0
        Run.PreRender:Connect(function() Render += 1 end)
        Run.PreAnimation:Connect(function() Anim += 1 end)
        for i, Service in { Provider, Clips, Clips } do
            local Source = Instance.new("KeyframeSequence")
            local Key = Instance.new("Keyframe")
            Key.Time = i
            Key.Parent = Source
            Source.Loop = true
            local Id = Provider:RegisterKeyframeSequence(Source)
            if i == 3 then Source.Loop = false end
            local Get = if Service == Provider then Provider.GetKeyframeSequenceAsync else Clips.GetAnimationClipAsync
            Run.PreRender:Wait()
            local R, A, Order = Render, Anim, ""
            task.spawn(function() task.wait() Order ..= "1" end)
            local First, Second, EndR, EndA
            local Thread = task.spawn(function()
                First = Get(Service, Id)
                Order ..= "F"
                Second = Get(Service, Id)
                EndR, EndA = Render, Anim
                Order ..= "S"
            end)
            task.spawn(function() task.wait() Order ..= "2" end)
            assert(Order == "" and not pcall(task.spawn, Thread))
            task.wait(0.05)
            assert(Order == "FS12" and EndR == R + 1 and EndA == A, Order)
            assert(First == Second and First ~= Source and First.Parent == nil and First.Loop)
            assert(Content:GetAssetFetchStatus(Id) == Enum.AssetFetchStatus.Success)
        end
        "#,
        1.0,
    );
}

#[test]
fn only_the_first_script_track_pays_to_prepare_a_registered_sequence() {
    check(
        r#"
        task.wait()
        local _, Animator = Rig()
        local Content = game:GetService("ContentProvider")
        local Clips = game:GetService("AnimationClipProvider")
        local function Load(A)
            local T = os.clock()
            local Track = Animator:LoadAnimation(A)
            return (os.clock() - T) * 1e6, Track
        end
        for i, Kind in {"fresh", "sequence", "clip", "preload"} do
            local A = Sequence({ {0, 0}, {i, 1} })
            if Kind == "sequence" then Provider:GetKeyframeSequenceAsync(A.AnimationId)
            elseif Kind == "clip" then Clips:GetAnimationClipAsync(A.AnimationId)
            elseif Kind == "preload" then Content:PreloadAsync({A}) end
            local B = A:Clone()
            local First, Track = Load(A)
            local Again, Other = Load(B)
            assert((First > 350) == (Kind == "fresh" or Kind == "sequence"), Kind .. " " .. First)
            assert(Again < 20 and Track ~= Other)
            task.wait(0.06)
            assert(Track.Length == i and Other.Length == i and Load(B) < 20)
        end
        "#,
        1.0,
    );
}

#[test]
fn a_track_requested_at_sequence_return_misses_just_that_animation_step() {
    check(
        r#"
        local _, Animator = Rig()
        local Content = game:GetService("ContentProvider")
        local Run = game:GetService("RunService")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 0}, {2, 1} })
        Run.PreRender:Wait()
        Provider:GetKeyframeSequenceAsync(A.AnimationId)
        local First = Animator:LoadAnimation(A)
        local Second = Animator:LoadAnimation(A)
        local Ordinary = Animator:LoadAnimation(B)
        assert(Content:GetAssetFetchStatus(B.AnimationId) == Enum.AssetFetchStatus.Success)
        assert(First.Length == 0 and Second.Length == 0 and Ordinary.Length == 0)
        Run.PreAnimation:Wait()
        assert(First.Length == 0 and Second.Length == 0 and Ordinary.Length == 2)
        First:Destroy()
        Run.PreAnimation:Wait()
        assert(Second.Length == 1 and Animator:LoadAnimation(A).Length == 1)
        "#,
        1.0,
    );
}

#[test]
fn overlapping_registered_getters_keep_the_provider_copy_after_cancellation() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local Clips = game:GetService("AnimationClipProvider")
        local Run = game:GetService("RunService")
        for i, Cancel in {true, false} do
            local Seq = Instance.new("KeyframeSequence")
            Seq.Loop, Seq.Priority = false, Enum.AnimationPriority.Action3
            Instance.new("Keyframe", Seq).Time = i
            local Id = Provider:RegisterKeyframeSequence(Seq)
            Run.PreRender:Wait()
            local A, C, D
            assert(Content:GetAssetFetchStatus(Id) == Enum.AssetFetchStatus.None)
            local First = task.spawn(function() A = Provider:GetKeyframeSequenceAsync(Id) end)
            assert(Content:GetAssetFetchStatus(Id) == Enum.AssetFetchStatus.Success)
            local B = Provider:GetKeyframeSequenceAsync(Id)
            assert(A == nil and B.Loop and B.Priority == Enum.AnimationPriority.Action and #B:GetChildren() == 0)
            B.Name, B.Priority = "Edited", Enum.AnimationPriority.Action4
            local Other = task.spawn(function() C = Clips:GetAnimationClipAsync(Id) end)
            task.spawn(function() D = Clips:GetAnimationClipAsync(Id) end)
            assert(C == nil and D == nil)
            if Cancel then
                task.cancel(First)
                task.cancel(Other)
            end
            task.wait()
            assert(B.Name == "Edited" and not B.Loop and B.Priority == Enum.AnimationPriority.Action3)
            assert(#B:GetChildren() == 1 and B:GetChildren()[1].Time == i)
            assert(D and D ~= B and D ~= Seq and #D:GetChildren() == 1)
            assert(if Cancel then A == nil and C == nil else A == B and C == D)
            assert(Provider:GetKeyframeSequenceAsync(Id) == B and Clips:GetAnimationClipAsync(Id) == D)
        end
        "#,
        1.0,
    );
}

#[test]
fn a_preloaded_sequence_retains_its_provider_wait_and_a_cancelled_wait_stays_cancelled() {
    check(
        r#"
        local Content = game:GetService("ContentProvider")
        local Run = game:GetService("RunService")
        local A = Sequence({ {0, 0}, {1, 1} })
        local B = Sequence({ {0, 1}, {1, 0} })
        Content:PreloadAsync({ A })
        local Anim, Returned = 0, false
        Run.PreAnimation:Connect(function() Anim += 1 end)
        Run.PreRender:Wait()
        local Before = Anim
        local Thread = task.spawn(function()
            Provider:GetKeyframeSequenceAsync(B.AnimationId)
            Returned = true
        end)
        task.cancel(Thread)
        local Copy = Provider:GetKeyframeSequenceAsync(A.AnimationId)
        assert(Anim == Before + 1 and Copy:IsA("KeyframeSequence"))
        assert(Content:GetAssetFetchStatus(A.AnimationId) == Enum.AssetFetchStatus.Success)
        task.wait()
        assert(not Returned)
        "#,
        1.0,
    );
}

#[test]
fn get_keyframe_sequence_async_copies_a_registered_sequence() {
    check(
        &format!(
            "{DESCRIBE}{}",
            r#"
        local Sequence = Instance.new("KeyframeSequence")
        Sequence.Name = "Wave"
        Sequence.Loop = true
        Sequence.Priority = Enum.AnimationPriority.Movement
        for Index, Time in { 0, 0.5 } do
            local Keyframe = Instance.new("Keyframe")
            Keyframe.Time = Time
            if Index == 1 then Keyframe.Name = "Start" end
            local Root = Instance.new("Pose")
            Root.Name = "HumanoidRootPart"
            Root.Weight = 0
            Root.Parent = Keyframe
            local Torso = Instance.new("Pose")
            Torso.Name = "Torso"
            Torso.Weight = 0.5
            Torso.CFrame = CFrame.Angles(Time, 0, 0)
            Torso.EasingStyle = Enum.PoseEasingStyle.Cubic
            Torso.EasingDirection = Enum.PoseEasingDirection.Out
            Torso.Parent = Root
            local Marker = Instance.new("KeyframeMarker")
            Marker.Name = "Step"
            Marker.Value = tostring(Index)
            Marker.Parent = Keyframe
            Keyframe.Parent = Sequence
        end
        local Id = Provider:RegisterKeyframeSequence(Sequence)
        -- (a `:` call returns through the namecall continuation, a `.` call straight from the stub)
        local Order = {}
        local A
        task.spawn(function()
            A = Provider:GetKeyframeSequenceAsync(Id)
            table.insert(Order, "returned")
        end)
        table.insert(Order, "spawned")
        local B = Provider.GetKeyframeSequenceAsync(Provider, Id)
        -- Both direct repeats in Studio 0.751 returned before the first caller resumed.
        assert(table.concat(Order, ",") == "spawned" and A == nil, "only the first call yields")
        task.wait()
        assert(table.concat(Order, ",") == "spawned,returned", "the first call completes: " .. table.concat(Order, ","))
        assert(typeof(A) == "Instance" and A:IsA("KeyframeSequence") and A.Parent == nil, "an unparented KeyframeSequence")
        assert(A ~= Sequence and A == B, "one copy, the same each call")
        -- (the copy has the class's name, not the sequence's)
        local Original = Describe(Sequence)
        local Expected = string.gsub(Original, "KeyframeSequence Wave", "KeyframeSequence KeyframeSequence", 1)
        assert(Describe(A) == Expected, Describe(A) .. "\n--\n" .. Expected)
        local Root = A:FindFirstChild("Start").HumanoidRootPart
        assert(Root:IsA("Pose") and Root.Weight == 0 and Root.Torso.Weight == 0.5, "the weight-0 parent pose and its child")
        Root.Torso.Weight = 1
        assert(Describe(Sequence) == Original, "the copy is its own")
        assert(Provider:GetKeyframeSequenceAsync(Id) == A and Root.Torso.Weight == 1, "the same instance again, as the script left it")
        -- the sequence changed after it was registered: the copy is the sequence as registered
        Sequence.Loop = false
        Sequence:GetChildren()[2]:Destroy()
        A:Destroy()
        local Again = Provider:GetKeyframeSequenceAsync(Id)
        assert(Again == A, "even destroyed")
        -- an id that loads nothing raises (this engine loads no files), after the yield
        local Failed = {}
        task.spawn(function()
            local Ok, Message = pcall(function()
                return Provider:GetKeyframeSequenceAsync("rbxassetid://999999999")
            end)
            table.insert(Failed, Ok)
            table.insert(Failed, Message)
        end)
        assert(#Failed == 0, "it yields before it raises")
        local Ok, Message = pcall(Provider.GetKeyframeSequenceAsync, Provider, "rbxassetid://999999999")
        assert(not Ok and Message:find("Failed to load animation rbxassetid://999999999", 1, true) == 1, tostring(Message))
        assert(Failed[1] == false and Failed[2] == Message, tostring(Failed[2]))
        local Missing, Why = pcall(function() return Provider:GetKeyframeSequenceAsync() end)
        assert(not Missing and Why:find("Argument 1 missing or nil", 1, true), tostring(Why))
        "#
        ),
        1.0,
    );
}

#[test]
fn get_keyframe_sequence_async_makes_a_files_sequence() {
    let directory = crate::test_temp::Temp::new("keyframe-sequences");
    write_sequence(&directory.join("4343.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });
    run(
        &lua,
        &engine,
        &format!(
            "{DESCRIBE}{}",
            r#"
        local First
        for _, Id in { "rbxassetid://4343", "http://www.roblox.com/asset/?id=4343", "rbxassetid://4343&version=2", "rbxassetid://4343?version=9" } do
            local Sequence = Provider:GetKeyframeSequenceAsync(Id)
            -- (measured, a 0.747 playing client and server: named as a registered one's copy is, the same copy every call
            -- and for every form of the id)
            assert(Sequence:IsA("KeyframeSequence") and Sequence.Name == "KeyframeSequence" and Sequence.Parent == nil, Id)
            assert(Sequence.Loop == false and Sequence.Priority == Enum.AnimationPriority.Action3, tostring(Sequence.Priority))
            local Keyframes = Sequence:GetChildren()
            assert(#Keyframes == 2 and near(Keyframes[2].Time, 0.8), "the file's keyframes")
            local Root = Keyframes[2].HumanoidRootPart
            assert(Root.Weight == 0 and Root.Torso.Weight == 0, "weight-0 parent poses")
            local Arm = Root.Torso["Right Arm"]
            assert(Arm.Weight == 1 and near(angle(Arm.CFrame), 1), tostring(Arm.CFrame))
            assert(Arm.EasingStyle == Enum.PoseEasingStyle.Linear and Arm.EasingDirection == Enum.PoseEasingDirection.In)
            assert(First == nil or Sequence == First, "one copy of the id")
            if First then
                assert(Describe(Sequence) == Describe(First), Describe(Sequence))
            end
            First = Sequence
        end
        local Ok, Message = pcall(function()
            return Provider:GetKeyframeSequenceAsync("rbxassetid://999999999")
        end)
        assert(not Ok and Message:find("Failed to load animation rbxassetid://999999999", 1, true) == 1, tostring(Message))
        -- what a client cannot read raises its own words (measured in Studio 0.747)
        for Id, Expected in {
            ["4343"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            [" rbxassetid://4343"] = "Invalid animation id '<error: unknown AssetId protocol>': ",
            ["rbxassetid:// 4343"] = "Invalid animation id '<error:  assetid does not start with a number>': ",
            [""] = "Invalid animation id '<error: null id>': ",
        } do
            local Read, Why = pcall(function() return Provider:GetKeyframeSequenceAsync(Id) end)
            assert(not Read and Why == Expected, `{Id}: {Why}`)
        end
        "#
        ),
        1.0,
    );
}

/// A track's marker signal fires when tracks before it that had a marker signal were collected: the signals' slots are
/// reused, and a script must get the new signal, not what it held for the slot before.
#[test]
fn a_marker_signal_fires_after_earlier_tracks_were_collected() {
    check(
        r#"
        local Seen = {}
        for Round = 1, 8 do
            local Model, Animator = Rig()
            local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {0.1, 0.5, "Hit", { Impact = "big" }}, {0.2, 0} }))
            local Count = 0
            Track:GetMarkerReachedSignal("Impact"):Connect(function() Count += 1 end)
            Track:Play(0)
            task.wait(0.4)
            table.insert(Seen, Count)
            Model:Destroy()
            for _ = 1, 200 do local _ = table.create(1000, 0) end
            task.wait(0.2)
        end
        assert(table.concat(Seen, " ") == "1 1 1 1 1 1 1 1", table.concat(Seen, " "))
        "#,
        6.0,
    );
}

/// A destroyed Animator keeps the tracks it still lists, and they are freed with it once no script holds it.
#[test]
fn a_destroyed_animators_tracks_are_freed_with_it() {
    let (lua, engine) = start("play");
    let kept = || {
        let (shared, _) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()).unwrap();
        let animations = shared.borrow();
        (animations.active.len(), animations.left.values().map(Vec::len).sum::<usize>(), animations.tracks.len())
    };
    let waste = "for _ = 1, 30 do for _ = 1, 200 do local _ = table.create(1000, 0) end task.wait() end";
    let play = format!(
        r#"
        do
            local Model, Animator = Rig()
            for _ = 1, 2 do
                Animator:LoadAnimation(Sequence({{ {{0, 0}}, {{5, 0.5}} }}, true)):Play(0)
            end
            task.wait(0.1)
            Model:Destroy()
            shared.Kept = Animator
        end
        {waste}
        assert(#shared.Kept:GetPlayingAnimationTracks() == 2)
        "#
    );
    run(&lua, &engine, &play, 2.0);
    assert_eq!(kept(), (0, 2, 2), "the Animator is held");
    run(&lua, &engine, &format!("shared.Kept = nil {waste}"), 4.0);
    assert_eq!(kept(), (0, 0, 0), "nothing holds it");
}

/// Registering a clip keeps it as it is then (source::register), for the Get...Async members to give later. It is kept
/// as data: no instance is made and no serial used, so a script that registers a sequence and never changes it sees
/// what it saw before clips were kept, and keeping a sequence of 1,200 instances takes well under a millisecond (about
/// 0.2 ms on the machine this was written on).
#[test]
fn registering_a_clip_makes_nothing_a_script_sees() {
    let (lua, engine) = start("play");
    let counts = |engine: &Rc<Engine>| {
        let state = engine.state.borrow();
        (state.dom.live_count(), state.dom.created())
    };
    run(
        &lua,
        &engine,
        r#"
        local Sequence = Instance.new("KeyframeSequence")
        Sequence.Name = "Registered"
        for Index = 1, 300 do
            local Keyframe = Instance.new("Keyframe")
            Keyframe.Time = Index / 30
            local Root = Instance.new("Pose")
            Root.Name = "HumanoidRootPart"
            Root.Weight = 0
            Root.Parent = Keyframe
            local Torso = Instance.new("Pose")
            Torso.Name = "Torso"
            Torso.CFrame = CFrame.Angles(Index / 100, 0, 0)
            Torso.Parent = Root
            local Arm = Instance.new("Pose")
            Arm.Name = "Right Arm"
            Arm.CFrame = CFrame.new(Index, 0, 0)
            Arm.Parent = Torso
            Keyframe.Parent = Sequence
        end
        Sequence.Parent = workspace
        "#,
        0.1,
    );
    // (what running a script that does nothing makes: the script's own instance; the Workspace's Terrain is made by the first look at
    // its children)
    run(&lua, &engine, "local _ = workspace.Registered", 0.1);
    let before = counts(&engine);
    run(&lua, &engine, "local _ = workspace.Registered", 0.1);
    let idle = counts(&engine);
    run(&lua, &engine, r#"_G.Id = Provider:RegisterKeyframeSequence(workspace.Registered)"#, 0.1);
    let registered = counts(&engine);
    assert_eq!((registered.0 - idle.0, registered.1 - idle.1), (idle.0 - before.0, idle.1 - before.1), "registering made instances");
    let sequence = {
        let state = engine.state.borrow();
        let workspace = state.dom.at(engine.world().workspace);
        *workspace.children.iter().find(|&&child| state.dom.at(child).name.as_bytes() == b"Registered").expect("the sequence")
    };
    // The fastest round, not the mean: the gates run this beside other builds, and a round that waited for a core
    // measures the machine, not KeptTree.
    let mut each = f64::INFINITY;
    for _ in 0..20 {
        let started = crate::profiler::cpu::ThreadTime::now();
        let kept = crate::instance::KeptTree::of(&engine.state.borrow(), sequence).expect("kept");
        let nodes = kept.nodes().len();
        drop(kept);
        each = each.min(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(nodes, 1201);
    }
    assert!(each < 2.0, "keeping a sequence of 1,201 instances took {each:.3} ms (fastest of 20)");
    // and the copy made later is the sequence as it was registered
    run(
        &lua,
        &engine,
        r#"
        local Sequence = workspace.Registered
        Sequence:GetChildren()[1]:Destroy()
        Sequence.Loop = false
        local Copy = Provider:GetKeyframeSequenceAsync(_G.Id)
        assert(#Copy:GetChildren() == 300 and #Sequence:GetChildren() == 299, "the copy has the keyframe destroyed since")
        assert(Copy.Loop == true and Copy.Name == "KeyframeSequence", "and the Loop it had")
        assert(#Copy:GetDescendants() == 1200, #Copy:GetDescendants())
        "#,
        0.5,
    );
}

/// KeyframeSequence, Keyframe and Pose list methods are Parent writes and child lists (measured on a 0.747 playing client and
/// server: tools/parity/probes/animation_lists.luau).
#[test]
fn keyframe_list_methods_are_parent_writes_and_child_lists() {
    check(
        r#"
        local Sequence = Instance.new("KeyframeSequence")
        local A, B = Instance.new("Keyframe"), Instance.new("Keyframe")
        A.Name, B.Name, A.Time, B.Time = "A", "B", 2, 1
        Sequence:AddKeyframe(A)
        Sequence:AddKeyframe(B)
        local Part = Instance.new("Part")
        Sequence:AddKeyframe(Part)
        assert(Part.Parent == Sequence, "any instance is parented")
        local Listed = Sequence:GetKeyframes()
        assert(#Listed == 2 and Listed[1] == A and Listed[2] == B, "keyframes in child order, Time not looked at")
        Sequence:RemoveKeyframe(Part)
        assert(Part.Parent == nil, "any child is taken out")
        local Elsewhere = Instance.new("Keyframe")
        Elsewhere.Parent = workspace
        Sequence:RemoveKeyframe(Elsewhere)
        assert(Elsewhere.Parent == workspace, "a keyframe that is no child stays")
        Sequence:AddKeyframe(nil)
        local Ok, Why = pcall(function() Sequence:AddKeyframe() end)
        assert(not Ok and Why == "Argument 1 missing or nil", Why)
        Ok, Why = pcall(function() Sequence:AddKeyframe(5) end)
        assert(not Ok and Why == "Unable to cast value to Object", Why)
        Ok, Why = pcall(function() Sequence:AddKeyframe(Sequence) end)
        assert(not Ok and Why == "Attempt to set KeyframeSequence as its own parent", Why)
        local Pose, Number = Instance.new("Pose"), Instance.new("NumberPose")
        A:AddPose(Pose)
        A:AddPose(Number)
        assert(#A:GetPoses() == 1 and A:GetPoses()[1] == Pose, "a NumberPose is no Pose")
        assert(A:GetPoses() ~= A:GetPoses(), "a new table each call")
        local Sub = Instance.new("Pose")
        Pose:AddSubPose(Sub)
        assert(#Pose:GetSubPoses() == 1 and Pose:GetSubPoses()[1] == Sub)
        local Marker = Instance.new("KeyframeMarker")
        A:AddMarker(Marker)
        assert(#A:GetMarkers() == 1 and A:GetMarkers()[1] == Marker)
        A:RemoveMarker(Marker)
        assert(Marker.Parent == nil)
        "#,
        0.1,
    );
}

/// ValueCurve and CompositeValueCurve cast their arguments and keep nothing (measured: animation_value_curves.luau).
#[test]
fn value_curves_cast_their_arguments_and_keep_nothing() {
    check(
        r#"
        local Curve = Instance.new("ValueCurve")
        local Inserted = Curve:InsertKeyValue(1, 10, Enum.KeyInterpolationMode.Linear)
        assert(type(Inserted) == "table" and next(Inserted) == nil and Curve.Length == 0 and Curve.ValueType == "nil")
        assert(Curve:GetValueAtTime(1) == nil and #Curve:GetKeys() == 0 and #Curve:GetKeyIndicesAtTime(1) == 0)
        assert(Curve:RemoveKeyAtIndex(1) == 0 and Curve:SetKeys({ 1, 2 }) == 0)
        local Key = Curve:GetKeyAtIndex(7)
        assert(typeof(Key) == "ValueCurveKey" and Key.Time == 0 and Key.Value == nil and Key.Interpolation == Enum.KeyInterpolationMode.Constant)
        assert(Key == Curve:GetKeyAtIndex(1) and not rawequal(Key, Curve:GetKeyAtIndex(1)), "new keys that are equal")
        local Ok, Why = pcall(function() Curve:InsertKeyValue({}, 1, Enum.Material.Plastic) end)
        assert(Why == "Unable to cast Material to KeyInterpolationMode", Why)
        Ok, Why = pcall(function() Curve:InsertKeyValue({}, nil) end)
        assert(Why == "Argument 2 missing or nil", Why)
        Ok, Why = pcall(function() Curve:InsertKeyValue({}, 1) end)
        assert(Why == "Unable to cast Array to float", Why)
        Ok, Why = pcall(function() Curve:InsertKey(FloatCurveKey.new(0, 1)) end)
        assert(Why == "Unable to cast FloatCurveKey to ValueCurveKey", Why)
        Ok, Why = pcall(function() Curve:SetKeys({ a = 1 }) end)
        assert(Why == "Unable to cast Dictionary to Array", Why)
        local Composite = Instance.new("CompositeValueCurve")
        assert(#Composite:GetComponentCurves() == 0 and Composite:GetValueAtTime(0) == nil)
        "#,
        0.1,
    );
}

/// A frame steps the Animators under a WorldRoot only, and an animator over a rig without joints holds its tracks (measured on
/// a 0.747 playing client and server: animation_stepping.luau); GetTrackByAnimationId finds the tracks that have not ended.
#[test]
fn only_animators_under_a_world_root_step() {
    check(
        r#"
        local Model, Animator = Rig()
        local Animation = Sequence({ {0, 0}, {1, 1} })
        local Track = Animator:LoadAnimation(Animation)
        assert(Animator:GetTrackByAnimationId(Animation.AnimationId) == nil, "a track not played is not found")
        Model.Parent = game:GetService("ReplicatedStorage")
        Track:Play(0)
        task.wait(0.2)
        assert(Track.TimePosition == 0 and Track.WeightCurrent == 0, "an animator outside a WorldRoot does not step")
        assert(Animator:GetTrackByAnimationId(Animation.AnimationId) == Track, "a played track is found")
        Track:Stop(0)
        task.wait(0.1)
        assert(Animator:GetTrackByAnimationId(Animation.AnimationId) == Track, "nor does it end there")
        Model.Parent = workspace
        task.wait(0.1)
        assert(Animator:GetTrackByAnimationId(Animation.AnimationId) == nil, "in the Workspace it ends")
        local Bare = Instance.new("Model")
        local Controller = Instance.new("AnimationController")
        Controller.Parent = Bare
        local Lone = Instance.new("Animator")
        Lone.Parent = Controller
        Bare.Parent = workspace
        local Held = Lone:LoadAnimation(Animation)
        Held:Play(0)
        task.wait(0.2)
        assert(Held.TimePosition == 0 and Held.WeightCurrent == 0, "a rig without joints holds its tracks")
        Held:Stop(0)
        task.wait(0.1)
        assert(Lone:GetTrackByAnimationId(Animation.AnimationId) == nil, "a stop still ends them")
        "#,
        1.0,
    );
}

/// IKControl's chain reads before any solve, the members a game script may not call, the node pins and the track parameters
/// (measured: animation_members.luau).
#[test]
fn ik_chains_pins_parameters_and_locked_members() {
    check(
        r#"
        local Model, Animator, Shoulder, Arm = Rig()
        local IK = Instance.new("IKControl")
        IK.ChainRoot = Model.HumanoidRootPart
        IK.EndEffector = Arm
        assert(IK:GetChainCount() == 1, IK:GetChainCount())
        assert(near(IK:GetChainLength(), math.sqrt(2.5), 1e-5), IK:GetChainLength())
        assert((IK:GetNodeWorldCFrame(2).Position - Vector3.new(1.5, 3.5, 0)).Magnitude < 1e-5, tostring(IK:GetNodeWorldCFrame(2)))
        assert(IK:GetNodeWorldCFrame(0) == CFrame.identity and IK:GetNodeLocalCFrame(1) == IK:GetNodeWorldCFrame(1))
        -- two motors that hold a part each by the other: the chain ends where it comes back to a part it has
        local Ring, A, B = Instance.new("Model"), Instance.new("Part"), Instance.new("Part")
        A.Parent, B.Parent, Ring.Parent = Ring, Ring, workspace
        for _, Pair in { { A, B }, { B, A } } do
            local Motor = Instance.new("Motor6D")
            Motor.Part0, Motor.Part1, Motor.Parent = Pair[1], Pair[2], Ring
        end
        IK.EndEffector = B
        assert(IK:GetChainCount() == 1, IK:GetChainCount())
        local Provider = game:GetService("KeyframeSequenceProvider")
        local Ok, Why = pcall(function() return Provider:GetMemStats() end)
        assert(Why == "The current thread cannot call 'GetMemStats' (lacking capability RobloxScript)", Why)
        Ok, Why = pcall(function() return Provider:GetKeyframeSequence("rbxassetid://1") end)
        assert(Why == "The current thread cannot call 'GetKeyframeSequence' (lacking capability Plugin)", Why)
        Ok, Why = pcall(function() return Provider:GetAnimationsAsync("x") end)
        assert(Why == "Unable to cast string to User", Why)
        Ok, Why = pcall(function() return Provider:GetAnimationsAsync(1) end)
        assert(Why == "HTTP 403", Why)
        local Node = Instance.new("AnimationNodeDefinition")
        local Fired = 0
        Node.InputPinsChanged:Connect(function() Fired += 1 end)
        Node:AddInputPin("a")
        Node:AddInputPin("a")
        Node:RemoveInputPin("zz")
        Node:SetOrderedInputPinNames({ "x", 1 })
        task.wait()
        local Pins = Node:GetOrderedInputPinNames()
        assert(#Pins == 2 and Pins[1] == "a" and Fired == 3, #Pins .. " " .. Fired)
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }))
        Track:SetParameter("v", Vector3.new(1, 2, 3))
        Track:SetParameter("v", {})
        assert(Track:GetParameter("v") == Vector3.new(1, 2, 3), "a table changes nothing")
        Track:SetParameter(5, 0 / 0)
        assert(Track:GetParameter("5") == 0, "NaN is kept as 0")
        Ok, Why = pcall(function() Track:GetTargetNames() end)
        assert(Why == "AnimationTrack:GetTargetNames is not available yet!", Why)
        Ok, Why = pcall(function() Animator:ApplyJointVelocities({ Arm }) end)
        assert(Why == "Value at index 1 was not a Motor6D.", Why)
        Ok, Why = pcall(function() Animator:RegisterEvaluationParallelCallback(print) end)
        assert(Why == "RegisterEvaluationParallelCallback is not enabled!", Why)
        "#,
        1.0,
    );
}

/// Animator:ApplyJointVelocities (creator-docs, Animator): a motor whose parts are still one assembly is passed over; once it is out
/// of the DataModel, Part1 takes the joint's motion as the playing track gives it at its time and speed (a swing of 1 rad a second
/// about X, 0.5 studs from the shoulder: our own formula, animation/mod.rs apply_joint_velocity), twice as fast at Speed 2.
#[test]
fn apply_joint_velocities_moves_part1_by_the_playing_tracks() {
    check(
        r#"
        local Model, Animator, Shoulder, Arm = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }, true))
        Track:Play(0)
        task.wait(0.3)
        Animator:ApplyJointVelocities({ Shoulder })
        assert(Arm.AssemblyAngularVelocity == Vector3.zero and Arm.AssemblyLinearVelocity == Vector3.zero, "joined: passed over")
        Shoulder.Parent = nil
        Animator:ApplyJointVelocities({ Shoulder })
        local Spin, Velocity = Arm.AssemblyAngularVelocity, Arm.AssemblyLinearVelocity
        -- (about 1 rad/s: the pose between the two keyframes does not turn at quite a constant rate, 1.011 at 0.3 s)
        assert((Spin - Vector3.new(1, 0, 0)).Magnitude < 3e-2, tostring(Spin))
        assert(near(Velocity.Magnitude, 0.5, 2e-2) and math.abs(Velocity.X) < 1e-3, tostring(Velocity))
        Track:AdjustSpeed(2)
        Animator:ApplyJointVelocities({ Shoulder })
        assert((Arm.AssemblyAngularVelocity - Vector3.new(2, 0, 0)).Magnitude < 6e-2, tostring(Arm.AssemblyAngularVelocity))
        Track:AdjustSpeed(0)
        Animator:ApplyJointVelocities({ Shoulder })
        assert(Arm.AssemblyAngularVelocity.Magnitude < 1e-3, tostring(Arm.AssemblyAngularVelocity))
        "#,
        1.0,
    );
}

/// TimePosition written reads at once as the step will take it, and a Transform a script writes fires no Changed (measured on a
/// 0.747 playing client and server: animation_writes.luau).
#[test]
fn time_position_writes_read_as_taken_and_transform_writes_are_silent() {
    check(
        r#"
        local Model, Animator, Shoulder = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 1} }, true))
        task.wait() -- its first track has the clip a frame later
        Track.TimePosition = -0.25
        assert(Track.TimePosition == 0.75, "looped, the time into the clip: " .. Track.TimePosition)
        Track.TimePosition = 2.5
        assert(Track.TimePosition == 0.5, Track.TimePosition)
        Track.Looped = false
        Track.TimePosition = 5
        assert(Track.TimePosition == 1, "not looped, held in the clip: " .. Track.TimePosition)
        Track.TimePosition = -1
        assert(Track.TimePosition == 0, Track.TimePosition)
        local Fired = 0
        Shoulder.Changed:Connect(function() Fired += 1 end)
        Shoulder:GetPropertyChangedSignal("Transform"):Connect(function() Fired += 1 end)
        Shoulder.Transform = CFrame.new(0, 1, 0)
        task.wait()
        assert(Fired == 0 and Shoulder.Transform.Y == 1, "a Transform write is silent")
        "#,
        0.2,
    );
}

/// An AnimationTrack's TimePosition, Priority and Looped writes and a FloatCurve's Name cost what a 0.747 client and server spend,
/// each charged once (cost.rs measured_write, ANIMATION_TRACK_WRITE; a numeric TimePosition string cost.rs numeric_string).
#[test]
fn track_and_curve_writes_cost_what_a_client_and_a_server_spend_once() {
    use crate::cost::*;
    let source = r#"
        task.wait()
        local _, Animator = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {4.3, 1} }, true))
        local Curve = Instance.new("FloatCurve")
        Curve.Parent = workspace
        local Action, Idle = Enum.AnimationPriority.Action, Enum.AnimationPriority.Idle
        local function Each(Call)
            Call()
            Call()
            local Start = os.clock()
            for _ = 1, 50 do Call() end
            return (os.clock() - Start) / 50
        end
        -- (two writes a call; a quiet write's statements, so a row reads its price less a quiet write's)
        local Empty = Each(function() end)
        local Quiet = Each(function() Curve.Name = "a" Curve.Name = "a" end) - Empty
        local function Row(Name, Call)
            print("price " .. Name .. " " .. string.format("%.1f", (Each(Call) - Empty - Quiet) / 2 * 1e9))
        end
        for _, State in { "playing", "stopped" } do
            if State == "playing" then Track:Play(0) else Track:Stop(0) end
            task.wait()
            Row(State .. "/tp", function() Track.TimePosition = 0.5 Track.TimePosition = 1 end)
            Row(State .. "/tp held", function() Track.TimePosition = 0.5 Track.TimePosition = 0.5 end)
            Row(State .. "/tp text", function() Track.TimePosition = "0.5" Track.TimePosition = "1" end)
            Row(State .. "/tp nan", function() Track.TimePosition = 0 / 0 Track.TimePosition = 0 / 0 end)
            Track.TimePosition = 0.5
            Track.TimePosition = 0 / 0
            print("nan reads " .. Track.TimePosition)
            Row(State .. "/priority", function() Track.Priority = Action Track.Priority = Idle end)
            Row(State .. "/priority held", function() Track.Priority = Idle Track.Priority = Idle end)
            Row(State .. "/looped", function() Track.Looped = false Track.Looped = true end)
        end
        Row("curve name", function() Curve.Name = "a" Curve.Name = "b" end)
    "#;
    let ns = |seconds: f64| seconds * 1e9;
    for server in [false, true] {
        let run_context = if server { crate::RunContext::Server } else { crate::RunContext::Client };
        let engine = Engine::new(Options { mode: "play".into(), run_context, ..Options::default() }).expect("engine");
        let lua = Lua::new().expect("VM");
        engine_lua::start(&lua, &engine).expect("start");
        let lines = run(&lua, &engine, source, 1.0);
        let price = |row: &str| -> f64 {
            let line = lines.iter().find(|line| line.starts_with(&format!("print: price {row} "))).unwrap_or_else(|| panic!("no {row} in {lines:#?}"));
            line.rsplit(' ').next().unwrap().parse().unwrap()
        };
        let near = |row: &str, want: f64, within: f64| {
            let got = price(row);
            assert!((got - want).abs() <= within, "server {server} {row}: {got} ns over a quiet write, not {want}\n{lines:#?}");
        };
        let track = ns(ANIMATION_TRACK_WRITE[usize::from(server)] - WRITE_QUIET);
        for state in ["playing", "stopped"] {
            let at = |row: &str| format!("{state}/{row}");
            near(&at("tp"), track, 1.0);
            near(&at("tp held"), 0.0, 1.0);
            near(&at("tp nan"), 0.0, 1.0);
            near(&at("tp text"), track + ns(numeric_string("AnimationTrack", "TimePosition", server).unwrap()), 1.0);
            // (an enum's upvalue and a boolean against the quiet row's constant: a few interpreted ops apart)
            near(&at("priority"), track, 3.0);
            near(&at("priority held"), 0.0, 3.0);
            near(&at("looped"), track, 3.0);
        }
        // (NaN changes nothing: the time held reads on)
        assert_eq!(lines.iter().filter(|line| line.as_str() == "print: nan reads 0.5").count(), 2, "{lines:#?}");
        near("curve name", ns(measured_write("FloatCurve", "Name", server).unwrap() - WRITE_QUIET), 1.0);
    }
}

#[test]
fn half_weight_on_identical_half_turns_keeps_the_joint_steady() {
    let half = glam::Vec3::new(9.0, 23.0, 3.0).normalize() * std::f32::consts::PI;
    let sample = |kept| {
        let q = super::turns::mixed(half, half, kept);
        let (rotation, offset) = super::blend_single(0.5, q, Vec3A::ZERO);
        super::transform(rotation, offset, false).matrix3
    };
    let at_key = sample(1.0);
    for kept in [0.801, 0.8, 0.799, 0.0] {
        assert!(sample(kept).abs_diff_eq(at_key, 1e-6), "kept {kept}");
    }
}

/// `blend_single` matches `blend` bit-for-bit on every component, including negative zeros, weights above 1,
/// zero/subnormal weights and non-finite inputs.
#[test]
fn blend_single_is_bit_identical_to_blend() {
    let mut seed: u64 = 0x517c_c1b7_2722_0a95;
    let next_u32 = |s: &mut u64| {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 32) as u32
    };
    let next_f32 = |s: &mut u64| (next_u32(s) as f32 / u32::MAX as f32) * 4.0 - 2.0;
    let weights = [-1.0f32, -0.0, 0.0, 1e-6, 0.001, 0.3, 0.5, 1.0, 1.5, 2.5, f32::INFINITY, f32::NAN];
    let special_quats = [
        Quat::IDENTITY,
        Quat::from_xyzw(-0.0, -0.0, -0.0, 1.0),
        Quat::from_xyzw(-0.0, 0.0, -0.0, -1.0),
        Quat::from_xyzw(0.0, 0.0, 0.0, 0.0),
        Quat::from_rotation_x(1.2345),
        -Quat::from_rotation_y(2.3456),
        Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0),
    ];
    let special_trans = [
        Vec3A::ZERO,
        Vec3A::new(-0.0, -0.0, -0.0),
        Vec3A::new(1.5, -2.25, 0.125),
        Vec3A::new(f32::NAN, 1.0, -1.0),
    ];
    let assert_bits = |w: f32, q: Quat, t: Vec3A| {
        let mut layers = [(3u32, w, q, t)];
        let (bq, bt) = blend(&mut layers);
        let (sq, st) = super::blend_single(w, q, t);
        let eq = |a: f32, b: f32| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan());
        assert!(
            eq(bq.x, sq.x) && eq(bq.y, sq.y) && eq(bq.z, sq.z) && eq(bq.w, sq.w),
            "quat mismatch for w={w:?} q={q:?}: blend={bq:?} single={sq:?}"
        );
        assert!(
            eq(bt.x, st.x) && eq(bt.y, st.y) && eq(bt.z, st.z),
            "trans mismatch for w={w:?} t={t:?}: blend={bt:?} single={st:?}"
        );
    };
    for &w in &weights {
        for &q in &special_quats {
            for &t in &special_trans {
                assert_bits(w, q, t);
            }
        }
    }
    for _ in 0..2000 {
        let w = (next_u32(&mut seed) as f32 / u32::MAX as f32) * 2.5;
        let raw = Quat::from_xyzw(
            next_f32(&mut seed),
            next_f32(&mut seed),
            next_f32(&mut seed),
            next_f32(&mut seed),
        );
        let q = if raw.length_squared() > 0.0 {
            raw.normalize()
        } else {
            Quat::IDENTITY
        };
        let t = Vec3A::new(next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed));
        assert_bits(w, q, t);
    }
}

/// `sample_bracketed` matches `sample` bit-for-bit for packed evenly-keyed clips and 30 Hz sampled CurveAnimations.
#[test]
fn sample_bracketed_is_bit_identical_to_sample() {
    let mut packed = clip::Clip::default();
    packed.even = true;
    packed.uniform_times = true;
    packed.length = 1.0;
    packed.joints.push(clip::JointTrack {
        parent: "HumanoidRootPart".into(),
        name: "Torso".into(),
        rotation: true,
        keys: vec![
            Key { time: 0.0, translation: Vec3A::new(0.0, 0.0, 0.0), rotation: Quat::IDENTITY, style: clip::PACKED, direction: 0 },
            Key { time: 0.5, translation: Vec3A::new(1.0, -2.0, 3.0), rotation: Quat::from_rotation_x(1.0), style: clip::PACKED, direction: 0 },
            Key { time: 1.0, translation: Vec3A::new(-1.5, 4.0, 0.5), rotation: -Quat::from_rotation_y(2.0), style: clip::PACKED, direction: 0 },
        ],
    });
    let mut sampled = clip::Clip::default();
    sampled.curve = true;
    sampled.uniform_times = true;
    sampled.length = 0.5;
    sampled.joints.push(clip::JointTrack {
        parent: String::new(),
        name: "Torso".into(),
        rotation: true,
        keys: (0..=16)
            .map(|i| Key {
                time: (i as f32 / 30.0).min(0.5),
                translation: Vec3A::new(i as f32 * 0.1, -(i as f32) * 0.05, 0.25),
                rotation: Quat::from_rotation_z(i as f32 * 0.2),
                style: clip::SAMPLED,
                direction: 0,
            })
            .collect(),
    });
    let times = [-1.0f32, -0.0, 0.0, 1e-7, 1e-5, 0.0333333, 0.25, 0.5, 0.75, 1.0, 2.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for (clip, turn) in [(&packed, false), (&sampled, false), (&packed, true), (&sampled, true)] {
        for &time in &times {
            let bracket = clip.bracket(time);
            let (q1, t1) = clip::sample(&clip.joints[0].keys, time, clip.even, turn);
            let (q2, t2) = clip::sample_bracketed(&clip.joints[0].keys, time, clip.even, bracket, turn);
            assert_eq!(q1.to_array().map(f32::to_bits), q2.to_array().map(f32::to_bits), "quat at time={time:?}");
            assert_eq!(t1.to_array().map(f32::to_bits), t2.to_array().map(f32::to_bits), "trans at time={time:?}");
        }
    }
}

/// A script writing Motor6D.Transform while an animator's tracks are frozen or at weight 0 is overwritten on the
/// next step (the unchanged-pose skip invalidates when any joint's version changes).
#[test]
fn frozen_and_zero_weight_rigs_reapply_after_script_transform_write() {
    check(
        r#"
        local Model, Animator, Shoulder = Rig()
        local Track = Animator:LoadAnimation(Sequence({ {0, 0}, {1, 2} }, true))
        Track:Play(0, 1, 0)
        Track.TimePosition = 0.5
        task.wait(0.1)
        local Posed = angle(Shoulder.Transform)
        assert(near(Posed, 1, 2e-2), "frozen track posed: " .. tostring(Posed))
        -- Script overwrites Transform while track is frozen; next step must restore the track's pose
        Shoulder.Transform = CFrame.new(99, 0, 0)
        task.wait(0.05)
        assert(near(angle(Shoulder.Transform), 1, 2e-2) and math.abs(Shoulder.Transform.X) < 1e-4, "frozen track restored: " .. tostring(Shoulder.Transform))
        -- Weight 0.0005 (< POSING_WEIGHT) holds rest pose; script write must be reset back to identity
        Track:AdjustWeight(0.0005, 0)
        task.wait(0.05)
        assert(Shoulder.Transform == CFrame.identity, "weight-0 holds identity")
        Shoulder.Transform = CFrame.new(5, 6, 7)
        task.wait(0.05)
        assert(Shoulder.Transform == CFrame.identity, "weight-0 resets script write back to identity")
        "#,
        0.5,
    );
}

/// Clips decoded ahead of the frames (source.rs warm): the clip files of the directories, ids alone, the newest first within the
/// byte budget; each warmed clip the one a load of the file decodes, field for field; and threads asking for one file at once
/// decode it once, the others waiting for that decode (`R_ENGINE_CLIP_WARM=0` turns both off).
#[test]
fn clips_decoded_ahead_are_the_ones_a_load_decodes() {
    let directory = crate::test_temp::Temp::new("warm-clips");
    let (older, newer) = (directory.join("4343.rbxm"), directory.join("5555.rbxm"));
    write_sequence(&older);
    write_sequence(&newer);
    write_sequence(&directory.join("named.rbxm"));
    std::fs::write(directory.join("6666.txt"), b"not a clip").unwrap();
    let stamp = |path: &std::path::Path, seconds: u64| std::fs::File::options().write(true).open(path).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)).unwrap();
    stamp(&older, 1_000_000);
    stamp(&newer, 2_000_000);
    let directories = [directory.clone(), directory.join("missing")];
    assert_eq!(super::source::warm_files(&directories, u64::MAX), vec![newer.clone(), older.clone()], "the clip files, the newest first");
    let one = std::fs::metadata(&newer).unwrap().len();
    assert_eq!(super::source::warm_files(&directories, one), vec![newer.clone()], "within the budget");
    assert!(super::source::warm_files(&directories, one - 1).is_empty());
    let (_lua, engine) = start("play");
    let fields = |clip: &clip::Clip| format!("{:?}", clip::Clip { id: 0, ..clip.clone() });
    let warmed = super::source::warmed(&[newer.clone(), older.clone()]);
    for (path, warmed) in [&newer, &older].into_iter().zip(&warmed) {
        let warmed = warmed.as_ref().expect("warmed");
        let store = crate::lua::modules::store::derived_store(&directory.join("state"), "clip-store", "test").expect("a store");
        let loaded = super::source::clip_from_file_stored(&engine, path, store, |dom| clip::Clip::find(&clip::FileTree(dom), dom.root_ref())).expect("loaded");
        assert_eq!(fields(warmed), fields(&loaded));
        assert!(warmed.length > 0.0 && !warmed.joints.is_empty(), "the file's keyframes");
    }
    assert_eq!(super::source::decodes_at_once(&older, 4), 1, "one decode, the other threads waiting for it");
}

/// Two clips get one id only when they are the same byte by byte: a curve's keys are kept as text that is no UTF-8 (source.rs digest;
/// tools/parity/probes/registered_clip_ids.luau), so curves whose keys differ play their own. Tags count by their bytes too, and an
/// attribute that holds an instance by its place in the clip, or as a handle of none, which is what the clip an id gives holds too.
#[test]
fn registered_curves_that_differ_in_a_key_get_their_own_ids() {
    let source = r#"
        local Clips, Ids, Count = game:GetService("AnimationClipProvider"), {}, 0
        local function Curve(I)
            local Clip, Root, Torso, Arm, Position = Instance.new("CurveAnimation"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Vector3Curve")
            Root.Name, Torso.Name, Arm.Name, Position.Name = "HumanoidRootPart", "Torso", "Right Arm", "Position"
            for _, Time in { 0, 1 } do Position:X():InsertKey(FloatCurveKey.new(Time, I / 64, Enum.KeyInterpolationMode.Linear)) end
            Position.Parent, Arm.Parent, Torso.Parent, Root.Parent = Arm, Torso, Root, Clip
            return Clip
        end
        local Placed = {}
        for I = 1, 40 do
            local Id = Clips:RegisterAnimationClip(Curve(I))
            assert(Id == Clips:RegisterAnimationClip(Curve(I)), "an equal clip has the same id")
            if not Ids[Id] then Count += 1 end
            Ids[Id] = true
            local Model, Animator, Shoulder = Rig()
            local Animation = Instance.new("Animation")
            Animation.AnimationId = Id
            local Track = Animator:LoadAnimation(Animation)
            Track:Play(0)
            Placed[I] = Shoulder
        end
        assert(Count == 40, `{Count} ids of 40 clips`)
        task.wait(0.2)
        for I, Shoulder in Placed do assert(near(Shoulder.Transform.X, I / 64, 1e-5), `clip {I} plays {Shoulder.Transform.X}`) end
        local function Tagged(Byte) local Clip = Curve(1) Clip:AddTag(string.char(Byte)) return Clips:RegisterAnimationClip(Clip) end
        assert(Tagged(128) ~= Tagged(129) and Tagged(128) == Tagged(128), "a tag's bytes")
        local Clip, A, B, Inner = Curve(2), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder")
        Inner.Name, Inner.Parent = "Inner", Clip
        local Bare = Clips:RegisterAnimationClip(Clip)
        local function Held(On, Value) On:SetAttribute("Target", InstanceHandle.new(Value)) return Clips:RegisterAnimationClip(Clip) end
        local Outside, Own, Root = Held(Clip, A), Held(Clip, Inner), Held(Clip, Clip)
        assert(Outside == Held(Clip, B) and Outside == Held(Clip, nil), "any instance outside counts as none")
        assert(Outside ~= Bare and Own ~= Bare and Own ~= Outside and Root ~= Own and Root ~= Outside, "one in the clip counts as its place")
        Held(Clip, B)
        local Got = Clips:GetAnimationClipAsync(Outside):GetAttribute("Target")
        assert(typeof(Got) == "InstanceHandle" and Got:Get() == nil, "a handle of none")
        local Copy, Whole = Clips:GetAnimationClipAsync(Own), Clips:GetAnimationClipAsync(Root)
        assert(Copy:GetAttribute("Target"):Get() == Copy.Inner and Whole:GetAttribute("Target"):Get() == Whole, "the given clip's own")
        local function Sequence(Value)
            local Sequence, Folder = Instance.new("KeyframeSequence"), Instance.new("Folder")
            Folder.Parent = Sequence
            Folder:SetAttribute("Target", InstanceHandle.new(if Value == "clip" then Sequence else Folder))
            return game:GetService("KeyframeSequenceProvider"):GetKeyframeSequenceAsync(Clips:RegisterAnimationClip(Sequence)):FindFirstChildOfClass("Folder")
        end
        assert(Sequence("clip"):GetAttribute("Target"):Get() == nil, "KeyframeSequenceProvider's root is none of the clip's")
        local Folder = Sequence("Folder")
        assert(Folder:GetAttribute("Target"):Get() == Folder, "the Folder's own")
        "#;
    check(&format!("{RIG}{source}"), 1.0);
}

/// The instances a clip's attributes hold cost a registering little: 50,000 Folders that each hold the last one, and 5,000 attributes
/// that hold the end of a chain 5,000 deep (setting 20,000 on one instance takes seconds), take about as long as the same clips with numbers in place of them (source.rs digest
/// numbers the clip once: looking each one up among its parent's children and writing out its path cost the square of the clip's size).
#[test]
fn a_clip_whose_attributes_hold_instances_is_registered_as_fast_as_any() {
    let (lua, engine) = start("play");
    // The fastest round: the gates run this beside other builds, and one that waited for a core measures the machine. Each round
    // does all of the work, since the id is looked up by the finished digest.
    let time = |build: &str, held: &str| {
        run(&lua, &engine, &format!("shared.Clip = Instance.new(\"KeyframeSequence\") local Clip, Held = shared.Clip, function(Target) return {held} end {build}"), 0.0);
        let round = |_| {
            let start = std::time::Instant::now();
            run(&lua, &engine, "game:GetService(\"AnimationClipProvider\"):RegisterAnimationClip(shared.Clip)", 0.0);
            start.elapsed().as_secs_f64()
        };
        (0..5).map(round).fold(f64::INFINITY, f64::min)
    };
    let wide = r#"
        for I = 1, 50000 do Instance.new("Folder").Parent = Clip end
        local All = Clip:GetChildren()
        for _, Folder in All do Folder:SetAttribute("Target", Held(All[#All])) end"#;
    let deep = r#"
        local End = Clip
        for I = 1, 5000 do local Next = Instance.new("Folder") Next.Parent = End End = Next end
        for I = 1, 5000 do Clip:SetAttribute(`Target{I}`, Held(End)) end"#;
    let times = [("wide", wide), ("deep", deep)].map(|(name, build)| (name, time(build, "1"), time(build, "InstanceHandle.new(Target)")));
    for (name, numbers, instances) in times {
        assert!(instances < 5.0 * numbers + 0.2, "{name}: {instances:.4} s of host time, {numbers:.4} with numbers in place of the instances ({times:?})");
    }
}

/// Holds the O(1) track lists (`Animations`) against the old Vec/FxHashMap `retain` lists as the reference
/// across thousands of randomised operations: loads (inside/outside, asset/registered/live/file), plays,
/// stops/finishes, releases of destroyed Animators, rigs moving out and in, live-copy edits, arrivals, and
/// frees (single and burst). Checks the single list-membership invariant, exact `active` and
/// `GetPlayingAnimationTracks` order, and exact arrival order at every step.
#[test]
fn track_lists_match_reference_under_random_operations() {
    use rustc_hash::FxHashMap;
    use std::sync::Arc;

    // Track size must not grow past the previous layout (176 bytes on 64-bit).
    assert!(std::mem::size_of::<super::Track>() <= 176, "Track grew to {} bytes", std::mem::size_of::<super::Track>());

    #[derive(Clone)]
    enum RefPending {
        At(f64),
        Registered,
        UnplacedReg,
        File(String),
    }

    struct RefTrack {
        animator: crate::InstanceId,
        active: bool,
        order: u64,
        pending: Option<RefPending>,
        asked: bool,
        live: Option<crate::InstanceId>,
    }

    #[derive(Default)]
    struct RefModel {
        tracks: FxHashMap<crate::InstanceId, RefTrack>,
        active: Vec<crate::InstanceId>,
        pending: Vec<crate::InstanceId>,
        unplaced: FxHashMap<crate::InstanceId, Vec<crate::InstanceId>>,
        live: FxHashMap<crate::InstanceId, Vec<crate::InstanceId>>,
        left: FxHashMap<crate::InstanceId, Vec<crate::InstanceId>>,
    }

    impl RefModel {
        fn remove_track(&mut self, id: crate::InstanceId) {
            if let Some(track) = self.tracks.remove(&id) {
                self.active.retain(|&active| active != id);
                self.pending.retain(|&pending| pending != id);
                if let Some(waiting) = self.unplaced.get_mut(&track.animator) {
                    waiting.retain(|&kept| kept != id);
                    if waiting.is_empty() {
                        self.unplaced.remove(&track.animator);
                    }
                }
                if let Some(live) = track.live
                    && let Some(tracks) = self.live.get_mut(&live)
                {
                    tracks.retain(|&kept| kept != id);
                    if tracks.is_empty() {
                        self.live.remove(&live);
                    }
                }
            }
        }

        fn playing_tracks(&self, animator: crate::InstanceId) -> Vec<crate::InstanceId> {
            let mut found: Vec<(u64, crate::InstanceId)> = self
                .tracks
                .iter()
                .filter(|(_, track)| track.animator == animator && track.active)
                .map(|(&id, track)| (track.order, id))
                .collect();
            crate::sort::ord(&mut found);
            found.into_iter().map(|(_, id)| id).collect()
        }

        fn idle(&self) -> bool {
            self.active.is_empty()
                && !self.pending.iter().any(|id| {
                    self.tracks.get(id).is_some_and(|t| {
                        t.asked && matches!(t.pending, Some(RefPending::At(_) | RefPending::Registered))
                    })
                })
        }
    }

    let id_of = |index: u32, generation: u32| crate::InstanceId { index, generation };
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut next_usize = |bound: usize| (next_u64() as usize) % bound;

    let mut anims = super::Animations::default();
    let mut refm = RefModel::default();

    // 8 Animators (some start outside DM, some inside) and 3 live clip copies.
    let animators: Vec<crate::InstanceId> = (1..=8).map(|i| id_of(i, 1)).collect();
    let copies: Vec<crate::InstanceId> = (100..=102).map(|i| id_of(i, 1)).collect();
    let files = ["animations/1.rbxm", "animations/2.rbxm", "animations/3.rbxm"];
    let clip = Arc::new(clip::Clip::default());

    let mut inside = vec![false; animators.len()];
    let mut destroyed = vec![false; animators.len()];
    let mut live_ids: Vec<crate::InstanceId> = Vec::new();
    let mut next_track_index: u32 = 1000;
    let mut play_order: u64 = 0;
    let mut now: f64 = 0.0;

    let check_all = |anims: &super::Animations, refm: &RefModel, animators: &[crate::InstanceId], copies: &[crate::InstanceId]| {
        anims.assert_invariants();
        let got_active: Vec<_> = anims.active.iter().collect();
        assert_eq!(got_active, refm.active, "active order mismatch");
        assert_eq!(anims.idle_lists(), refm.idle(), "idle_lists mismatch");
        for &a in animators {
            assert_eq!(anims.animator_active_tracks(a), refm.playing_tracks(a), "GetPlayingAnimationTracks mismatch for {a:?}");
            let mut got_unp: Vec<_> = anims.unplaced_tracks(a).to_vec();
            let mut want_unp: Vec<_> = refm.unplaced.get(&a).cloned().unwrap_or_default();
            for &id in &refm.pending {
                if let Some(t) = refm.tracks.get(&id)
                    && t.animator == a
                    && !t.asked
                    && matches!(t.pending, Some(RefPending::At(_)))
                {
                    want_unp.push(id);
                }
            }
            got_unp.sort_by_key(|id| (id.index, id.generation));
            want_unp.sort_by_key(|id| (id.index, id.generation));
            assert_eq!(got_unp, want_unp, "unplaced set mismatch for {a:?}");
        }
        for &c in copies {
            let mut got_live: Vec<_> = anims.live_tracks(c).to_vec();
            let mut want_live: Vec<_> = refm.live.get(&c).cloned().unwrap_or_default();
            got_live.sort_by_key(|id| (id.index, id.generation));
            want_live.sort_by_key(|id| (id.index, id.generation));
            assert_eq!(got_live, want_live, "live set mismatch for {c:?}");
        }
    };

    for step in 0..4000usize {
        let op = next_usize(100);
        match op {
            // Load a new track (30%)
            0..=29 => {
                let ai = next_usize(animators.len());
                let animator = animators[ai];
                let tid = id_of(next_track_index, 1);
                next_track_index += 1;
                let asked = inside[ai] || destroyed[ai];
                let kind = next_usize(5);
                let (wait, ref_pending, live_copy) = match kind {
                    // Registered clip
                    0 => {
                        if !asked {
                            (super::Wait::UnplacedRegistered(Arc::clone(&clip)), Some(RefPending::UnplacedReg), None)
                        } else {
                            (super::Wait::Registered(Arc::clone(&clip)), Some(RefPending::Registered), None)
                        }
                    }
                    // Asset clip (arrives at discrete future or present time)
                    1 => {
                        let at = now + (next_usize(4) as f64) * 0.1;
                        if !asked {
                            (super::Wait::UnplacedAsset(at, Arc::clone(&clip)), Some(RefPending::At(at)), None)
                        } else {
                            (super::Wait::At(at, Arc::clone(&clip)), Some(RefPending::At(at)), None)
                        }
                    }
                    // Live copy (already loaded)
                    2 => {
                        let c = copies[next_usize(copies.len())];
                        (super::Wait::None, None, Some(c))
                    }
                    // Downloading file
                    3 => {
                        let f = files[next_usize(files.len())];
                        (super::Wait::File { file: f.into(), asked }, Some(RefPending::File(f.to_string())), None)
                    }
                    // Immediate loaded clip
                    _ => (super::Wait::None, None, None),
                };

                let initial_clip = if wait.is_waiting() { None } else { Some(Arc::clone(&clip)) };
                anims.insert_track(
                    tid,
                    super::Track::new(animator, initial_clip, crate::value::Str::from("a"), super::Relay::Own),
                    wait,
                    live_copy.map(|c| (c, Some(Arc::clone(&clip)))),
                );
                match &ref_pending {
                    Some(RefPending::UnplacedReg) => refm.unplaced.entry(animator).or_default().push(tid),
                    Some(_) => refm.pending.push(tid),
                    None => {}
                }
                if let Some(c) = live_copy {
                    refm.live.entry(c).or_default().push(tid);
                }
                refm.tracks.insert(tid, RefTrack {
                    animator,
                    active: false,
                    order: 0,
                    pending: ref_pending,
                    asked,
                    live: live_copy,
                });
                live_ids.push(tid);
            }
            // Play a track (15%)
            30..=44 if !live_ids.is_empty() => {
                let tid = live_ids[next_usize(live_ids.len())];
                let rt = refm.tracks.get_mut(&tid).unwrap();
                let at = anims.tracks.get_mut(&tid).unwrap();
                if !rt.active {
                    play_order += 1;
                    rt.active = true;
                    rt.order = play_order;
                    refm.active.push(tid);
                    at.active = true;
                    at.order = play_order;
                    anims.activate(tid);
                }
            }
            // Stop / finish an active track (12%)
            45..=56 if !refm.active.is_empty() => {
                let tid = refm.active[next_usize(refm.active.len())];
                let rt = refm.tracks.get_mut(&tid).unwrap();
                rt.active = false;
                refm.active.retain(|&id| id != tid);
                let at = anims.tracks.get_mut(&tid).unwrap();
                at.active = false;
                assert!(anims.deactivate(tid));
            }
            // Move a rig in or out of DataModel (10%)
            57..=66 => {
                let ai = next_usize(animators.len());
                if !destroyed[ai] {
                    let was_inside = inside[ai];
                    inside[ai] = !was_inside;
                    if !was_inside && inside[ai] {
                        let animator = animators[ai];
                        // `placed`: move all unplaced tracks of `animator`
                        let mut moved = Vec::new();
                        anims.take_unplaced_for(animator, &mut moved);
                        for (tid, wait) in moved {
                            match wait {
                                super::Wait::UnplacedRegistered(c) => anims.set_wait(tid, super::Wait::Registered(c)),
                                super::Wait::UnplacedAsset(at, c) => anims.set_wait(tid, super::Wait::At(at, c)),
                                _ => panic!("unexpected wait in unplaced"),
                            }
                        }
                        if let Some(unp) = refm.unplaced.remove(&animator) {
                            for tid in unp {
                                if let Some(rt) = refm.tracks.get_mut(&tid) {
                                    rt.pending = Some(RefPending::Registered);
                                    rt.asked = true;
                                    refm.pending.push(tid);
                                }
                            }
                        }
                        for &tid in &refm.pending {
                            if let Some(rt) = refm.tracks.get_mut(&tid)
                                && rt.animator == animator
                                && matches!(rt.pending, Some(RefPending::At(_)))
                            {
                                rt.asked = true;
                            }
                        }
                    }
                }
            }
            // Advance clock & run arrivals (12%)
            67..=78 => {
                if next_usize(2) == 0 {
                    now += 0.05;
                }
                let mode = next_usize(3);
                match mode {
                    // registered_arrivals
                    0 => {
                        let mut got = Vec::new();
                        anims.take_pending_registered(&mut got);
                        if got.len() > 1 {
                            got.sort_by_key(|&(seq, ..)| seq);
                        }
                        let mut got_ids: Vec<_> = got.into_iter().map(|(_, id, _)| id).collect();
                        let mut want_ids = Vec::new();
                        refm.pending.retain(|&tid| {
                            let Some(rt) = refm.tracks.get_mut(&tid) else { return false };
                            if rt.asked && matches!(rt.pending, Some(RefPending::Registered)) {
                                rt.pending = None;
                                want_ids.push(tid);
                                false
                            } else {
                                rt.pending.is_some()
                            }
                        });
                        // Registered arrivals fire no events; set must match identically.
                        got_ids.sort_by_key(|id| (id.index, id.generation));
                        want_ids.sort_by_key(|id| (id.index, id.generation));
                        assert_eq!(got_ids, want_ids, "registered_arrivals mismatch at step {step}");
                    }
                    // step_of due_at
                    1 => {
                        let mut got = Vec::new();
                        anims.take_due_at(now, &mut got);
                        if got.len() > 1 {
                            got.sort_by_key(|&(seq, ..)| seq);
                        }
                        let got_ids: Vec<_> = got.into_iter().map(|(_, id, _)| id).collect();
                        let mut want_ids = Vec::new();
                        refm.pending.retain(|&tid| {
                            let Some(rt) = refm.tracks.get_mut(&tid) else { return false };
                            if rt.asked && matches!(rt.pending, Some(RefPending::At(at)) if at <= now + 1e-9) {
                                rt.pending = None;
                                want_ids.push(tid);
                                false
                            } else {
                                rt.pending.is_some()
                            }
                        });
                        // Asset arrivals fire AssetFetchStatusChanged: exact order must match!
                        assert_eq!(got_ids, want_ids, "due_at arrival order mismatch at step {step}");
                    }
                    // fetched
                    _ => {
                        let file = files[next_usize(files.len())];
                        let mut got = Vec::new();
                        anims.take_pending_file(file, &mut got);
                        if got.len() > 1 {
                            got.sort_by_key(|&(seq, ..)| seq);
                        }
                        let got_ids: Vec<_> = got.iter().map(|&(_, id, ..)| id).collect();
                        let mut want_ids = Vec::new();
                        for &tid in &refm.pending {
                            if let Some(rt) = refm.tracks.get(&tid)
                                && matches!(&rt.pending, Some(RefPending::File(f)) if f == file)
                            {
                                want_ids.push(tid);
                            }
                        }
                        assert_eq!(got_ids, want_ids, "fetched order mismatch at step {step}");
                        let arrives = now + 0.1;
                        let succeed = next_usize(4) != 0;
                        for &(_, tid, _, was_asked) in &got {
                            let animator = anims.tracks[&tid].animator;
                            let ai = animators.iter().position(|&a| a == animator).unwrap();
                            let asked = was_asked || inside[ai] || destroyed[ai];
                            if succeed {
                                let wait = if asked {
                                    super::Wait::At(arrives, Arc::clone(&clip))
                                } else {
                                    super::Wait::UnplacedAsset(arrives, Arc::clone(&clip))
                                };
                                anims.set_wait(tid, wait);
                                if let Some(rt) = refm.tracks.get_mut(&tid) {
                                    rt.asked = asked;
                                    rt.pending = Some(RefPending::At(arrives));
                                }
                            } else if let Some(rt) = refm.tracks.get_mut(&tid) {
                                rt.pending = None;
                                refm.pending.retain(|&id| id != tid);
                            }
                        }
                    }
                }
            }
            // Destroy Animator (release its active tracks to `left`) (5%)
            79..=83 => {
                let ai = next_usize(animators.len());
                let animator = animators[ai];
                if !destroyed[ai] {
                    destroyed[ai] = true;
                    inside[ai] = false;
                    let released: Vec<_> = anims.active.iter().filter(|&id| anims.tracks[&id].animator == animator).collect();
                    for tid in &released {
                        assert!(anims.deactivate(*tid));
                        anims.left.entry(animator).or_default().push(*tid);
                    }
                    refm.active.retain(|id| !released.contains(id));
                    for tid in released {
                        refm.left.entry(animator).or_default().push(tid);
                    }
                }
            }
            // Attach or invalidate a live copy (5%)
            84..=88 => {
                let c = copies[next_usize(copies.len())];
                if next_usize(2) == 0 && !live_ids.is_empty() {
                    let tid = live_ids[next_usize(live_ids.len())];
                    if refm.tracks[&tid].live.is_none() {
                        anims.follow_live(tid, c, None);
                        refm.tracks.get_mut(&tid).unwrap().live = Some(c);
                        refm.live.entry(c).or_default().push(tid);
                    }
                } else {
                    let _ = anims.invalidate_live(c);
                }
            }
            // Free 1 or a burst of tracks (11%)
            _ if !live_ids.is_empty() => {
                let burst = if next_usize(5) == 0 { live_ids.len().min(12) } else { 1 };
                for _ in 0..burst {
                    if live_ids.is_empty() {
                        break;
                    }
                    let pick = next_usize(live_ids.len());
                    let tid = live_ids.swap_remove(pick);
                    // Only free tracks not held in `left` (which are pinned until the Animator is freed).
                    let animator = refm.tracks[&tid].animator;
                    if refm.left.get(&animator).is_some_and(|l| l.contains(&tid)) {
                        live_ids.push(tid);
                        continue;
                    }
                    assert!(anims.remove_track(tid).is_some());
                    refm.remove_track(tid);
                }
            }
            _ => {}
        }
        check_all(&anims, &refm, &animators, &copies);
    }

    // Free every Animator's `left` and then every remaining track; all lists must end empty.
    for &a in &animators {
        anims.left.remove(&a);
        refm.left.remove(&a);
    }
    for tid in live_ids {
        assert!(anims.remove_track(tid).is_some());
        refm.remove_track(tid);
    }
    check_all(&anims, &refm, &animators, &copies);
    assert!(anims.tracks.is_empty());
    assert!(anims.active.is_empty());
    assert!(!anims.has_unplaced());
    assert!(!anims.has_pending_registered());
    assert!(!anims.has_pending_at());
    assert!(!anims.has_pending_file());
    assert!(!anims.has_live());
}

/// Real-engine randomised test: loads, plays, stops, drops/collects tracks across rigs moved in and out
/// of the DataModel, live copies edited, and Animators destroyed, verifying the membership invariant and
/// `GetPlayingAnimationTracks` order after every round and confirming unplaced asset tracks leave the engine idle.
#[test]
fn randomized_engine_tracks_keep_invariants_and_order() {
    let directory = crate::test_temp::Temp::new("anim-rand-invariants");
    write_sequence(&directory.join("4242.rbxm"));
    let (lua, engine) = start("play");
    enable(&engine, Loading { directories: vec![directory.clone()], download: false });

    let assert_state = |engine: &Rc<Engine>| {
        let (shared, _) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()).unwrap();
        shared.borrow().assert_invariants();
    };

    // Unplaced asset and registered tracks leave `idle()` true and arrive when moved in.
    run(
        &lua,
        &engine,
        r#"
        local M, An = Rig()
        M.Parent = nil
        local Asset = Instance.new("Animation")
        Asset.AnimationId = "rbxassetid://4242"
        local Reg = Sequence({ {0, 0}, {1, 1} }, true)
        shared.Out = { M = M, An = An, Tracks = {} }
        for I = 1, 200 do
            table.insert(shared.Out.Tracks, An:LoadAnimation(if I % 2 == 0 then Asset else Reg))
        end
        "#,
        0.1,
    );
    assert_state(&engine);
    assert!(super::idle(&engine), "unplaced asset and registered tracks must leave animation::idle true");
    run(
        &lua,
        &engine,
        r#"
        shared.Out.Tracks = nil
        shared.Out.M:Destroy()
        shared.Out = nil
        "#,
        0.2,
    );
    lua.gc_collect().unwrap();
    lua.gc_collect().unwrap();
    let freed = engine_lua::raw::collect(&lua, &engine).unwrap();
    assert!(freed >= 200, "freed {freed}");
    assert_state(&engine);

    // Randomised rounds with real GC collections and GetPlayingAnimationTracks order checks.
    run(
        &lua,
        &engine,
        r#"
        local Clips = game:GetService("AnimationClipProvider")
        local Curve = Instance.new("CurveAnimation")
        local R, T, A, P = Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Vector3Curve")
        R.Name, T.Name, A.Name, P.Name = "HumanoidRootPart", "Torso", "Right Arm", "Position"
        P:X():InsertKey(FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Linear))
        P:X():InsertKey(FloatCurveKey.new(2, 1, Enum.KeyInterpolationMode.Linear))
        P.Parent, A.Parent, T.Parent, R.Parent = A, T, R, Curve
        local LiveId = Clips:RegisterAnimationClip(Curve)
        local Copy = Clips:GetAnimationClipAsync(LiveId)
        local LiveAnim = Instance.new("Animation")
        LiveAnim.AnimationId = LiveId
        local AssetAnim = Instance.new("Animation")
        AssetAnim.AnimationId = "rbxassetid://4242"

        local Seed = 13579
        local function Rand(N)
            Seed = (Seed * 1103515245 + 12345) % 2147483648
            return (math.floor(Seed / 65536) % N) + 1
        end
        shared.Env = { Rigs = {}, LiveAnim = LiveAnim, AssetAnim = AssetAnim, Copy = Copy, Rand = Rand, Made = 0 }
        for I = 1, 6 do
            local M, An = Rig()
            if I % 2 == 0 then M.Parent = nil end
            shared.Env.Rigs[I] = { M = M, An = An, Tracks = {}, Alive = true }
        end
        "#,
        0.4,
    );
    assert_state(&engine);

    for round in 0..25 {
        let now_s = 0.5 + round as f64 * 0.05;
        run(
            &lua,
            &engine,
            r#"
            local E = shared.Env
            for _ = 1, 15 do
                local Entry = E.Rigs[E.Rand(#E.Rigs)]
                if not Entry.Alive then continue end
                local Op = E.Rand(7)
                if Op <= 2 then
                    E.Made += 1
                    local Anim = if Op == 1 then E.AssetAnim elseif E.Made % 2 == 0 then E.LiveAnim else Sequence({ {0, 0}, {1 + E.Made / 100, 1} }, true)
                    table.insert(Entry.Tracks, Entry.An:LoadAnimation(Anim))
                elseif Op == 3 and #Entry.Tracks > 0 then
                    Entry.Tracks[E.Rand(#Entry.Tracks)]:Play(0)
                elseif Op == 4 and #Entry.Tracks > 0 then
                    Entry.Tracks[E.Rand(#Entry.Tracks)]:Stop(0)
                elseif Op == 5 then
                    local Dest = E.Rand(3)
                    Entry.M.Parent = if Dest == 1 then workspace elseif Dest == 2 then game:GetService("ReplicatedStorage") else nil
                elseif Op == 6 and #Entry.Tracks > 0 then
                    table.remove(Entry.Tracks, E.Rand(#Entry.Tracks))
                elseif Op == 7 then
                    local X = E.Copy.HumanoidRootPart.Torso["Right Arm"].Position:X()
                    X:InsertKey(FloatCurveKey.new(2 + (E.Made % 5) * 0.1, 1, Enum.KeyInterpolationMode.Linear))
                end
            end
            for _, Entry in E.Rigs do
                if Entry.Alive then
                    -- Verify GetPlayingAnimationTracks lists only active tracks, without duplicates
                    local Listed, Seen = Entry.An:GetPlayingAnimationTracks(), {}
                    for _, Track in Listed do
                        assert(not Seen[Track], "duplicate track in GetPlayingAnimationTracks")
                        Seen[Track] = true
                    end
                end
            end
            "#,
            now_s,
        );
        if round == 12 {
            run(&lua, &engine, "shared.Env.Rigs[1].An:Destroy() shared.Env.Rigs[1].Alive = false shared.Env.Rigs[1].Tracks = {}", now_s + 0.02);
        }
        lua.gc_collect().unwrap();
        lua.gc_collect().unwrap();
        let _ = engine_lua::raw::collect(&lua, &engine).unwrap();
        assert_state(&engine);
    }

    run(
        &lua,
        &engine,
        r#"
        for _, Entry in shared.Env.Rigs do
            Entry.Tracks = {}
            Entry.M:Destroy()
        end
        shared.Env = nil
        "#,
        2.0,
    );
    lua.gc_collect().unwrap();
    lua.gc_collect().unwrap();
    let _ = engine_lua::raw::collect(&lua, &engine).unwrap();
    assert_state(&engine);
}

/// Caching the decoded clip for tracks following one live copy: many tracks reuse the decoded clip,
/// edits invalidate the cache at once, and freeing all tracks drops the cached clip so later edits
/// while unfollowed are still picked up by the next load.
#[test]
fn live_copy_cache_invalidates_on_edit_and_when_all_tracks_are_freed() {
    let (lua, engine) = start("play");
    run(
        &lua,
        &engine,
        r#"
        local Clips = game:GetService("AnimationClipProvider")
        local Clip, Root, Torso, Arm, Pos = Instance.new("CurveAnimation"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Folder"), Instance.new("Vector3Curve")
        Root.Name, Torso.Name, Arm.Name, Pos.Name, Clip.Loop = "HumanoidRootPart", "Torso", "Right Arm", "Position", true
        Pos:X():InsertKey(FloatCurveKey.new(0, 1, Enum.KeyInterpolationMode.Linear))
        Pos:X():InsertKey(FloatCurveKey.new(2, 1, Enum.KeyInterpolationMode.Linear))
        Pos.Parent, Arm.Parent, Torso.Parent, Root.Parent = Arm, Torso, Root, Clip
        local Id = Clips:RegisterAnimationClip(Clip)
        local Copy = Clips:GetAnimationClipAsync(Id)
        local Anim = Instance.new("Animation")
        Anim.AnimationId = Id
        local M, An, Shoulder = Rig()
        local A, B = An:LoadAnimation(Anim), An:LoadAnimation(Anim)
        assert(A.Length == 2 and B.Length == 2)
        -- Edit while followed: cache invalidates immediately, existing and new tracks see 4 s and new pose 3
        local X = Copy.HumanoidRootPart.Torso["Right Arm"].Position:X()
        X:RemoveKeyAtIndex(1)
        X:RemoveKeyAtIndex(1)
        X:InsertKey(FloatCurveKey.new(0, 3, Enum.KeyInterpolationMode.Linear))
        X:InsertKey(FloatCurveKey.new(4, 3, Enum.KeyInterpolationMode.Linear))
        local C = An:LoadAnimation(Anim)
        assert(A.Length == 4 and B.Length == 4 and C.Length == 4, `{A.Length} {B.Length} {C.Length}`)
        C:Play(0)
        task.wait(0.1)
        assert(near(Shoulder.Transform.X, 3, 0.2), `posed from edited copy: {Shoulder.Transform.X}`)
        C:Stop(0)
        task.wait(0.05)
        shared.Hold = { M = M, An = An, Anim = Anim, Copy = Copy }
        "#,
        0.5,
    );
    lua.gc_collect().unwrap();
    lua.gc_collect().unwrap();
    let _ = engine_lua::raw::collect(&lua, &engine).unwrap();
    {
        let (shared, _) = engine.extension::<AnimationExtension>().and_then(|found| found.state.borrow().clone()).unwrap();
        let animations = shared.borrow();
        animations.assert_invariants();
        assert!(!animations.has_live(), "live group dropped once all tracks freed");
    }
    // Edit while 0 tracks follow `Copy`: next loaded track must read the new length (6 s).
    run(
        &lua,
        &engine,
        r#"
        shared.Hold.Copy.HumanoidRootPart.Torso["Right Arm"].Position:X():InsertKey(FloatCurveKey.new(6, 5, Enum.KeyInterpolationMode.Linear))
        local D = shared.Hold.An:LoadAnimation(shared.Hold.Anim)
        assert(D.Length == 6, `read after unfollowed edit: {D.Length}`)
        "#,
        0.6,
    );
}
