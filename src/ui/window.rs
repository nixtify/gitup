//! The window in both of its forms: floating above everything, or an ordinary one.

use std::{rc::Rc, time::Duration};

use gtk::{Align, gdk, glib, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use super::{
    App, Page, Step, Task, overview, repositories, settings, sheets, versions,
    widgets::{button, column, icon, icon_button, label, line, px, scrolled, set_narrow},
};
use crate::{config::WindowMode, theme::Theme};

/// Below this width at 100%, the sidebar shows symbols only.
const COMPACT: f32 = 820.0;
/// Below this width at 100%, a page puts controls below their text.
const NARROW: f32 = 600.0;
/// The window can be made this small at 100%, so that it fits into half or a third of a monitor.
const LEAST: (f32, f32) = (520.0, 380.0);

struct Sheet {
    layer: gtk::Overlay,
    content: gtk::Widget,
    width: f32,
}

pub struct View {
    pub window: gtk::ApplicationWindow,
    /// What this window is. The setting may already say something else.
    is_overlay: bool,
    overlay: gtk::Overlay,
    panel: gtk::ScrolledWindow,
    sidebar: gtk::Box,
    stack: gtk::Stack,
    pages: Vec<(Page, gtk::Box)>,
    navigation: Vec<(Page, gtk::ToggleButton)>,
    account: gtk::Button,
    check: gtk::Button,
    step: gtk::Button,
    pub overview: overview::Live,
    /// Sheets that are open, the topmost last.
    sheets: std::cell::RefCell<Vec<Sheet>>,
}

/// Interface size for a monitor. Large ones get larger text, but not proportionally so: they are
/// usually further away and there to show more.
fn automatic_scale(monitor_height: i32) -> f32 {
    (monitor_height as f32 / 1080.0).powf(0.6).clamp(0.9, 2.0)
}

fn wanted_scale(percent: u32, theme: &Theme, monitor_height: i32) -> f32 {
    let base = if percent == 0 { automatic_scale(monitor_height) } else { percent as f32 / 100.0 };
    (base * theme.scale).clamp(0.6, 3.0)
}

/// Size of the panel: about 70% of the monitor, within readable limits, never over its edge.
fn panel_size(width: i32, height: i32, scale: f32) -> (i32, i32) {
    let fit = |available: i32, share: f32, least: f32, most: f32| {
        let wanted = (available as f32 * share).clamp(least * scale, most * scale);
        wanted.min(available as f32 - 32.0).max(1.0) as i32
    };
    (fit(width, 0.7, 860.0, 1700.0), fit(height, 0.76, 600.0, 1100.0))
}

impl App {
    pub(super) fn show(self: &Rc<Self>) {
        if self.view.borrow().is_none() {
            self.build();
        }
        if let Some(view) = &*self.view.borrow() {
            view.window.set_visible(true);
            view.window.present();
        }
    }

    /// Creates the window again, for everything that cannot change while it is open.
    pub(super) fn rebuild(self: &Rc<Self>) {
        if self.view.borrow().is_none() {
            return;
        }
        let app = Rc::clone(self);
        // Later, because the widget that asked for this is still handling its click.
        glib::idle_add_local_once(move || {
            let hold = app.gtk.hold();
            let position = app.position().map(|position| position.value());
            if let Some(view) = app.view.take() {
                view.window.destroy();
            }
            app.show();
            let shown = Rc::clone(&app);
            glib::timeout_add_local_once(Duration::from_millis(100), move || {
                if let (Some(value), Some(position)) = (position, shown.position()) {
                    position.set_value(value);
                }
            });
            drop(hold);
        });
    }

    /// How far the visible page is scrolled.
    fn position(&self) -> Option<gtk::Adjustment> {
        let view = self.view.borrow();
        let page = view.as_ref()?.stack.visible_child()?;
        page.downcast_ref::<gtk::ScrolledWindow>().map(gtk::ScrolledWindow::vadjustment)
    }

    pub(super) fn is_overlay(&self) -> bool {
        self.settings.borrow().ui.window == WindowMode::Overlay && gtk4_layer_shell::is_supported()
    }

    fn build(self: &Rc<Self>) {
        let is_overlay = self.is_overlay();
        let (monitor_width, monitor_height) = monitor_size(None);
        let percent = self.settings.borrow().ui.scale;
        self.set_scale(wanted_scale(percent, &self.theme.borrow(), monitor_height));
        let (width, height) = panel_size(monitor_width, monitor_height, super::scale());

        let window = gtk::ApplicationWindow::builder()
            .application(&self.gtk)
            .title("gitup")
            .css_classes(["gitup", if is_overlay { "overlay" } else { "plain" }])
            .build();
        let frame = gtk::Box::default();
        let (sidebar, navigation, account, check, step) = self.sidebar(is_overlay);
        frame.append(&sidebar);

        let live = overview::build(self);
        let stack = gtk::Stack::builder().hexpand(true).vexpand(true).vhomogeneous(false).build();
        if self.theme.borrow().animations {
            stack.set_transition_type(gtk::StackTransitionType::Crossfade);
            stack.set_transition_duration(120);
        }
        stack.add_named(&live.root, Some(Page::Backup.name()));
        let mut pages = Vec::new();
        for page in Page::ALL.into_iter().filter(|page| *page != Page::Backup) {
            let content = column(16.0);
            content.add_css_class("page");
            stack.add_named(&scrolled(&content), Some(page.name()));
            pages.push((page, content));
        }
        frame.append(&stack);
        // GTK takes the smallest window size from the widgets as they are now, and would never let the window
        // become small enough for them to adapt. A scroller in between hides that size. It never scrolls.
        let panel = gtk::ScrolledWindow::builder()
            .css_classes(["panel"])
            .overflow(gtk::Overflow::Hidden)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::External)
            .child(&frame)
            .build();

        let overlay = gtk::Overlay::new();
        if is_overlay {
            window.init_layer_shell();
            window.set_namespace(Some("gitup"));
            window.set_layer(Layer::Overlay);
            window.set_keyboard_mode(KeyboardMode::Exclusive);
            window.set_exclusive_zone(-1);
            for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
                window.set_anchor(edge, true);
            }
            let scrim = gtk::Box::builder().css_classes(["scrim"]).hexpand(true).vexpand(true).build();
            let click = gtk::GestureClick::new();
            click.connect_released(glib::clone!(
                #[strong(rename_to = app)]
                self,
                move |_, _, _, _| app.close()
            ));
            scrim.add_controller(click);
            overlay.set_child(Some(&scrim));
            panel.set_halign(Align::Center);
            panel.set_valign(Align::Center);
            panel.set_size_request(width, height);
            overlay.add_overlay(&panel);
        } else {
            panel.set_size_request(px(LEAST.0), px(LEAST.1));
            window.set_default_size(width, height);
            // Keeps rounded corners and resize borders without a bar at the top.
            window.set_titlebar(Some(&gtk::Box::builder().visible(false).build()));
            overlay.set_child(Some(&panel));
        }
        window.set_child(Some(&overlay));

        window.connect_close_request(glib::clone!(
            #[strong(rename_to = app)]
            self,
            move |_| {
                app.view.replace(None);
                glib::Propagation::Proceed
            }
        ));
        window.add_controller(self.shortcuts());
        window.connect_realize(glib::clone!(
            #[strong(rename_to = app)]
            self,
            move |window| {
                let Some(surface) = window.surface() else { return };
                let app = Rc::clone(&app);
                surface.connect_layout(move |_, _, _| {
                    let app = Rc::clone(&app);
                    // Sizes must not change in the middle of a layout.
                    glib::idle_add_local_once(move || app.fit());
                });
            }
        ));

        self.view.replace(Some(View {
            window,
            is_overlay,
            overlay,
            panel,
            sidebar,
            stack,
            pages,
            navigation,
            account,
            check,
            step,
            overview: live,
            sheets: std::cell::RefCell::default(),
        }));
        self.go(self.page.get());
        self.refresh();
    }

    /// Adapts to the real size of the window, which for the overlay is the whole monitor.
    fn fit(self: &Rc<Self>) {
        let height;
        let rescale = {
            let view = self.view.borrow();
            let Some(view) = &*view else { return };
            // Not the size of the surface, because that includes the invisible border around the window.
            let width = view.window.width();
            height = view.window.height();
            if width == 0 || height == 0 {
                return;
            }
            let monitor = if view.is_overlay { height } else { monitor_size(Some(&view.window)).1 };
            let wanted = wanted_scale(self.settings.borrow().ui.scale, &self.theme.borrow(), monitor);
            let inner = if view.is_overlay {
                let (width, height) = panel_size(width, height, wanted);
                if (view.panel.width_request(), view.panel.height_request()) != (width, height) {
                    view.panel.set_size_request(width, height);
                }
                width
            } else {
                width
            };
            let compact = (inner as f32) < COMPACT * wanted;
            set_compact(&view.sidebar, compact);
            let narrow = ((inner - sidebar_width(compact)) as f32) < NARROW * wanted;
            if super::NARROW.replace(narrow) != narrow || narrow != view.stack.has_css_class("narrow") {
                if narrow {
                    view.stack.add_css_class("narrow")
                } else {
                    view.stack.remove_css_class("narrow")
                }
                set_narrow(view.stack.upcast_ref(), narrow);
            }
            for sheet in &*view.sheets.borrow() {
                sheet.content.set_width_request(px(sheet.width).min(inner - px(32.0)));
            }
            (wanted - super::scale()).abs() > 0.02
        };
        if rescale {
            // Another monitor than expected. Spacing and icons are fixed when widgets are made.
            self.rebuild_at(height);
        }
    }

    fn rebuild_at(self: &Rc<Self>, height: i32) {
        let monitor = match &*self.view.borrow() {
            Some(view) if !view.is_overlay => monitor_size(Some(&view.window)).1,
            _ => height,
        };
        self.set_scale(wanted_scale(self.settings.borrow().ui.scale, &self.theme.borrow(), monitor));
        self.refresh();
    }

    fn sidebar(
        self: &Rc<Self>,
        is_overlay: bool,
    ) -> (gtk::Box, Vec<(Page, gtk::ToggleButton)>, gtk::Button, gtk::Button, gtk::Button) {
        let sidebar = column(6.0);
        sidebar.add_css_class("sidebar");
        // The brand wants to grow inside the sidebar, not together with it.
        sidebar.set_hexpand(false);

        let brand = line(8.0);
        brand.set_margin_bottom(px(10.0));
        let name = label("gitup", &["brand", "wide"]);
        name.set_hexpand(true);
        name.set_margin_start(px(8.0));
        brand.append(&name);
        let app = Rc::clone(self);
        let close = icon_button("close", "Close (Esc)", move || app.close());
        // The first button gets the focus on its own, and Enter must not close the window.
        close.set_focusable(false);
        brand.append(&close);
        if is_overlay {
            sidebar.append(&brand);
        } else {
            sidebar.append(&gtk::WindowHandle::builder().child(&brand).build());
        }

        let mut navigation: Vec<(Page, gtk::ToggleButton)> = Vec::new();
        for page in Page::ALL {
            let content = line(12.0);
            content.append(&icon(match page {
                Page::Backup => "backup",
                Page::Repositories => "repositories",
                Page::Versions => "versions",
                Page::Settings => "settings",
            }));
            content.append(&label(page.name(), &["wide"]));
            let item = gtk::ToggleButton::builder().child(&content).css_classes(["nav"]).build();
            item.set_tooltip_text(Some(page.name()));
            item.set_group(navigation.first().map(|(_, first)| first));
            let app = Rc::clone(self);
            item.connect_clicked(move |_| app.go(page));
            sidebar.append(&item);
            navigation.push((page, item));
        }

        let space = gtk::Box::builder().vexpand(true).build();
        sidebar.append(&space);
        let app = Rc::clone(self);
        let account = action("account", "nav", move || {
            if app.accounts.borrow().is_empty() {
                sheets::sign_in(&app);
            } else {
                app.go(Page::Settings);
            }
        });
        sidebar.append(&account);
        let app = Rc::clone(self);
        let check = action("refresh", "tall", move || app.start(Task::Check));
        set_action(&check, None, "Check for changes");
        sidebar.append(&check);
        let app = Rc::clone(self);
        let step = action("backup", "tall", move || app.take_step());
        sidebar.append(&step);
        (sidebar, navigation, account, check, step)
    }

    fn shortcuts(self: &Rc<Self>) -> gtk::EventControllerKey {
        let keys = gtk::EventControllerKey::new();
        let app = Rc::clone(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let control = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            match key {
                gdk::Key::Escape => {
                    if !app.close_sheet() {
                        app.close();
                    }
                }
                gdk::Key::b if control && app.next_step() == Step::Backup => app.take_step(),
                gdk::Key::r if control && app.next_step() == Step::Backup => app.start(Task::Check),
                gdk::Key::q if control => app.quit(),
                gdk::Key::_1 if control => app.go(Page::Backup),
                gdk::Key::_2 if control => app.go(Page::Repositories),
                gdk::Key::_3 if control => app.go(Page::Versions),
                gdk::Key::_4 | gdk::Key::comma if control => app.go(Page::Settings),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        keys
    }

    pub(super) fn close(&self) {
        if let Some(view) = self.view.take() {
            view.window.destroy();
        }
    }

    pub(super) fn is_focused(&self) -> bool {
        // Only ordinary windows learn from the desktop whether they are active.
        let overlay = self.is_overlay();
        let view = self.view.borrow();
        view.as_ref().is_some_and(|view| view.window.is_visible() && (overlay || view.window.is_active()))
    }

    pub(super) fn go(self: &Rc<Self>, page: Page) {
        self.page.set(page);
        self.refresh();
        if let Some(view) = &*self.view.borrow() {
            for (other, button) in &view.navigation {
                button.set_active(*other == page);
            }
            view.stack.set_visible_child_name(page.name());
        }
    }

    /// Brings the visible page and the sidebar in line with the data.
    pub(super) fn refresh(self: &Rc<Self>) {
        let page = {
            let view = self.view.borrow();
            let Some(view) = &*view else { return };
            let accounts = self.accounts.borrow();
            let text = match accounts.as_slice() {
                [] => "Not signed in".into(),
                [account] => account.login.clone(),
                many => format!("{} accounts", many.len()),
            };
            set_action(&view.account, None, &text);
            let step = self.next_step();
            view.check.set_sensitive(step == Step::Backup);
            let (symbol, text) = match step {
                Step::SignIn => ("account", "Sign in"),
                Step::ChooseFolder => ("folder", "Choose folder"),
                Step::Backup => ("backup", "Back up now"),
                Step::Cancel => ("stop", "Stop"),
            };
            set_action(&view.step, Some(symbol), text);
            for (class, wanted) in [("danger", step == Step::Cancel), ("primary", step != Step::Cancel)] {
                if wanted { view.step.add_css_class(class) } else { view.step.remove_css_class(class) }
            }
            view.pages.iter().find(|(page, _)| *page == self.page.get()).cloned()
        };
        overview::update(self);
        if let Some((page, content)) = page {
            let build = match page {
                Page::Repositories => repositories::fill,
                Page::Versions => versions::fill,
                _ => settings::fill,
            };
            keep_position(&content, || build(self, &content));
        }
    }

    /// Shows something on top of the panel.
    pub(super) fn open_sheet(self: &Rc<Self>, content: &impl IsA<gtk::Widget>, width: f32) {
        let view = self.view.borrow();
        let Some(view) = &*view else { return };
        let layer = gtk::Overlay::new();
        let scrim = gtk::Box::builder().css_classes(["scrim"]).build();
        let click = gtk::GestureClick::new();
        let app = Rc::clone(self);
        click.connect_released(move |_, _, _, _| {
            app.close_sheet();
        });
        scrim.add_controller(click);
        layer.set_child(Some(&scrim));
        content.set_halign(Align::Center);
        content.set_valign(Align::Center);
        content.set_width_request(px(width).min(view.panel.width() - px(32.0)));
        layer.add_overlay(content);
        layer.set_measure_overlay(content, false);
        view.overlay.add_overlay(&layer);
        content.child_focus(gtk::DirectionType::TabForward);
        view.sheets.borrow_mut().push(Sheet { layer, content: content.clone().upcast(), width });
    }

    /// Closes the topmost sheet and says whether there was one.
    pub(super) fn close_sheet(&self) -> bool {
        let view = self.view.borrow();
        let Some(view) = &*view else { return false };
        let sheet = view.sheets.borrow_mut().pop();
        if let Some(sheet) = &sheet {
            view.overlay.remove_overlay(&sheet.layer);
        }
        sheet.is_some()
    }

    /// Makes room for a window of another program, which would open behind the overlay.
    /// The returned function brings the panel back.
    pub(super) fn step_aside(self: &Rc<Self>) -> impl FnOnce() + use<> {
        let hold = self.gtk.hold();
        let hidden = self.is_overlay()
            && self.view.borrow().as_ref().is_some_and(|view| {
                let visible = view.window.is_visible();
                view.window.set_visible(false);
                visible
            });
        let app = Rc::clone(self);
        move || {
            if hidden {
                app.show();
            }
            drop(hold);
        }
    }

    pub(super) fn parent_window(&self) -> Option<gtk::ApplicationWindow> {
        self.view.borrow().as_ref().map(|view| view.window.clone()).filter(|window| window.is_visible())
    }
}

/// A sidebar button whose symbol and text can change.
fn action(symbol: &str, class: &str, clicked: impl Fn() + 'static) -> gtk::Button {
    let item = button(symbol, "", &[class], clicked);
    if let Some(content) = item.child() {
        if class == "nav" {
            content.set_halign(Align::Start);
            content.set_property("spacing", px(12.0));
        }
        if let Some(text) = content.last_child() {
            text.add_css_class("wide");
        }
    }
    item.set_valign(Align::Fill);
    item
}

fn set_action(button: &gtk::Button, symbol: Option<&str>, text: &str) {
    button.set_tooltip_text(Some(text));
    let Some(content) = button.child().and_downcast::<gtk::Box>() else { return };
    if let Some(words) = content.last_child().and_downcast::<gtk::Label>() {
        words.set_label(text);
        words.set_ellipsize(gtk::pango::EllipsizeMode::End);
    }
    if let (Some(symbol), Some(old)) = (symbol, content.first_child()) {
        content.remove(&old);
        content.prepend(&icon(symbol));
    }
}

fn sidebar_width(compact: bool) -> i32 {
    px(if compact { 60.0 } else { 224.0 })
}

/// Shows only the symbols where there is not enough room for words.
fn set_compact(sidebar: &gtk::Box, compact: bool) {
    fn visit(widget: &gtk::Widget, compact: bool) {
        if widget.has_css_class("wide") {
            widget.set_visible(!compact);
        }
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && let Some(content) = button.child()
        {
            let left = button.has_css_class("nav") && !compact;
            content.set_halign(if left { Align::Start } else { Align::Center });
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            visit(&current, compact);
            child = current.next_sibling();
        }
    }
    if sidebar.has_css_class("compact") == compact && sidebar.width_request() > 0 {
        return;
    }
    if compact {
        sidebar.add_css_class("compact")
    } else {
        sidebar.remove_css_class("compact")
    }
    sidebar.set_width_request(sidebar_width(compact));
    visit(sidebar.upcast_ref(), compact);
}

fn keep_position(content: &gtk::Box, fill: impl FnOnce()) {
    let scroller = content.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>();
    let position = scroller.as_ref().map(|scroller| scroller.vadjustment().value());
    fill();
    if let (Some(scroller), Some(position)) = (scroller, position)
        && position > 0.0
    {
        glib::idle_add_local_once(move || scroller.vadjustment().set_value(position));
    }
}

/// Logical size of the monitor that shows the window, or of the first one.
fn monitor_size(window: Option<&gtk::ApplicationWindow>) -> (i32, i32) {
    let Some(display) = gdk::Display::default() else { return (1920, 1080) };
    window
        .and_then(|window| display.monitor_at_surface(&window.surface()?))
        .or_else(|| display.monitors().item(0).and_downcast())
        .map(|monitor| monitor.geometry())
        .filter(|area| area.width() > 0 && area.height() > 0)
        .map_or((1920, 1080), |area| (area.width(), area.height()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_fits_on_every_monitor() {
        for (width, height) in
            [(800, 600), (1024, 768), (1366, 768), (1920, 1080), (2560, 1440), (3840, 2160)]
        {
            let scale = automatic_scale(height);
            let (panel_width, panel_height) = panel_size(width, height, scale);
            assert!(panel_width < width && panel_height < height, "{width}x{height}");
            assert!(panel_width * 2 >= width, "too small on {width}x{height}: {panel_width}");
            assert!(panel_height * 2 >= height, "too small on {width}x{height}: {panel_height}");
        }
    }
}
