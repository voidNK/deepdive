//! The application state and the eframe glue.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use deepdive_core::config::{Config, ThemeChoice};
use deepdive_core::edit::{EditError, is_jpeg_name};
use deepdive_core::i18n::{self, Catalog, Lang};
use deepdive_core::model::RootId;
use deepdive_core::store::Store;
use eframe::egui;

use crate::actions::{Actions, Launcher, SystemLauncher, UrlOpener, can_open, full_path};
use crate::cli::Args;
use crate::dirs::Dirs;
use crate::editing::batch::BatchItem;
use crate::editing::{Availability, Editing, Editor, Event, FileWriter, Writer, availability, error_text};
use crate::engine::Engine;
use crate::form::similar;
use crate::gallery::Gallery;
use crate::indexing::{Env, IndexDriver};
use crate::library::Library;
use crate::map::{Fetch, UreqFetch};
use crate::picker::{FolderPicker, RfdPicker};
use crate::secrets::{Keychain, Secrets, pg_account};
use crate::settings::{ConfigSaver, Edited, PickFor, SettingsForm, parse_path};
use crate::startup::{self, StoreState};
use crate::storage_move::{Move, Mover, OldStore, Outcome, Target, apply_target, drop_later, old_store_of};
use crate::ui::details::Intent;
use crate::update::{self, Phase, Updater};
use crate::viewer::{FetchFull, Viewer};
use crate::{fonts, logging, theme};

/// The main views of the "Bibliothek" layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Grid,
    List,
    Map,
    Settings,
}

/// Loading of the system CJK font for results with CJK names (once, off the UI thread).
enum CjkFont {
    Idle,
    Loading(Receiver<Option<Vec<u8>>>),
    Done,
}

/// A password the user asked to keep in the keychain, saved once the index opened with it.
struct PendingSave {
    account: String,
    password: String,
}

pub struct App {
    pub(crate) dirs: Dirs,
    pub(crate) cfg: Config,
    pub(crate) cat: Catalog,
    /// The language of the UI (also of the place names "Find place" asks for).
    pub(crate) lang: Lang,
    pub(crate) secrets: Arc<dyn Secrets>,
    notify: Arc<dyn Fn() + Send + Sync>,
    pub(crate) state: StoreState,
    rx: Option<Receiver<StoreState>>,
    /// Serves searches and changes; exists while the index is open.
    pub(crate) engine: Option<Engine>,
    /// The PostgreSQL password of this session (typed in, or kept when the keychain is unavailable).
    password: Option<String>,
    pending_save: Option<PendingSave>,
    pub(crate) password_input: String,
    pub(crate) save_to_keychain: bool,
    /// Why the keychain cannot be used (read failed before): kept over rejected passwords until an index opened.
    keychain_error: Option<String>,
    /// The store the library's state (selection, held changes) belongs to; `None` after it was forgotten.
    lib_store: Option<OldStore>,
    pub(crate) view: View,
    /// The page shown in the settings view (this session only).
    pub(crate) settings_page: crate::ui::SettingsPage,
    /// Spaces, folders, saved searches, the search form and the live search.
    pub lib: Library,
    /// Indexing jobs, their progress and the schedule.
    pub index: IndexDriver,
    /// Thumbnail textures of the visible tiles.
    pub(crate) gallery: Gallery,
    /// Full-size images of the lightbox.
    pub(crate) viewer: Viewer,
    cjk: CjkFont,
    /// How often the system CJK font load was started (the state machine allows one).
    cjk_loads: u32,
    pub(crate) left_open: bool,
    pub(crate) right_open: bool,
    /// The column being dragged to another width (`true`: the left one); saved when the mouse button is released.
    pub(crate) column_drag: Option<bool>,
    pub(crate) show_info: bool,
    /// Opening files and showing them in the file manager (on threads).
    pub(crate) actions: Actions,
    /// The IPTC edit mode: the editor window and the thread that checks and writes files.
    pub editing: Editing,
    /// "Find place" in the editor: asks the geocoder for the place at the GPS position.
    pub(crate) geocoder: crate::geocode::Geocoder,
    /// Downloads map tiles (tests use a fake).
    tile_fetch: Arc<dyn Fetch>,
    /// Text typed into the filter of the raw fields in the details column.
    pub(crate) raw_filter: String,
    /// The sorted and filtered raw field list of the selected file.
    pub(crate) raw_cache: crate::ui::details::RawCache,
    /// Text buffers and threads of the settings view.
    pub(crate) settings: SettingsForm,
    /// Moving the index to another store.
    pub(crate) mover: Mover,
    saver: ConfigSaver,
    system_locale: Option<String>,
    /// The last message of the storage section (`true` = error).
    pub(crate) storage_note: Option<(String, bool)>,
    /// The bundled CJK subset was added to the fonts (for ja/zh, and for the language list).
    ui_cjk: bool,
    /// Demo mode: a made-up index in memory; nothing is written, no network, no indexing.
    demo: Option<DemoBuild>,
    /// `--screenshot`: takes the scenes of the manual one after the other.
    screenshots: Option<crate::screenshots::Driver>,
    /// Keeps the raw fields of the details unfolded (screenshots).
    pub(crate) raw_open: bool,
    /// Looks for a newer version and installs it after a click.
    pub(crate) updater: Updater,
    /// The new version is in place: the window closes and the program starts again once `shutdown` has run.
    restart_after_exit: bool,
    /// The path of this program, taken at start: after an update replaced the file Linux no longer reports it.
    exe: Option<std::path::PathBuf>,
}

/// The demo index being built in the background.
struct DemoBuild {
    files: usize,
    /// Steps done so far (see `demo::work_units`).
    progress: Arc<AtomicUsize>,
}

/// The language of the demo: `--lang`, else the system's, else English. The screenshots default to English.
pub fn demo_lang(args: &Args) -> Lang {
    args.lang.as_deref().and_then(Lang::from_code).unwrap_or_else(|| {
        if args.screenshot_dir.is_some() {
            Lang::En
        } else {
            i18n::detect(sys_locale::get_locale().as_deref())
        }
    })
}

/// The language of the UI: the configured one, else the system's, else English.
pub fn resolve_lang(cfg: &Config, system_locale: Option<&str>) -> Lang {
    cfg.language
        .as_deref()
        .and_then(Lang::from_code)
        .unwrap_or_else(|| i18n::detect(system_locale))
}

impl App {
    /// Startup: reads the config, sets up language, theme, fonts and logo loading, and starts opening the index.
    /// In demo mode (`--demo`) nothing is read or written: the index is made up in memory.
    pub fn new(cc: &eframe::CreationContext<'_>, args: &Args) -> anyhow::Result<App> {
        let dirs = Dirs::resolve()?;
        if args.demo {
            return Ok(App::new_demo(cc, args, dirs));
        }
        logging::init(&dirs.data_dir);
        let cfg = startup::load_config(&dirs);
        let lang = resolve_lang(&cfg, sys_locale::get_locale().as_deref());
        let ctx = cc.egui_ctx.clone();
        egui_extras::install_image_loaders(&ctx);
        theme::apply(&ctx, cfg.theme);
        if lang.needs_cjk() {
            fonts::install_ui_cjk(&ctx);
        }
        log::info!("deepdive {} starting, language {}", deepdive_core::VERSION, lang.code());
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        let wake_ctx = cc.egui_ctx.clone();
        crate::instance::listen(&crate::instance::port_file(&dirs), move || {
            // the window may be minimised, so `update` may not run: send the commands from here
            wake_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            wake_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            wake_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            wake_ctx.request_repaint();
        });
        let mut app = App::build(dirs, cfg, lang, Arc::new(Keychain), notify, None);
        app.system_locale = sys_locale::get_locale();
        app.ui_cjk = lang.needs_cjk();
        #[cfg(target_os = "macos")]
        std::thread::spawn(update::sync_bundle_version);
        app.start_update_check();
        Ok(app)
    }

    fn new_demo(cc: &eframe::CreationContext<'_>, args: &Args, dirs: Dirs) -> App {
        let lang = demo_lang(args);
        let ctx = cc.egui_ctx.clone();
        egui_extras::install_image_loaders(&ctx);
        let mut app = App::for_demo(dirs, lang, args.demo_files, Arc::new(move || ctx.request_repaint()));
        theme::apply(&cc.egui_ctx, app.cfg.theme);
        if lang.needs_cjk() {
            fonts::install_ui_cjk(&cc.egui_ctx);
        }
        app.ui_cjk = lang.needs_cjk();
        app.screenshots = args
            .screenshot_dir
            .clone()
            .map(|dir| crate::screenshots::Driver::new(dir, args.delay));
        app
    }

