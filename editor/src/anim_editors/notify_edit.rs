//! Notify and notify-state editing shared by the Sequence and Montage editors,
//! plus the lane layout that keeps dense markers readable.
//!
//! Both asset kinds store the same three lists (instant notifies, ranged
//! states, payload schemas). [`NotifyView`] borrows them and exposes every
//! authoring command; each model wraps a call in `AnimDocument::edit` so the
//! change is undoable. All times are seconds on the asset's own timeline and
//! are clamped to `[0, limit]`, where `limit` is the clip or montage length.

use rust_i18n::t;
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::notifies::{AnimationNotify, NotifyField, NotifyTarget, NotifyValue};
use skeletal_assets::notify_schema::{
    check_payload, AnimationNotifyState, NotifyFieldDef, NotifyFieldType, NotifyPayloadSchema,
};

/// Smallest range a state may be dragged or resized to.
pub const MIN_STATE_LENGTH: f32 = 0.01;

pub struct NotifyView<'a> {
    pub notifies: &'a mut Vec<AnimationNotify>,
    pub states: &'a mut Vec<AnimationNotifyState>,
    pub schemas: &'a mut Vec<NotifyPayloadSchema>,
}

fn identifier_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Which list an id lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    Notify,
    State,
}

impl NotifyView<'_> {
    pub fn add_notify(&mut self, name: &str, time: f32, limit: f32) -> String {
        let mut notify =
            AnimationNotify::new(name.trim().to_string(), time.clamp(0.0, limit.max(0.0)));
        if notify.name.is_empty() {
            notify.name = "Notify".into();
        }
        let id = notify.id.clone();
        self.notifies.push(notify);
        id
    }

    pub fn add_state(&mut self, name: &str, start: f32, end: f32, limit: f32) -> String {
        let limit = limit.max(MIN_STATE_LENGTH);
        let start = start.clamp(0.0, limit - MIN_STATE_LENGTH);
        let end = end.clamp(start + MIN_STATE_LENGTH, limit);
        let mut state = AnimationNotifyState::new(name.trim().to_string(), start, end);
        if state.name.is_empty() {
            state.name = "State".into();
        }
        let id = state.id.clone();
        self.states.push(state);
        id
    }

    /// Move a notify, or slide a state keeping its length. Returns whether anything changed.
    pub fn move_to(&mut self, id: &str, time: f32, limit: f32) -> bool {
        if let Some(n) = self.notifies.iter_mut().find(|n| n.id == id) {
            let t = time.clamp(0.0, limit.max(0.0));
            let changed = n.time != t;
            n.time = t;
            return changed;
        }
        if let Some(s) = self.states.iter_mut().find(|s| s.id == id) {
            let length = s.end - s.start;
            let start = time.clamp(0.0, (limit - length).max(0.0));
            let changed = s.start != start;
            s.start = start;
            s.end = start + length;
            return changed;
        }
        false
    }

    /// Set one or both ends of a state, keeping at least [`MIN_STATE_LENGTH`].
    pub fn resize_state(
        &mut self,
        id: &str,
        start: Option<f32>,
        end: Option<f32>,
        limit: f32,
    ) -> bool {
        let Some(s) = self.states.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        let new_start = start
            .unwrap_or(s.start)
            .clamp(0.0, limit.max(MIN_STATE_LENGTH) - MIN_STATE_LENGTH);
        let new_end = end.unwrap_or(s.end).clamp(
            new_start + MIN_STATE_LENGTH,
            limit.max(new_start + MIN_STATE_LENGTH),
        );
        let new_start = new_start.min(new_end - MIN_STATE_LENGTH);
        let changed = (s.start, s.end) != (new_start, new_end);
        s.start = new_start;
        s.end = new_end;
        changed
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = (self.notifies.len(), self.states.len());
        self.notifies.retain(|n| n.id != id);
        self.states.retain(|s| s.id != id);
        before != (self.notifies.len(), self.states.len())
    }

    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        if let Some(n) = self.notifies.iter_mut().find(|n| n.id == id) {
            let changed = n.name != name;
            n.name = name.to_string();
            return changed;
        }
        if let Some(s) = self.states.iter_mut().find(|s| s.id == id) {
            let changed = s.name != name;
            s.name = name.to_string();
            return changed;
        }
        false
    }

    pub fn set_disabled(&mut self, id: &str, disabled: bool) -> bool {
        match self.states.iter_mut().find(|s| s.id == id) {
            Some(s) => {
                let changed = s.disabled != disabled;
                s.disabled = disabled;
                changed
            }
            None => false,
        }
    }

    pub fn set_tick_interval(&mut self, id: &str, interval: Option<f32>) -> Result<bool, String> {
        if interval.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return Err(t!("SkeletalEditor.NotifyEdit.TickIntervalMustBePositive").to_string());
        }
        let s = self
            .states
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchNotifyState").to_string())?;
        let changed = s.tick_interval != interval;
        s.tick_interval = interval;
        Ok(changed)
    }

    pub fn set_target(&mut self, id: &str, target: NotifyTarget) -> Result<bool, String> {
        if let NotifyTarget::ClassVariable(v) = &target {
            if !identifier_ok(v) {
                return Err(
                    t!("SkeletalEditor.NotifyEdit.TheTargetMustNameAClass").to_string(),
                );
            }
        }
        if let Some(n) = self.notifies.iter_mut().find(|n| n.id == id) {
            let changed = n.target != target;
            n.target = target;
            return Ok(changed);
        }
        if let Some(s) = self.states.iter_mut().find(|s| s.id == id) {
            let changed = s.target != target;
            s.target = target;
            return Ok(changed);
        }
        Err(t!("SkeletalEditor.NotifyEdit.NoSuchNotify").to_string())
    }

    fn fields_mut(&mut self, id: &str) -> Option<&mut Vec<NotifyField>> {
        if let Some(n) = self.notifies.iter_mut().find(|n| n.id == id) {
            return Some(&mut n.fields);
        }
        self.states
            .iter_mut()
            .find(|s| s.id == id)
            .map(|s| &mut s.fields)
    }

    pub fn fields(&self, id: &str) -> Option<&[NotifyField]> {
        if let Some(n) = self.notifies.iter().find(|n| n.id == id) {
            return Some(&n.fields);
        }
        self.states
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.fields.as_slice())
    }

    pub fn schema_of(&self, id: &str) -> Option<&NotifyPayloadSchema> {
        let schema = self
            .notifies
            .iter()
            .find(|n| n.id == id)
            .map(|n| &n.schema)
            .or_else(|| self.states.iter().find(|s| s.id == id).map(|s| &s.schema))?;
        schema
            .as_ref()
            .and_then(|sid| self.schemas.iter().find(|s| &s.id == sid))
    }

    /// Set (or add) a payload field. With a schema, the name must be declared
    /// and the value is coerced to its type.
    pub fn set_field(&mut self, id: &str, name: &str, value: NotifyValue) -> Result<bool, String> {
        if !identifier_ok(name) {
            return Err(
                t!("SkeletalEditor.NotifyEdit.AFieldNameIsLettersDigits").to_string(),
            );
        }
        if matches!(value, NotifyValue::Float(v) if !v.is_finite()) {
            return Err(t!("SkeletalEditor.NotifyEdit.NumbersMustBeFinite").to_string());
        }
        let value = match self.schema_of(id) {
            Some(schema) => {
                let def = schema
                    .fields
                    .iter()
                    .find(|d| d.name == name)
                    .ok_or_else(|| {
                        t!(
                            "SkeletalEditor.NotifyEdit.NameIsNotDeclaredBySchema",
                            name = name,
                            name2 = schema.name
                        )
                        .to_string()
                    })?;
                coerce(&value, def.ty).ok_or_else(|| {
                    t!(
                        "SkeletalEditor.NotifyEdit.NameMustBeTy",
                        name = name,
                        ty = format!("{:?}", def.ty)
                    )
                    .to_string()
                })?
            }
            None => value,
        };
        let fields = self
            .fields_mut(id)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchNotify").to_string())?;
        match fields.iter_mut().find(|f| f.name == name) {
            Some(f) => {
                let changed = f.value != value;
                f.value = value;
                Ok(changed)
            }
            None => {
                fields.push(NotifyField {
                    name: name.to_string(),
                    value,
                });
                Ok(true)
            }
        }
    }

    pub fn remove_field(&mut self, id: &str, name: &str) -> bool {
        match self.fields_mut(id) {
            Some(fields) => {
                let before = fields.len();
                fields.retain(|f| f.name != name);
                before != fields.len()
            }
            None => false,
        }
    }

    /// Bind a payload schema (or none). Declared fields missing from the
    /// payload are filled from the schema defaults, in schema order.
    pub fn set_schema(&mut self, id: &str, schema: Option<&str>) -> Result<bool, String> {
        let def = match schema {
            Some(sid) => Some(
                self.schemas
                    .iter()
                    .find(|s| s.id == sid)
                    .cloned()
                    .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchPayloadSchema").to_string())?,
            ),
            None => None,
        };
        let target: (&mut Option<String>, &mut Vec<NotifyField>) =
            if let Some(n) = self.notifies.iter_mut().find(|n| n.id == id) {
                (&mut n.schema, &mut n.fields)
            } else if let Some(s) = self.states.iter_mut().find(|s| s.id == id) {
                (&mut s.schema, &mut s.fields)
            } else {
                return Err(t!("SkeletalEditor.NotifyEdit.NoSuchNotify").to_string());
            };
        let new = schema.map(str::to_string);
        let mut changed = *target.0 != new;
        *target.0 = new;
        if let Some(def) = def {
            for field in &def.fields {
                if !target.1.iter().any(|f| f.name == field.name) {
                    if let Some(value) = field.default.clone() {
                        target.1.push(NotifyField {
                            name: field.name.clone(),
                            value,
                        });
                        changed = true;
                    }
                }
            }
        }
        Ok(changed)
    }

    // ---- payload schemas ----------------------------------------------

    pub fn add_schema(&mut self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(t!("SkeletalEditor.NotifyEdit.ASchemaNeedsAName").to_string());
        }
        if self.schemas.iter().any(|s| s.name == name) {
            return Err(t!("SkeletalEditor.NotifyEdit.ASchemaWithThatNameExists").to_string());
        }
        let schema = NotifyPayloadSchema::new(name);
        let id = schema.id.clone();
        self.schemas.push(schema);
        Ok(id)
    }

    pub fn add_schema_field(
        &mut self,
        schema_id: &str,
        name: &str,
        ty: NotifyFieldType,
        required: bool,
    ) -> Result<bool, String> {
        let schema = self
            .schemas
            .iter_mut()
            .find(|s| s.id == schema_id)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchPayloadSchema").to_string())?;
        let mut candidate = schema.clone();
        candidate.fields.push(NotifyFieldDef {
            name: name.to_string(),
            ty,
            default: None,
            required,
        });
        candidate.validate()?;
        *schema = candidate;
        Ok(true)
    }

    pub fn set_schema_default(
        &mut self,
        schema_id: &str,
        field: &str,
        default: Option<NotifyValue>,
    ) -> Result<bool, String> {
        let schema = self
            .schemas
            .iter_mut()
            .find(|s| s.id == schema_id)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchPayloadSchema").to_string())?;
        let mut candidate = schema.clone();
        let def = candidate
            .fields
            .iter_mut()
            .find(|f| f.name == field)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchField").to_string())?;
        def.default = default;
        candidate.validate()?;
        let changed = *schema != candidate;
        *schema = candidate;
        Ok(changed)
    }

    pub fn remove_schema_field(&mut self, schema_id: &str, field: &str) -> Result<bool, String> {
        let schema = self
            .schemas
            .iter_mut()
            .find(|s| s.id == schema_id)
            .ok_or(t!("SkeletalEditor.NotifyEdit.NoSuchPayloadSchema").to_string())?;
        let before = schema.fields.len();
        schema.fields.retain(|f| f.name != field);
        Ok(before != schema.fields.len())
    }

    // ---- validation -----------------------------------------------------

    /// Problems with the records, each located at the notify id and with a repair
    /// when there is a mechanical one.
    pub fn diagnostics(&self, limit: f32) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        for n in self.notifies.iter() {
            if n.time > limit + 1e-4 {
                out.push(
                    Diagnostic::error(
                        "notify.outside",
                        t!(
                            "SkeletalEditor.NotifyEdit.NotifyNameIsAfterTheEnd",
                            name = n.name,
                            limit = format!("{:.3}", limit)
                        )
                        .to_string(),
                    )
                    .at(&n.id)
                    .repair(t!("SkeletalEditor.NotifyEdit.MoveItInsideTheTimeline").to_string()),
                );
            }
            if let Err(message) = check_payload(self.schemas, &n.schema, &n.fields) {
                out.push(payload_diagnostic(&n.id, message));
            }
        }
        for s in self.states.iter() {
            if s.end > limit + 1e-4 {
                out.push(
                    Diagnostic::error(
                        "notify.state_outside",
                        t!(
                            "SkeletalEditor.NotifyEdit.StateNameEndsAfterTheEnd",
                            name = s.name,
                            limit = format!("{:.3}", limit)
                        )
                        .to_string(),
                    )
                    .at(&s.id)
                    .repair(t!("SkeletalEditor.NotifyEdit.TrimTheState").to_string()),
                );
            }
            if let Err(message) = check_payload(self.schemas, &s.schema, &s.fields) {
                out.push(payload_diagnostic(&s.id, message));
            }
        }
        out
    }
}

