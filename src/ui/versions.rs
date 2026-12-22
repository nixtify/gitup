//! Everything that has been saved so far.

use std::{path::PathBuf, rc::Rc};

use gtk::prelude::*;
use jiff::tz::TimeZone;

use super::{
    App, Done, Headline, Task, sheets,
    widgets::{background, beside, button, card, clear, column, icon_button, label, line, paragraph},
};
use crate::{
    backup::{self, Event, Level, store, store::Version},
    config::Layout,
    util::{count, human_size},
};

pub fn fill(app: &Rc<App>, content: &gtk::Box) {
    clear(content);
    content.append(&label("Versions", &["title"]));
    let versions = app.versions.borrow();
    if versions.is_empty() {
        content.append(&paragraph("Your backups will show up here.", &["dim"]));
        return;
    }
    let keep = match app.settings.borrow().keep_versions {
        0 => "gitup keeps all of them".to_owned(),
        1 => "gitup keeps only the newest one".to_owned(),
        keep => format!("gitup keeps the newest {keep}"),
    };
    content.append(&paragraph(
        &format!(
            "{} using {}. Whatever stays the same is stored only once. {keep}.",
            count(versions.len(), "version", "versions"),
            human_size(app.used.get())
        ),
        &["dim"],
    ));
    for version in versions.iter().rev() {
        content.append(&entry(app, version));
    }
}

fn entry(app: &Rc<App>, version: &Version) -> gtk::Box {
    let manifest = &version.manifest;
    let entry = card(10.0);
    let words = column(2.0);
    words.set_hexpand(true);
    words.append(&label(&format!("Version {}", manifest.version), &["heading"]));
    let created = manifest.created_at.to_zoned_datetime(TimeZone::system());
    words.append(&label(&created.strftime("%A, %-d %B %Y, %H:%M").to_string(), &["caption"]));
    let mut facts = vec![count(manifest.repositories.len(), "repository", "repositories")];
    for (state, word) in [
        (store::State::New, "new"),
        (store::State::Updated, "changed"),
        (store::State::Kept, "gone from GitHub"),
        (store::State::Stale, "failed"),
    ] {
        match manifest.count(state) {
            0 => {}
            number => facts.push(format!("{number} {word}")),
        }
    }
    facts.push(human_size(manifest.size()));
    facts.push(
        match manifest.layout {
            Layout::Folder => "folders",
            Layout::Zip => "ZIP files",
            Layout::Single => "one ZIP file",
        }
        .into(),
    );
    words.append(&paragraph(&facts.join("  ·  "), &["caption"]));
    let row = line(12.0);

    let (opened, path) = (Rc::clone(app), version.path.clone());
    row.append(&icon_button("folder", "Open folder", move || opened.open_folder(&path)));
    let (checked, target) = (Rc::clone(app), version.clone());
    let verify_button =
        icon_button("verify", "Check every file for damage", move || verify(&checked, &target));
    row.append(&verify_button);
    let (deleted, target) = (Rc::clone(app), version.clone());
    let delete_button =
        icon_button("delete", "Delete this version", move || confirm_delete(&deleted, &target));
    row.append(&delete_button);
    let (restored, target) = (Rc::clone(app), version.clone());
    let restore_button = button("restore", "Restore", &[], move || sheets::restore(&restored, &target));
    row.append(&restore_button);
    for button in [verify_button, delete_button, restore_button] {
        button.set_sensitive(!app.is_running());
    }
    entry.append(&beside(&words, &row));
    entry
}

fn verify(app: &Rc<App>, version: &Version) {
    let Some(cancel) = app.begin(Task::Verify) else { return };
    let version = version.clone();
    app.work(&cancel, move |cancel, events| {
        let label = format!("Version {}", version.manifest.version);
        let text = format!("Checking version {}", version.manifest.version);
        let problems = store::verify(&version, cancel, &|done, total| {
            events(Event::Progress { text: text.clone(), done, total });
        })?;
        for problem in &problems {
            events(Event::Log { level: Level::Error, repo: None, text: problem.clone() });
        }
        Ok(Done::Told(if problems.is_empty() {
            let text = format!("{label} is intact");
            events(Event::Log { level: Level::Success, repo: None, text: text.clone() });
            Headline::good(text, "Every file is exactly as it was saved")
        } else {
            let found = count(problems.len(), "problem", "problems");
            Headline::bad(format!("{label} is damaged"), format!("{found} found. The log has the details"))
        }))
    });
}

pub fn restore(app: &Rc<App>, version: &Version, names: Vec<String>, folder: PathBuf) {
    let Some(cancel) = app.begin(Task::Restore) else { return };
    let version = version.clone();
    app.work(&cancel, move |cancel, events| {
        let total = names.len();
        for (done, name) in names.iter().enumerate() {
            events(Event::Progress { text: format!("Restoring {name}"), done, total });
            let target = backup::restore(&version, name, &folder, cancel)?;
            let text = format!("Restored to {}", target.display());
            events(Event::Log { level: Level::Success, repo: Some(name.clone()), text });
        }
        let title = format!("{} restored", count(total, "repository", "repositories"));
        Ok(Done::Told(Headline::good(title, format!("You find them in {}", folder.display()))))
    });
}

fn confirm_delete(app: &Rc<App>, version: &Version) {
    let title = format!("Delete version {}?", version.manifest.version);
    let text = "Other versions stay complete. This cannot be undone.";
    let (chosen, version) = (Rc::clone(app), version.clone());
    sheets::confirm(app, &title, text, "Delete", move || {
        let (app, version) = (Rc::clone(&chosen), version.clone());
        let label = version.label();
        let work = move || {
            let destination = version.path.parent().unwrap_or(&version.path);
            let _lock = store::lock(destination)?;
            store::delete(&version)
        };
        background(work, move |result| {
            match result {
                Ok(()) => app.write(Level::Info, None, &format!("Deleted {label}")),
                Err(error) => app.write(Level::Error, None, &format!("{error:#}")),
            }
            // What counts as a change depends on the latest version.
            app.plan.replace(None);
            app.reload_versions();
        });
    });
}
