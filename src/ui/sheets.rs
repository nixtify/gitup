//! Small panels on top of the page: signing in, choosing a folder, asking before deleting.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::Result;
use gtk::{gio, glib, prelude::*};
use rustix::fs::Access;

use super::{
    App, versions,
    widgets::{
        background, button, card, clear, column, copy_text, icon, label, line, paragraph, px, scrolled,
        separator, text_button,
    },
};
use crate::{
    accounts,
    backup::{Level, store::Version},
    login, paths,
    util::{self, Cancel, disk_space, human_size},
};

const TOKEN_URL: &str = "https://github.com/settings/tokens/new?scopes=repo,read:org&description=gitup";

fn sheet(title: &str, width: f32) -> gtk::Box {
    let sheet = column(14.0);
    sheet.add_css_class("sheet");
    sheet.set_size_request(px(width), -1);
    sheet.append(&label(title, &["heading"]));
    sheet
}

fn buttons(sheet: &gtk::Box) -> gtk::Box {
    let row = line(8.0);
    row.set_halign(gtk::Align::End);
    row.set_margin_top(px(4.0));
    sheet.append(&row);
    row
}

fn cancel_button(app: &Rc<App>) -> gtk::Button {
    let app = Rc::clone(app);
    text_button("Cancel", &["ghost"], move || {
        app.close_sheet();
    })
}

pub fn confirm(app: &Rc<App>, title: &str, text: &str, action: &str, confirmed: impl Fn() + 'static) {
    let sheet = sheet(title, 380.0);
    sheet.append(&paragraph(text, &["dim"]));
    let row = buttons(&sheet);
    row.append(&cancel_button(app));
    let closing = Rc::clone(app);
    row.append(&text_button(action, &["danger"], move || {
        closing.close_sheet();
        confirmed();
    }));
    app.open_sheet(&sheet);
}

// Signing in

/// Brings the panel back after it made room for the browser.
type ComeBack = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

pub fn sign_in(app: &Rc<App>) {
    let sheet = sheet("Sign in to GitHub", 440.0);
    let body = column(14.0);
    sheet.append(&body);
    let cancel = Cancel::default();
    let stopping = cancel.clone();
    sheet.connect_unrealize(move |_| stopping.cancel());
    offer(app, &body, &cancel, None);
    app.open_sheet(&sheet);
}

fn offer(app: &Rc<App>, body: &gtk::Box, cancel: &Cancel, problem: Option<&str>) {
    clear(body);
    if let Some(problem) = problem {
        body.append(&paragraph(problem, &["notice"]));
    }
    body.append(&paragraph(
        "This login is only for gitup. Git, the GitHub CLI and everything else keep theirs.",
        &["dim"],
    ));
    let (starting, page, stop) = (Rc::clone(app), body.clone(), cancel.clone());
    body.append(&button("browser", "Continue in the browser", &["primary"], move || {
        ask_browser(&starting, &page, &stop);
    }));
    body.append(&separator());
    body.append(&paragraph("Or paste a personal access token:", &["caption"]));
    let row = line(8.0);
    let entry = gtk::PasswordEntry::builder().hexpand(true).placeholder_text("ghp_…").build();
    row.append(&entry);
    let (adding, page, stop, typed) = (Rc::clone(app), body.clone(), cancel.clone(), entry.clone());
    let use_token = move || {
        let token = typed.text().trim().to_owned();
        if !token.is_empty() {
            keep_token(&adding, &page, &stop, token);
        }
    };
    let pressed = use_token.clone();
    entry.connect_activate(move |_| pressed());
    row.append(&button("key", "Use token", &[], use_token));
    body.append(&row);
    let row = buttons(body);
    let opening = Rc::clone(app);
    row.append(&text_button("Create a token", &["ghost"], move || {
        // The user has to come back by hand, because nobody can tell when a token is copied.
        opening.open_uri(TOKEN_URL);
    }));
    row.append(&cancel_button(app));
}

fn waiting(app: &Rc<App>, body: &gtk::Box, text: &str) {
    clear(body);
    body.append(&paragraph(text, &["dim"]));
    let cancel = cancel_button(app);
    buttons(body).append(&cancel);
    cancel.grab_focus();
}

fn ask_browser(app: &Rc<App>, body: &gtk::Box, cancel: &Cancel) {
    waiting(app, body, "Asking GitHub for a code…");
    let (sender, codes) = async_channel::unbounded::<String>();
    // Set while the panel is out of the way of the browser.
    let aside: ComeBack = Rc::default();
    let (showing, page, hidden) = (Rc::clone(app), body.clone(), Rc::clone(&aside));
    glib::spawn_future_local(async move {
        while let Ok(code) = codes.recv().await {
            show_code(&showing, &page, &code, &hidden);
        }
    });
    let stop = cancel.clone();
    let work = move || {
        let on_code = |code| {
            let _ = sender.send_blocking(code);
        };
        login::browser(&on_code, &stop)
    };
    let (app, page, cancel) = (Rc::clone(app), body.clone(), cancel.clone());
    background(work, move |result| {
        if cancel.is_cancelled() {
            return;
        }
        if let Some(back) = aside.take() {
            back();
        }
        match result {
            Ok(token) => keep_token(&app, &page, &cancel, token),
            Err(error) => offer(&app, &page, &cancel, Some(&format!("{error:#}"))),
        }
    });
}