    /// A demo app (no window): `files` made-up files in an index in memory, an in-memory keychain, no logging.
    /// `dirs` is only named, never written.
    pub fn for_demo(dirs: Dirs, lang: Lang, files: usize, notify: Arc<dyn Fn() + Send + Sync>) -> App {
        let cfg = Config {
            language: Some(lang.code().to_string()),
            scan_on_start: false,
            map_enabled: false,
            ..Config::default()
        };
        let demo = DemoBuild {
            files,
            progress: Arc::new(AtomicUsize::new(0)),
        };
        App::build(
            dirs,
            cfg,
            lang,
            Arc::new(crate::secrets::Memory::default()),
            notify,
            Some(demo),
        )
    }

    /// An app for UI tests: no window, an in-memory keychain, English unless the config says otherwise.
    pub fn for_test(dirs: Dirs, cfg: Config) -> App {
        let lang = resolve_lang(&cfg, None);
        App::build(
            dirs,
            cfg,
            lang,
            Arc::new(crate::secrets::Memory::default()),
            Arc::new(|| {}),
            None,
        )
    }

    /// An app for UI tests with the given keychain (e.g. [`crate::secrets::Memory::unavailable`]).
    pub fn for_test_with_secrets(dirs: Dirs, cfg: Config, secrets: Arc<dyn Secrets>) -> App {
        let lang = resolve_lang(&cfg, None);
        App::build(dirs, cfg, lang, secrets, Arc::new(|| {}), None)
    }

    /// How many times the system CJK font was asked for (at most once).
    pub fn cjk_loads(&self) -> u32 {
        self.cjk_loads
    }

    /// Demo mode: made-up data, nothing is written, no network. (The update check must not run.)
    pub fn is_demo(&self) -> bool {
        self.demo.is_some()
    }

    /// The lightbox loads full-size images from this store (not in the demo, which has no real files).
    fn attach_viewer(&mut self, store: &Arc<dyn Store>) {
        match self.full_fetch(store) {
            Some(fetch) => self.viewer.attach_fetch(fetch, self.notify.clone()),
            None => self.viewer.detach(),
        }
    }

