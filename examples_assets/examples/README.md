# Animation examples

Read-only examples of every file type the Animation plugin registers. They
are one consistent set: a humanoid skeleton, a mesh skinned to it, clips for
it, and one of each asset built on the clips. Assets refer to each other by
stable id (never by name or path), so you can copy the whole folder into a
project, or any file with the files it names, and the references still hold.

All files are JSON except `.skmesh` (binary, see below). In the JSON assets
that allow it, a free-form `description` field says what the example shows;
it is a note the engine ignores and the editors keep when they save. The
`.skeleton` format has no such field, so its notes are here.

## The set

| Folder | File | Type | Shows |
|---|---|---|---|
| `skeleton/` | `humanoid.skeleton` | Skeleton | 21 bones in T-pose (Y up, metres, arms along X), three sockets (weapon grip, hat, back holster) and four named masks (UpperBody, RightArm, LowerBody, HeadSoft) the montages and graphs use by name |
| `skeleton/` | `stylized.skeleton` | Skeleton | a shorter character with different bone names, the target of the retargeting examples |
| `meshes/` | `humanoid_blockout.skmesh` | Skeletal Mesh | a box per bone, each rigidly weighted to its joint, skinned to the humanoid skeleton |
| `meshes/` | `stylized_blockout.skmesh` | Skeletal Mesh | the same idea for the stylized skeleton |
| `animations/` | `humanoid_idle.animseq` | Animation Sequence | a looping idle |
| `animations/` | `humanoid_walk.animseq` | Animation Sequence | 1.5 m/s with feet that stay where they land, root motion, notifies with a typed payload schema, a step curve |
| `animations/` | `humanoid_run.animseq` | Animation Sequence | 4.5 m/s, a cycle for blending with the walk |
| `animations/` | `humanoid_jump.animseq` | Animation Sequence | a one-shot with notifies, a notify state (begin, tick, end) and a float curve |
| `animations/` | `humanoid_crouch_idle.animseq`, `humanoid_crouch_walk.animseq` | Animation Sequence | crouched at rest and at 1.5 m/s |
| `animations/` | `humanoid_swim_idle.animseq`, `humanoid_swim.animseq` | Animation Sequence | treading water and a front crawl |
| `animations/` | `humanoid_wave.animseq` | Animation Sequence | only the right arm keyed, an overlay |
| `animations/` | `humanoid_slash.animseq` | Animation Sequence | an upper-body attack |
| `animations/` | `humanoid_recorded_*.animseq` | Animation Sequence | nine cuts of a recorded person who stands, walks, runs, steps aside, turns and stops, for motion matching |
| `blend_spaces/` | `humanoid_locomotion.blendspace` | Blend Space | 1D by speed, phase sync |
| `blend_spaces/` | `humanoid_strafe.blendspace` | Blend Space | 2D by direction (wrapping) and speed |
| `blend_spaces/` | `humanoid_crouch.blendspace`, `humanoid_swim.blendspace` | Blend Space | 1D by speed, for the Crouch and Swim states |
| `montages/` | `sword_slash.montage` | Animation Montage | a masked upper-body slot track, sections that chain, blend in and out, notifies |
| `montages/` | `wave_twice.montage` | Animation Montage | an inline mask, a trimmed clip looped twice, overlap interruption |
| `animation_graphs/` | `humanoid_locomotion.animgraph` | Animation Graph | a state machine (Idle, Locomotion, Crouch, Jump, Swim) with transition rules driven by parameters, then a slot for montages; `Speed`, `IsCrouching`, `IsFalling` and `IsSwimming` follow what the character does |
| `animation_graphs/` | `humanoid_upper_body_layer.animgraph` | Animation Graph | a layered blend per bone through a skeleton mask |
| `animation_graphs/` | `humanoid_motion_matching.animgraph` | Animation Graph | motion matching: one Pose Search node over the recorded clips, which follows the character without any parameter |
| `ik_rigs/` | `humanoid.ikrig` | IK Rig | chains, goals, two-bone and FABRIK solvers, joint limits |
| `ik_rigs/` | `stylized.ikrig` | IK Rig | the same chain names on a different skeleton |
| `retargeting/` | `humanoid_to_stylized.animretarget` | Retarget Profile | bone-to-bone mappings between the two skeletons (a profile maps by bone or by rig chain, not both) |
| `retargeting/` | `humanoid_to_stylized.ikretarget` | IK Retargeter | per-chain FK and IK settings between the two rigs |
| `pose_search/` | `humanoid_locomotion.posedb` | Pose Search Database | motion matching channels over the clips |
| `pose_search/` | `humanoid_recorded.posedb` | Pose Search Database | the recorded clips and their mirror images, matched by the feet, the pelvis and the way ahead |

## Recorded motion

The `humanoid_recorded_*` clips are cuts of the
[100STYLE dataset](https://doi.org/10.5281/zenodo.8127870) by Ian Mason,
Sebastian Starke and Taku Komura ("Real-Time Style Modelling of Human
Locomotion via Feature-Wise Transformations and Local Motion Phases", 2022),
used under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). They
were cut, put on the example skeleton and rid of the keys nobody sees. A game
that ships them must name the authors too.

To use motion of your own, record it in the motion capture editor (**Make an
animation** in its inspector) or import its `.bvh`, `.fbx` or `.glb` (each take
becomes a skeleton and a sequence), bring it to your character's skeleton with
a retarget profile (its **Create** button writes a sequence), and list the sequences in a
copy of `humanoid_recorded.posedb`. Five to ten minutes of one person who
walks, runs, starts, stops and turns every way is enough for a character to
move well.

## Notes on the formats

* **Keys are local transforms.** A track's keyframe holds the bone's whole
  local transform (translation, Euler rotation in degrees XYZ, scale), so the
  translation of a track starts at the bone's bind translation. A sequence
  need not key every bone.
* **`.skmesh` is binary**: a short magic and version, a JSON header (mesh and
  skeleton ids, joint table with inverse bind matrices, material slots, LODs)
  and then packed vertices and indices. Open it in the Skeletal Mesh editor.
* **A `.skelanim` folder** (the old format) is not provided: new files are
  made as a skeleton plus sequences.
* **The ids are fixed**, so copying a file does not make a new asset. A copy
  in your project keeps the id and stands in for the read-only file here:
  everything that names the asset gets your copy, and deleting it gives the id
  back. Two files of your own with one id make a reference ambiguous, so a
  second copy needs its own `id` (a new UUID), or use the editor's duplicate
  command.
* The Physics plugin's example ragdoll (`skeletal_physics/humanoid_ragdoll.physasset`
  in its examples) fits this skeleton. It names no mesh, so nobody turns into
  a ragdoll by itself: in your copy of it, set `skeletal_mesh` to
  `humanoid_blockout.skmesh`'s id (`5ce1e7a1-0000-4000-8000-0000000000a1`).