fn show_code(app: &Rc<App>, body: &gtk::Box, code: &str, aside: &ComeBack) {
    clear(body);
    body.append(&paragraph("GitHub will ask for this code:", &["dim"]));
    let shown = label(code, &["code"]);
    shown.set_selectable(true);
    shown.set_xalign(0.5);
    body.append(&shown);
    let (opening, code, aside) = (Rc::clone(app), code.to_owned(), Rc::clone(aside));
    let open = button("copy", "Copy code and open the browser", &["primary"], move || {
        copy_text(&code);
        if opening.launch(login::DEVICE_URL).is_ok() {
            aside.borrow_mut().get_or_insert_with(|| Box::new(opening.step_aside()));
        }
    });
    body.append(&open);
    let words =
        format!("Enter it at {}. gitup comes back by itself once you have confirmed.", login::DEVICE_URL);
    let words = paragraph(&words, &["caption"]);
    words.set_selectable(true);
    body.append(&words);
    buttons(body).append(&cancel_button(app));
    open.grab_focus();
}

fn keep_token(app: &Rc<App>, body: &gtk::Box, cancel: &Cancel, token: String) {
    waiting(app, body, "Checking the login…");
    let (app, body, cancel) = (Rc::clone(app), body.clone(), cancel.clone());
    let work = move || accounts::add(&token);
    app.clone().with_keyring(work, move |result| match result {
        Ok(account) => {
            app.write(Level::Success, None, &format!("Signed in as {}", account.login));
            if let Some(problem) = accounts::shortcoming(&account) {
                app.write(Level::Warning, None, problem);
            }
            app.close_sheet();
            app.reload_accounts();
        }
        Err(error) => offer(&app, &body, &cancel, Some(&format!("{error:#}"))),
    });
}

// Choosing a folder

/// A disk, stick or network share that can be written to.
struct Drive {
    path: PathBuf,
    free: u64,
    total: u64,
}