    /// The loader thread's fetch: file -> path (through the store and its root) -> decoded pixels. Everything it needs
    /// is captured here, it runs off the UI thread.
    fn full_fetch(&self, store: &Arc<dyn Store>) -> Option<FetchFull> {
        if self.is_demo() {
            return None;
        }
        let store = store.clone();
        let tools = deepdive_core::extract::ffprobe::Tools::detect(&self.cfg);
        Some(Arc::new(move |id, max_edge| {
            let detail = store.file_detail(id).map_err(|e| e.to_string())?;
            let roots = store.roots().map_err(|e| e.to_string())?;
            let root = roots
                .into_iter()
                .find(|r| r.id == detail.root_id)
                .ok_or_else(|| format!("folder {} is not indexed any more", detail.root_id))?;
            if !can_open(&root) {
                return Err(format!("folder {} is offline", root.path));
            }
            let ext = detail
                .rel_path
                .rsplit_once('.')
                .map(|(_, e)| e.to_string())
                .unwrap_or_default();
            let src = deepdive_core::thumb::full::FullSource {
                path: full_path(&root, &detail.rel_path),
                ext,
                kind: detail.kind,
                orientation: detail.meta.orientation,
            };
            match deepdive_core::thumb::full::load_full(&src, &tools, max_edge)? {
                deepdive_core::thumb::full::FullOutcome::Image(img) => Ok(Some(
                    egui::ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.rgba),
                )),
                deepdive_core::thumb::full::FullOutcome::NoSource => Ok(None),
            }
        }))
    }

    /// How far the demo index is built (percent), while it is being built.
    pub fn demo_percent(&self) -> Option<usize> {
        let demo = self.demo.as_ref()?;
        let total = crate::demo::work_units(demo.files).max(1);
        Some((demo.progress.load(Ordering::Relaxed) * 100 / total).min(100))
    }

    fn build(
        dirs: Dirs,
        cfg: Config,
        lang: Lang,
        secrets: Arc<dyn Secrets>,
        notify: Arc<dyn Fn() + Send + Sync>,
        demo: Option<DemoBuild>,
    ) -> App {
        let picker: Arc<dyn FolderPicker> = Arc::new(RfdPicker);
        let mut lib = Library::new(picker.clone(), notify.clone());
        lib.demo = demo.is_some();
        let settings = SettingsForm::new(&cfg, &dirs.data_dir, picker.clone(), notify.clone());
        let mover = Mover::new(dirs.data_dir.clone(), secrets.clone(), notify.clone());
        let saver = ConfigSaver::new(dirs.config_file.clone());
        let actions = Actions::new(Arc::new(SystemLauncher), notify.clone());
        let editing = Editing::new(Arc::new(FileWriter), notify.clone());
        let notify_for_updater = notify.clone();
        let notify_for_geocoder = notify.clone();
        let mut app = App {
            dirs,
            cfg,
            cat: Catalog::load(lang),
            lang,
            secrets,
            notify,
            state: StoreState::Opening,
            rx: None,
            engine: None,
            password: None,
            pending_save: None,
            password_input: String::new(),
            save_to_keychain: true,
            keychain_error: None,
            lib_store: None,
            view: View::Grid,
            settings_page: Default::default(),
            lib,
            index: IndexDriver::default(),
            gallery: Gallery::default(),
            viewer: Viewer::default(),
            cjk: CjkFont::Idle,
            cjk_loads: 0,
            left_open: true,
            right_open: true,
            column_drag: None,
            show_info: false,
            actions,
            editing,
            geocoder: crate::geocode::Geocoder::new(
                Arc::new(crate::update::UreqHttp::with_timeout(crate::geocode::TIMEOUT)),
                notify_for_geocoder,
            ),
            tile_fetch: Arc::new(UreqFetch::new()),
            raw_filter: String::new(),
            raw_cache: Default::default(),
            settings,
            mover,
            saver,
            system_locale: None,
            storage_note: None,
            ui_cjk: false,
            demo,
            screenshots: None,
            raw_open: false,
            updater: Updater::system(notify_for_updater),
            restart_after_exit: false,
            exe: std::env::current_exe().ok(),
        };
        app.start_open();
        app
    }

    /// The full-size images of the lightbox.
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    /// The open index, once there is one.
    pub fn store(&self) -> Option<&Arc<dyn Store>> {
        match &self.state {
            StoreState::Ready(store) => Some(store),
            _ => None,
        }
    }

    /// (Re)starts opening the index in the background. What the next index will be is only known from the config
    /// (another password, another backend), so everything that names ids of the current one is forgotten first.
    pub(crate) fn start_open(&mut self) {
        self.lib.store_changed();
        self.editing.forget();
        self.geocoder.forget();
        self.lib_store = None;
        self.open_again();
    }

    /// "Erneut versuchen" and a typed password: opens again. For the very same index (same file, same connection
    /// data) selection and held changes stay; the ids still mean the same. For another one (the settings were
    /// changed meanwhile) they are dropped.
    pub(crate) fn reopen(&mut self) {
        if self.lib_store.as_ref() == Some(&old_store_of(&self.cfg, &self.dirs.data_dir)) {
            self.open_again();
        } else {
            self.start_open();
        }
    }

    /// Opens the index from the config again, keeping the library's state (only for an index with the same ids).
    fn open_again(&mut self) {
        self.state = StoreState::Opening;
        self.engine = None;
        self.gallery.detach();
        self.viewer.detach();
        self.index.closed();
        let notify = self.notify.clone();
        if let Some(demo) = &self.demo {
            self.rx = Some(start_demo(demo, self.cat, notify));
            return;
        }
        self.rx = Some(startup::open_in_background(
            self.cfg.clone(),
            self.dirs.clone(),
            self.secrets.clone(),
            self.password.clone(),
            move || notify(),
        ));
    }

    /// The user typed a password: remember it for this session and open again.
    pub(crate) fn submit_password(&mut self) {
        let password = std::mem::take(&mut self.password_input);
        let keychain_ok = matches!(
            &self.state,
            StoreState::NeedsPassword {
                keychain_error: None,
                ..
            }
        );
        self.pending_save = match (&self.cfg.postgres, self.save_to_keychain && keychain_ok) {
            (Some(pg), true) => Some(PendingSave {
                account: pg_account(pg),
                password: password.clone(),
            }),
            _ => None,
        };
        self.password = Some(password);
        self.reopen();
    }

    /// Switches to the local SQLite file and saves the config (on a thread), then opens again.
    pub(crate) fn use_local_sqlite(&mut self) {
        self.cfg.backend = deepdive_core::config::Backend::Sqlite;
        self.save_config();
        self.pending_save = None;
        self.start_open();
    }

    /// Saves the config on a thread (a slow disk must not stall the UI); the newest state wins.
    pub(crate) fn save_config(&self) {
        if self.demo.is_some() {
            return;
        }
        self.saver.save(&self.cfg);
    }

    /// A setting changed: save it, and the next index run uses it.
    pub(crate) fn settings_changed(&mut self) {
        self.save_config();
        self.index.set_config(&self.cfg);
    }

    /// The language of the UI (`None` = the system's), at once and without restart.
    pub(crate) fn set_language(&mut self, code: Option<String>, ctx: &egui::Context) {
        self.cfg.language = code;
        let lang = resolve_lang(&self.cfg, self.system_locale.as_deref());
        if lang.needs_cjk() {
            self.ensure_ui_cjk(ctx);
        }
        self.lang = lang;
        self.cat = Catalog::load(lang);
        self.settings_changed();
    }

    /// Adds the bundled CJK subset once (the ja/zh UI and the names 日本語 / 简体中文 in the language list need it).
    pub(crate) fn ensure_ui_cjk(&mut self, ctx: &egui::Context) {
        if !self.ui_cjk {
            fonts::install_ui_cjk(ctx);
            self.ui_cjk = true;
        }
    }

    /// System, light or dark, at once.
    pub(crate) fn set_theme(&mut self, choice: ThemeChoice, ctx: &egui::Context) {
        self.cfg.theme = choice;
        theme::apply(ctx, choice);
        self.settings_changed();
    }

    /// A text field of the settings changed: it is taken over [`crate::settings::SAVE_DELAY`] after the last change
    /// (see [`App::flush_settings`]), not on every keystroke.
    pub(crate) fn settings_text_edited(&mut self, what: Edited, now: Instant) {
        self.settings.debounce.touch(what, now);
    }

    /// Takes over the text field edits that were quiet for long enough. The text stays as typed (the user may still
    /// be in the field).
    pub(crate) fn flush_settings(&mut self, now: Instant) {
        if let Some(edited) = self.settings.debounce.take_due(now) {
            self.apply_edited(edited, false);
        }
    }

    /// A text field lost focus: everything pending is taken over at once and shown normalised.
    pub(crate) fn settings_fields_left(&mut self) {
        if let Some(edited) = self.settings.debounce.take_now() {
            self.apply_edited(edited, true);
        }
    }

    fn apply_edited(&mut self, edited: Edited, tidy: bool) {
        if edited.indexing {
            self.indexing_fields_changed(tidy);
        }
        if edited.tools {
            self.tools_changed();
        }
        if edited.tile_url {
            self.take_tile_url(tidy);
        }
        if edited.connections {
            self.take_connection_fields(tidy);
        }
    }

    /// The text fields of the indexing section were edited: take them over; with `tidy` also show them normalised.
    pub(crate) fn indexing_fields_changed(&mut self, tidy: bool) {
        self.cfg.image_exts = crate::settings::parse_ext_list(&self.settings.image_exts);
        self.cfg.video_exts = crate::settings::parse_ext_list(&self.settings.video_exts);
        self.cfg.exclude_dirs = crate::settings::parse_lines(&self.settings.excludes);
        if tidy {
            self.settings.image_exts = self.cfg.image_exts.join(", ");
            self.settings.video_exts = self.cfg.video_exts.join(", ");
        }
        self.settings_changed();
    }

    /// The tile URL field was left: a valid template is taken over, an invalid one is not (the field turns red).
    #[cfg(test)]
    pub(crate) fn tile_url_edited(&mut self) {
        self.take_tile_url(true);
    }

    fn take_tile_url(&mut self, tidy: bool) {
        if let Some(url) = crate::settings::parse_tile_url(&self.settings.tile_url) {
            if tidy {
                self.settings.tile_url = url.clone();
                // only a settled URL changes the tile source (a new source clears the other URLs' caches)
                self.lib.map.commit_tile_url(url.clone());
            }
            self.cfg.tile_url = url;
            self.settings_changed();
        }
    }

    /// The text fields of the Connections page: the valid ones are taken over and saved (never a secret).
    fn take_connection_fields(&mut self, tidy: bool) {
        if self.settings.connections.apply(&mut self.cfg) {
            self.save_config();
        }
        if tidy {
            self.settings.connections.tidy(&self.cfg);
        }
    }

    /// The Connections page is shown: the keychain is asked (once, on a thread) whether secrets are stored. No
    /// network here; that happens only on "Verbindung prüfen".
    pub(crate) fn connections_shown(&mut self) {
        if self.demo.is_none() {
            self.settings.connections.load_secrets(&self.secrets);
        }
    }

    /// The hidden field of `kind` was left: what was typed goes to the keychain.
    pub(crate) fn store_secret(&mut self, kind: crate::settings::SecretKind) {
        if self.demo.is_none() {
            self.settings.connections.store_secret(kind, self.secrets.as_ref());
        }
    }

    /// "Entfernen": the secret of `kind` leaves the keychain.
    pub(crate) fn remove_secret(&mut self, kind: crate::settings::SecretKind) {
        if self.demo.is_none() {
            self.settings.connections.remove_secret(kind, self.secrets.as_ref());
        }
    }

    pub(crate) fn set_mail_security(&mut self, security: deepdive_core::config::MailSecurity) {
        use deepdive_core::config::MailSecurity;
        // the standard port follows the choice: 587 for STARTTLS, 465 for TLS (any other port was chosen on purpose)
        let typed = crate::settings::parse_port(&self.settings.connections.mail_port);
        let port = match (security, typed) {
            (MailSecurity::Tls, Some(587)) => Some(465),
            (MailSecurity::StartTls, Some(465)) => Some(587),
            _ => None,
        };
        if let Some(port) = port {
            self.cfg.mail.port = port;
            self.settings.connections.mail_port = port.to_string();
        }
        self.cfg.mail.security = security;
        self.save_config();
    }

    pub(crate) fn set_ollama_model(&mut self, model: String) {
        self.cfg.ollama.model = model;
        self.save_config();
    }

    pub(crate) fn set_anthropic_model(&mut self, model: String) {
        self.cfg.anthropic.model = model;
        self.save_config();
    }

    /// "Verbindung prüfen" (mail): what was typed counts, then the login is tried on a thread.
    pub(crate) fn check_mail(&mut self) {
        if self.demo.is_some() {
            return;
        }
        self.settings_fields_left();
        let mail = self.cfg.mail.clone();
        self.settings.connections.start_mail_check(&mail, &self.secrets);
    }

    /// "Verbindung prüfen" (Ollama): only with a valid address.
    pub(crate) fn check_ollama(&mut self) {
        if self.demo.is_some() {
            return;
        }
        self.settings_fields_left();
        if crate::settings::parse_ollama_url(&self.settings.connections.ollama_url).is_some() {
            let url = self.cfg.ollama.url.clone();
            self.settings.connections.start_ollama_check(&url);
        }
    }

    /// "Verbindung prüfen" (Anthropic): the model list of the API, with the stored key.
    pub(crate) fn check_anthropic(&mut self) {
        if self.demo.is_some() {
            return;
        }
        self.settings
            .connections
            .start_anthropic_check(crate::connections::ANTHROPIC_API, &self.secrets);
    }

    /// The ffprobe/ffmpeg paths were edited (or "Erkennen" pressed): take them over and search again.
    pub(crate) fn tools_changed(&mut self) {
        self.cfg.ffprobe_path = parse_path(&self.settings.ffprobe);
        self.cfg.ffmpeg_path = parse_path(&self.settings.ffmpeg);
        self.settings_changed();
        self.settings.detect_tools(&self.cfg);
    }

    /// "Platzhalter-Vorschaubilder neu erzeugen": placeholders are queued again; once the index says how many, a
    /// thumbnail run for all roots starts (see `Library::thumbs_job`).
    pub(crate) fn requeue_thumbs(&mut self) {
        if let Some(engine) = &self.engine
            && !self.lib.hold_writes
            && self.demo.is_none()
        {
            engine.send(crate::engine::Request::RequeueThumbsNone);
        }
    }

    /// The other store as entered, or the message why it is incomplete.
    fn target(&mut self) -> Option<Target> {
        match self.settings.target() {
            Ok(target) => Some(target),
            Err(key) => {
                self.storage_note = Some((self.cat.tr(key).to_string(), true));
                None
            }
        }
    }

    /// "Verbindung testen".
    pub(crate) fn test_connection(&mut self) {
        self.storage_note = None;
        if let Some(target) = self.target() {
            self.mover.test(target);
        }
    }

    /// A move or switch is about to start: from now on changes wait in the library and no index run starts (not
    /// only from the next frame on), and the mover opens the target only once the changes already sent are done.
    /// When the mover refuses, the next `poll_move` lifts the hold again.
    fn hold_for_move(&mut self) {
        self.lib.hold_writes = true;
        self.index.paused = true;
        if let Some(engine) = &self.engine {
            self.mover.wait_for_changes(engine.barrier());
        }
    }

    /// "Index dorthin verschieben": refused while an index run is active (the button is disabled then, too).
    pub(crate) fn start_move(&mut self) {
        self.storage_note = None;
        if self.store().is_none() {
            return;
        }
        if let Some(target) = self.target() {
            let old = old_store_of(&self.cfg, &self.dirs.data_dir);
            let running = self.index.is_running();
            self.hold_for_move();
            if !self.mover.start_move(target, old, self.password.clone(), running) && running {
                self.storage_note = Some((self.cat.tr("storage.busy_indexing").to_string(), true));
            }
        }
    }

    /// The user confirmed the copy (and, for a non-empty target, the overwrite).
    pub(crate) fn confirm_move(&mut self) {
        if let Some(src) = self.store().cloned() {
            let running = self.index.is_running();
            self.mover.confirm(src, running, &self.cat);
        }
    }

    /// "Nur umschalten (ohne Kopieren)".
    pub(crate) fn switch_only(&mut self) {
        self.storage_note = None;
        if let Some(target) = self.target() {
            let running = self.index.is_running();
            self.hold_for_move();
            if !self.mover.switch_only(target, running) && running {
                self.storage_note = Some((self.cat.tr("storage.busy_indexing").to_string(), true));
            }
        }
    }

    /// The old store of the last move, while it can still be deleted: not in demo mode, and never the store that is
    /// in use now (a move back to it would otherwise offer to delete the live index).
    pub(crate) fn old_store_offer(&self) -> Option<OldStore> {
        self.cfg
            .old_store
            .clone()
            .filter(|old| self.demo.is_none() && *old != old_store_of(&self.cfg, &self.dirs.data_dir))
    }

    /// "Löschen" in the question about the old store; the store in use now is what it is checked against.
    pub(crate) fn delete_old_store(&mut self) {
        let live = self.store().cloned();
        self.mover.delete(live);
    }

    /// "Alten Speicher löschen ...": asks the question about deleting the old store again.
    pub(crate) fn ask_delete_old(&mut self) {
        if let (Some(old), Some(live)) = (self.old_store_offer(), self.store().cloned()) {
            self.mover.ask_delete_old(old, live);
        }
    }

    /// Takes over what the move threads reported, and holds back new index runs while a move is going on.
    fn poll_move(&mut self) {
        for outcome in self.mover.poll(&self.cat) {
            match outcome {
                Outcome::Switch { store, target, copied } => self.switch_store(store, target, copied),
                Outcome::OldIsLive(old) => {
                    if self.cfg.old_store.as_ref() == Some(&old) {
                        self.cfg.old_store = None;
                        self.save_config();
                    }
                }
                Outcome::OldDeleted(old) => {
                    if self.cfg.old_store.as_ref() == Some(&old) {
                        self.cfg.old_store = None;
                        self.save_config();
                    }
                }
                Outcome::Message { text, error } => {
                    self.lib.notice(text.clone(), error, Instant::now());
                    self.storage_note = Some((text, error));
                }
            }
        }
        // after a move the old store is remembered, so that it can be deleted later if the question is skipped
        if let Move::Done { old } = self.mover.state()
            && self.cfg.old_store.as_ref() != Some(old)
        {
            self.cfg.old_store = Some(old.clone());
            self.save_config();
        }
        self.index.paused = matches!(
            self.mover.state(),
            Move::Testing | Move::Confirm { .. } | Move::Copying { .. }
        );
        self.lib.hold_writes = self.index.paused;
    }

    /// After a move (or "Nur umschalten"): the config points at the target, and search, indexer and thumbnails use
    /// the new store. The old store is closed off the UI thread and left untouched.
    ///
    /// `copied`: the target holds a copy of the index, so every id still means the same space, folder and file, and
    /// changes held back during the copy are sent to it. Otherwise ("Nur umschalten") the target is another index:
    /// everything that names an id of the old one (held changes, questions, answers, selection) is dropped.
    fn switch_store(&mut self, store: Arc<dyn Store>, target: Target, copied: bool) {
        self.password = match &target {
            Target::Postgres { password, .. } if !password.is_empty() => Some(password.clone()),
            _ => None,
        };
        self.pending_save = None;
        apply_target(&mut self.cfg, &target);
        self.lib_store = Some(old_store_of(&self.cfg, &self.dirs.data_dir));
        // switching to the remembered old store makes it the live one: it is not "old" any more
        if self.cfg.old_store.as_ref() == self.lib_store.as_ref() {
            self.cfg.old_store = None;
        }
        self.settings_changed();
        if !copied {
            self.lib.store_changed();
            self.editing.forget();
            self.geocoder.forget();
        }
        let live = matches!(self.state, StoreState::Ready(_)) && self.engine.is_some();
        if live && self.index.replace_store(store.clone()) {
            if let Some(engine) = &self.engine {
                engine.replace_store(store.clone());
            }
            self.gallery.attach(store.clone(), self.notify.clone());
            self.attach_viewer(&store);
            let old = std::mem::replace(&mut self.state, StoreState::Ready(store));
            if let StoreState::Ready(old) = old {
                self.mover.old_closing(Arc::downgrade(&old));
                drop_later(Some(old));
            }
            self.lib.restart();
        } else if live {
            // An index run is still active (the move checks this first, so only by a narrow race): open the new
            // store from the config, which first lets that run end.
            drop_later(Some(store));
            let old = std::mem::replace(&mut self.state, StoreState::Opening);
            if let StoreState::Ready(old) = old {
                // a later "Löschen" waits for the last handle on the old store, here too
                self.mover.old_closing(Arc::downgrade(&old));
                drop_later(Some(old));
            }
            // the library was already cleared above unless the ids stay the same
            self.open_again();
        } else {
            // No index was open (e.g. the old one failed to open): the target simply becomes the index.
            self.rx = None;
            self.opened(StoreState::Ready(store));
        }
    }

    /// Takes over the paths chosen in file dialogs of the settings view.
    fn poll_settings(&mut self) {
        for (what, path) in self.settings.poll() {
            let text = path.display().to_string();
            match what {
                PickFor::Ffprobe => self.settings.ffprobe = text,
                PickFor::Ffmpeg => self.settings.ffmpeg = text,
                PickFor::SqliteFolder => continue,
            }
            self.tools_changed();
        }
    }

    /// Reads the system CJK font on a thread (once) when a displayed hit, space, folder, keyword or detail text needs
    /// it, and adds it when it is there.
    fn poll_cjk(&mut self, ctx: &egui::Context) {
        match &self.cjk {
            CjkFont::Idle if self.lib.results.has_cjk || self.lib.shows_cjk() => {
                self.cjk_loads += 1;
                let (tx, rx) = std::sync::mpsc::channel();
                let notify = self.notify.clone();
                let spawned = std::thread::Builder::new().name("cjk-font".into()).spawn(move || {
                    let _ = tx.send(fonts::find_system_cjk());
                    notify();
                });
                self.cjk = if spawned.is_ok() {
                    CjkFont::Loading(rx)
                } else {
                    CjkFont::Done
                };
            }
            CjkFont::Loading(rx) => match rx.try_recv() {
                Ok(bytes) => {
                    if let Some(bytes) = bytes {
                        fonts::add_system_cjk(ctx, bytes);
                    }
                    self.cjk = CjkFont::Done;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.cjk = CjkFont::Done,
            },
            _ => {}
        }
    }

    fn poll_store(&mut self) {
        let Some(rx) = &self.rx else { return };
        match rx.try_recv() {
            Ok(state) => {
                self.rx = None;
                if matches!(state, StoreState::Ready(_))
                    && let Some(save) = self.pending_save.take()
                {
                    let secrets = self.secrets.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = secrets.save(&save.account, &save.password) {
                            log::warn!("cannot save the password in the keychain: {e}");
                        }
                    });
                }
                self.opened(state);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                self.state = StoreState::Failed(self.cat.tr("error.startup_ended").into());
            }
        }
    }

    /// The outcome of opening the index: on success the engine, thumbnails and indexer start on it.
    fn opened(&mut self, state: StoreState) {
        let mut state = state;
        match &mut state {
            StoreState::NeedsPassword { keychain_error, .. } => {
                self.password = None;
                // a rejected password does not read the keychain again: what it said before still holds
                match keychain_error {
                    Some(e) => self.keychain_error = Some(e.clone()),
                    None => *keychain_error = self.keychain_error.clone(),
                }
            }
            StoreState::Ready(_) => self.keychain_error = None,
            _ => {}
        }
        if let StoreState::Ready(store) = &state {
            self.lib_store = Some(old_store_of(&self.cfg, &self.dirs.data_dir));
            self.gallery.attach(store.clone(), self.notify.clone());
            self.attach_viewer(store);
            let engine = Engine::start(store.clone(), self.notify.clone());
            if self.demo.is_none() {
                self.index
                    .store_opened(&self.cfg, self.dirs.config_dir.clone(), self.notify.clone());
            }
            self.engine = Some(engine);
            self.lib.restart();
        }
        self.state = state;
    }

    /// Replaces the folder and file dialogs (tests use a fixed answer).
    pub fn set_folder_picker(&mut self, picker: Arc<dyn FolderPicker>) {
        self.lib.set_picker(picker.clone());
        self.settings.set_picker(picker);
    }

    /// Replaces what opens files (tests use a recording launcher).
    pub fn set_launcher(&mut self, launcher: Arc<dyn Launcher>) {
        self.actions.set_launcher(launcher);
    }

    /// Replaces what downloads map tiles (tests use a fake that never reaches the internet).
    pub fn set_tile_fetch(&mut self, fetch: Arc<dyn Fetch>) {
        self.tile_fetch = fetch;
    }

    /// Replaces the updater (tests use a fake transport that never reaches the internet).
    pub fn set_updater(&mut self, updater: Updater) {
        self.updater = updater;
    }

    /// Looks for a newer version in a thread, if the settings allow it and this is no demo (which never goes online).
    /// Says whether the check started; a failing check leaves only a log line.
    pub fn start_update_check(&mut self) -> bool {
        self.updater.start_check(self.cfg.check_updates, self.is_demo())
    }

    /// The path of the program as taken at start (what a restart after an update starts).
    pub fn exe_path(&self) -> Option<&std::path::Path> {
        self.exe.as_deref()
    }

    /// The new version is installed and the program starts again after the window closed.
    pub fn restart_pending(&self) -> bool {
        self.restart_after_exit
    }

    /// Whether the window is to close now for the restart after an update. Waits while an index move is working:
    /// closing would abort the copy and drop the writes held for it.
    fn begin_restart(&mut self) -> bool {
        if matches!(self.updater.phase, Phase::Installed(_)) && !self.restart_after_exit && !self.mover.working() {
            // closing runs `on_exit`, which stops the indexer and writes the config before the new copy starts
            self.restart_after_exit = true;
            return true;
        }
        false
    }

    /// Replaces what opens web addresses (tests use a recording opener).
    pub fn set_url_opener(&mut self, opener: Arc<dyn UrlOpener>) {
        self.actions.set_url_opener(opener);
    }

    /// Opens a file with the system's program; while its folder is not reachable only the hint is shown.
    fn open_file(&mut self, root_id: RootId, rel_path: &str) {
        if self.demo.is_some() {
            self.lib
                .notice(self.cat.tr("demo.data_hint").to_string(), false, Instant::now());
            return;
        }
        match self.lib.root(root_id) {
            Some(root) if can_open(root) => self.actions.open(full_path(root, rel_path)),
            _ => self
                .lib
                .notice(self.cat.tr("action.offline").to_string(), true, Instant::now()),
        }
    }

    /// What the user chose in the details column.
    pub(crate) fn run_intent(&mut self, intent: Intent, ctx: &egui::Context) {
        let Some(detail) = self.lib.detail.clone() else { return };
        if self.demo.is_some() && matches!(intent, Intent::Open | Intent::Reveal) {
            return self.open_file(detail.root_id, &detail.rel_path);
        }
        let root = self.lib.root(detail.root_id).cloned();
        match intent {
            Intent::Open => self.open_file(detail.root_id, &detail.rel_path),
            Intent::Reveal => match root {
                Some(root) if can_open(&root) => self.actions.reveal(full_path(&root, &detail.rel_path)),
                _ => self
                    .lib
                    .notice(self.cat.tr("action.offline").to_string(), true, Instant::now()),
            },
            Intent::CopyPath => {
                let path = root.map_or_else(
                    || detail.rel_path.clone(),
                    |r| full_path(&r, &detail.rel_path).display().to_string(),
                );
                ctx.copy_text(path);
            }
            Intent::Similar(by) => {
                if let Some(query) = similar(&detail, by, self.lib.form.space) {
                    self.lib.load_saved(&query);
                }
            }
            Intent::Edit => self.start_edit(),
        }
    }

    /// Takes the double click on a hit and the errors of finished actions.
    fn poll_actions(&mut self) {
        if let Some(id) = self.lib.open_request.take()
            && let Some(hit) = self.lib.results.hits.iter().find(|h| h.id == id)
        {
            let (root_id, rel_path) = (hit.root_id, hit.rel_path.clone());
            self.open_file(root_id, &rel_path);
        }
        for error in self.actions.poll_errors() {
            let text = self.cat.trf("action.failed", &[("error", &error)]);
            self.lib.notice(text, true, Instant::now());
        }
    }

    /// Replaces what checks and writes files in edit mode (tests use a recording writer).
    pub fn set_edit_writer(&mut self, writer: Arc<dyn Writer>) {
        self.editing.set_writer(writer);
    }

    /// What the "Edit" button of file `id` does; `None` while edit mode is off or the details of `id` are not loaded
    /// (the editor is filled from them).
    pub(crate) fn edit_availability(&self, id: deepdive_core::model::FileId) -> Option<Availability> {
        let detail = self.lib.detail.as_ref().filter(|d| d.id == id)?;
        if !self.cfg.edit_mode {
            return None;
        }
        let reachable = self.lib.root(detail.root_id).is_some_and(can_open);
        let (check, checking) = self.editing.check_of(id);
        Some(availability(
            self.is_demo(),
            &detail.rel_path,
            reachable,
            self.lib.hold_writes,
            self.editing.is_open(),
            detail.extracted,
            check,
            checking,
        ))
    }

    /// "Edit" for the file of the details: checks it on the edit thread; the editor opens when it passes.
    pub(crate) fn start_edit(&mut self) {
        let Some(detail) = &self.lib.detail else { return };
        if self.editing.is_open() || self.edit_availability(detail.id) != Some(Availability::Ready) {
            return;
        }
        let Some(root) = self.lib.root(detail.root_id) else {
            return;
        };
        let path = full_path(root, &detail.rel_path);
        self.editing.request(detail.id, path, (detail.size, detail.mtime));
    }

    /// "Save" in the editor: writes the changed fields, never in demo mode, outside edit mode or while the index is
    /// being moved.
    pub(crate) fn save_edit(&mut self) {
        if self.may_write() {
            self.editing.save();
        }
    }

    /// Files may be written now: edit mode on, not the demo, the index not being moved.
    fn may_write(&self) -> bool {
        self.cfg.edit_mode && !self.is_demo() && !self.lib.hold_writes
    }

    /// The button "Edit N files": `None` while edit mode is off or fewer than two files are selected; else whether
    /// it can be used now (never in the demo, not while the index is moved or an edit window is open).
    pub(crate) fn batch_availability(&self) -> Option<Availability> {
        if !self.cfg.edit_mode || self.lib.selection_len() < 2 {
            return None;
        }
        Some(if self.is_demo() {
            Availability::Disabled("demo.data_hint")
        } else if self.lib.hold_writes {
            Availability::Disabled("edit.moving")
        } else if self.editing.is_open() {
            Availability::Disabled("edit.already_open")
        } else if self.lib.selection_pending() {
            Availability::Disabled("edit.selecting")
        } else {
            Availability::Ready
        })
    }

    /// "Edit N files": opens the window for the selected files. Each one is written where it is, or skipped up
    /// front when it is not a JPEG or its folder is offline.
    pub(crate) fn start_batch(&mut self) {
        if self.batch_availability() != Some(Availability::Ready) {
            return;
        }
        // all selected files, also those of the search not loaded yet (select all)
        let items = self
            .lib
            .selected_refs()
            .into_iter()
            .map(|hit| {
                let root = self.lib.root(hit.root_id).filter(|r| can_open(r));
                let target = if !is_jpeg_name(Path::new(&hit.rel_path)) {
                    Err(EditError::NotJpeg.key())
                } else {
                    root.map(|r| full_path(r, &hit.rel_path)).ok_or("action.offline")
                };
                BatchItem {
                    id: hit.id,
                    name: hit.name,
                    target,
                }
            })
            .collect();
        self.editing.open_batch(items);
    }

    /// The question "Change N files?" was answered "yes": the files are written one after the other.
    pub(crate) fn apply_batch(&mut self) {
        if !self.may_write() {
            return;
        }
        if let Some(batch) = self.editing.batch.as_mut() {
            batch.start();
        }
    }

    /// Replaces how "Find place" reaches the geocoder (tests use a fake that never goes online).
    pub fn set_geocoder_http(&mut self, http: Arc<dyn crate::update::Http>) {
        self.geocoder = crate::geocode::Geocoder::new(http, self.notify.clone());
    }

    /// "Find place" in the editor: asks the geocoder for the place at the file's GPS position. The only network
    /// access of edit mode, and only on this click; never in the demo.
    pub(crate) fn locate_place(&mut self) {
        if self.is_demo() || self.geocoder.busy() {
            return;
        }
        let Some(editor) = self.editing.editor.as_mut() else {
            return;
        };
        let Some((lat, lon)) = editor.gps else { return };
        editor.locating = true;
        editor.place_note = None;
        self.geocoder.locate(editor.id, lat, lon, self.lang);
    }

    /// Hands the geocoder's answer to the editor of its file (dropped when that editor is gone).
    fn poll_geocoder(&mut self) {
        while let Some((id, answer)) = self.geocoder.poll() {
            if let Some(editor) = self.editing.editor.as_mut().filter(|e| e.id == id) {
                editor.located(answer);
            }
        }
    }

    /// While the edit area is shown the editor follows the selection: an editor without changes lets go of its file
    /// once another file is selected, and the newly selected file opens in it when it can be edited. An editor with
    /// changes (or writing, or asking for its place) keeps its file. After a save the file opens again once the
    /// index holds its new state.
    fn follow_selection(&mut self) {
        // the area is only drawn below the grid and the list: elsewhere nothing is checked
        let shown = matches!(self.view, View::Grid | View::List);
        if !self.editing.docked || !shown || self.editing.batch.is_some() {
            return;
        }
        let selected = self.lib.selected;
        if let Some(editor) = &self.editing.editor {
            let idle = editor.phase != crate::editing::Phase::Saving && !editor.is_changed() && !editor.locating;
            if Some(editor.id) == selected || !idle {
                return;
            }
            self.editing.release();
        }
        if self.lib.selection_len() != 1 {
            return;
        }
        let Some(d) = self.lib.detail.as_ref().filter(|d| Some(d.id) == selected) else {
            return;
        };
        if self.editing.after_save == Some((d.id, (d.size, d.mtime))) {
            return;
        }
        if self.edit_availability(d.id) == Some(Availability::Ready) {
            self.start_edit();
        }
    }

    /// Takes the answers of the edit thread: opens the editor, sends a written file's new state to the index, or
    /// says what went wrong. Sends the next file of an edit of several.
    fn poll_editing(&mut self) {
        if !self.cfg.edit_mode {
            self.editing.close_all();
        }
        self.editing.forget_check_unless(self.lib.selected);
        let mut events = self.editing.poll();
        events.extend(self.editing.pump_batch(self.may_write()));
        for event in events {
            match event {
                Event::Editable { id, path } => {
                    let detail = self.lib.detail.as_ref().filter(|d| d.id == id);
                    if let Some(detail) = detail
                        && self.editing.docked
                        && self.cfg.edit_mode
                        && !self.is_demo()
                        && !self.editing.is_open()
                    {
                        self.editing.editor = Some(Editor::new(path, detail));
                    }
                }
                Event::Saved { id, written } => self.lib.save_edited(id, *written, false),
                Event::BatchSaved { id, written } => self.lib.save_edited(id, *written, true),
                Event::BatchFinished { changed } => {
                    if changed > 0 {
                        self.lib.edits_done();
                    }
                }
                Event::Unchanged { .. } => {
                    let text = self.cat.tr("edit.unchanged").to_string();
                    self.lib.notice(text, false, Instant::now());
                }
                Event::SavedNotReread { .. } => {
                    let text = self.cat.tr("edit.err.written_not_reread").to_string();
                    self.lib.notice(text, true, Instant::now());
                }
                Event::Failed { error, .. } => {
                    let text = error_text(&self.cat, &error);
                    self.lib.notice(text, true, Instant::now());
                }
            }
        }
        self.poll_geocoder();
        self.follow_selection();
        self.lib.editor_open = self.editing.docked;
    }

    /// Asks the index for spaces, roots, counts and the current search again (after changes made behind the UI).
    pub fn refresh_library(&mut self) {
        self.lib.restart();
    }

    /// One frame of the whole UI.
    pub fn update_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(mut driver) = self.screenshots.take()
            && !driver.drive(self, ui.ctx())
        {
            self.screenshots = Some(driver);
        }
        self.poll_store();
        if let Some(engine) = &self.engine
            && let Some(wait) = self.lib.tick(engine, &self.cat, std::time::Instant::now())
        {
            ui.ctx().request_repaint_after(wait);
        }
        if let (Some(engine), StoreState::Ready(store)) = (&self.engine, &self.state) {
            let env = Env {
                engine,
                store,
                cfg: &self.cfg,
                cat: &self.cat,
                notify: &self.notify,
            };
            if let Some(wait) = self.index.tick(&env, &mut self.lib, std::time::Instant::now()) {
                ui.ctx().request_repaint_after(wait);
            }
        }
        if matches!(self.state, StoreState::Opening) {
            // The background thread also repaints when done; this is the safety net.
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if self.demo.is_none() && (self.view == View::Map || self.lib.map.tiles.is_some()) {
            // the tile source follows the settings (on/off, URL, cache size); it only exists while the map is on
            self.lib
                .map
                .sync_tiles(&self.cfg, &self.dirs.data_dir, &self.tile_fetch, ui.ctx());
        }
        self.gallery.pump(ui.ctx(), self.lib.results.gen_no);
        // full-size images only while the lightbox is open: the shown one and its neighbours
        self.viewer.want(&self.lib.lightbox_wanted());
        self.viewer.pump(ui.ctx());
        self.poll_cjk(ui.ctx());
        self.poll_actions();
        self.poll_editing();
        self.poll_settings();
        self.flush_settings(Instant::now());
        self.poll_move();
        self.updater.poll();
        if self.begin_restart() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.view == View::Settings && !self.is_demo() && self.settings.tools.is_none() && !self.settings.detecting()
        {
            self.settings.detect_tools(&self.cfg);
        }
        let stats_page = self.view == View::Settings && self.settings_page == crate::ui::SettingsPage::Statistics;
        if self.lib.stats_opened(stats_page && self.engine.is_some()) {
            self.settings.measure_cache();
        }
        crate::ui::show(self, ui);
        // after the view: the edit of this very frame counts; wake up when the typed text is due, no busy loop
        if let Some(wait) = self.settings.debounce.wait(Instant::now()) {
            ui.ctx().request_repaint_after(wait);
        }
        if let Some(engine) = &self.engine {
            self.lib.flush(engine);
        }
    }
}