fn payload_diagnostic(id: &str, message: String) -> Diagnostic {
    let repair = if message.contains("not declared") {
        t!("SkeletalEditor.NotifyEdit.RemoveTheUndeclaredFields").to_string()
    } else if message.contains("Required field") {
        t!("SkeletalEditor.NotifyEdit.SetTheRequiredField").to_string()
    } else {
        t!("SkeletalEditor.NotifyEdit.ChangeTheValueToTheDeclared").to_string()
    };
    Diagnostic::error("notify.payload", message)
        .at(id)
        .repair(repair)
}

fn coerce(value: &NotifyValue, ty: NotifyFieldType) -> Option<NotifyValue> {
    Some(match (value, ty) {
        (NotifyValue::Bool(_), NotifyFieldType::Bool)
        | (NotifyValue::Int(_), NotifyFieldType::Int)
        | (NotifyValue::Float(_), NotifyFieldType::Float)
        | (NotifyValue::String(_), NotifyFieldType::String) => value.clone(),
        (NotifyValue::Int(i), NotifyFieldType::Float) => NotifyValue::Float(*i as f64),
        _ => return None,
    })
}

// ---- lane layout ---------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    struct Owner {
        notifies: Vec<AnimationNotify>,
        states: Vec<AnimationNotifyState>,
        schemas: Vec<NotifyPayloadSchema>,
    }

    impl Owner {
        fn new() -> Self {
            Self {
                notifies: vec![],
                states: vec![],
                schemas: vec![],
            }
        }
        fn view(&mut self) -> NotifyView<'_> {
            NotifyView {
                notifies: &mut self.notifies,
                states: &mut self.states,
                schemas: &mut self.schemas,
            }
        }
    }

    #[test]
    fn notifies_and_states_are_clamped_moved_resized_and_deleted() {
        let mut o = Owner::new();
        let mut v = o.view();
        let n = v.add_notify("Footstep", 9.0, 2.0);
        assert_eq!(v.notifies[0].time, 2.0, "clamped to the clip");
        assert!(v.move_to(&n, 0.5, 2.0));
        assert!(!v.move_to(&n, 0.5, 2.0));
        let s = v.add_state("Window", 0.5, 1.5, 2.0);
        assert!(v.move_to(&s, 1.8, 2.0));
        assert_eq!(
            (v.states[0].start, v.states[0].end),
            (1.0, 2.0),
            "a slid state keeps its length and stays inside"
        );
        assert!(v.resize_state(&s, Some(1.9), Some(1.0), 2.0));
        assert!(v.states[0].end - v.states[0].start >= MIN_STATE_LENGTH - 1e-6);
        assert!(v.delete(&n) && v.delete(&s) && !v.delete(&s));
    }

    #[test]
    fn payload_fields_follow_the_bound_schema() {
        let mut o = Owner::new();
        let mut v = o.view();
        let n = v.add_notify("Footstep", 0.5, 2.0);
        assert!(v.set_field(&n, "1bad", NotifyValue::Bool(true)).is_err());
        assert!(
            v.set_field(&n, "loud", NotifyValue::Bool(true)).unwrap(),
            "free-form until a schema is bound"
        );
        let schema = v.add_schema("Foot").unwrap();
        assert!(v.add_schema("Foot").is_err());
        v.add_schema_field(&schema, "surface", NotifyFieldType::String, true)
            .unwrap();
        v.add_schema_field(&schema, "volume", NotifyFieldType::Float, false)
            .unwrap();
        assert!(
            v.add_schema_field(&schema, "volume", NotifyFieldType::Float, false)
                .is_err(),
            "duplicate field"
        );
        assert!(
            v.add_schema_field(&schema, "entity", NotifyFieldType::Int, false)
                .is_err(),
            "reserved name"
        );
        v.set_schema_default(&schema, "volume", Some(NotifyValue::Float(0.8)))
            .unwrap();
        assert!(
            v.set_schema_default(&schema, "volume", Some(NotifyValue::Int(1)))
                .is_err(),
            "default must match the type"
        );
        assert!(v.set_schema(&n, Some(&schema)).unwrap());
        assert!(
            v.fields(&n).unwrap().iter().any(|f| f.name == "volume"),
            "defaults filled in"
        );
        // the free-form field is now undeclared and the required one missing
        let codes: Vec<_> = v
            .diagnostics(2.0)
            .iter()
            .map(|d| d.message.clone())
            .collect();
        assert_eq!(codes.len(), 1);
        assert!(
            v.set_field(&n, "loud", NotifyValue::Bool(false)).is_err(),
            "undeclared names are refused"
        );
        assert!(
            v.set_field(&n, "volume", NotifyValue::Int(1)).unwrap(),
            "an int is coerced to the declared float"
        );
        assert_eq!(
            v.fields(&n)
                .unwrap()
                .iter()
                .find(|f| f.name == "volume")
                .unwrap()
                .value,
            NotifyValue::Float(1.0)
        );
        v.set_field(&n, "surface", NotifyValue::String("Stone".into()))
            .unwrap();
        assert_eq!(v.diagnostics(2.0).len(), 1, "only the undeclared field is left to say");
        v.set_schema(&n, None).unwrap();
        assert!(v.diagnostics(2.0).is_empty());
    }

    #[test]
    fn targets_ticks_and_disabled_are_validated() {
        let mut o = Owner::new();
        let mut v = o.view();
        let n = v.add_notify("Hit", 0.1, 1.0);
        let s = v.add_state("Trail", 0.2, 0.6, 1.0);
        assert!(v
            .set_target(&n, NotifyTarget::ClassVariable("not valid".into()))
            .is_err());
        assert!(v
            .set_target(&n, NotifyTarget::ClassVariable("Weapon".into()))
            .unwrap());
        assert!(v.set_tick_interval(&s, Some(0.0)).is_err());
        assert!(v.set_tick_interval(&s, Some(0.05)).unwrap());
        assert!(v.set_disabled(&s, true) && !v.set_disabled(&s, true));
        assert!(
            !v.set_disabled(&n, true),
            "instant notifies have no disabled flag"
        );
        assert!(!v.rename(&n, "  "));
        assert!(v.rename(&n, "Impact"));
    }

    #[test]
    fn diagnostics_flag_markers_past_the_end_with_a_repair() {
        let mut o = Owner::new();
        let mut v = o.view();
        let n = v.add_notify("Late", 3.0, 5.0);
        let s = v.add_state("Long", 1.0, 4.0, 5.0);
        let d = v.diagnostics(2.0);
        assert_eq!(d.len(), 2);
        assert!(d.iter().all(|d| d.repair.is_some()));
        assert!(
            d.iter().any(|d| d.location.as_deref() == Some(n.as_str()))
                && d.iter().any(|d| d.location.as_deref() == Some(s.as_str()))
        );
    }
}
