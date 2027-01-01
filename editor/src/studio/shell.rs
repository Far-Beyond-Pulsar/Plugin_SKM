//! The frame every animation editor shares: command row, docks, status bar,
//! saving, undo, problems, shared editing and playback.

use rust_i18n::t;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use editor_task_queue::{TaskDescription, TaskDuration};
use gpui::*;
use plugin_editor_api::{OpenAsset, Redo, Undo};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::issue::Severity;
use skeletal_assets::report::asset_report;
use ui::button::{Button, ButtonVariants};
use ui::collab::{share_model, ModelShare, SharedModel};
use ui::confirm::{ConfirmHost, Confirmation};
use ui::dock::{DockItem, DockPlacement, Panel, PanelControl, PanelEvent, PanelView};
use ui::input::InputState;
use ui::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use ui::workspace::Workspace;
use ui::{
    h_flex, v_flex, ActiveTheme, ContextModal, Disableable, Icon, IconName, Selectable, Sizable,
};
use ui_common::in_task::InTask as _;
use ui_common::{chrome, tokens};

use super::assets::Assets;
use super::fields::{self, Fields};
use super::model::EditorModel;
use crate::anim_editors::document::SaveOutcome;
use crate::anim_editors::mask_share::{MaskLibraryShare, MasksChanged};
use crate::anim_editors::refs::{self, DepNode, DepState, ProjectRefIndex, RefIndex, RefStatus};
use crate::core::asset_index::{self, ProjectAssetSource, Referrer};
use ui::timeline::Clock;

/// What an editor is called and how its docks are named.
pub struct Kind {
    pub title: &'static str,
    pub icon: IconName,
    pub left: &'static str,
    pub center: &'static str,
    /// The time dock and its height.
    pub bottom: Option<(&'static str, f32)>,
    /// Whether clips of this skeleton can be browsed and dragged in.
    pub assets: bool,
}

/// An animation editor: a model and what its docks show.
pub trait Studio: SharedModel + EventEmitter<PanelEvent> + Focusable + Render {
    type Model: EditorModel;
    const KIND: Kind;

    /// Why there is no document to show: nothing of the editor is built until
    /// there is one, so nothing can be edited or saved.
    fn unloaded(&self) -> Option<&Unloaded> {
        None
    }

    fn model(&self) -> &Self::Model;
    fn model_mut(&mut self) -> &mut Self::Model;
    fn shell(&self) -> &Shell<Self>;
    fn shell_mut(&mut self) -> &mut Shell<Self>;