/// Builds the demo index on a thread; the outcome arrives like that of opening a real index.
fn start_demo(demo: &DemoBuild, cat: Catalog, notify: Arc<dyn Fn() + Send + Sync>) -> Receiver<StoreState> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (files, progress) = (demo.files, demo.progress.clone());
    progress.store(0, Ordering::Relaxed);
    std::thread::spawn(move || {
        let state = match crate::demo::build(files, &cat, |n| {
            progress.store(n, Ordering::Relaxed);
            notify();
        }) {
            Ok(store) => StoreState::Ready(store),
            Err(e) => StoreState::Failed(format!("{e:#}")),
        };
        let _ = tx.send(state);
        notify();
    });
    rx
}

/// How long closing the app waits for a running index run to stop (it gives back the locks of its roots).
const EXIT_WAIT_INDEX: Duration = Duration::from_secs(3);
/// How long closing the app waits for the config thread before it writes the config itself.
const EXIT_WAIT_CONFIG: Duration = Duration::from_secs(1);

impl App {
    /// The window was closed: stops a running index run and waits a bounded time for it to end (otherwise its roots
    /// stay locked and "Indexing" for the next start), and writes the last setting change before the process ends.
    /// Blocks, which is fine here: nothing is drawn any more.
    pub fn shutdown(&mut self) {
        self.settings_fields_left(); // what was typed in the last 500 ms counts
        self.index.shutdown(EXIT_WAIT_INDEX);
        if self.demo.is_none() {
            self.saver.shutdown(&self.cfg, EXIT_WAIT_CONFIG);
        }
        log::info!("deepdive closed");
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.update_ui(ui);
    }

