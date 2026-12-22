//! The backup page: where things stand, and a log of everything that happens.

use std::{cell::Cell, rc::Rc, time::Duration};

use gtk::{glib, prelude::*};

use super::{
    App, Headline, Step, ago, sheets,
    widgets::{button, card, column, icon, label, line, paragraph, px, text_button},
};
use crate::{
    paths,
    util::{count, disk_space, human_size},
};

/// The parts that change while a job runs.
pub struct Live {
    pub root: gtk::Box,
    title: gtk::Label,
    text: gtk::Label,
    progress: gtk::ProgressBar,
    tasks: gtk::Box,
    hint: gtk::Label,
    place: gtk::Label,
    space: gtk::Label,
    usage: gtk::ProgressBar,
    open: gtk::Button,
    change: gtk::Button,
}

pub fn build(app: &Rc<App>) -> Live {
    let root = column(14.0);
    root.add_css_class("page");

    let words = column(4.0);
    let title = paragraph("", &["title"]);
    let text = paragraph("", &["dim"]);
    text.set_lines(3);
    text.set_ellipsize(gtk::pango::EllipsizeMode::End);
    words.append(&title);
    words.append(&text);
    root.append(&words);
    let progress = gtk::ProgressBar::new();
    root.append(&progress);
    // Shows that something is going on while nobody knows yet how much there is to do.
    let waiting = Rc::downgrade(app);
    glib::timeout_add_local(
        Duration::from_millis(100),
        glib::clone!(
            #[weak]
            progress,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                let Some(app) = waiting.upgrade() else { return glib::ControlFlow::Break };
                if app.running.borrow().as_ref().is_some_and(|running| running.total == 0) {
                    progress.pulse();
                }
                glib::ControlFlow::Continue
            }
        ),
    );

    let terminal = column(0.0);
    terminal.add_css_class("terminal");
    terminal.set_overflow(gtk::Overflow::Hidden);
    let tasks = column(4.0);
    tasks.add_css_class("tasks");
    terminal.append(&tasks);
    let hint = paragraph("Everything gitup does is written down here", &["dim"]);
    hint.set_halign(gtk::Align::Center);
    let layers = gtk::Overlay::builder().child(&log(app)).vexpand(true).build();
    layers.add_overlay(&hint);
    terminal.append(&layers);
    root.append(&terminal);

    let place_card = card(8.0);
    let row = line(12.0);
    row.append(&icon("drive"));
    let words = column(2.0);
    words.set_hexpand(true);
    let place = label("", &[]);
    place.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let space = label("", &["caption"]);
    words.append(&place);
    words.append(&space);
    row.append(&words);
    let opened = Rc::clone(app);
    let open = button("folder", "Open", &[], move || {
        if let Some(path) = opened.destination() {
            opened.open_folder(&path);
        }
    });
    row.append(&open);
    let chooser = Rc::clone(app);
    let change = text_button("Change", &[], move || sheets::choose_destination(&chooser));
    row.append(&change);
    place_card.append(&row);
    let usage = gtk::ProgressBar::builder().css_classes(["usage"]).build();
    place_card.append(&usage);
    root.append(&place_card);

    Live { root, title, text, progress, tasks, hint, place, space, usage, open, change }
}

fn log(app: &Rc<App>) -> gtk::ScrolledWindow {
    let view = gtk::TextView::builder()
        .buffer(&app.log)
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(px(14.0))
        .right_margin(px(14.0))
        .top_margin(px(12.0))
        .bottom_margin(px(12.0))
        .pixels_below_lines(px(3.0))
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    // Follows new lines, except while the user is reading further up.
    let follow = Rc::new(Cell::new(true));
    let position = scroller.vadjustment();
    let following = Rc::clone(&follow);
    position.connect_value_changed(move |position| {
        following.set(position.value() + position.page_size() >= position.upper() - 24.0);
    });
    position.connect_changed(move |position| {
        if follow.get() {
            position.set_value(position.upper() - position.page_size());
        }
    });
    scroller
}

