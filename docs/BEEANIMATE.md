# Clip Editor+ scene workflow

Open **Avatar → Clip Editor+** in Edit mode. To use the original editor, choose **Window → Avatar → Legacy Clip Editor**. Select one or more rigs in Explorer. Selecting another rig keeps the previous rig in the scene. The last selection becomes the active rig. Create a clip if the rig has no saved animation. Clip Editor+ keeps the Animation Clip Editor’s DopeSheet and Curves visible when you add rigs. Switch rigs below the joint list.

## Rotate selected joints

Shift-click or Ctrl-click joints in the viewport to select them together. Press **R** to switch between Move and Rotate. With IK off, use the dropdown beside **Local** or **World** in the timeline toolbar.

- **Median** (default) rotates the selection around the average of its joint positions. Select both upper legs to put the pivot halfway between the hips.
- **Individual** rotates each joint around its own origin. The rings stay centered between the joints.
- **Active** rotates the group around the last selected joint.

Click **Local** or **World** to switch axes, or press **Ctrl+L** over the viewport or timeline. Local uses the active joint’s axes for a group and each joint’s own axes for Individual. Narrow layouts combine both controls in the **Pivot** menu. IK targets only the active joint.

Hold **Shift** while dragging a Move arrow or Rotate ring for unsnapped movement at one-tenth speed. The readout shows **0.1×**. Release Shift to resume normal speed and snapping from the adjusted pose. You can switch repeatedly within one drag and undo it in one step.

## Scene and Clip

- Click **Scene** below the joint list to see all tracks. Click **Clip** to return. **Scene** shows rig summaries, camera, camera effects and property tracks. Drag on the ruler to scrub. Play or Space advances all rigs on the same clock. Shorter clips hold their last pose. Set a longer duration beside the time display when you want to key beyond the last diamond.
- Click a rig name to edit its joints, IK, events, keyframes or curves in **Clip**. Each rig has its own clip history. Right-click a rig name in Scene to remove it from a multi-rig project.
- **+ Track** lists properties supported by the Explorer selection and global lighting. Select a part for position and rotation, a ParticleEmitter for rate, time scale and brightness, or a light or post-processing effect for its numeric settings. Choose a track name, scrub, select **+ Key here**, and edit the values. Drag a property or camera diamond to move it to a free frame.
- **Project → Camera** captures the current viewport with **+ Key view**. Move to another time, reposition the viewport, and add a second key. Enable **Monitor** for a rendered 16:9 preview. **Lock view** drives the main viewport. Edit a key's position, yaw, pitch and field of view. The two draggable handles under the first key adjust how fast the transition progresses. The monitor uses a reduced quality level and does not draw editor overlays or simulate a separate particle system.
- **Project → Motion tools** controls past and future ghosts, their colors, opacity, sample interval and motion paths. Clear **Solid ghosts** for a skeleton view. **Project → Pose library** applies a pose to the active rig. The thumbnails are schematic. Use the blend slider to reduce the amount applied.

## Run a Luau fragment at a marker

1. In DopeSheet, enable **Show Animation Events** in the gear menu. Double-click a marker or choose **+** on the Animation Events row. For a new marker, choose **+ Add event**, enter its name and press Enter.
2. Type Luau in the fragment editor. **Example** inserts a print statement. **Test** runs the current draft once, even with automatic playback muted. Syntax errors appear beside the code. Check Output for prints and runtime errors.
3. Enable **Run on marker** and click **Save**. The same event name on the same rig shares a fragment across frames. Use the marker parameter to vary the behavior. **Preview while scrubbing** and **Mute rig previews** also apply to fragments.

This example uses a marker parameter such as `Left` or `Right` to select an R15 foot. It looks for a Sound named `Step` and a ParticleEmitter named `Dust` under that foot.

```luau
local foot = rig:FindFirstChild(parameter .. "Foot")
if not foot or reverse then return end
local step = foot:FindFirstChild("Step")
local dust = foot:FindFirstChild("Dust")
if step then game:GetService("SoundService"):PlayLocalSound(step) end
if dust then dust:Emit(12) end
```

