//! Which repositories are saved, how, and what makes them large.

use std::{collections::BTreeMap, rc::Rc};

use gtk::prelude::*;

use super::{
    App, Task,
    widgets::{button, card, clear, column, label, line, paragraph, px, segments, text_button, toggle},
};
use crate::{
    backup::store::{LargeFile, Skipped, State},
    config::{Branches, Content},
    util::{count, human_size},
};

const FILES_SHOWN: usize = 12;

#[derive(Default)]
struct Row {
    name: String,
    state: Option<State>,
    facts: Vec<&'static str>,
    changes: Vec<&'static str>,
    description: Option<String>,
    size: u64,
    /// GitHub's own estimate, until there is a copy to measure.
    estimated: bool,
    since: Option<u32>,
    error: Option<String>,
    /// Every branch on GitHub.
    branches: Vec<String>,
    largest: Vec<LargeFile>,
    skipped: Vec<Skipped>,
}

/// Puts together what the last check, the latest version and the settings know.
fn rows(app: &App) -> Vec<Row> {
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let mut row = |name: &str, fill: &dyn Fn(&mut Row)| {
        let row = rows.entry(name.to_lowercase()).or_default();
        row.name = name.into();
        fill(row);
    };
    if let Some(version) = app.versions.borrow().last() {
        for entry in &version.manifest.repositories {
            row(&entry.name, &|row| {
                row.state = matches!(entry.state, State::Kept | State::Stale).then_some(entry.state);
                row.size = entry.size;
                row.since = Some(entry.since);
                row.error.clone_from(&entry.error);
                row.branches.clone_from(&entry.branches);
                row.largest.clone_from(&entry.largest);
                row.skipped.clone_from(&entry.skipped);
            });
        }
    }
    let facts = |private: bool, fork: bool, archived: bool| {
        [(private, "private"), (fork, "fork"), (archived, "archived")]
            .into_iter()
            .filter_map(|(is, word)| is.then_some(word))
            .collect::<Vec<_>>()
    };
    if let Some(plan) = &*app.plan.borrow() {
        for repo in &plan.repos {
            row(&repo.name, &|row| {
                row.state = (repo.state != State::Unchanged).then_some(repo.state);
                row.facts = facts(repo.private, repo.fork, repo.archived);
                if !repo.branches.is_empty() {
                    row.branches.clone_from(&repo.branches);
                }
                row.changes.clone_from(&repo.changes);
                row.description.clone_from(&repo.description);
                row.error.clone_from(&repo.error);
                if row.since.is_none() {
                    (row.size, row.estimated) = (repo.size_hint, true);
                }
            });
        }
        for repo in &plan.excluded {
            row(&repo.full_name, &|row| {
                row.facts = facts(repo.private, repo.fork, repo.archived);
                row.description.clone_from(&repo.description);
                (row.size, row.estimated) = (repo.size * 1000, true);
            });
        }
    }
    for (name, _) in app.settings.borrow().repos.iter().filter(|(_, rule)| rule.exclude) {
        row(name, &|row| row.state = None);
    }
    rows.into_values().collect()
}

pub fn fill(app: &Rc<App>, content: &gtk::Box) {
    clear(content);
    let rows = Rc::new(rows(app));
    content.append(&label("Repositories", &["title"]));
    if rows.is_empty() {
        content.append(&paragraph("gitup has not looked at your repositories yet.", &["dim"]));
        let start = Rc::clone(app);
        let check = button("refresh", "Load repositories", &["primary"], move || start.start(Task::Check));
        check.set_halign(gtk::Align::Start);
        check.set_sensitive(!app.accounts.borrow().is_empty() && !app.is_running());
        content.append(&check);
        return;
    }

    let search =
        gtk::Entry::builder().placeholder_text("Search").hexpand(true).text(&*app.search.borrow()).build();
    let bar = line(8.0);
    bar.append(&search);
    for (text, exclude) in [("All", false), ("None", true)] {
        let (chosen, shown) = (Rc::clone(app), Rc::clone(&rows));
        let button = text_button(text, &[], move || {
            let needle = chosen.search.borrow().to_lowercase();
            chosen.change(|settings| {
                for row in shown.iter().filter(|row| row.name.to_lowercase().contains(&needle)) {
                    settings.set_rule(&row.name, |rule| rule.exclude = exclude);
                }
            });
            chosen.refresh();
        });
        button.set_tooltip_text(Some(if exclude {
            "Leave all of these out"
        } else {
            "Back up all of these"
        }));
        bar.append(&button);
    }
    content.append(&bar);

    let summary = label("", &["caption"]);
    content.append(&summary);
    let list = column(2.0);
    content.append(&list);
    let show = {
        let (app, rows) = (Rc::clone(app), Rc::clone(&rows));
        move || {
            clear(&list);
            let needle = app.search.borrow().to_lowercase();
            let shown: Vec<_> = rows.iter().filter(|row| row.name.to_lowercase().contains(&needle)).collect();
            let size: u64 = shown.iter().map(|row| row.size).sum();
            summary.set_label(&format!(
                "{}  ·  {}  ·  Click one for details",
                count(shown.len(), "repository", "repositories"),
                human_size(size)
            ));
            for index in 0..rows.len() {
                if rows[index].name.to_lowercase().contains(&needle) {
                    list.append(&item(&app, &rows, index));
                }
            }
        }
    };
    show();
    let searched = Rc::clone(app);
    search.connect_changed(move |search| {
        searched.search.replace(search.text().trim().to_owned());
        show();
    });
}

