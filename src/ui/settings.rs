//! All settings on one page. Every change applies and is saved at once.

use std::rc::Rc;

use gtk::prelude::*;

use super::{
    App, Page, sheets,
    widgets::{
        button, card, choice, clear, column, icon, icon_button, label, line, paragraph, segments, separator,
        setting, text_button, toggle,
    },
};
use crate::{
    accounts::{self, Account, Storage},
    backup::Level,
    config::{Appearance, Branches, Content, Corners, Layout, Settings, WindowMode},
    paths,
    theme::{self, Source},
    util::human_size,
};

pub fn fill(app: &Rc<App>, content: &gtk::Box) {
    clear(content);
    content.append(&label("Settings", &["title"]));
    accounts_section(app, content);
    destination_section(app, content);
    content_section(app, content);
    repositories_section(app, content);
    look_section(app, content);
    let version = format!("gitup {}  ·  {}", env!("CARGO_PKG_VERSION"), paths::display(&Settings::path()));
    let about = label(&version, &["caption"]);
    about.set_selectable(true);
    content.append(&about);
}

/// A titled card whose rows are divided by lines.
struct Section(gtk::Box);

impl Section {
    fn new(page: &gtk::Box, title: &str) -> Self {
        let section = column(8.0);
        section.append(&label(title, &["section"]));
        let card = card(0.0);
        section.append(&card);
        page.append(&section);
        Self(card)
    }

    fn add(&self, row: &impl IsA<gtk::Widget>) {
        if self.0.first_child().is_some() {
            self.0.append(&separator());
        }
        self.0.append(row);
    }

    fn switch(
        &self,
        app: &Rc<App>,
        title: &str,
        description: &str,
        field: impl Fn(&mut Settings) -> &mut bool + 'static,
    ) {
        let active = *field(&mut app.settings.borrow().clone());
        let app = Rc::clone(app);
        let control = toggle(active, move |on| app.change(|settings| *field(settings) = on));
        self.add(&setting(title, description, &control));
    }
}

fn accounts_section(app: &Rc<App>, page: &gtk::Box) {
    let section = Section::new(page, "GitHub accounts");
    for account in &*app.accounts.borrow() {
        section.add(&account_row(app, account));
    }
    let row = line(12.0);
    let words = "Logins belong to gitup alone. Git, the GitHub CLI and your browser stay as they are.";
    let words = paragraph(words, &["caption"]);
    words.set_hexpand(true);
    row.append(&words);
    let adding = Rc::clone(app);
    let class = if app.accounts.borrow().is_empty() { "primary" } else { "default" };
    row.append(&button("plus", "Add account", &[class], move || sheets::sign_in(&adding)));
    section.add(&row);
}

fn account_row(app: &Rc<App>, account: &Account) -> gtk::Box {
    let row = line(12.0);
    row.append(&icon("account"));
    let words = column(2.0);
    words.set_hexpand(true);
    words.append(&label(&account.login, &[]));
    let place = match account.storage {
        Storage::Keyring => "Login kept in the keyring",
        Storage::File => "No keyring found, so the login is kept in a file only you can read",
    };
    let name = account.name.as_ref().filter(|name| !name.is_empty()).map(|name| format!("{name}  ·  "));
    words.append(&paragraph(&(name.unwrap_or_default() + place), &["caption"]));
    if let Some(problem) = accounts::shortcoming(account) {
        words.append(&paragraph(problem, &["caption", "bad"]));
    }
    row.append(&words);

    let (removing, login) = (Rc::clone(app), account.login.clone());
    row.append(&icon_button("delete", "Sign out", move || {
        let (app, login) = (Rc::clone(&removing), login.clone());
        let title = format!("Sign out {login}?");
        sheets::confirm(
            &removing,
            &title,
            "Backups that already exist stay where they are.",
            "Sign out",
            move || {
                let (app, login) = (Rc::clone(&app), login.clone());
                app.clone().with_keyring(
                    move || accounts::remove(&login),
                    move |result| {
                        if let Err(error) = result {
                            app.write(Level::Error, None, &format!("{error:#}"));
                        }
                        app.reload_accounts();
                    },
                );
            },
        );
    }));
    let (switched, login) = (Rc::clone(app), account.login.clone());
    let enabled = toggle(account.enabled, move |on| {
        if let Err(error) = accounts::set_enabled(&login, on) {
            switched.write(Level::Error, None, &format!("{error:#}"));
        }
        let app = Rc::clone(&switched);
        // The switch is part of what gets rebuilt.
        gtk::glib::idle_add_local_once(move || app.reload_accounts());
    });
    enabled.set_tooltip_text(Some("Back up this account"));
    row.append(&enabled);
    row
}