**Variables** lists the rig Model (`rig`), marker strings (`name`, `parameter`), marker time (`frame`, `seconds`) and flags (`reverse`, `scrub`, `testing`). The fragment runs in the live Edit DataModel. Changes can persist after playback or cancelling the dialog. Only test or enable code you trust. Avoid long waits and repeated event connections.

## Edit the entire event script

Clip Editor+ links one ModuleScript in ReplicatedStorage to each clip with events. **Save** updates it automatically. **Save & Open Script** opens it in Script Editor. You can also choose **Project → Open event script** (under **More** in a narrow panel), even before adding the first marker.

Put shared functions, imports and state above the handlers. Edit each handler directly in Script Editor or use the inline fragment field. Keep the generated function headers and matching end comments so Clip Editor+ can locate each body. Clip Editor+ maintains the timing section when you change markers. Removing the last occurrence of an event leaves its function available for reuse and stops binding it during playback.

Preview runs the whole module. Shared locals persist between marker hits until the source changes. **Test** uses a separate copy with your unsaved draft. After changing the module in Script Editor or reopening the project, review it and enable **Run on marker** again. Changes in Edit mode can affect your place.

Save your place to keep the ModuleScript. The **.bee** project includes a copy of the source for restoring a missing module. The linked script in the place takes precedence over that copy. Older sound and particle bindings remain preview-only.

## Use fragments in a game

The preview switch only affects Edit mode. Gameplay runs the saved handlers for all active event names. Review the whole module before binding it.

Publish the animation with its markers and use the corresponding AnimationTrack. For a clip named Walk, add this to your playback script after loading the track.

```luau
local Clip = require(game:GetService("ReplicatedStorage"):WaitForChild("Walk_Anim"))
local disconnect = Clip.Bind(track, character)
track:Play()
-- Call disconnect() when you retire the track.
```

Use the module name shown in Explorer. Choose a LocalScript for local effects or a server Script for server behavior. Each call connects one listener per event name. The fragment receives the actual `rig`, `track`, marker `name` and `parameter`. The module uses the closest matching authored timestamp to determine `seconds` and `frame`. The `reverse` flag follows playback speed. The `testing` and `scrub` flags are false in game.

Stopping and replaying a track keeps its bindings. Rebinding replaces the previous listeners. Call the returned function or `Clip.Unbind(track)` to remove them. Destroying the track or rig also disconnects them.

The linked module updates in place. Publish the animation again when you change marker names or timing. Your gameplay script controls binding and playback.

## Automatic scene recovery

On desktop, open Clip Editor+ in the same place to resume the latest local scene. CE+ checks for changes every 10 seconds and finishes saving when you close the editor, save or switch places, start Play, or quit. Recovery includes the active rig and other clips, event script backups, camera effects, props, property tracks, ghost and path settings, playhead and Scene/Clip view. Playback resumes paused.

The dot on **Project** (**More** in narrow layouts) shows the latest snapshot status. Blue means writing, green means a local snapshot exists and orange means recovery needs attention. Open the menu for the timestamp or error. Choose **Version history** and confirm a timestamp to restore an earlier scene. If a snapshot is damaged or a rig is missing, automatic recovery pauses. Reopen after restoring the hierarchy, choose an older snapshot, or choose **Start saving current scene**.

Snapshots stay on this device under Rustudio’s AutoSaves/ClipEditorPlus directory. CE+ keeps up to 12 snapshots per place, including the two latest and older minute checkpoints. Roblox places use their place ID. Local files and folder projects use their path. Untitled places share a separate history under **Version history → Untitled places** and never restore automatically.

Save the place itself to keep models and linked ModuleScripts. Recovery does not publish clips, sync to collaborators or replace a portable project backup.

## Keeping the project

Use the **Project** menu below the joint list (**More** in narrow layouts) for project files and export. **Save project** writes a local .bee file. Use **Open project** with the same place open. Objects are located by name, class and occurrence among identically named siblings. Keep that hierarchy intact. The file includes animation data and scene tracks, not models, meshes or the place itself. Save the place separately. Clip autosave does not replace saving the scene project.

