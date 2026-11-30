//! The animation editors' settings: a person's preferences for how timelines
//! and blend spaces behave, the same in every project. The plugin's root
//! registers them ([`registration`]).

use std::sync::OnceLock;

use pulsar_config::{ConfigValue, FieldType, NamespaceSchema, SchemaEntry};
use pulsar_settings::plugin::PluginEditorSettings;

const SNAP_SAMPLES: &str = "snap_blend_samples";
const MONTAGE_SNAP: &str = "montage_snap_seconds";
const STATE_LENGTH: &str = "notify_state_seconds";

/// What the animation editors read.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationEditorSettings {
    /// A blend space editor opens with samples snapping to its grid.
    pub snap_blend_samples: bool,
    /// A dragged montage segment's edge snaps to another edge within this
    /// many seconds; 0 never snaps.
    pub montage_snap_seconds: f32,
    /// How long a notify state added from the timeline is.
    pub notify_state_seconds: f32,
}

impl Default for AnimationEditorSettings {
    fn default() -> Self {
        Self {
            snap_blend_samples: true,
            montage_snap_seconds: 0.03,
            notify_state_seconds: 0.25,
        }
    }
}

impl AnimationEditorSettings {
    /// The settings `value` holds, defaults where it has none.
    fn from_values(value: impl Fn(&str) -> Option<ConfigValue>) -> Self {
        let defaults = Self::default();
        let seconds = |key: &str, default: f32, (min, max): (f64, f64)| {
            value(key)
                .and_then(|v| v.as_float().ok())
                .map_or(default, |s| s.clamp(min, max) as f32)
        };
        Self {
            snap_blend_samples: value(SNAP_SAMPLES)
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(defaults.snap_blend_samples),
            montage_snap_seconds: seconds(MONTAGE_SNAP, defaults.montage_snap_seconds, (0.0, 0.25)),
            notify_state_seconds: seconds(
                STATE_LENGTH,
                defaults.notify_state_seconds,
                (0.01, 10.0),
            ),
        }
    }
}

/// `seconds` as the settings hold it: the nearest thousandth, so a default
/// reads as written.
fn thousandths(seconds: f32) -> f64 {
    (f64::from(seconds) * 1000.0).round() / 1000.0
}

fn schema() -> NamespaceSchema {
    let defaults = AnimationEditorSettings::default();
    NamespaceSchema::new("Animation Editors", "Timelines, montages and blend spaces")
        .setting(
            SNAP_SAMPLES,
            SchemaEntry::new(
                "A blend space editor opens with samples snapping to its grid; its toolbar \
                 still turns snapping on and off. Applies to editors opened from then on",
                defaults.snap_blend_samples,
            )
            .label("Snap Blend Samples")
            .page("Blend Spaces")
            .field_type(FieldType::Checkbox),
        )
        .setting(
            MONTAGE_SNAP,
            SchemaEntry::new(
                "A dragged montage segment's start or end snaps to another segment's edge or \
                 a section start within this many seconds. 0 never snaps",
                thousandths(defaults.montage_snap_seconds),
            )
            .label("Segment Snap Distance (s)")
            .page("Timelines")
            .field_type(FieldType::Slider {
                min: 0.0,
                max: 0.25,
                step: 0.005,
            }),
        )
        .setting(
            STATE_LENGTH,
            SchemaEntry::new(
                "How long a notify state added from the timeline is",
                thousandths(defaults.notify_state_seconds),
            )
            .label("New Notify State Length (s)")
            .page("Timelines")
            .field_type(FieldType::NumberInput {
                min: Some(0.01),
                max: Some(10.0),
                step: Some(0.05),
            }),
        )
}

/// The plugin root's origin, under which the settings are registered.
static ORIGIN: OnceLock<&'static str> = OnceLock::new();

/// The settings group, for the plugin root `origin` to register.
pub fn registration(origin: &'static str) -> PluginEditorSettings {
    let _ = ORIGIN.set(origin);
    PluginEditorSettings {
        origin,
        id: "",
        schema,
    }
}

/// The person's settings now (the defaults while the group is not
/// registered).
pub(crate) fn current() -> AnimationEditorSettings {
    ORIGIN
        .get()
        .and_then(|origin| pulsar_settings::plugin::editor_handle(origin, ""))
        .map(|handle| AnimationEditorSettings::from_values(|key| handle.value(key)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsar_config::ConfigManager;

    #[test]
    fn the_schema_reaches_what_the_editors_read() {
        let config = ConfigManager::new();
        let handle = config.register("editor", "animation", schema()).unwrap();
        let read = || AnimationEditorSettings::from_values(|key| handle.get(key).ok());
        assert_eq!(read(), AnimationEditorSettings::default());
        handle.set(SNAP_SAMPLES, false).unwrap();
        handle.set(MONTAGE_SNAP, 0.1).unwrap();
        handle.set(STATE_LENGTH, 1.5).unwrap();
        assert_eq!(
            read(),
            AnimationEditorSettings {
                snap_blend_samples: false,
                montage_snap_seconds: 0.1,
                notify_state_seconds: 1.5,
            }
        );
    }
}
