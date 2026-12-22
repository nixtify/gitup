//! The interface: one process that keeps working while its window is closed.

mod overview;
mod repositories;
mod settings;
mod sheets;
mod style;
mod versions;
mod widgets;
mod window;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    time::Duration,
};

use anyhow::Result;
use gtk::{gdk, gio, glib, prelude::*};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};

use crate::{
    accounts::{self, Account},
    backup::{Event, Job, Level, Outcome, Plan, store, store::State},
    config::{Settings, Ui},
    paths,
    theme::{self, Theme},
    util::{Cancel, count},
};
use widgets::background;

pub const ID: &str = "io.github.nixtify.gitup";
const LOG_LINES: i32 = 5000;

thread_local! {
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static NARROW: Cell<bool> = const { Cell::new(false) };
}

/// The interface size that widgets are being built for.
pub fn scale() -> f32 {
    SCALE.get()
}

/// Whether pages have too little room for text and its controls side by side.
pub fn narrow() -> bool {
    NARROW.get()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Backup,
    Repositories,
    Versions,
    Settings,
}

impl Page {
    pub const ALL: [Self; 4] = [Self::Backup, Self::Repositories, Self::Versions, Self::Settings];

    pub fn name(self) -> &'static str {
        match self {
            Self::Backup => "Backup",
            Self::Repositories => "Repositories",
            Self::Versions => "Versions",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Task {
    Check,
    Backup,
    Verify,
    Restore,
}

/// A job in progress. The window may come and go while it exists.
struct Running {
    task: Task,
    cancel: Cancel,
    text: String,
    done: usize,
    total: usize,
    active: BTreeMap<String, String>,
    /// Keeps the program alive without a window.
    _hold: gio::ApplicationHoldGuard,
}

enum Message {
    Event(Event),
    Done(Result<Done>),
}

/// What a job leaves behind.
enum Done {
    Checked(Plan),
    Saved(Outcome),
    Told(Headline),
}

/// What the overview says about the last job.
#[derive(Clone)]
struct Headline {
    title: String,
    text: String,
    bad: bool,
}

impl Headline {
    fn good(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self { title: title.into(), text: text.into(), bad: false }
    }

    fn bad(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self { title: title.into(), text: text.into(), bad: true }
    }
}

pub struct App {
    gtk: gtk::Application,
    provider: gtk::CssProvider,
    log: gtk::TextBuffer,
    settings: RefCell<Settings>,
    theme: RefCell<Theme>,
    accounts: RefCell<Vec<Account>>,
    versions: RefCell<Vec<store::Version>>,
    /// Bytes on disk, with shared files counted once.
    used: Cell<u64>,
    plan: RefCell<Option<Plan>>,
    running: RefCell<Option<Running>>,
    headline: RefCell<Option<Headline>>,
    view: RefCell<Option<window::View>>,
    page: Cell<Page>,
    search: RefCell<String>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    reload_pending: Cell<bool>,
    quitting: Cell<bool>,
}

pub fn run() -> ExitCode {
    let application = gtk::Application::builder().application_id(ID).build();
    let app: Rc<RefCell<Option<Rc<App>>>> = Rc::default();
    application.connect_startup(glib::clone!(
        #[strong]
        app,
        move |application| {
            app.replace(Some(App::new(application)));
        }
    ));
    application.connect_activate(move |_| {
        if let Some(app) = &*app.borrow() {
            app.show();
        }
    });
    application.run_with_args::<&str>(&[]).into()
}

/// GTK reserves room for letters as they are without hinting, but draws them hinted, which can make them a pixel
/// taller. That pixel is cut off, or stays behind when the text changes. Without hinting both are the same.
fn whole_letters(settings: &gtk::Settings) {
    settings.set_gtk_xft_antialias(1);
    settings.set_gtk_xft_hinting(0);
    settings.set_gtk_xft_hintstyle(Some("hintnone"));
    settings.set_gtk_hint_font_metrics(false);
    // GTK 4.16 and later ignore the settings above unless told otherwise.
    choose(settings, "gtk-font-rendering", "manual");
}

/// Sets a setting that only newer versions of GTK have. Says whether this one has it.
fn choose(settings: &gtk::Settings, name: &str, choice: &str) -> bool {
    let value = settings
        .find_property(name)
        .and_then(|property| glib::EnumClass::with_type(property.value_type())?.to_value_by_nick(choice));
    if let Some(value) = &value {
        settings.set_property_from_value(name, value);
    }
    value.is_some()
}

impl App {
    fn new(application: &gtk::Application) -> Rc<Self> {
        let (settings, problem) = match Settings::load() {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(format!("{error:#}. Using the defaults for now"))),
        };
        let theme = Theme::load(&settings.ui, desktop_is_light());
        let app = Rc::new(Self {
            gtk: application.clone(),
            provider: gtk::CssProvider::new(),
            log: gtk::TextBuffer::new(None),
            settings: RefCell::new(settings),
            theme: RefCell::new(theme),
            accounts: RefCell::default(),
            versions: RefCell::default(),
            used: Cell::new(0),
            plan: RefCell::default(),
            running: RefCell::default(),
            headline: RefCell::default(),
            view: RefCell::default(),
            page: Cell::new(Page::Backup),
            search: RefCell::default(),
            monitors: RefCell::default(),
            reload_pending: Cell::new(false),
            quitting: Cell::new(false),
        });
        if let Some(settings) = gtk::Settings::default() {
            // A fixed base, so that desktop themes cannot fight with the style sheet.
            settings.set_gtk_theme_name(Some("Default"));
            whole_letters(&settings);
        }
        if let Some(display) = gdk::Display::default() {
            // Above the user's gtk.css, which Noctalia fills with rules for other programs.
            let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
            gtk::style_context_add_provider_for_display(&display, &app.provider, priority);
        }
        match accounts::load() {
            Ok(accounts) => *app.accounts.borrow_mut() = accounts,
            Err(error) => app.write(Level::Error, None, &format!("{error:#}")),
        }
        if let Some(problem) = problem {
            app.write(Level::Error, None, &problem);
        }
        app.apply_style();
        app.watch_theme();
        app.reload_versions();
        app.quit_on_signals();
        app
    }

    fn quit_on_signals(self: &Rc<Self>) {
        let Ok(mut signals) = Signals::new([SIGINT, SIGTERM]) else { return };
        let (sender, receiver) = async_channel::unbounded();
        std::thread::spawn(move || signals.forever().all(|signal| sender.send_blocking(signal).is_ok()));
        let app = Rc::clone(self);
        glib::spawn_future_local(async move {
            while receiver.recv().await.is_ok() {
                app.quit();
            }
        });
    }

    /// Ends the program, after the current job has cleaned up behind itself.
    fn quit(&self) {
        self.quitting.set(true);
        match &*self.running.borrow() {
            Some(running) => running.cancel.cancel(),
            None => self.gtk.quit(),
        }
    }

    // Look

    fn set_scale(&self, scale: f32) {
        SCALE.set(scale);
        self.apply_style();
    }

    fn apply_style(&self) {
        let theme = self.theme.borrow();
        self.provider.load_from_string(&style::sheet(&theme, scale()));
        let table = self.log.tag_table();
        let palette = &theme.palette;
        if let Some(settings) = gtk::Settings::default() {
            // Dialogs that GTK brings along choose their own colors. New versions have a better name for it.
            let scheme = if palette.is_dark() { "dark" } else { "light" };
            if !choose(&settings, "gtk-interface-color-scheme", scheme) {
                settings.set_gtk_application_prefer_dark_theme(palette.is_dark());
            }
        }
        for (name, color) in [
            ("time", palette.on_surface_variant),
            ("info", palette.on_surface),
            ("success", palette.tertiary),
            ("warning", palette.secondary),
            ("error", palette.error),
            ("repo", palette.primary),
        ] {
            let tag = table.lookup(name).unwrap_or_else(|| {
                let tag = gtk::TextTag::new(Some(name));
                table.add(&tag);
                tag
            });
            tag.set_foreground(Some(&color.to_string()));
        }
    }

    fn watch_theme(self: &Rc<Self>) {
        let mut monitors = self.monitors.borrow_mut();
        for directory in theme::watched() {
            let file = gio::File::for_path(directory);
            let Ok(monitor) = file.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            else {
                continue;
            };
            let app = Rc::clone(self);
            monitor.connect_changed(move |_, _, _, _| {
                // Several files change at once, and each of them more than once.
                if !app.reload_pending.replace(true) {
                    let app = Rc::clone(&app);
                    glib::timeout_add_local_once(Duration::from_millis(150), move || {
                        app.reload_pending.set(false);
                        app.reload_theme();
                    });
                }
            });
            monitors.push(monitor);
        }
    }

    fn reload_theme(self: &Rc<Self>) {
        let theme = Theme::load(&self.settings.borrow().ui, desktop_is_light());
        if *self.theme.borrow() == theme {
            return;
        }
        let resized = self.theme.replace(theme).scale != self.theme.borrow().scale;
        self.apply_style();
        if resized {
            self.rebuild();
        } else if self.page.get() == Page::Settings {
            self.refresh();
        }
    }

    // Settings and data

    /// Changes a setting and saves it.
    fn change(self: &Rc<Self>, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.borrow().ui.clone();
        change(&mut self.settings.borrow_mut());
        let result = self.settings.borrow().save();
        if let Err(error) = result {
            self.write(Level::Warning, None, &format!("{error:#}"));
        }
        let after = self.settings.borrow().ui.clone();
        if before != after {
            self.look_changed(&before, &after);
        }
    }

    fn look_changed(self: &Rc<Self>, before: &Ui, after: &Ui) {
        *self.theme.borrow_mut() = Theme::load(after, desktop_is_light());
        self.apply_style();
        if before.window != after.window || before.scale != after.scale {
            self.rebuild();
        }
    }

    fn destination(&self) -> Option<PathBuf> {
        self.settings.borrow().destination()
    }

    fn set_destination(self: &Rc<Self>, path: &Path) {
        self.change(|settings| settings.destination = paths::display(path));
        self.plan.replace(None);
        self.headline.replace(None);
        self.reload_versions();
        self.refresh();
    }

    fn reload_versions(self: &Rc<Self>) {
        let Some(destination) = self.destination() else {
            self.versions.borrow_mut().clear();
            return;
        };
        let app = Rc::clone(self);
        let work = move || {
            let found = store::versions(&destination);
            (found, store::disk_usage(&destination))
        };
        background(work, move |(found, used)| {
            match found {
                Ok(found) => {
                    for problem in found.damaged {
                        app.write(Level::Warning, None, &problem);
                    }
                    app.versions.replace(found.good);
                    app.used.set(used);
                }
                Err(error) => app.write(Level::Error, None, &format!("{error:#}")),
            }
            app.refresh();
        });
    }

    fn reload_accounts(self: &Rc<Self>) {
        match accounts::load() {
            Ok(accounts) => *self.accounts.borrow_mut() = accounts,
            Err(error) => self.write(Level::Error, None, &format!("{error:#}")),
        }
        self.plan.replace(None);
        self.refresh();
    }

    // Log

    fn write(&self, level: Level, repo: Option<&str>, text: &str) {
        let (tag, mark) = match level {
            Level::Info => ("info", "·"),
            Level::Success => ("success", "✓"),
            Level::Warning => ("warning", "!"),
            Level::Error => ("error", "✗"),
        };
        let time = glib::DateTime::now_local().and_then(|now| now.format("%H:%M:%S")).unwrap_or_default();
        let log = &self.log;
        let insert = |text: &str, tag: &str| log.insert_with_tags_by_name(&mut log.end_iter(), text, &[tag]);
        if log.char_count() > 0 {
            insert("\n", "info");
        }
        insert(&format!("{time}  "), "time");
        insert(&format!("{mark} "), tag);
        if let Some(repo) = repo {
            insert(&format!("{repo}  "), "repo");
        }
        insert(text, tag);
        let extra = log.line_count() - LOG_LINES;
        if extra > 0
            && let Some(mut end) = log.iter_at_line(extra)
        {
            log.delete(&mut log.start_iter(), &mut end);
        }
    }

    // Jobs

    fn is_running(&self) -> bool {
        self.running.borrow().is_some()
    }

    fn start(self: &Rc<Self>, task: Task) {
        let Some(cancel) = self.begin(task) else { return };
        let settings = self.settings.borrow().clone();
        let app = Rc::clone(self);
        self.with_keyring(accounts::sessions, move |sessions| {
            app.work(&cancel, move |cancel, events| {
                let sessions = sessions?;
                let job = Job { settings: &settings, sessions: &sessions, cancel, events };
                if task == Task::Check {
                    job.check().map(Done::Checked)
                } else {
                    job.backup().map(Done::Saved)
                }
            });
        });
    }

    /// Takes the only place there is for a job.
    fn begin(self: &Rc<Self>, task: Task) -> Option<Cancel> {
        if self.is_running() {
            return None;
        }
        let cancel = Cancel::default();
        self.headline.replace(None);
        self.running.replace(Some(Running {
            task,
            cancel: cancel.clone(),
            text: "Starting".into(),
            done: 0,
            total: 0,
            active: BTreeMap::new(),
            _hold: self.gtk.hold(),
        }));
        self.go(Page::Backup);
        Some(cancel)
    }

    fn work(
        self: &Rc<Self>,
        cancel: &Cancel,
        work: impl FnOnce(&Cancel, &(dyn Fn(Event) + Sync)) -> Result<Done> + Send + 'static,
    ) {
        let (sender, receiver) = async_channel::unbounded();
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let events = |event| {
                let _ = sender.send_blocking(Message::Event(event));
            };
            // A bug in a job must not leave the window waiting forever.
            let result = catch_unwind(AssertUnwindSafe(|| work(&cancel, &events)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("This should not have happened. Please report it")));
            let _ = sender.send_blocking(Message::Done(result));
        });
        let app = Rc::clone(self);
        glib::spawn_future_local(async move {
            while let Ok(message) = receiver.recv().await {
                app.receive(message);
            }
        });
    }

    /// Runs work that needs the keyring. A locked one asks for its password in a window of its own.
    fn with_keyring<T: Send + 'static>(
        self: &Rc<Self>,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(T) + 'static,
    ) {
        let app = Rc::clone(self);
        background(accounts::keyring_is_locked, move |locked| {
            let back = locked.then(|| app.step_aside());
            background(work, move |result| {
                if let Some(back) = back {
                    back();
                }
                then(result);
            });
        });
    }

    fn receive(self: &Rc<Self>, message: Message) {
        match message {
            Message::Event(Event::Log { level, repo, text }) => self.write(level, repo.as_deref(), &text),
            Message::Event(Event::Progress { text, done, total }) => {
                if let Some(running) = &mut *self.running.borrow_mut()
                    && !running.cancel.is_cancelled()
                {
                    (running.text, running.done, running.total) = (text, done, total);
                }
            }
            Message::Event(Event::Task { repo, text }) => {
                if let Some(running) = &mut *self.running.borrow_mut() {
                    match text {
                        Some(text) => running.active.insert(repo, text),
                        None => running.active.remove(&repo),
                    };
                }
            }
            Message::Done(result) => return self.finish(result),
        }
        overview::update(self);
    }

    fn finish(self: &Rc<Self>, result: Result<Done>) {
        let Some(running) = self.running.take() else { return };
        let headline = match result {
            Ok(Done::Checked(plan)) => {
                let headline = (plan.changed() == 0 && plan.failed() == 0).then(up_to_date);
                self.plan.replace(Some(plan));
                headline
            }
            Ok(Done::Saved(outcome)) => {
                let incomplete = outcome.incomplete;
                let headline = match &outcome.version {
                    Some(version) => {
                        let manifest = &version.manifest;
                        Headline::good(
                            format!("Version {} is saved", manifest.version),
                            format!(
                                "{} changed or new, {} the same",
                                manifest.count(State::New) + manifest.count(State::Updated),
                                manifest.count(State::Unchanged),
                            ),
                        )
                    }
                    None => up_to_date(),
                };
                // The plan described the way to this version, so it is used up now.
                self.plan.replace(outcome.version.is_none().then_some(outcome.plan));
                Some(match incomplete {
                    0 => headline,
                    number => Headline::bad(
                        headline.title,
                        format!(
                            "{} could not be saved completely. The log says why",
                            count(number, "repository", "repositories")
                        ),
                    ),
                })
            }
            Ok(Done::Told(headline)) => Some(headline),
            Err(_) if running.cancel.is_cancelled() => {
                self.write(Level::Warning, None, "Stopped. Nothing was changed");
                None
            }
            Err(error) => {
                self.write(Level::Error, None, &format!("{error:#}"));
                let title = match running.task {
                    Task::Check => "The check failed",
                    Task::Backup => "The backup failed",
                    Task::Verify => "The version could not be checked",
                    Task::Restore => "The restore failed",
                };
                Some(Headline::bad(title, format!("{error:#}")))
            }
        };
        if let Some(headline) = &headline
            && running.task != Task::Check
            && !self.is_focused()
        {
            let notification = gio::Notification::new(&headline.title);
            notification.set_body(Some(&headline.text));
            self.gtk.send_notification(Some("job"), &notification);
        }
        self.headline.replace(headline);
        if self.quitting.get() {
            self.gtk.quit();
        }
        self.reload_versions();
        self.refresh();
    }

    /// What the big button does next. It leads through the first start step by step.
    fn next_step(&self) -> Step {
        if self.is_running() {
            Step::Cancel
        } else if self.accounts.borrow().is_empty() {
            Step::SignIn
        } else if self.destination().is_none() {
            Step::ChooseFolder
        } else {
            Step::Backup
        }
    }

    fn take_step(self: &Rc<Self>) {
        match self.next_step() {
            Step::Cancel => {
                if let Some(running) = &mut *self.running.borrow_mut() {
                    running.cancel.cancel();
                    running.text = "Stopping".into();
                }
                overview::update(self);
            }
            Step::SignIn => sheets::sign_in(self),
            Step::ChooseFolder => sheets::choose_destination(self),
            Step::Backup => self.start(Task::Backup),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    SignIn,
    ChooseFolder,
    Backup,
    Cancel,
}

fn up_to_date() -> Headline {
    Headline::good("Everything is up to date", "Nothing has changed since the last version")
}

/// Only GNOME-like desktops have a meaningful light setting. Elsewhere it is just the default.
fn desktop_is_light() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let known = ["gnome", "unity", "ubuntu", "pantheon", "budgie"].iter().any(|name| desktop.contains(name));
    let schema = "org.gnome.desktop.interface";
    known
        && gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup(schema, true))
            .is_some_and(|found| found.has_key("color-scheme"))
        && gio::Settings::new(schema).string("color-scheme") != "prefer-dark"
}

/// "just now", "3 hours ago", "yesterday".
fn ago(seconds: i64) -> String {
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    let words = |number: i64, singular, plural| format!("{} ago", count(number as usize, singular, plural));
    match days {
        ..=0 if minutes < 2 => "just now".into(),
        ..=0 if hours < 1 => words(minutes, "minute", "minutes"),
        ..=0 => words(hours, "hour", "hours"),
        1 => "yesterday".into(),
        2..60 => words(days, "day", "days"),
        _ => words(days / 30, "month", "months"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_naturally() {
        let texts: Vec<_> = [-5, 90, 600, 7200, 90_000, 432_000, 8_000_000].map(ago).into();
        let expected = [
            "just now",
            "just now",
            "10 minutes ago",
            "2 hours ago",
            "yesterday",
            "5 days ago",
            "3 months ago",
        ];
        assert_eq!(texts, expected);
    }
}