**Export scene** writes a Luau data module. Requiring it returns the project table, including camera keys, interpolation handles, effects, rig clips, prop switches and property tracks. Times are in ticks at 2400 ticks per second. This export supplies data for custom playback code. The snapshot command inside Poses copies sampled pose data and inline fragment bodies for the active clip. Shared module helpers live in the linked event script.

## Authoring animations through MCP

Connect to the Rustudio window with the place open in Edit mode. Enable Clip Editor+ in Manage Plugins. Inspection and sampling use the Read group. Opening, editing, posing and saving use Edit and follow the window's confirmation and Team Create settings.

1. Find the rig Model with `get_tree`. Pass its path or ID to `bee_inspect`. Use the returned part names, parent links and C0/C1 offsets. A Motor6D named RightShoulder might drive a part named RightUpperArm. Key the part.
2. Call `bee_open` with `{"rig":"Workspace.Dancer","new_clip":"Greeting","fps":30}`. For an existing animation, use `saved_clip` with an ID from inspection. Supplying just `rig` focuses that actor. Other actors stay in the scene. Get the current `clip.clip_id` from the response before editing.
3. Block the important poses with `bee_edit`. Start with the body weight shift, then layer shoulder, elbow, wrist and head motion at slightly different frames. This example is a short R15 head turn with anticipation, overshoot and settling.

```json
{
  "clip_id": "<clip.clip_id>",
  "poses": [
    {"frame": 0, "easing": "Smooth", "joints": [{"part": "Head", "rotation": [0,0,0]}, {"part": "UpperTorso", "rotation": [0,0,0]}]},
    {"frame": 4, "easing": "EaseIn", "joints": [{"part": "Head", "rotation": [-3,-4,2]}]},
    {"frame": 11, "easing": "EaseOut", "joints": [{"part": "Head", "rotation": [2,32,-3]}]},
    {"frame": 14, "easing": "Smooth", "joints": [{"part": "UpperTorso", "rotation": [0,10,0]}]},
    {"frame": 18, "easing": "Smooth", "joints": [{"part": "Head", "rotation": [0,24,0]}]},
    {"frame": 30, "copy_frame": 0, "easing": "Smooth"}
  ],
  "markers": [{"frame": 11, "name": "Look", "parameter": "Side"}]
}
```

Frame numbers start at zero. Positions use local studs before rig scaling. Rotations use XYZ Euler degrees. Omitting a vector keeps the sampled value. Each pose can set easing, and each joint can override it. Curve clips use their underlying linear, cubic or constant interpolation. A later pose can copy an earlier frame of all keyed transform tracks and optionally set `"mirror":true` to swap left and right. A joint or marker with `"delete":true` removes that key. A batch supports up to 256 poses, 2048 joint entries including copies and 256 markers. A failed batch leaves the clip unchanged.

For hand or foot placement, use a joint like `{"part":"LeftHand","ik_target":[-1.5,2.6,-0.6]}`. Targets are world positions of the part center. Optional rotation is also world space for IK. Set the torso before the limbs. Check the returned error in studs and resample after later adjustments. For foot plants, sample the initial foot position and use it as the target on several frames during contact. The solver keys poses at the requested frames. It does not create a continuous constraint.

4. Use `bee_sample` with `{"clip_id":"<clip.clip_id>","frames":[0,4,8,11,14,18,24,30],"parts":["Head","UpperTorso","LeftFoot"]}`. This leaves the playhead untouched. Check maximum world displacement from the first sample over each contact interval. For loops, compare endpoint position and orientation, then sample both sides of the wrap to check velocity. Maximum step is the distance between consecutive samples, so use evenly spaced frames for comparisons. Bone tracks return local transforms only. Request up to 128 frames, 64 parts and 1024 frame-part pairs per call.
5. Call `bee_seek` with the clip ID and a frame, then `screenshot` to check silhouette, balance and clipping. Seek pauses all actors and skips event execution. Refine with another batch. To edit shared marker code, use `get_source` and `set_source` on the returned event module. Preserve the linked function boundaries.
6. Use `bee_clip` with the clip ID and action `undo`, `redo` or `save`. Each changed batch is one clip history step. Saving writes to AnimSaves. Use `save_place` separately to save the place. These tools do not publish assets.