    fn on_exit(&mut self) {
        self.shutdown();
        if self.restart_after_exit {
            match &self.exe {
                Some(exe) => {
                    if let Err(e) = update::restart(exe) {
                        log::error!("restart after the update failed: {e:#}");
                    }
                }
                None => log::error!("restart after the update failed: the path of the program is unknown"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Request;
    use crate::library::Dialog;
    use deepdive_core::store::SqliteStore;

    #[test]
    fn screenshots_default_to_english() {
        let args = Args {
            screenshot_dir: Some("x".into()),
            ..Args::default()
        };
        assert_eq!(demo_lang(&args), Lang::En);
        let de = Args {
            lang: Some("de".into()),
            ..args
        };
        assert_eq!(demo_lang(&de), Lang::De);
    }

    fn test_cfg() -> Config {
        Config {
            language: Some("en".into()),
            scan_on_start: false,
            ..Config::default()
        }
    }

    #[test]
    fn only_a_settled_tile_url_reaches_the_tile_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(dir.path()), test_cfg());
        let t0 = Instant::now();
        let ctx = egui::Context::default();
        let fetch = app.tile_fetch.clone();
        let mut cfg = app.cfg.clone();
        cfg.map_enabled = true;
        app.lib.map.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
        app.settings.tile_url = "https://t.example.org/{z}/{x}/{y}.png".into();
        app.settings_text_edited(crate::settings::Edited::TILE_URL, t0);
        app.flush_settings(t0 + Duration::from_secs(1));
        assert_eq!(app.cfg.tile_url, "https://t.example.org/{z}/{x}/{y}.png", "saved");
        cfg.tile_url = app.cfg.tile_url.clone();
        app.lib.map.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
        assert_eq!(
            app.lib.map.tiles_url(),
            Some(deepdive_core::config::DEFAULT_TILE_URL),
            "the debounced save did not reach the tile source"
        );
        app.settings_text_edited(crate::settings::Edited::TILE_URL, t0);
        app.settings_fields_left();
        app.lib.map.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
        assert_eq!(app.lib.map.tiles_url(), Some("https://t.example.org/{z}/{x}/{y}.png"));
    }

    #[test]
    fn invalid_tile_url_leaves_the_config_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(dir.path()), test_cfg());
        app.settings.tile_url = "ftp://nope".into();
        app.tile_url_edited();
        assert_eq!(app.cfg.tile_url, deepdive_core::config::DEFAULT_TILE_URL);
        app.settings.tile_url = "https://t.example.org/{z}/{x}/{y}.png".into();
        app.tile_url_edited();
        assert_eq!(app.cfg.tile_url, "https://t.example.org/{z}/{x}/{y}.png");
    }

