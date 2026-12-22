//! Building blocks that the pages share.

use gtk::{Align, Orientation, gdk, glib, gsk, pango, prelude::*};

/// Line drawings on a 24 by 24 grid. They take the colour of the text around them.
fn icon_path(name: &str) -> &'static str {
    match name {
        "backup" => "M4 9v10a1 1 0 0 0 1 1h14a1 1 0 0 0 1 -1v-10 M3 4h18v5h-18z M10 13h4",
        "repositories" => {
            "M7 7v10 M7 14c0 -3 10 -1 10 -5 M5 5a2 2 0 1 0 4 0a2 2 0 1 0 -4 0 \
             M5 19a2 2 0 1 0 4 0a2 2 0 1 0 -4 0 M15 7a2 2 0 1 0 4 0a2 2 0 1 0 -4 0"
        }
        "versions" => "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0 -18 M12 7v5l3 2",
        "settings" => {
            "M4 7h9 M17 7h3 M13 7a2 2 0 1 0 4 0a2 2 0 1 0 -4 0 M4 17h3 M11 17h9 M7 17a2 2 0 1 0 4 0a2 2 0 1 0 -4 0"
        }
        "account" => "M8 8a4 4 0 1 0 8 0a4 4 0 1 0 -8 0 M5 20a7 6 0 0 1 14 0",
        "folder" => "M3 6a1 1 0 0 1 1 -1h5l2 2h9a1 1 0 0 1 1 1v10a1 1 0 0 1 -1 1h-16a1 1 0 0 1 -1 -1z",
        "drive" => "M3 14h18v4a1 1 0 0 1 -1 1h-16a1 1 0 0 1 -1 -1z M3 14l3 -9h12l3 9 M17 16.5h0.5",
        "refresh" => "M20 11a8 8 0 0 0 -14 -4l-2 2 M4 5v4h4 M4 13a8 8 0 0 0 14 4l2 -2 M20 19v-4h-4",
        "close" => "M6 6l12 12 M18 6l-12 12",
        "stop" => "M7 7h10v10h-10z",
        "delete" => "M4 7h16 M9 7v-3h6v3 M6 7l1 13h10l1 -13 M10 11v5 M14 11v5",
        "search" => "M4 10a6 6 0 1 0 12 0a6 6 0 1 0 -12 0 M14.5 14.5l5.5 5.5",
        "plus" => "M12 5v14 M5 12h14",
        "restore" => "M4 12a8 8 0 1 0 3 -6l-3 3 M4 4v5h5",
        "verify" => "M12 3l8 3v6c0 5 -4 8 -8 9c-4 -1 -8 -4 -8 -9v-6z M9 12l2 2l4 -4",
        "copy" => "M8 8h12v12h-12z M16 8v-4h-12v12h4",
        "key" => "M4 15a4 4 0 1 0 8 0a4 4 0 1 0 -8 0 M11 12l8 -8 M16 7l3 3",
        "browser" => "M3 5h18v14h-18z M3 9h18 M6 7h0.5",
        _ => "M12 11v5 M12 8h0.1",
    }
}

pub fn icon(name: &str) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().valign(Align::Center).halign(Align::Center).build();
    let path = gsk::Path::parse(icon_path(name)).expect("icon paths are valid");
    resize_icon(&area, crate::ui::scale());
    area.set_draw_func(move |area, context, width, height| {
        let side = f64::from(width.min(height));
        context.translate((f64::from(width) - side) / 2.0, (f64::from(height) - side) / 2.0);
        context.scale(side / 24.0, side / 24.0);
        let color = area.color();
        context.set_source_rgba(
            color.red().into(),
            color.green().into(),
            color.blue().into(),
            color.alpha().into(),
        );
        context.set_line_width(1.8);
        context.set_line_cap(gtk::cairo::LineCap::Round);
        context.set_line_join(gtk::cairo::LineJoin::Round);
        path.to_cairo(context);
        let _ = context.stroke();
    });
    area
}

fn resize_icon(area: &gtk::DrawingArea, scale: f32) {
    let size = (18.0 * scale).round() as i32;
    area.set_content_width(size);
    area.set_content_height(size);
}

/// Spacing in the current interface size.
pub fn px(value: f32) -> i32 {
    (value * crate::ui::scale()).round() as i32
}

pub fn column(spacing: f32) -> gtk::Box {
    gtk::Box::new(Orientation::Vertical, px(spacing))
}

pub fn line(spacing: f32) -> gtk::Box {
    gtk::Box::new(Orientation::Horizontal, px(spacing))
}

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(classes)
        .ellipsize(pango::EllipsizeMode::End)
        .build()
}