pub fn update(app: &Rc<App>) {
    let view = app.view.borrow();
    let Some(view) = &*view else { return };
    let live = &view.overview;

    let headline = headline(app);
    live.title.set_label(&headline.title);
    live.text.set_label(&headline.text);
    live.text.set_visible(!headline.text.is_empty());
    if headline.bad {
        live.title.add_css_class("bad")
    } else {
        live.title.remove_css_class("bad")
    }
    live.hint.set_visible(app.log.char_count() == 0);

    let running = app.running.borrow();
    live.progress.set_visible(running.is_some());
    live.change.set_sensitive(running.is_none());
    let active = running.as_ref().map(|running| &running.active).filter(|active| !active.is_empty());
    live.tasks.set_visible(active.is_some());
    if let Some(running) = running.as_ref().filter(|running| running.total > 0) {
        live.progress.set_fraction(running.done as f64 / running.total as f64);
    }
    // Updates arrive many times per second, so the lines are reused.
    let mut lines = live.tasks.first_child();
    for (repo, text) in active.into_iter().flatten() {
        let text = format!("{repo}  {text}");
        if let Some(line) = lines.and_downcast_ref::<gtk::Label>() {
            line.set_label(&text);
            lines = line.next_sibling();
        } else {
            live.tasks.append(&label(&text, &["accent"]));
            lines = None;
        }
    }
    while let Some(line) = lines {
        lines = line.next_sibling();
        live.tasks.remove(&line);
    }
    // The numbers settle once the job is over.
    if running.is_none() || live.place.label().is_empty() {
        update_place(app, live);
    }
}

fn update_place(app: &Rc<App>, live: &Live) {
    let Some(destination) = app.destination() else {
        live.place.set_label("No folder chosen yet");
        live.space.set_label("Any folder or drive will do");
        live.usage.set_visible(false);
        live.open.set_visible(false);
        live.change.set_label("Choose");
        return;
    };
    live.change.set_label("Change");
    live.open.set_visible(destination.is_dir());
    live.place.set_label(&paths::display(&destination));
    let mut words = Vec::new();
    let versions = app.versions.borrow().len();
    if versions > 0 {
        words.push(format!(
            "{} using {}",
            count(versions, "version", "versions"),
            human_size(app.used.get())
        ));
    }
    // The folder itself may not exist before the first backup.
    let space = destination.ancestors().find(|path| path.is_dir()).and_then(disk_space);
    live.usage.set_visible(space.is_some());
    if let Some((free, total)) = space {
        words.push(format!("{} of {} free", human_size(free), human_size(total)));
        let used = 1.0 - free as f64 / total.max(1) as f64;
        live.usage.set_fraction(used);
        if used > 0.95 { live.usage.add_css_class("full") } else { live.usage.remove_css_class("full") }
    }
    live.space.set_label(&words.join("  ·  "));
}

fn headline(app: &Rc<App>) -> Headline {
    if let Some(running) = &*app.running.borrow() {
        let text = match running.total {
            0 => "You can close the window. gitup keeps working and tells you when it is done".into(),
            total => format!("{} of {total}", running.done),
        };
        return Headline::good(running.text.clone(), text);
    }
    if let Some(headline) = &*app.headline.borrow() {
        return headline.clone();
    }
    match app.next_step() {
        Step::SignIn => {
            return Headline::good(
                "Welcome to gitup",
                "Sign in to GitHub to begin. The login is for gitup only, nothing else on this computer uses it",
            );
        }
        Step::ChooseFolder => {
            return Headline::good("Where should backups go?", "Choose a folder or a drive");
        }
        Step::Backup | Step::Cancel => {}
    }
    if let Some(plan) = &*app.plan.borrow() {
        let settings = app.settings.borrow();
        let changed: Vec<_> = plan
            .repos
            .iter()
            .filter(|repo| repo.needs_backup() && !settings.excluded(&repo.name))
            .map(|repo| repo.name.as_str())
            .collect();
        if !changed.is_empty() {
            let verb = if changed.len() == 1 { "needs" } else { "need" };
            let title = format!("{} {verb} a backup", count(changed.len(), "repository", "repositories"));
            return Headline::good(title, changed.join(", "));
        }
    }
    match app.versions.borrow().last() {
        Some(version) => {
            let manifest = &version.manifest;
            let seconds = jiff::Timestamp::now().as_second() - manifest.created_at.as_second();
            Headline::good(
                format!("Last backup {}", ago(seconds)),
                format!(
                    "Version {} with {}",
                    manifest.version,
                    count(manifest.repositories.len(), "repository", "repositories")
                ),
            )
        }
        None => Headline::good("Ready for the first backup", "Later backups only save what has changed"),
    }
}