fn destination_section(app: &Rc<App>, page: &gtk::Box) {
    let section = Section::new(page, "Where and how");
    let settings = app.settings.borrow().clone();
    let place = settings.destination().map_or("Not chosen yet".into(), |path| paths::display(&path));
    let choosing = Rc::clone(app);
    let change =
        text_button(if settings.destination.is_empty() { "Choose" } else { "Change" }, &[], move || {
            sheets::choose_destination(&choosing)
        });
    section.add(&setting("Backup folder", &place, &change));

    let steps = [1, 2, 3, 5, 10, 20, 50, 0];
    let (options, chosen) = with_current(&steps, settings.keep_versions);
    let names: Vec<String> =
        options.iter().map(|keep| if *keep == 0 { "All".into() } else { keep.to_string() }).collect();
    let keeping = Rc::clone(app);
    let keep = choice(&names.iter().map(String::as_str).collect::<Vec<_>>(), chosen, move |index| {
        keeping.change(|settings| settings.keep_versions = options[index]);
    });
    section.add(&setting(
        "Versions to keep",
        "A backup removes the oldest versions beyond this number",
        &keep,
    ));

    let layouts = [Layout::Folder, Layout::Zip, Layout::Single];
    let chosen = layouts.iter().position(|layout| *layout == settings.layout).unwrap_or(0);
    let formatting = Rc::clone(app);
    let layout = segments(&["Folders", "ZIP each", "One ZIP"], chosen, move |index| {
        formatting.change(|settings| settings.layout = layouts[index]);
    });
    section.add(&setting(
        "Format",
        "Unchanged folders and single ZIP files are shared between versions. One big ZIP is written anew each time",
        &layout,
    ));
}

/// The usual choices, plus whatever the settings file says.
fn with_current<T: Copy + PartialEq>(usual: &[T], current: T) -> (Vec<T>, usize) {
    let mut options = usual.to_vec();
    if !options.contains(&current) {
        options.push(current);
    }
    let chosen = options.iter().position(|option| *option == current).unwrap_or(0);
    (options, chosen)
}

fn content_section(app: &Rc<App>, page: &gtk::Box) {
    let section = Section::new(page, "What is saved");
    let settings = app.settings.borrow().clone();
    let chosen = usize::from(settings.content == Content::Source);
    let choosing = Rc::clone(app);
    let content = segments(&["Full history", "Current files"], chosen, move |index| {
        let content = [Content::Full, Content::Source][index];
        choosing.change(|settings| settings.content = content);
    });
    section.add(&setting(
        "Repositories",
        "Everything Git knows, or only the files of the default branch. Each repository can differ",
        &content,
    ));
    let chosen = match settings.branches {
        Branches::All => 0,
        Branches::Default => 1,
        // Written by hand, so neither button describes it.
        Branches::Only(_) => usize::MAX,
    };
    let choosing = Rc::clone(app);
    let branches = segments(&["All", "Default branch"], chosen, move |index| {
        let branches = [Branches::All, Branches::Default][index].clone();
        choosing.change(|settings| settings.branches = branches);
    });
    let words = "For \"Full history\". Open a repository in the list to pick single branches";
    section.add(&setting("Branches", words, &branches));
    let compiled =
        "Skips APKs, installers, libraries and folders like target or node_modules in \"Current files\"";
    section.switch(app, "Leave out compiled files", compiled, |s| &mut s.skip_build_output);
    let (options, chosen) = with_current(&[0, 10, 25, 50, 100, 250, 500, 1000], settings.max_file_mb);
    let names: Vec<String> = options
        .iter()
        .map(|size| if *size == 0 { "No limit".into() } else { human_size(size * 1_000_000) })
        .collect();
    let limiting = Rc::clone(app);
    let limit = choice(&names.iter().map(String::as_str).collect::<Vec<_>>(), chosen, move |index| {
        limiting.change(|settings| settings.max_file_mb = options[index]);
    });
    section.add(&setting("Largest file", "For \"Current files\" and files of releases", &limit));
    section.switch(app, "Git LFS files", "", |s| &mut s.include.lfs);
    section.switch(app, "Wikis", "", |s| &mut s.include.wikis);
    section
        .switch(app, "Issues and pull requests", "With all comments and reviews", |s| &mut s.include.issues);
    section.switch(app, "Release notes", "", |s| &mut s.include.releases);
    let files = "Downloads such as APKs and installers. These can need far more space than the code";
    section.switch(app, "Release files", files, |s| &mut s.include.release_files);
    let commits = "Also those from forks, and from branches that are gone";
    section.switch(app, "Pull request commits", commits, |s| &mut s.include.pull_request_commits);
}