pub fn paragraph(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(classes)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .natural_wrap_mode(gtk::NaturalWrapMode::None)
        .build()
}

pub fn button(symbol: &str, text: &str, classes: &[&str], action: impl Fn() + 'static) -> gtk::Button {
    let content = line(8.0);
    content.set_halign(Align::Center);
    content.append(&icon(symbol));
    content.append(&gtk::Label::new(Some(text)));
    let button = gtk::Button::builder().child(&content).css_classes(classes).valign(Align::Center).build();
    button.connect_clicked(move |_| action());
    button
}

pub fn text_button(text: &str, classes: &[&str], action: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::builder().label(text).css_classes(classes).valign(Align::Center).build();
    button.connect_clicked(move |_| action());
    button
}

pub fn icon_button(symbol: &str, tooltip: &str, action: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::builder()
        .child(&icon(symbol))
        .tooltip_text(tooltip)
        .css_classes(["ghost", "icon"])
        .valign(Align::Center)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button.connect_clicked(move |_| action());
    button
}

pub fn card(spacing: f32) -> gtk::Box {
    let card = column(spacing);
    card.add_css_class("card");
    card
}

/// A setting: what it is on the left, the control on the right.
pub fn setting(title: &str, description: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let words = column(2.0);
    words.set_hexpand(true);
    words.set_valign(Align::Center);
    words.append(&paragraph(title, &[]));
    if !description.is_empty() {
        words.append(&paragraph(description, &["caption"]));
    }
    beside(&words, control)
}

/// Text with its controls on the right, or below it where there is not enough room.
pub fn beside(words: &gtk::Box, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = line(16.0);
    row.add_css_class("beside");
    row.append(words);
    control.set_valign(Align::Center);
    row.append(control);
    set_narrow(row.upcast_ref(), crate::ui::narrow());
    row
}

/// Adapts everything inside a widget to the room there is.
pub fn set_narrow(widget: &gtk::Widget, narrow: bool) {
    // A switch is small enough to stay where it is.
    if widget.has_css_class("beside")
        && let Some(row) = widget.downcast_ref::<gtk::Box>()
        && let Some(control) = row.last_child()
        && !control.is::<gtk::Switch>()
    {
        row.set_orientation(if narrow { Orientation::Vertical } else { Orientation::Horizontal });
        row.set_spacing(px(if narrow { 8.0 } else { 16.0 }));
        control.set_halign(if narrow { Align::Start } else { Align::Fill });
        return;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        set_narrow(&current, narrow);
        child = current.next_sibling();
    }
}

pub fn toggle(active: bool, changed: impl Fn(bool) + 'static) -> gtk::Switch {
    let switch = gtk::Switch::builder().active(active).valign(Align::Center).build();
    switch.connect_active_notify(move |switch| changed(switch.is_active()));
    switch
}

/// A row of buttons of which exactly one is chosen.
pub fn segments(options: &[&str], chosen: usize, changed: impl Fn(usize) + Clone + 'static) -> gtk::Box {
    let group = gtk::Box::builder().css_classes(["segments"]).valign(Align::Center).build();
    let mut first: Option<gtk::ToggleButton> = None;
    for (index, text) in options.iter().enumerate() {
        let button = gtk::ToggleButton::builder().label(*text).active(index == chosen).build();
        button.set_group(first.as_ref());
        let changed = changed.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                changed(index);
            }
        });
        first.get_or_insert_with(|| button.clone());
        group.append(&button);
    }
    group
}

pub fn choice(options: &[&str], chosen: usize, changed: impl Fn(usize) + 'static) -> gtk::DropDown {
    let list = gtk::DropDown::from_strings(options);
    list.set_selected(chosen as u32);
    list.set_valign(Align::Center);
    list.connect_selected_notify(move |list| changed(list.selected() as usize));
    list
}

pub fn separator() -> gtk::Separator {
    gtk::Separator::new(Orientation::Horizontal)
}

pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(child)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build()
}

pub fn clear(container: &gtk::Box) {
    // GTK would otherwise look for the next focus among widgets that are on their way out.
    if let Some(root) = container.root()
        && root.focus().is_some_and(|focus| focus.is_ancestor(container))
    {
        root.set_focus(gtk::Widget::NONE);
    }
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub fn copy_text(text: &str) {
    if let Some(display) = gdk::Display::default() {
        display.clipboard().set_text(text);
    }
}

/// Runs blocking work on another thread and continues here with its result.
pub fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(T) + 'static,
) {
    glib::spawn_future_local(async move {
        if let Ok(result) = gtk::gio::spawn_blocking(work).await {
            then(result);
        }
    });
}