    fn left(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement;
    fn center(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement;
    fn right(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement;
    fn bottom(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        div().into_any_element()
    }

    /// Length in seconds and frames per second of what plays.
    fn span(&self) -> (f32, f32) {
        (1.0, 30.0)
    }
    /// Where the preview is, in words.
    fn time_text(&self) -> String {
        let (length, fps) = self.span();
        let t = self.shell().clock.t;
        format!("{:03} f  {t:.2} / {length:.2} s", (t * fps).round() as i32)
    }
    /// Move the playhead on by `dt` real seconds. Returns the time played.
    fn run(&mut self, dt: f32) -> f32 {
        let (length, _) = self.span();
        self.shell_mut().clock.advance(dt, length)
    }
    /// A frame passed: `dt` seconds of the asset, zero while paused.
    fn tick(&mut self, _dt: f32, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Whether something moves that is not the clock (an easing, a preview).
    fn moving(&self) -> bool {
        false
    }
    /// The editor's own entries of the Edit menu.
    fn menu(&self, menu: PopupMenu, _me: WeakEntity<Self>) -> PopupMenu {
        menu
    }
    fn hints(&self) -> Vec<(&'static str, &'static str)>;
    /// A key the shell does not handle. Whether it did something.
    fn key(&mut self, _key: &Keystroke, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        false
    }
    fn delete(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Select what a problem's location names (a sample, segment, chain...).
    fn select_location(&mut self, _at: &str, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// The model changed; refresh anything built from it.
    fn after_change(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Others changed the model: any reference may differ.
    fn after_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.after_change(window, cx);
    }
    /// The skeleton this asset is for, which narrows the assets offered.
    fn skeleton(&self) -> Option<String> {
        None
    }
    /// The skeleton whose mask library the editor shows.
    fn mask_skeleton(&self) -> Option<String> {
        None
    }
    fn masks_changed(&mut self) {}
    /// Other animation assets of the project changed: what was built from them
    /// is out of date.
    fn assets_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.masks_changed();
        self.after_remote(window, cx);
    }
}

/// A document that is not in the editor.
pub enum Unloaded {
    /// Being read; what is being done.
    Reading(&'static str),
    Failed(String),
}

/// Problems, referrers and dependencies, recomputed when the document changes.
#[derive(Default)]
pub struct Derived {
    pub problems: Vec<Diagnostic>,
    pub used_by: Vec<Referrer>,
    pub deps: Vec<DepNode>,
    /// The project has been read for this document at least once: until then
    /// an empty `used_by` does not mean nothing uses it.
    pub read: bool,
}

impl Derived {
    fn read(root: &Path, kind: &str, id: &str, bytes: &[u8], model: Vec<Diagnostic>) -> Self {
        let mut problems = model;
        if let Some(source) = ProjectAssetSource::open(root) {
            for d in asset_report(&source, kind, bytes) {
                if !problems
                    .iter()
                    .any(|m| m.code == d.code && m.location == d.location && m.message == d.message)
                {
                    problems.push(d);
                }
            }
        }
        problems.sort_by_key(|d| match d.severity {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Info => 2,
        });
        let index = ProjectRefIndex::new(root);
        Self {
            problems,
            used_by: index.used_by(kind, id),
            deps: refs::dependency_tree(&index, kind, id, 5),
            read: true,
        }
    }
}

/// How long files have to stay quiet before the editor reads them again.
const SETTLE: Duration = Duration::from_millis(150);

type Wake = Rc<dyn Fn(&mut App)>;

/// State every editor carries.
pub struct Shell<E> {
    pub root: PathBuf,
    pub focus: FocusHandle,
    pub clock: Clock,
    pub fields: Fields<E>,
    pub derived: Derived,
    pub status: Option<String>,
    /// Questions that need an answer before something is destroyed.
    pub confirm: ConfirmHost,
    /// Another tab or tool changed the file since this document read it.
    pub external_change: bool,
    pub share: Option<ModelShare>,
    /// The editor this is the shell of.
    me: WeakEntity<E>,
    pub assets: Assets,
    /// The structure dock's search box.
    pub search: Option<Entity<InputState>>,
    masks: Option<(Entity<MaskLibraryShare>, Subscription)>,
    /// What each shown reference points at, until the document changes.
    statuses: RefCell<HashMap<String, RefStatus>>,
    /// The time the previews were last posed at.
    posed_at: f32,
    derived_at: Option<u64>,
    /// The problems and referrers being worked out; replaced, and so dropped,
    /// by a newer change.
    deriving: Option<Task<()>>,
    workspace: Option<Entity<Workspace>>,
    live: Vec<Wake>,
    /// The transport's time, which changes every frame while playing.
    pub time: Option<AnyView>,
    subs: Vec<Subscription>,
}

impl<E: Studio> Shell<E> {
    /// Look for problems again: what they are judged by has arrived.
    pub fn recheck(&mut self) {
        self.derived_at = None;
    }

    pub fn new(path: &Path, cx: &mut Context<E>) -> Self {
        Self {
            me: cx.weak_entity(),
            root: crate::core::library::editor_project_root(path),
            focus: cx.focus_handle(),
            clock: Clock::default(),
            fields: Fields::default(),
            derived: Derived::default(),
            confirm: ConfirmHost::new(cx),
            status: None,
            external_change: false,
            share: None,
            assets: Assets::default(),
            search: None,
            masks: None,
            statuses: RefCell::default(),
            posed_at: -1.0,
            derived_at: None,
            deriving: None,
            workspace: None,
            live: Vec::new(),
            time: None,
            subs: Vec::new(),
        }
    }

    /// A surface that redraws every frame while something plays.
    pub fn live<V: 'static>(&mut self, view: &Entity<V>) {
        let view = view.downgrade();
        self.live.push(Rc::new(move |cx| {
            let _ = view.update(cx, |_, cx| cx.notify());
        }));
    }

    /// What a reference of this asset points at.
    pub fn status_of(
        &self,
        kind: &'static str,
        id: Option<&str>,
        skeleton: Option<&str>,
    ) -> RefStatus {
        let key = format!("{kind}/{}/{}", id.unwrap_or(""), skeleton.unwrap_or(""));
        let mut known = self.statuses.borrow_mut();
        known
            .entry(key)
            .or_insert_with(|| {
                refs::ref_status(&ProjectRefIndex::new(&self.root), kind, id, skeleton)
            })
            .clone()
    }

    pub fn query(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|s| s.read(cx).value().to_lowercase())
            .unwrap_or_default()
    }
}

// ---- docks -----------------------------------------------------------------

type Body<E> = fn(&mut E, &mut Window, &mut Context<E>) -> AnyElement;

/// One dock of an editor. It rebuilds when the editor notifies.
pub struct DockView<E: Studio> {
    editor: WeakEntity<E>,
    title: &'static str,
    body: Body<E>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl<E: Studio> DockView<E> {
    fn panel(
        editor: &Entity<E>,
        title: &'static str,
        body: Body<E>,
        cx: &mut App,
    ) -> Arc<dyn PanelView> {
        Arc::new(cx.new(|cx| Self {
            editor: editor.downgrade(),
            title,
            body,
            focus: cx.focus_handle(),
            _observe: cx.observe(editor, |_, _, cx| cx.notify()),
        }))
    }
}

impl<E: Studio> EventEmitter<PanelEvent> for DockView<E> {}
impl<E: Studio> Focusable for DockView<E> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl<E: Studio> Panel for DockView<E> {
    fn panel_name(&self) -> &'static str {
        "animation-studio-dock"
    }
    fn title(&self, _window: &Window, _cx: &App) -> AnyElement {
        t!(self.title).to_string().into_any_element()
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(t!(self.title).to_string().into())
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
    fn zoomable(&self, _cx: &App) -> Option<PanelControl> {
        None
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl<E: Studio> Render for DockView<E> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body;
        let content = self
            .editor
            .update(cx, |editor, cx| body(editor, window, cx))
            .ok();
        v_flex()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .children(content)
    }
}

/// Read the project's assets if nothing has this run, then look again at every
/// reference: until then they all seem missing.
fn index_project<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    let root = this.shell().root.clone();
    let indexed = asset_index::is_indexed(&root);
    cx.spawn_in(window, async move |this, cx| {
        // Later editors read the files again: they may have changed while no
        // editor was watching.
        let scan = async move {
            if indexed {
                asset_index::refresh_descriptions(&root)
            } else {
                asset_index::ensure_indexed(&root);
                true
            }
        };
        if !cx.background_executor().spawn(scan).await {
            return;
        }
        let _ = this.update_in(cx, |this, window, cx| {
            look_again(this, window, cx);
        });
    })
    .detach();
}

fn look_again<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    let shell = this.shell_mut();
    shell.recheck();
    shell.assets.forget();
    this.assets_changed(window, cx);
    cx.notify();
}

/// Keep the editor current with files other tabs, tools or people change.
fn watch_files<E: Studio>(this: &E, window: &mut Window, cx: &mut Context<E>) {
    let (root, own) = (this.shell().root.clone(), this.model().path().to_path_buf());
    let mut events = engine_fs::subscribe();
    cx.spawn_in(window, async move |this, cx| {
        loop {
            // A burst (a save, an import, a checkout) is one change.
            let mut touched = match events.recv().await {
                Ok(event) => vec![event.path],
                Err(error) if error.to_string().contains("closed") => break,
                Err(_) => Vec::new(),
            };
            cx.background_executor().timer(SETTLE).await;
            while let Ok(event) = events.try_recv() {
                touched.push(event.path);
            }
            touched.sort();
            touched.dedup();
            touched.retain(|path| path.starts_with(&root) && asset_index::kind_of(path).is_some());
            if touched.is_empty() {
                if this.upgrade().is_none() {
                    break;
                }
                continue;
            }
            let (root, own) = (root.clone(), own.clone());
            let record = async move {
                let (mine, others): (Vec<PathBuf>, Vec<PathBuf>) = touched
                    .into_iter()
                    .partition(|path| crate::core::library::same_file(path, &own));
                others
                    .iter()
                    .for_each(|path| asset_index::record_asset(&root, path));
                (!mine.is_empty(), !others.is_empty())
            };
            let (mine, changed) = cx.background_executor().spawn(record).await;
            let alive = this.update_in(cx, |this, window, cx| {
                if mine && this.model().changed_on_disk() {
                    this.shell_mut().external_change = true;
                    cx.notify();
                }
                if changed {
                    look_again(this, window, cx);
                }
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
}

fn mount<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    index_project(this, window, cx);
    watch_files(this, window, cx);
    let me = cx.entity();
    let share = share_model(<E::Model as EditorModel>::shared_fields(), window, cx);
    let mut subs = Vec::new();
    let mut searches = Vec::new();
    let hints: [fn() -> String; 2] = [
        || t!("SkeletalEditor.Shell.Search").to_string(),
        || t!("SkeletalEditor.Shell.SearchClips").to_string(),
    ];
    for hint in hints {
        let input = cx.new(|cx| {
            // The input lives as long as the editor: its placeholder follows
            // the language (the appearance settings update the theme with it).
            cx.observe_global_in::<ui::Theme>(window, move |input: &mut InputState, window, cx| {
                input.set_placeholder(hint(), window, cx)
            })
            .detach();
            InputState::new(window, cx).placeholder(hint())
        });
        subs.push(
            cx.subscribe(&input, |_, _, event: &ui::input::InputEvent, cx| {
                if matches!(event, ui::input::InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        searches.push(input);
    }
    let kind = E::KIND;
    let workspace =
        cx.new(|cx| Workspace::new_with_channel(kind.title, ui::dock::DockChannel(1), window, cx));
    workspace.update(cx, |workspace, cx| {
        let area = workspace.dock_area().clone();
        let weak = area.downgrade();
        let left = DockView::panel(&me, kind.left, E::left, cx);
        let center = DockView::panel(&me, kind.center, E::center, cx);
        let mut right = vec![DockView::panel(
            &me,
            "SkeletalEditor.Shell.Properties",
            E::right,
            cx,
        )];
        if kind.assets {
            right.push(DockView::panel(
                &me,
                "SkeletalEditor.Shell.Assets",
                super::assets::panel::<E>,
                cx,
            ));
        }
        let bottom = kind
            .bottom
            .map(|(title, height)| (DockView::panel(&me, title, E::bottom, cx), height));
        // Built outside the area's own update: a dock item reads the area.
        let mut item = |panels| DockItem::tabs(panels, Some(0), &weak, window, cx);
        let (center, left, right) = (item(vec![center]), item(vec![left]), item(right));
        let bottom = bottom.map(|(panel, height)| (item(vec![panel]), height));
        area.update(cx, |area, cx| {
            area.set_center(center, window, cx);
            area.set_left_dock(left, Some(px(262.0)), true, window, cx);
            area.set_right_dock(right, Some(px(312.0)), true, window, cx);
            if let Some((bottom, height)) = bottom {
                area.set_bottom_dock(bottom, Some(px(height)), true, window, cx);
            }
        });
    });
    let time = super::clock::LiveView::new(
        &me,
        |e: &mut E, _| div().child(e.time_text()).into_any_element(),
        cx,
    );
    let shell = this.shell_mut();
    shell.live(&time);
    shell.time = Some(time.into());
    shell.share = Some(share);
    shell.assets.search = searches.pop();
    shell.search = searches.pop();
    shell.workspace = Some(workspace);
    shell.subs = subs;
    ui_common::frame_pump::spawn_frame_pump(&me, window, |this, window, cx| {
        let clock = &mut this.shell_mut().clock;
        let was = clock.playing;
        let dt = clock.delta(Instant::now());
        let step = this.run(dt);
        let clock = &this.shell().clock;
        let stopped = was && !clock.playing;
        let t = clock.t;
        let shell = this.shell_mut();
        let sought = shell.posed_at != t;
        shell.posed_at = t;
        if was || sought || this.moving() {
            this.tick(step, window, cx);
            let live = this.shell().live.clone();
            cx.defer(move |cx| live.iter().for_each(|wake| wake(cx)));
        }
        if stopped {
            cx.notify();
        }
    });
}

// ---- edits -----------------------------------------------------------------

/// Run an edit, then refresh what is built from the model. Every edit of an
/// editor goes through here.
pub fn edit<E: Studio>(
    this: &mut E,
    window: &mut Window,
    cx: &mut Context<E>,
    edit: impl FnOnce(&mut E::Model) -> Result<(), String>,
) -> bool {
    let result = edit(this.model_mut());
    let ok = result.is_ok();
    this.shell_mut().status = result.err();
    this.after_change(window, cx);
    cx.notify();
    ok
}

fn saved<E: Studio>(this: &mut E) {
    let path = this.model().path().to_path_buf();
    let shell = this.shell_mut();
    shell.status = None;
    shell.external_change = false;
    shell.derived_at = None;
    asset_index::record_asset(&shell.root, &path);
}

pub fn save<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    fields::commit(this, window, cx);
    match this.model_mut().save() {
        Ok(SaveOutcome::Saved) => saved(this),
        Ok(SaveOutcome::Conflict { .. }) => this.shell_mut().external_change = true,
        Err(error) => {
            this.shell_mut().status =
                Some(t!("SkeletalEditor.Shell.CouldNotSaveError", error = error).to_string())
        }
    }
    this.after_change(window, cx);
    cx.notify();
}

/// [`save`] for a caller that waits to hear how it went. A file changed on
/// disk by someone else is not written: the tab asks which to keep.
pub fn save_tab<E: Studio>(this: &E, window: &mut Window, cx: &mut App) -> ui::dock::SaveTab {
    let me = this.shell().me.clone();
    window.spawn(cx, async move |cx| {
        me.update_in(cx, |this, window, cx| {
            save(this, window, cx);
            if !this.model().is_dirty() {
                return Ok(());
            }
            if this.shell().external_change {
                return Err(ui_common::document_io::changed_on_disk());
            }
            let why = this.shell().status.clone();
            Err(why.unwrap_or_else(|| "the asset was not saved".to_owned()))
        })
        .unwrap_or_else(|error| Err(error.to_string()))
    })
}

fn overwrite<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    match this.model_mut().save_overwrite() {
        Ok(()) => saved(this),
        Err(error) => {
            this.shell_mut().status =
                Some(t!("SkeletalEditor.Shell.CouldNotSaveError", error = error).to_string())
        }
    }
    this.after_change(window, cx);
    cx.notify();
}

/// [`reload`], asking first when there are unsaved edits to lose.
fn request_reload<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    if !this.model().is_dirty() {
        reload(this, window, cx);
        return;
    }
    let path = this.model().path();
    let name = path.file_name().unwrap_or(path.as_os_str());
    let name: SharedString = name.to_string_lossy().into_owned().into();
    let confirm = this.shell().confirm.clone();
    confirm.ask(
        Confirmation::discard_unsaved(&[name]),
        window,
        cx,
        reload::<E>,
    );
    cx.notify();
}

fn reload<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    // What is read is not this person's edit: unsaved shared values go back
    // over it.
    if let Some(share) = &this.shell().share {
        share.reloaded();
    }
    match this.model_mut().reload() {
        Ok(()) => {
            let shell = this.shell_mut();
            shell.status = None;
            shell.external_change = false;
            shell.derived_at = None;
        }
        Err(error) => {
            this.shell_mut().status =
                Some(t!("SkeletalEditor.Shell.CouldNotReloadError", error = error).to_string())
        }
    }
    this.after_remote(window, cx);
    cx.notify();
}

pub fn history<E: Studio>(this: &mut E, redo: bool, window: &mut Window, cx: &mut Context<E>) {
    let done = if redo {
        this.model_mut().redo()
    } else {
        this.model_mut().undo()
    };
    if done {
        this.after_remote(window, cx);
        cx.notify();
    }
}

/// Take others' changes into the model and show them.
pub fn apply_shared<E: Studio>(
    this: &mut E,
    model: serde_json::Value,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    match this.model_mut().apply_shared(model) {
        Ok(false) => {}
        Ok(true) => {
            let external = this.model().changed_on_disk();
            let shell = this.shell_mut();
            shell.external_change = external;
            shell.derived_at = None;
            this.after_remote(window, cx);
            cx.notify();
        }
        Err(error) => tracing::warn!("animation editor: couldn't take a shared change: {error}"),
    }
}

fn follow_masks<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    let skeleton = this.mask_skeleton();
    let followed = match (&this.shell().masks, &skeleton) {
        (Some((share, _)), Some(id)) => share.read(cx).is_of(id),
        (None, None) => true,
        _ => false,
    };
    if followed {
        return;
    }
    let root = this.shell().root.clone();
    let masks = skeleton.map(|id| {
        let share = cx.new(|cx| MaskLibraryShare::new(root, id, window, cx));
        let changed = cx.subscribe(&share, |this: &mut E, _, _: &MasksChanged, cx| {
            this.masks_changed();
            cx.notify();
        });
        (share, changed)
    });
    this.shell_mut().masks = masks;
}

// ---- frame -----------------------------------------------------------------

/// A menu entry that runs on the editor.
pub fn entry<E: Studio>(
    me: &WeakEntity<E>,
    label: impl Into<SharedString>,
    run: impl Fn(&mut E, &mut Window, &mut Context<E>) + 'static,
) -> PopupMenuItem {
    let me = me.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = me.update(cx, |this, cx| {
            run(this, window, cx);
            this.model_mut().end_gesture();
            cx.notify();
        });
    })
}

pub fn open_asset(path: PathBuf, window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(OpenAsset { path }), cx);
}

/// The assets that use this one, as rows that open them.
pub fn used_by<E: Studio>(this: &E, ui: &fields::Ui<E>, cx: &mut Context<E>) -> AnyElement {
    // One file can name another in several places.
    let mut seen = std::collections::HashSet::new();
    let users = this
        .shell()
        .derived
        .used_by
        .iter()
        .filter(|u| seen.insert(&u.path));
    let users = users
        .map(|u| (file_name(&u.path), u.path.clone()))
        .collect();
    links(
        t!("SkeletalEditor.Shell.UsedBy").to_string(),
        t!("SkeletalEditor.Shell.NothingUsesThisYet").to_string(),
        users,
        ui,
        cx,
    )
}

/// A section of assets by name; a click opens one.
pub fn links<E: Studio>(
    title: String,
    empty: String,
    files: Vec<(String, PathBuf)>,
    ui: &fields::Ui<E>,
    cx: &mut Context<E>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let mut rows: Vec<AnyElement> = files
        .into_iter()
        .enumerate()
        .map(|(i, (name, path))| {
            h_flex()
                .id(SharedString::from(format!("{title}-{i}")))
                .w_full()
                .h(px(24.0))
                .px_1()
                .gap_1p5()
                .items_center()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary))
                .text_xs()
                .child(
                    Icon::new(IconName::Link)
                        .size(tokens::ICON_BUTTON)
                        .text_color(theme.muted_foreground),
                )
                .child(div().flex_1().min_w_0().truncate().child(name))
                .on_click(move |_, window, cx| open_asset(path.clone(), window, cx))
                .into_any_element()
        })
        .collect();
    if rows.is_empty() {
        rows.push(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(empty)
                .into_any_element(),
        );
    }
    ui.section(title, None, rows, cx)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn file_menu<E: Studio>(this: &E, cx: &mut Context<E>) -> impl IntoElement {
    let me = cx.entity().downgrade();
    let used: Vec<PathBuf> = this
        .shell()
        .derived
        .used_by
        .iter()
        .map(|r| r.path.clone())
        .collect();
    let uses: Vec<PathBuf> = this
        .shell()
        .derived
        .deps
        .iter()
        .filter_map(|d| match &d.state {
            DepState::Resolved { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    Button::new("studio-kind")
        .icon(E::KIND.icon)
        .label(t!(E::KIND.title).to_string())
        .ghost()
        .small()
        .dropdown_caret(true)
        .popup_menu(move |menu, window, cx| {
            let menu = menu
                .item(entry(
                    &me,
                    t!("SkeletalEditor.Shell.Save").to_string(),
                    save,
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.Shell.ReloadFromDisk").to_string(),
                    request_reload,
                ))
                .separator();
            let files = |paths: Vec<PathBuf>, empty: String| {
                move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                    if paths.is_empty() {
                        return menu.label(empty.clone());
                    }
                    for path in &paths {
                        let target = path.clone();
                        menu = menu.menu_handler(file_name(path), move |window, cx| {
                            open_asset(target.clone(), window, cx)
                        });
                    }
                    menu
                }
            };
            menu.submenu(
                t!("SkeletalEditor.Shell.Uses").to_string(),
                window,
                cx,
                files(
                    uses.clone(),
                    t!("SkeletalEditor.Shell.NoOtherAssets").to_string(),
                ),
            )
            .submenu(
                t!("SkeletalEditor.Shell.UsedBy").to_string(),
                window,
                cx,
                files(
                    used.clone(),
                    t!("SkeletalEditor.Shell.NothingYet").to_string(),
                ),
            )
        })
}

fn problems_pill<E: Studio>(this: &E, cx: &mut Context<E>) -> AnyElement {
    let theme = cx.theme().clone();
    let me = cx.entity().downgrade();
    let list: Vec<(String, Option<String>, Option<String>)> = this
        .shell()
        .derived
        .problems
        .iter()
        .map(|d| (d.message.clone(), d.repair.clone(), d.location.clone()))
        .collect();
    let worst = this.shell().derived.problems.first().map(|d| d.severity);
    let (icon, color) = match worst {
        Some(Severity::Error) => (IconName::CircleX, theme.danger),
        Some(Severity::Warning) => (IconName::TriangleAlert, theme.yellow),
        Some(Severity::Info) => (IconName::Info, theme.muted_foreground),
        None => (IconName::Check, theme.muted_foreground),
    };
    let label = match list.len() {
        0 => t!("SkeletalEditor.Shell.NoProblems").to_string(),
        1 => t!("SkeletalEditor.Shell.1Problem").to_string(),
        n => t!("SkeletalEditor.Shell.NProblems", n = n).to_string(),
    };
    Button::new("studio-problems")
        .icon(Icon::new(icon).text_color(color))
        .label(label)
        .outline()
        .small()
        .popup_menu_with_anchor(Corner::TopRight, move |mut menu, _, _| {
            if list.is_empty() {
                return menu.label(t!("SkeletalEditor.Shell.NothingToFixInThisAsset").to_string());
            }
            menu = menu.max_w(px(440.0)).scrollable();
            for (message, repair, location) in &list {
                let at = location.clone();
                menu = menu.item(entry(
                    &me,
                    message.clone(),
                    move |this: &mut E, window, cx| {
                        if let Some(at) = &at {
                            this.select_location(at, window, cx);
                        }
                    },
                ));
                if let Some(repair) = repair {
                    menu = menu
                        .label(t!("SkeletalEditor.Shell.FixRepair", repair = repair).to_string());
                }
            }
            menu
        })
        .into_any_element()
}

fn dock_toggle<E: Studio>(
    this: &E,
    id: &'static str,
    icon: IconName,
    tip: String,
    side: DockPlacement,
    cx: &mut Context<E>,
) -> Button {
    let area = this
        .shell()
        .workspace
        .as_ref()
        .map(|w| w.read(cx).dock_area().clone());
    let open = area
        .as_ref()
        .is_some_and(|a| a.read(cx).is_dock_open(side, cx));
    Button::new(id)
        .icon(icon)
        .ghost()
        .small()
        .selected(open)
        .tooltip(tip)
        .on_click(cx.listener(move |_, _, window, cx| {
            if let Some(area) = &area {
                area.update(cx, |a, cx| a.toggle_dock(side, window, cx));
            }
            cx.notify();
        }))
}

fn commands<E: Studio>(this: &E, cx: &mut Context<E>) -> AnyElement {
    let me = cx.entity().downgrade();
    let model = this.model();
    let (dirty, can_undo, can_redo) = (model.is_dirty(), model.can_undo(), model.can_redo());
    let named = |verb: &str, label: Option<String>| match label.filter(|l| !l.is_empty()) {
        Some(label) => format!("{verb} {}", label.to_lowercase()),
        None => verb.to_string(),
    };
    let undo = named(&t!("SkeletalEditor.Shell.Undo"), model.undo_label());
    let redo = named(&t!("SkeletalEditor.Shell.Redo"), model.redo_label());
    let (undo_item, redo_item) = (undo.clone(), redo.clone());
    let edit_menu = Button::new("studio-edit")
        .label(t!("SkeletalEditor.Shell.Edit").to_string())
        .ghost()
        .small()
        .popup_menu(move |menu, _, cx| {
            let menu = menu
                .item(entry(&me, undo_item.clone(), |e: &mut E, w, cx| {
                    history(e, false, w, cx)
                }))
                .item(entry(&me, redo_item.clone(), |e: &mut E, w, cx| {
                    history(e, true, w, cx)
                }))
                .separator();
            match me.upgrade() {
                Some(this) => this.read(cx).menu(menu, me.clone()),
                None => menu,
            }
        });
    chrome::toolbar(cx)
        .child(file_menu(this, cx))
        .child(edit_menu)
        .child(div().flex_1())
        .child(
            Button::new("studio-undo")
                .icon(IconName::Undo)
                .ghost()
                .small()
                .disabled(!can_undo)
                .tooltip(t!("SkeletalEditor.Shell.UndoCtrlZ", undo = undo).to_string())
                .on_click(cx.listener(|this, _, w, cx| history(this, false, w, cx))),
        )
        .child(
            Button::new("studio-redo")
                .icon(IconName::Redo)
                .ghost()
                .small()
                .disabled(!can_redo)
                .tooltip(t!("SkeletalEditor.Shell.RedoCtrlY", redo = redo).to_string())
                .on_click(cx.listener(|this, _, w, cx| history(this, true, w, cx))),
        )
        .child(super::clock::rule(cx))
        .child(dock_toggle(
            this,
            "studio-left",
            IconName::PanelLeft,
            t!("SkeletalEditor.Shell.LeftPanel").to_string(),
            DockPlacement::Left,
            cx,
        ))
        .child(dock_toggle(
            this,
            "studio-right",
            IconName::PanelRight,
            t!("SkeletalEditor.Shell.RightPanel").to_string(),
            DockPlacement::Right,
            cx,
        ))
        .child(problems_pill(this, cx))
        .child(
            Button::new("studio-save")
                .label(t!("SkeletalEditor.Shell.Save").to_string())
                .small()
                .primary()
                .disabled(!dirty)
                .tooltip(t!("SkeletalEditor.Shell.SaveCtrlS").to_string())
                .on_click(cx.listener(|this, _, w, cx| save(this, w, cx))),
        )
        .into_any_element()
}

fn banner(severity: chrome::Severity, text: String, actions: Vec<Button>, cx: &App) -> AnyElement {
    chrome::message(severity, text, cx)
        .children(actions)
        .into_any_element()
}

fn status_bar<E: Studio>(this: &E, cx: &App) -> AnyElement {
    let theme = cx.theme();
    chrome::status_bar(cx)
        .gap_3()
        .overflow_hidden()
        .text_xs()
        .text_color(theme.muted_foreground)
        .children(this.hints().into_iter().map(|(keys, what)| {
            h_flex()
                .gap_1()
                .flex_shrink_0()
                .child(
                    div()
                        .text_color(theme.foreground.opacity(0.8))
                        .child(t!(keys).to_string()),
                )
                .child(t!(what).to_string())
        }))
        .child(div().flex_1())
        .child(if this.model().is_dirty() {
            t!("SkeletalEditor.Shell.UnsavedChanges").to_string()
        } else {
            t!("SkeletalEditor.Shell.Saved").to_string()
        })
        .into_any_element()
}

fn on_key<E: Studio>(this: &mut E, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<E>) {
    let key = &e.keystroke;
    if key.key == "escape" && fields::cancel(this, window, cx) {
        cx.stop_propagation();
        return;
    }
    if key.modifiers.secondary() && key.key == "s" {
        save(this, window, cx);
        cx.stop_propagation();
        return;
    }
    let typing = window
        .focused_input(cx)
        .is_some_and(|input| input.focus_handle(cx).is_focused(window));
    if typing {
        return;
    }
    let (length, fps) = this.span();
    if !this.key(key, window, cx) {
        let clock = &mut this.shell_mut().clock;
        let jump = if key.modifiers.shift { 10 } else { 1 };
        match key.key.as_str() {
            "space" | " " => clock.toggle(length, fps),
            "home" => clock.seek(0.0, length),
            "left" => clock.step(-jump, length, fps),
            "right" => clock.step(jump, length, fps),
            "delete" => {
                this.delete(window, cx);
                this.model_mut().end_gesture();
            }
            "escape" => this.model_mut().clear_selection(),
            _ => return,
        }
    }
    cx.stop_propagation();
    cx.notify();
}

/// Lay out the whole editor. An editor's `render` is this call.
pub fn frame<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) -> AnyElement {
    if let Some(state) = this.unloaded() {
        let theme = cx.theme();
        let (text, color) = match state {
            Unloaded::Reading(what) => (format!("{}\u{2026}", t!(*what)), theme.muted_foreground),
            Unloaded::Failed(error) => (
                t!(
                    "SkeletalEditor.Shell.CouldNotOpenThisFileError",
                    error = error
                )
                .to_string(),
                theme.danger,
            ),
        };
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_4()
            .bg(theme.background)
            .track_focus(&this.shell().focus)
            .text_sm()
            .text_color(color)
            .child(text)
            .into_any_element();
    }
    if this.shell().workspace.is_none() {
        mount(this, window, cx);
    }
    follow_masks(this, window, cx);
    let generation = this.model().generation();
    // Derived data waits for the end of a drag: it reads the project, in a task.
    if this.shell().derived_at != Some(generation) && !this.model().in_gesture() {
        let model = this.model();
        let root = this.shell().root.clone();
        let (kind, id) = (model.kind(), model.asset_id());
        let (bytes, found) = (model.asset_text(), model.validation());
        // A document just opened is what is on disk.
        let external = this.shell().derived_at.is_some() && model.changed_on_disk();
        let deriving = cx.in_task(
            TaskDescription::new(
                t!("SkeletalEditor.Shell.CheckAnimationAsset").to_string(),
                "animation",
                TaskDuration::Short,
            ),
            move |ctx| {
                ctx.set_phase(t!("SkeletalEditor.Shell.ReadingReferences").to_string());
                Derived::read(&root, kind, &id, &bytes, found)
            },
            |this: &mut E, derived, cx| {
                this.shell_mut().derived = derived;
                cx.notify();
            },
        );
        let shell = this.shell_mut();
        shell.statuses.borrow_mut().clear();
        shell.deriving = Some(deriving);
        shell.derived_at = Some(generation);
        shell.external_change |= external;
    }
    let theme = cx.theme().clone();
    let focus = this.shell().focus.clone();
    let mut banners = Vec::new();
    if this.shell().external_change {
        let keep = cx.listener(|this: &mut E, _: &ClickEvent, w, cx| overwrite(this, w, cx));
        let theirs = cx.listener(|this: &mut E, _: &ClickEvent, w, cx| request_reload(this, w, cx));
        banners.push(banner(
            chrome::Severity::Warning,
            t!("SkeletalEditor.Shell.ThisFileChangedOnDiskKeep").to_string(),
            vec![
                Button::new("keep")
                    .label(t!("SkeletalEditor.Shell.KeepMine").to_string())
                    .xsmall()
                    .on_click(keep),
                Button::new("theirs")
                    .label(t!("SkeletalEditor.Shell.LoadNew").to_string())
                    .xsmall()
                    .on_click(theirs),
            ],
            cx,
        ));
    }
    if let Some(status) = this.shell().status.clone() {
        let close = cx.listener(|this: &mut E, _: &ClickEvent, _, cx| {
            this.shell_mut().status = None;
            cx.notify();
        });
        banners.push(banner(
            chrome::Severity::Error,
            status,
            vec![Button::new("dismiss")
                .icon(IconName::Close)
                .tooltip(t!("SkeletalEditor.Shell.Dismiss").to_string())
                .ghost()
                .xsmall()
                .on_click(close)],
            cx,
        ));
    }
    let confirm = this.shell().confirm.clone();
    let studio = v_flex()
        .id("animation-studio")
        .key_context("AnimEditor")
        .track_focus(&focus)
        .size_full()
        .relative()
        .bg(theme.background)
        .text_color(theme.foreground)
        .on_action(cx.listener(|this, _: &Undo, w, cx| history(this, false, w, cx)))
        .on_action(cx.listener(|this, _: &Redo, w, cx| history(this, true, w, cx)))
        .on_key_down(cx.listener(on_key))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                if this.shell().fields.idle() {
                    this.shell().focus.focus(window, cx);
                }
            }),
        )
        .child(commands(this, cx))
        .children(banners)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .children(this.shell().workspace.clone()),
        )
        .child(status_bar(this, cx))
        .children(this.shell().fields.scrubbing().then(|| fields::track(cx)))
        .children(fields::overlay(this, cx));
    // Over the whole editor, so nothing of it can be used while it asks.
    confirm.wrap(studio).into_any_element()
}