fn item(app: &Rc<App>, rows: &Rc<Vec<Row>>, index: usize) -> gtk::Box {
    let row = &rows[index];
    let item = column(0.0);
    item.add_css_class("item");

    let head = line(12.0);
    let words = line(8.0);
    words.set_hexpand(true);
    let name = label("", &[]);
    let (owner, short) = row.name.split_once('/').unwrap_or(("", &row.name));
    name.set_markup(&format!(
        "<span alpha=\"65%\">{}/</span><b>{}</b>",
        gtk::glib::markup_escape_text(owner),
        gtk::glib::markup_escape_text(short)
    ));
    words.append(&name);
    if let Some(state) = row.state {
        let (class, text) = match state {
            State::New => ("new", "new"),
            State::Updated => ("updated", "changed"),
            State::Kept => ("kept", "gone from GitHub"),
            State::Stale => ("stale", "failed"),
            State::Unchanged => ("", ""),
        };
        words.append(&badge(text, class));
    }
    for fact in &row.facts {
        words.append(&badge(fact, ""));
    }
    head.append(&words);
    if row.size > 0 {
        let about = if row.estimated { "~" } else { "" };
        head.append(&label(&format!("{about}{}", human_size(row.size)), &["caption"]));
    }
    let (switched, full) = (Rc::clone(app), row.name.clone());
    let include = toggle(!app.settings.borrow().excluded(&row.name), move |on| {
        switched.change(|settings| settings.set_rule(&full, |rule| rule.exclude = !on));
        super::overview::update(&switched);
    });
    include.set_tooltip_text(Some("Back up this repository"));
    include.set_valign(gtk::Align::Center);
    head.append(&include);
    item.append(&head);

    let more = gtk::Revealer::builder().transition_duration(120).build();
    item.append(&more);
    // The details cost more than the row itself, so they wait until somebody asks.
    let click = gtk::GestureClick::new();
    let (app, rows, opened) = (Rc::clone(app), Rc::clone(rows), item.clone());
    click.connect_released(move |_, _, _, _| {
        if more.child().is_none() {
            more.set_child(Some(&details(&app, &rows[index])));
        }
        let open = !more.reveals_child();
        more.set_reveal_child(open);
        if open { opened.add_css_class("open") } else { opened.remove_css_class("open") }
    });
    words.add_controller(click);
    words.set_cursor_from_name(Some("pointer"));
    item
}

fn badge(text: &str, class: &str) -> gtk::Label {
    let badge = gtk::Label::builder().label(text).css_classes(["badge"]).valign(gtk::Align::Center).build();
    if !class.is_empty() {
        badge.add_css_class(class);
    }
    badge
}

fn details(app: &Rc<App>, row: &Row) -> gtk::Box {
    let details = column(10.0);
    details.set_margin_top(px(8.0));
    details.set_margin_bottom(px(6.0));
    if let Some(description) = row.description.as_ref().filter(|text| !text.is_empty()) {
        details.append(&paragraph(description, &["dim"]));
    }
    if let Some(error) = &row.error {
        let notice = paragraph(error, &["notice"]);
        notice.set_selectable(true);
        details.append(&notice);
    }
    if !row.changes.is_empty() {
        details.append(&paragraph(&format!("Changed: {}", row.changes.join(", ")), &["caption"]));
    }
    if let Some(since) = row.since {
        details.append(&paragraph(&format!("This copy is from version {since}"), &["caption"]));
    }

    let rule = app.settings.borrow().repos.get(&row.name).and_then(|rule| rule.content);
    let chosen = match rule {
        None => 0,
        Some(Content::Full) => 1,
        Some(Content::Source) => 2,
    };
    let picker = branch_picker(app, row);
    picker.set_visible(app.settings.borrow().content_for(&row.name) == Content::Full);
    let (changing, name, branches) = (Rc::clone(app), row.name.clone(), picker.clone());
    details.append(&segments(&["As in settings", "Full history", "Current files"], chosen, move |index| {
        let content = [None, Some(Content::Full), Some(Content::Source)][index];
        changing.change(|settings| settings.set_rule(&name, |rule| rule.content = content));
        branches.set_visible(changing.settings.borrow().content_for(&name) == Content::Full);
    }));
    details.append(&picker);

    if !row.largest.is_empty() {
        details.append(&label("Largest files in its history", &["section"]));
        details.append(&files(row.largest.iter().map(|file| (file.path.as_str(), file.size, ""))));
    }
    if !row.skipped.is_empty() {
        details
            .append(&label(&format!("{} left out", count(row.skipped.len(), "file", "files")), &["section"]));
        details.append(&files(
            row.skipped.iter().map(|file| (file.path.as_str(), file.size, file.reason.as_str())),
        ));
    }
    details
}