    #[test]
    fn a_pending_edit_schedules_a_wake_up_within_the_delay() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(dir.path()), test_cfg());
        let ctx = egui::Context::default();
        let delay = |app: &mut App| {
            let mut out = ctx.run_ui(Default::default(), |ui| app.update_ui(ui));
            out.textures_delta.clear();
            out.viewport_output.values().map(|v| v.repaint_delay).min().unwrap()
        };
        delay(&mut app); // settle the first frames
        app.settings_text_edited(crate::settings::Edited::INDEXING, Instant::now());
        let wait = delay(&mut app);
        assert!(wait <= crate::settings::SAVE_DELAY, "a timed repaint is due: {wait:?}");
    }

    #[test]
    fn shutdown_saves_pending_settings_edits() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(dir.path()), test_cfg());
        app.settings.excludes = "zz-pending".into();
        app.settings_text_edited(crate::settings::Edited::INDEXING, Instant::now());
        app.shutdown();
        let saved = Config::load(&Dirs::in_dir(dir.path()).config_file).unwrap();
        assert!(saved.exclude_dirs.contains(&"zz-pending".to_string()));
    }
    #[test]
    fn typed_settings_are_taken_over_only_after_the_quiet_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(dir.path()), test_cfg());
        let t0 = Instant::now();
        app.settings.excludes = "@eaDir\nzz-cache".into();
        app.settings_text_edited(crate::settings::Edited::INDEXING, t0);
        app.flush_settings(t0 + Duration::from_millis(499));
        assert!(app.cfg.exclude_dirs.iter().all(|e| e != "zz-cache"), "too early");
        app.flush_settings(t0 + Duration::from_millis(500));
        assert!(app.cfg.exclude_dirs.contains(&"zz-cache".to_string()));
        // the text in the field is not rewritten while the user may still be typing
        app.settings.image_exts = "jpg, png,".into();
        app.settings_text_edited(crate::settings::Edited::INDEXING, t0 + Duration::from_secs(1));
        app.flush_settings(t0 + Duration::from_secs(2));
        assert_eq!(app.settings.image_exts, "jpg, png,");
        assert_eq!(app.cfg.image_exts, ["jpg", "png"]);
        // an invalid tile URL is still not stored
        app.settings.tile_url = "ftp://nope".into();
        app.settings_text_edited(crate::settings::Edited::TILE_URL, t0 + Duration::from_secs(3));
        app.flush_settings(t0 + Duration::from_secs(4));
        assert_eq!(app.cfg.tile_url, deepdive_core::config::DEFAULT_TILE_URL);
    }
    /// An app whose own SQLite index (in `base`) is open.
    fn ready_app(base: &std::path::Path) -> App {
        let mut app = App::for_test(Dirs::in_dir(base), test_cfg());
        let start = Instant::now();
        while app.store().is_none() {
            assert!(start.elapsed() < Duration::from_secs(15), "the index did not open");
            app.poll_store();
            std::thread::sleep(Duration::from_millis(10));
        }
        app
    }

    #[test]
    fn switching_the_mail_security_moves_the_standard_port() {
        use deepdive_core::config::MailSecurity::{StartTls, Tls};
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::for_test(Dirs::in_dir(tmp.path()), test_cfg());
        assert_eq!((app.cfg.mail.port, app.cfg.mail.security), (587, StartTls));
        app.set_mail_security(Tls);
        assert_eq!(app.cfg.mail.port, 465);
        assert_eq!(app.settings.connections.mail_port, "465");
        app.set_mail_security(StartTls);
        assert_eq!(app.cfg.mail.port, 587);
        assert_eq!(app.settings.connections.mail_port, "587");
        // a port chosen by hand stays
        app.cfg.mail.port = 2525;
        app.settings.connections.mail_port = "2525".into();
        app.set_mail_security(Tls);
        assert_eq!(
            (app.cfg.mail.port, app.settings.connections.mail_port.as_str()),
            (2525, "2525")
        );
    }

    #[test]
    fn switch_only_forgets_everything_that_refers_to_the_old_index() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        let other_path = tmp.path().join("other.sqlite");
        let other: Arc<dyn Store> = Arc::new(SqliteStore::open(&other_path).unwrap());
        // state that names ids of the old index; a change was held back while the target was being opened
        app.lib.hold_writes = true;
        app.lib.confirm(Dialog::NewSpace("Neu".into()));
        app.lib.confirm(Dialog::RemoveFolder {
            space: 1,
            root: 1,
            sub_path: String::new(),
            label: "x".into(),
            orphans: vec![(1, "x".into())],
        });
        app.lib.dialog = Some(Dialog::RemoveMissing {
            root: 1,
            label: "x".into(),
            count: 100,
        });
        app.lib.confirmed_deletions.push((1, 100));
        app.lib.request_index([1]);
        app.lib.selected = Some(7);

        app.switch_store(other.clone(), Target::Sqlite(other_path), false);
        assert!(app.lib.dialog.is_none());
        assert!(app.lib.confirmed_deletions.is_empty());
        assert!(app.lib.index_requests.is_empty());
        assert!(app.lib.selected.is_none());
        assert!(app.lib.detail.is_none());
        // the held changes are dropped, not sent to the other index
        app.lib.hold_writes = false;
        let engine = app.engine.as_ref().unwrap();
        app.lib.flush(engine);
        engine.send(Request::Spaces);
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            other.list_spaces().unwrap().is_empty(),
            "a held write reached the other index"
        );
    }

    /// One frame without drawing: replies, index jobs, sending.
    fn frame(app: &mut App) {
        let engine = app.engine.as_ref().unwrap();
        app.lib.tick(engine, &app.cat, Instant::now());
        let StoreState::Ready(store) = &app.state else {
            panic!("no index")
        };
        let env = Env {
            engine,
            store,
            cfg: &app.cfg,
            cat: &app.cat,
            notify: &app.notify,
        };
        app.index.tick(&env, &mut app.lib, Instant::now());
        app.lib.flush(engine);
    }

    #[test]
    fn removing_a_folder_while_it_is_indexed_does_not_break_the_run() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Fotos");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..3000 {
            std::fs::write(dir.join(format!("b{i}.jpg")), deepdive_testkit::jpeg_image(8, 8)).unwrap();
        }
        let mut app = ready_app(tmp.path());
        let store = app.store().unwrap().clone();
        let space = store.create_space("S").unwrap();
        store.add_folder(space, &dir).unwrap();
        let root = store.roots().unwrap()[0].id;
        app.lib.restart();
        let start = Instant::now();
        let pump = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
            while !done(app) {
                assert!(
                    start.elapsed() < Duration::from_secs(60),
                    "timed out waiting for {what}"
                );
                frame(app);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump(&mut app, "the library", &|a| a.lib.reset_done && a.lib.roots.len() == 1);
        app.lib.request_index([root]);
        pump(&mut app, "the run", &|_| {
            store.roots().unwrap()[0].status == deepdive_core::model::RootStatus::Indexing
        });
        app.lib.confirm(Dialog::RemoveFolder {
            space,
            root,
            sub_path: String::new(),
            label: "Fotos".into(),
            orphans: vec![(root, "Fotos".into())],
        });
        pump(&mut app, "the root to go", &|a| {
            store.roots().unwrap().is_empty() && !a.index.is_running()
        });
        assert_eq!(app.index.status().and_then(|s| s.last_error.clone()), None);
        let status = app.lib.status.as_ref().map(|s| (s.text.clone(), s.error));
        assert!(!status.as_ref().is_some_and(|(_, error)| *error), "{status:?}");
    }

    #[test]
    fn update_restart_waits_for_a_running_index_move() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        app.settings.target_pg = false;
        app.settings.sqlite_path = tmp.path().join("moved.sqlite").display().to_string();
        app.start_move();
        let start = Instant::now();
        while !matches!(app.mover.state(), Move::Confirm { .. }) {
            assert!(start.elapsed() < Duration::from_secs(30), "no question");
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        app.updater.phase = Phase::Installed(crate::update::Release::sample());
        assert!(app.mover.working());
        assert!(!app.begin_restart(), "no restart while the move waits for its answer");
        assert!(!app.restart_pending());
        app.mover.cancel();
        assert!(!app.mover.working());
        assert!(app.begin_restart());
        assert!(app.restart_pending());
        assert!(!app.begin_restart(), "only once");
    }

    #[test]
    fn shutdown_writes_the_last_setting_change() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        app.cfg.meta_workers = 11;
        app.settings_changed();
        app.shutdown();
        let saved = Config::load(&Dirs::in_dir(tmp.path()).config_file).unwrap();
        assert_eq!(saved.meta_workers, 11);
        assert!(!app.index.is_running());
    }

    #[test]
    fn after_a_copy_held_changes_go_to_the_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        let copy_path = tmp.path().join("copy.sqlite");
        let copy: Arc<dyn Store> = Arc::new(SqliteStore::open(&copy_path).unwrap());
        app.lib.hold_writes = true;
        app.lib.confirm(Dialog::NewSpace("Neu".into()));
        app.switch_store(copy.clone(), Target::Sqlite(copy_path), true);
        app.lib.hold_writes = false;
        app.lib.flush(app.engine.as_ref().unwrap());
        let start = Instant::now();
        while copy.list_spaces().unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "the held write was lost");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Moves the open index to `moved.sqlite` through the app, as the settings buttons do, up to the question about
    /// the old store.
    fn move_to_another_file(app: &mut App, base: &std::path::Path) -> std::path::PathBuf {
        let moved = base.join("moved.sqlite");
        app.settings.target_pg = false;
        app.settings.sqlite_path = moved.display().to_string();
        app.start_move();
        let start = Instant::now();
        let wait_for = |app: &mut App, what: &str, done: &dyn Fn(&Move) -> bool| {
            while !done(app.mover.state()) {
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "timed out waiting for {what}"
                );
                app.poll_move();
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(app, "the question", &|s| matches!(s, Move::Confirm { .. }));
        app.confirm_move();
        wait_for(app, "the copy", &|s| matches!(s, Move::Done { .. }));
        moved
    }

    #[test]
    fn the_old_store_is_remembered_until_it_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        let old = tmp.path().join("data/deepdive.sqlite");
        assert_eq!(app.cfg.old_store, None);
        move_to_another_file(&mut app, tmp.path());
        assert_eq!(app.cfg.old_store, Some(OldStore::Sqlite(old.clone())));
        // the question is skipped ("Behalten"): the old store is still offered in the settings
        app.mover.keep_old();
        assert!(matches!(app.mover.state(), Move::Idle));
        assert_eq!(app.old_store_offer(), Some(OldStore::Sqlite(old.clone())));
        // and survives a restart: it is in the saved config
        app.shutdown();
        let saved = Config::load(&Dirs::in_dir(tmp.path()).config_file).unwrap();
        assert_eq!(saved.old_store, Some(OldStore::Sqlite(old.clone())));
        // "Alten Speicher löschen ..." asks again, and the answer deletes it and forgets it
        app.ask_delete_old();
        let start = Instant::now();
        while !matches!(app.mover.state(), Move::Done { .. }) {
            assert!(start.elapsed() < Duration::from_secs(30), "the check did not end");
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        app.delete_old_store();
        let start = Instant::now();
        while app.cfg.old_store.is_some() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the old store was not deleted"
            );
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!old.exists());
        assert_eq!(app.old_store_offer(), None);
    }

    #[test]
    fn a_skipped_check_does_not_leave_a_stale_live_store_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        let live_a = tmp.path().join("data/deepdive.sqlite");
        // "Delete old storage ..." for some other store, answered with "Keep"
        let other = tmp.path().join("other.sqlite");
        drop(SqliteStore::open(&other).unwrap());
        app.cfg.old_store = Some(OldStore::Sqlite(other));
        app.ask_delete_old();
        let start = Instant::now();
        while !matches!(app.mover.state(), Move::Done { .. }) {
            assert!(start.elapsed() < Duration::from_secs(30), "the check did not end");
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        app.mover.keep_old();
        // later the index is moved away from A; deleting A must check against the NEW live store
        move_to_another_file(&mut app, tmp.path());
        app.delete_old_store();
        let start = Instant::now();
        while app.cfg.old_store.is_some() || live_a.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the old store A was not deleted"
            );
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(tmp.path().join("moved.sqlite").exists(), "the new live store stays");
    }

    #[test]
    fn the_store_in_use_is_never_offered_for_deletion_and_demo_offers_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        // e.g. moved away and back again: the remembered store is the one in use now
        app.cfg.old_store = Some(old_store_of(&app.cfg, &app.dirs.data_dir));
        assert_eq!(app.old_store_offer(), None);
        app.ask_delete_old();
        assert!(
            matches!(app.mover.state(), Move::Idle),
            "no question about the live index"
        );
        // the same store under another spelling is offered (spelling is all the config knows) but refused by identity
        let live_file = tmp.path().join("data/deepdive.sqlite");
        let spelled = tmp.path().join("data/../data/deepdive.sqlite");
        app.cfg.old_store = Some(OldStore::Sqlite(spelled));
        assert!(app.old_store_offer().is_some());
        app.ask_delete_old();
        let start = Instant::now();
        while app.cfg.old_store.is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "the check did not end");
            app.poll_move();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(live_file.exists(), "the live index is untouched");
        assert!(matches!(app.mover.state(), Move::Idle));
        let demo = App::for_demo(Dirs::in_dir(tmp.path()), Lang::En, 10, Arc::new(|| {}));
        let mut demo = demo;
        demo.cfg.old_store = Some(OldStore::Sqlite(tmp.path().join("x.sqlite")));
        assert_eq!(demo.old_store_offer(), None, "demo mode touches no store");
    }

    #[test]
    fn the_keychain_error_stays_over_rejected_passwords() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        let ask = |reason: &str, keychain_error: Option<&str>| StoreState::NeedsPassword {
            reason: reason.into(),
            keychain_error: keychain_error.map(String::from),
        };
        let error = |app: &App| match &app.state {
            StoreState::NeedsPassword { keychain_error, .. } => keychain_error.clone(),
            _ => panic!("no password question"),
        };
        app.opened(ask(startup::REASON_MISSING, Some("locked")));
        assert_eq!(error(&app).as_deref(), Some("locked"));
        // the typed password was rejected: the keychain was not asked again, but it still cannot be used
        app.opened(ask(startup::REASON_REJECTED, None));
        assert_eq!(error(&app).as_deref(), Some("locked"), "the checkbox stays disabled");
        // a working index ends the memory
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open_in_memory().unwrap());
        app.opened(StoreState::Ready(store));
        app.opened(ask(startup::REASON_MISSING, None));
        assert_eq!(error(&app), None);
    }

    #[test]
    fn retrying_for_the_same_index_keeps_the_selection_and_held_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready_app(tmp.path());
        app.lib.hold_writes = true;
        app.lib.confirm(Dialog::NewSpace("Neu".into()));
        app.lib.selected = Some(7);
        // the connection was lost: the failure screen offers "Erneut versuchen"
        app.state = StoreState::Failed("gone".into());
        app.reopen();
        assert_eq!(app.lib.selected, Some(7));
        assert_eq!(app.lib.held_writes(), 1, "the held change is still there");
        // a password typed for the same index
        app.state = StoreState::NeedsPassword {
            reason: startup::REASON_REJECTED.into(),
            keychain_error: None,
        };
        app.password_input = "secret".into();
        app.submit_password();
        assert_eq!((app.lib.selected, app.lib.held_writes()), (Some(7), 1));
        // another index (the settings were changed meanwhile): everything that named ids of the first is dropped
        app.rx = None;
        app.cfg.sqlite_path = Some(tmp.path().join("other.sqlite"));
        app.state = StoreState::Failed("gone".into());
        app.reopen();
        assert_eq!((app.lib.selected, app.lib.held_writes()), (None, 0));
    }
}