fn repositories_section(app: &Rc<App>, page: &gtk::Box) {
    let section = Section::new(page, "Which repositories");
    section.switch(app, "Your own", "", |s| &mut s.include.owned);
    section.switch(app, "Shared with you", "", |s| &mut s.include.collaborations);
    section.switch(app, "Organizations", "", |s| &mut s.include.organizations);
    section.switch(app, "Forks", "", |s| &mut s.include.forks);
    section.switch(app, "Archived", "", |s| &mut s.include.archived);
    let kept = "Takes the last copy along into every new version";
    section.switch(app, "Keep what is deleted on GitHub", kept, |s| &mut s.keep_deleted);
}

fn look_section(app: &Rc<App>, page: &gtk::Box) {
    let section = Section::new(page, "Look");
    let ui = app.settings.borrow().ui.clone();
    let changing = Rc::clone(app);
    let window =
        segments(&["Floating", "Window"], usize::from(ui.window == WindowMode::Window), move |index| {
            changing.change(|settings| settings.ui.window = [WindowMode::Overlay, WindowMode::Window][index]);
        });
    let words = if gtk4_layer_shell::is_supported() {
        "Floats above everything, or is a window like any other"
    } else {
        "This desktop cannot float gitup above everything, so it stays a window"
    };
    window.set_sensitive(gtk4_layer_shell::is_supported());
    section.add(&setting("Window", words, &window));

    let (options, chosen) = with_current(&[0, 80, 90, 100, 110, 125, 150, 175, 200], ui.scale);
    let names: Vec<String> =
        options.iter().map(|size| if *size == 0 { "Automatic".into() } else { format!("{size}%") }).collect();
    let sizing = Rc::clone(app);
    let size = choice(&names.iter().map(String::as_str).collect::<Vec<_>>(), chosen, move |index| {
        sizing.change(|settings| settings.ui.scale = options[index]);
    });
    section.add(&setting("Size", "Automatic follows the monitor", &size));

    let looks = [Appearance::Auto, Appearance::Dark, Appearance::Light];
    let chosen = looks.iter().position(|look| *look == ui.appearance).unwrap_or(0);
    let coloring = Rc::clone(app);
    let colors = segments(&["Automatic", "Dark", "Light"], chosen, move |index| {
        coloring.change(|settings| settings.ui.appearance = looks[index]);
    });
    let source = app.theme.borrow().source;
    let words = match source {
        Source::BuiltIn => "Automatic follows Noctalia or the desktop",
        Source::Shared | Source::Template => "Automatic follows Noctalia, which is in use right now",
    };
    section.add(&setting("Colours", words, &colors));

    let shapes = [Corners::Auto, Corners::Square, Corners::Rounded, Corners::Extra];
    let chosen = shapes.iter().position(|shape| *shape == ui.corners).unwrap_or(0);
    let shaping = Rc::clone(app);
    let corners = segments(&["Automatic", "Square", "Round", "Extra"], chosen, move |index| {
        shaping.change(|settings| settings.ui.corners = shapes[index]);
    });
    section.add(&setting("Corners", "Automatic follows Noctalia", &corners));

    if theme::has_noctalia() && source != Source::Template {
        let connect = gtk::Button::builder().label("Connect").css_classes(["primary"]).build();
        let connecting = Rc::clone(app);
        connect.connect_clicked(move |button| match theme::connect() {
            Ok(()) => {
                button.set_label("Connected");
                button.set_sensitive(false);
            }
            Err(error) => {
                connecting.write(Level::Error, None, &format!("{error:#}"));
                connecting.go(Page::Backup);
            }
        });
        let words = format!(
            "Adds gitup.toml and a template to {}, so that all colours follow at once",
            paths::display(&theme::noctalia_dir())
        );
        section.add(&setting("Noctalia colours", &words, &connect));
    }
}