fn branch_picker(app: &Rc<App>, row: &Row) -> gtk::Box {
    let picker = column(8.0);
    picker.append(&label("Branches", &["section"]));
    let rule = app.settings.borrow().repos.get(&row.name).and_then(|rule| rule.branches.clone());
    let list = card(0.0);
    list.set_visible(matches!(rule, Some(Branches::Only(_))));

    let mut names = row.branches.clone();
    // Chosen earlier, but gone from GitHub since then.
    if let Some(Branches::Only(chosen)) = &rule {
        names.extend(chosen.iter().filter(|name| !row.branches.contains(name)).cloned());
    }
    if names.is_empty() {
        list.append(&paragraph("Check for changes to see the branches.", &["caption"]));
    } else {
        let words = "Tags always belong to the backup. Branches created later have to be ticked here.";
        list.append(&paragraph(words, &["caption"]));
    }
    let checks: Rc<Vec<(String, gtk::CheckButton)>> = Rc::new(
        names
            .into_iter()
            .map(|name| {
                let active = match &rule {
                    Some(Branches::Only(chosen)) => chosen.contains(&name),
                    // Leaving something out has to be a decision.
                    _ => true,
                };
                (name.clone(), gtk::CheckButton::builder().label(&name).active(active).build())
            })
            .collect(),
    );
    let rows = column(0.0);
    checks.iter().for_each(|(_, check)| rows.append(check));
    if checks.len() > 8 {
        let scroller = gtk::ScrolledWindow::builder()
            .child(&rows)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(px(220.0))
            .build();
        list.append(&scroller);
    } else {
        list.append(&rows);
    }

    let save = {
        let (app, name, checks) = (Rc::clone(app), row.name.clone(), Rc::downgrade(&checks));
        move || {
            let Some(checks) = checks.upgrade() else { return };
            let chosen: Vec<String> =
                checks.iter().filter(|(_, check)| check.is_active()).map(|(name, _)| name.clone()).collect();
            if !chosen.is_empty() {
                app.change(|settings| {
                    settings.set_rule(&name, |rule| rule.branches = Some(Branches::Only(chosen)));
                });
            }
        }
    };
    for (_, check) in &*checks {
        let (save, all) = (save.clone(), Rc::downgrade(&checks));
        check.connect_toggled(move |check| {
            // A backup without any branch would be empty.
            if all.upgrade().is_some_and(|all| all.iter().all(|(_, check)| !check.is_active())) {
                check.set_active(true);
            }
            save();
        });
    }

    let chosen = match rule {
        None => 0,
        Some(Branches::All) => 1,
        Some(Branches::Default) => 2,
        Some(Branches::Only(_)) => 3,
    };
    let (app, name) = (Rc::clone(app), row.name.clone());
    let choices = segments(&["As in settings", "All", "Default branch", "Choose"], chosen, {
        let list = list.clone();
        // Keeps the ticks alive for as long as the buttons exist.
        let checks = Rc::clone(&checks);
        move |index| {
            list.set_visible(index == 3);
            if index == 3 && !checks.is_empty() {
                return save();
            }
            let branches = [None, Some(Branches::All), Some(Branches::Default), None][index].clone();
            app.change(|settings| settings.set_rule(&name, |rule| rule.branches = branches));
        }
    });
    picker.append(&choices);
    picker.append(&list);
    picker
}

fn files<'a>(files: impl Iterator<Item = (&'a str, u64, &'a str)>) -> gtk::Box {
    let list = card(4.0);
    let mut files = files.peekable();
    for (path, size, reason) in files.by_ref().take(FILES_SHOWN) {
        let row = line(12.0);
        let path = label(path, &["caption"]);
        path.set_hexpand(true);
        path.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        row.append(&path);
        if !reason.is_empty() {
            row.append(&label(reason, &["caption"]));
        }
        row.append(&gtk::Label::new(Some(&human_size(size))));
        list.append(&row);
    }
    if files.peek().is_some() {
        list.append(&label(&format!("and {} more", files.count()), &["caption"]));
    }
    list
}
