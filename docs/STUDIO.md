# Animation studio

One frame, one transport and one set of widgets for every animation editor. The approved look is
`docs/mockups/index.html`; this file says where each part lives.

```
editor/src/studio/        the shared framework, knows no asset kind
  model.rs                EditorModel: what the shell needs from a headless model
  shell.rs                Studio trait, dock workspace, command row, status bar, save/undo/problems
  clock.rs                the transport row
  edits_asset.rs          the open file as the assistant's asset tools read and replace it
  surface.rs              the shared canvas, with what the Assets tab drags onto it
  stage.rs                the 3D viewport: actors, marks, rings, picking
  fields.rs               property rows: numbers that scrub, sliders, choices, switches, references
  bones.rs                the bone tree
  assets.rs               the Assets tab: cards that scrub on hover and drag into the editor
  rig.rs                  the character an editor shows, found from its skeleton
editor/src/editors/       one thin view per asset kind, over its headless model
editor/src/anim_editors/  the headless models, documents and runtime previews
```

The time surface is shared with other editors and lives in WGPUI-Component as `ui::timeline`: `Canvas2d` and its
`Painter` (one GPU surface for shapes, text and hits), `Lanes` (time axis, ruler, playhead and rows) and the preview
`Clock`.

Rules
- An editor owns a model and says what its docks show. It never draws its own frame, transport or toolbar.
- Every edit goes through `shell::edit`, so undo, problems and shared editing follow.
- While playing, only the live surfaces and the clock redraw. The docks are cached views and rebuild when the
  editor notifies.
- A canvas builds its base layer when the document, view or hover changes; each frame draws only the overlay
  (playhead, weights, live values).
- Hits are plain data (`HitKey`), so a canvas can be tested without a window.

## Looking at a change

`editor/examples/studio.rs` opens one asset in its own window: `studio.exe <asset file>`. The
environment variable `STUDIO_SCRIPT` holds one command per line: `wait ms`, `shot file.png`,
`move x y`, `click x y [ctrl|shift|right]`, `double x y`, `drag x0 y0 x1 y1 [hold]`,
`wheel x y dy [ctrl]`, `key k`, `quit`.

## Issues log

Open, none of them blocks using the editors.

- Moving a smooth key does not recompute its neighbours' tangents.
- Montage: the clip underneath only advances while playing, and root motion is not shown.
- Animation graph: pose graph wires and nodes do not animate with live weights (state machines do).
- Renaming a limb of an IK rig can break retargeters, which pair limbs by name.
- Renaming a skeleton mask does not update the montages and graphs that name it. The skeleton
  editor lists them next to the name.
- A baked retarget clip has one linear key per frame. It is not reduced.
- Changing an asset's skeleton is checked when it is edited, not again when it is saved.
- Two files with the same asset id are reported but no longer repaired by a button.
- The FABRIK solver does not bend hinged joints along their hinge the way the two-bone one now does.
- The motion capture editor is a separate plugin and has not moved to this framework.
