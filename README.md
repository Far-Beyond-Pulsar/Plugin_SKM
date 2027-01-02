# Animation

Bring characters to life: import skeletons and clips, blend them, build animation graphs, and retarget motion from one skeleton to another.

https://github.com/user-attachments/assets/1ab9e9ba-8750-49b3-b6ad-d74473f0b969

<img width="2496" height="1310" alt="Screenshot 2026-06-12 at 9 00 12 PM" src="https://github.com/user-attachments/assets/29d52036-3191-4922-9df3-4091381c9c3e" />
<img width="2158" height="1182" alt="Screenshot 2026-06-13 at 12 14 39 AM" src="https://github.com/user-attachments/assets/c62099b6-105a-4835-a461-7b66b659e21e" />

## Getting started

1. Copy a rigged `.glb` model into your project's `assets` folder and click **Import...** with **Import animations** on.
2. Double-click the imported skeleton, mesh or clip to open its editor.
3. Add an object with a **SkeletalMeshComponent** and an **AnimationComponent**.

The [animation guide](https://github.com/Far-Beyond-Pulsar/docs/blob/main/public/docs/guides/game-dev/animation.md) walks through it.

## What you need

Pulsar. The plugin comes with the engine and is on by default, so there is nothing to install. A project can turn it off in its `Pulsar.toml`:

```toml
[plugins]
"pulsar.animation" = false
```

- For ragdolls and physics blends, the Physics plugin. For skeletal meshes in a level, the Meshes plugin.

## Sequences

The root registers the `animation` driver of `pulsar_timeline` for `.animseq` clips. A clip poses the animator
of the object its track is bound to, over whatever that animator plays, by the clip's weight; clips that overlap
blend by their weights. Nothing the component saves changes, so releasing a clip, saving or starting Play needs
no restore. A playing clip raises the notifies it passes (a loop's wrap included); scrubbing, baking and jumps
raise none. The sequence file is read off the calling thread, so `length` and `ready` answer once it has arrived.
Clips carry no root motion onto the object: the sequence's transform track places it.

## Controls

The status bar of every editor shows what the pointer and keys do there. These work everywhere:

**Viewport**: right drag looks, right drag with WASD flies, middle drag pans, a left drag on empty space
orbits, the wheel zooms, a click picks a bone, double-click frames it, a click on an axis ball snaps the
view, `F` frames everything.

**Playback**: `Space` plays, `Left` and `Right` step a frame, with `Shift` ten, `Home` goes to the start.

**Time lanes**: drag the ruler to scrub, drag keys, clips and events to move them, drag empty space to
select several, `Shift`+click adds, `Ctrl`+wheel zooms, `Delete` removes. In a sequence `K` keys the
selected bone and `Ctrl+A/C/X/V` work on keys.

**Skeleton**: `Insert` adds a bone or socket, `Delete` removes one. Bones other assets use are locked. See
[the hierarchy design and compatibility notes](docs/skeleton-hierarchy.md).

How the editors are built: [docs/STUDIO.md](docs/STUDIO.md).

## For developers

### Crates

`pulsar.animation` ("Animation") is a plugin of Pulsar-Native, vendored at
`plugins/vendor/skm_editor`.

| Crate | Path | What |
|---|---|---|
| `skeletal_animation_plugin` | `.` | The plugin's root crate, the one place it registers everything it contributes (runtime registrations always, the editor's with `editor`) |
| `animation_component` | `component/` | The animator component (graphs, Montages, notifies, root motion, the physics blend), its animation phase and the skeletal pose physics rigs read and drive |
| `skeletal_animation_editor` | `editor/` | The skeletal animation editors (skeletons, sequences, skeletal meshes and the higher-level animation assets) and their editor provider |
| `skeletal_assets` | `skeletal_assets/` | The skeletal asset formats, ids, math and skinning, shared with the asset importer |

The root crate is the one place the plugin submits its contributions: the
animator class, its tick phase, notify catalog, skeletal pose access and
record migration, and, with its `editor` feature, the editors' provider. The
other crates register nothing. A game links the root without `editor`; the
editor links it with. The editor crate still builds as a DLL plugin
(`export_plugin!`, without `builtin`).

### Rendering

Everything takes its colors from the active engine theme (`style.rs`). The viewport draws an analytic
anti-aliased ground grid, lit bones with an x-ray ghost for occluded parts, onion-skin poses, a motion path for
the selected bone, thick anti-aliased ribbon lines, and a temporally anti-aliased resolve. Time lanes, the
blend space map and state machines share one SDF shape pipeline (`studio/surface.wgsl`) with GPUI text on top.

Skeletal meshes use indexed vertex-stage GPU skinning with a cached bind-pose mesh
and per-preview joint palette. See [skinning contracts, tests and benchmarks](docs/gpu-skinning-preview.md).

### Previewing the GPU output headlessly

The renderers can be run without opening the editor. These tests render into an offscreen texture and skip
themselves when no GPU adapter is available:

```
SKM_PREVIEW_DIR=./previews cargo test -p skeletal_animation_editor --lib
```

With `SKM_PREVIEW_DIR` set, each render is also written out as a PNG (`viewport_dark.png`, `viewport_light.png`, …).

#### Checking a real rigged model

Two tests check the importer and the skinned viewport against a real rigged, animated glTF. They skip unless
pointed at one, and nothing made from the model is committed (check its license before sharing the outputs):

```
# 1. import it (asset_import) into a scratch folder
SKM_SAMPLE_DIR=<folder with BrainStem.glb> SKM_OUT_DIR=<scratch> cargo test -p asset_import --test real_sample
# 2. render it, optionally comparing skinned vertices with an independent reference (SKM_REF_JSON)
SKM_SAMPLE_OUT=<scratch> SKM_PREVIEW_DIR=<pngs> cargo test -p skeletal_animation_editor --lib render_real_sample
```