/// Implements the panel, focus and shared editing of an editor whose shell is
/// the field `shell` and whose model is the field `model`.
#[macro_export]
macro_rules! studio_panel {
    ($view:ty, $id:expr) => {
        impl $view {
            /// Register the document's undo history with the host.
            pub fn adopt_undo(&self, service: &plugin_editor_api::UndoService) {
                $crate::studio::model::EditorModel::adopt_undo(
                    $crate::studio::shell::Studio::model(self),
                    service,
                );
            }
        }
        impl ui::collab::SharedModel for $view {
            fn shared_file(&self, _cx: &gpui::App) -> Option<std::path::PathBuf> {
                let model = $crate::studio::shell::Studio::model(self);
                Some($crate::studio::model::EditorModel::path(model).to_path_buf())
            }
            fn shared_snapshot(&self, _cx: &gpui::App) -> Option<serde_json::Value> {
                $crate::studio::model::EditorModel::shared_snapshot(
                    $crate::studio::shell::Studio::model(self),
                )
            }
            fn shared_apply(
                &mut self,
                model: serde_json::Value,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) {
                $crate::studio::shell::apply_shared(self, model, window, cx);
            }
        }
        impl gpui::EventEmitter<ui::dock::PanelEvent> for $view {}
        impl gpui::Focusable for $view {
            fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
                let shell = $crate::studio::shell::Studio::shell(self);
                shell
                    .confirm
                    .focus_handle(cx)
                    .unwrap_or_else(|| shell.focus.clone())
            }
        }
        impl gpui::Render for $view {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                $crate::studio::shell::frame(self, window, cx)
            }
        }
        impl ui::dock::Panel for $view {
            fn panel_name(&self) -> &'static str {
                $id
            }
            fn tab_name(&self, _cx: &gpui::App) -> Option<gpui::SharedString> {
                $crate::studio::model::EditorModel::path($crate::studio::shell::Studio::model(self))
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string().into())
            }
            fn tab_icon(&self, _cx: &gpui::App) -> Option<ui::IconName> {
                Some(<Self as $crate::studio::shell::Studio>::KIND.icon)
            }
            fn tab_unsaved(&self, _cx: &gpui::App) -> bool {
                $crate::studio::model::EditorModel::is_dirty($crate::studio::shell::Studio::model(
                    self,
                ))
            }
            fn can_save_tab(&self, _cx: &gpui::App) -> bool {
                $crate::studio::shell::Studio::unloaded(self).is_none()
            }
            fn save_tab(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::App,
            ) -> ui::dock::SaveTab {
                $crate::studio::shell::save_tab(self, window, cx)
            }
            fn panel_file_path(&self, _cx: &gpui::App) -> Option<std::path::PathBuf> {
                Some(
                    $crate::studio::model::EditorModel::path($crate::studio::shell::Studio::model(
                        self,
                    ))
                    .to_path_buf(),
                )
            }
            fn title(&self, _window: &gpui::Window, cx: &gpui::App) -> gpui::AnyElement {
                gpui::IntoElement::into_any_element(
                    ui::dock::Panel::tab_name(self, cx).unwrap_or_default(),
                )
            }
        }
    };
}
