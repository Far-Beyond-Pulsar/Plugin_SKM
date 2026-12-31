//! What the animation plugin registers for the editor (the `editor`
//! feature): its asset editors.

use skeletal_animation_editor::builtin_provider::SkeletalAnimationBuiltinProvider;

/// Everything the animation plugin registers for the editor.
pub(crate) fn build(p: &mut pulsar_plugins::PluginBuilder) {
    // The animation editors' preferences, in the Editor Settings window.
    p.add(skeletal_animation_editor::settings::registration(
        p.origin(),
    ));

    // The files an assistant can read, check and write (the editor's MCP tools).
    for format in skeletal_animation_editor::asset_formats::formats(p.origin()) {
        p.add(format);
    }

    // ── Asset editors ───────────────────────────────────────────────────────

    // Skeletons, sequences, skeletal meshes and every higher-level animation
    // asset (blend spaces, montages, graphs, retargets, IK rigs, pose
    // databases) open in their editors.
    p.add(plugin_manager::PluginEditorProvider {
        origin: p.origin(),
        id: SkeletalAnimationBuiltinProvider::ID,
        create: SkeletalAnimationBuiltinProvider::create,
    });
}