fn drives() -> Vec<Drive> {
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut found: Vec<Drive> = mount_points(&mounts)
        .into_iter()
        .filter(|path| rustix::fs::access(path, Access::WRITE_OK | Access::EXEC_OK).is_ok())
        .filter_map(|path| {
            let (free, total) = disk_space(&path)?;
            Some(Drive { path, free, total })
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

/// Leaves out everything that belongs to the system rather than to the user.
fn mount_points(mounts: &str) -> Vec<PathBuf> {
    const NETWORK: [&str; 6] = ["nfs", "nfs4", "cifs", "smb3", "fuse.sshfs", "fuse.rclone"];
    const SYSTEM: [&str; 11] =
        ["/boot", "/efi", "/nix", "/usr", "/var", "/etc", "/tmp", "/snap", "/dev", "/sys", "/proc"];
    util::mounts(mounts)
        .filter_map(|(source, path, kind)| {
            let real = source.starts_with("/dev/") || NETWORK.contains(&kind);
            let system = path == Path::new("/") || SYSTEM.iter().any(|folder| path.starts_with(folder));
            (real && !system && !path.is_file()).then_some(path)
        })
        .collect()
}

pub fn choose_destination(app: &Rc<App>) {
    let app = Rc::clone(app);
    // A sleeping drive or a lost network share can take its time.
    background(drives, move |drives| {
        let sheet = sheet("Where should backups go?", 480.0);
        let list = column(8.0);
        let home = paths::home().join("Backups/gitup");
        list.append(&place(&app, "folder", &paths::display(&home), "In your home folder", home));
        for drive in drives {
            let words = format!("{} of {} free", human_size(drive.free), human_size(drive.total));
            list.append(&place(
                &app,
                "drive",
                &paths::display(&drive.path),
                &words,
                drive.path.join("gitup"),
            ));
        }
        sheet.append(&list);
        sheet.append(&paragraph(
            "On a drive, gitup uses a folder of its own. A drive appears here once it is mounted.",
            &["caption"],
        ));
        let row = buttons(&sheet);
        row.append(&cancel_button(&app));
        let choosing = Rc::clone(&app);
        row.append(&button("folder", "Other folder", &["primary"], move || {
            let app = Rc::clone(&choosing);
            choosing.pick_folder("Backup folder", move |path| {
                app.close_sheet();
                app.set_destination(&path);
            });
        }));
        app.open_sheet(&sheet);
    });
}

fn place(app: &Rc<App>, symbol: &str, title: &str, text: &str, path: PathBuf) -> gtk::Button {
    let content = line(12.0);
    content.append(&icon(symbol));
    let words = column(0.0);
    words.append(&label(title, &[]));
    words.append(&label(text, &["caption"]));
    words.set_margin_top(px(6.0));
    words.set_margin_bottom(px(6.0));
    content.append(&words);
    let button = gtk::Button::builder().child(&content).build();
    let app = Rc::clone(app);
    button.connect_clicked(move |_| {
        app.close_sheet();
        app.set_destination(&path);
    });
    button
}

// Restoring

pub fn restore(app: &Rc<App>, version: &Version) {
    let sheet = sheet(&format!("Restore from version {}", version.manifest.version), 480.0);
    sheet.append(&paragraph(
        "Each repository becomes an ordinary working folder. Nothing is overwritten and nothing is sent to GitHub.",
        &["dim"],
    ));
    let list = column(4.0);
    let mut checks = Vec::new();
    for entry in &version.manifest.repositories {
        let check = gtk::CheckButton::builder().label(&entry.name).build();
        list.append(&check);
        checks.push((entry.name.clone(), check));
    }
    let scroller = scrolled(&list);
    scroller.set_propagate_natural_height(true);
    scroller.set_max_content_height(px(280.0));
    let frame = card(0.0);
    frame.append(&scroller);
    sheet.append(&frame);

    let row = buttons(&sheet);
    let checks = Rc::new(checks);
    let all = Rc::clone(&checks);
    row.append(&text_button("All", &["ghost"], move || {
        let every = all.iter().all(|(_, check)| check.is_active());
        all.iter().for_each(|(_, check)| check.set_active(!every));
    }));
    row.append(&cancel_button(app));
    let (choosing, version, chosen) = (Rc::clone(app), version.clone(), Rc::clone(&checks));
    let go = button("folder", "Choose folder", &["primary"], move || {
        let names: Vec<String> =
            chosen.iter().filter(|(_, check)| check.is_active()).map(|(name, _)| name.clone()).collect();
        let (app, version) = (Rc::clone(&choosing), version.clone());
        choosing.pick_folder("Restore into", move |path| {
            app.close_sheet();
            versions::restore(&app, &version, names, path);
        });
    });
    go.set_sensitive(false);
    for (_, check) in &*checks {
        let (go, checks) = (go.clone(), Rc::downgrade(&checks));
        check.connect_toggled(move |_| {
            let any =
                checks.upgrade().is_some_and(|checks| checks.iter().any(|(_, check)| check.is_active()));
            go.set_sensitive(any);
        });
    }
    row.append(&go);
    app.open_sheet(&sheet);
}

// Other programs

impl App {
    fn pick_folder(self: &Rc<Self>, title: &str, chosen: impl FnOnce(PathBuf) + 'static) {
        let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
        if let Some(start) = self.destination().filter(|path| path.is_dir()) {
            dialog.set_initial_folder(Some(&gio::File::for_path(start)));
        }
        let back = self.step_aside();
        let app = Rc::clone(self);
        dialog.select_folder(self.parent_window().as_ref(), gio::Cancellable::NONE, move |result| {
            back();
            match result {
                Ok(folder) => match folder.path() {
                    Some(path) => chosen(path),
                    None => app.write(Level::Error, None, "This place is not a folder on this computer"),
                },
                Err(error) if error.matches(gtk::DialogError::Dismissed) => {}
                Err(error) => {
                    app.write(Level::Error, None, &format!("Cannot open the folder dialog: {error}"))
                }
            }
        });
    }

    /// Opens a folder and gets out of its way.
    pub(super) fn open_folder(&self, path: &Path) {
        let uri = gio::File::for_path(path).uri();
        self.open_uri(&uri);
    }

    /// Opens something in another program. The floating panel would cover it, so it closes.
    fn open_uri(&self, uri: &str) {
        if self.launch(uri).is_ok() && self.is_overlay() {
            self.close();
        }
    }

    fn launch(&self, uri: &str) -> Result<()> {
        let context = gio::AppLaunchContext::new();
        if std::env::var_os("APPDIR").is_some() {
            // Set by the AppImage for its own GTK, and wrong for every other program.
            ["GSETTINGS_SCHEMA_DIR", "GDK_PIXBUF_MODULE_FILE", "GTK_EXE_PREFIX"]
                .into_iter()
                .for_each(|name| context.unsetenv(name));
        }
        gio::AppInfo::launch_default_for_uri(uri, Some(&context)).inspect_err(|error| {
            self.write(Level::Error, None, &format!("Cannot open {uri}: {error}"));
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_places_for_the_user_are_offered() {
        let mounts = "/dev/sda2 / ext4 rw 0 0\n\
                      /dev/sda1 /boot vfat rw 0 0\n\
                      /dev/sda2 /nix/store ext4 ro 0 0\n\
                      tmpfs /run tmpfs rw 0 0\n\
                      /dev/sdb1 /run/media/me/My\\040Drive exfat rw 0 0\n\
                      nas:/data /mnt/nas nfs4 rw 0 0\n";
        assert_eq!(mount_points(mounts), [Path::new("/run/media/me/My Drive"), Path::new("/mnt/nas")]);
    }
}
