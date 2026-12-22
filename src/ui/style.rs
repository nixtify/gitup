//! The style sheet, written from the theme so that shape and size follow it as well.

use crate::theme::Theme;

pub fn sheet(theme: &Theme, scale: f32) -> String {
    let p = &theme.palette;
    let px = |value: f32| format!("{}px", (value * scale).round().max(1.0));
    let radius = |value: f32| format!("{}px", (value * scale * theme.corners).round());
    // Fully round shapes turn square together with everything else.
    let pill = |size: f32| format!("{}px", (size * scale * theme.corners.min(1.0)).round());
    let card_border = if theme.borders { p.outline.to_string() } else { "transparent".into() };
    let speed = if theme.animations { "120ms ease-out" } else { "0ms" };
    let font =
        theme.font.as_ref().map(|name| format!("font-family: \"{name}\", sans-serif;")).unwrap_or_default();

    format!(
        r#"
/* Dialogs that GTK brings along. */
window {{ background: {surface}; color: {on_surface}; }}
headerbar, .sidebar {{ background: {low}; color: {on_surface}; }}
.view, columnview, listview {{ background: {surface}; color: {on_surface}; }}

window.gitup {{ background: transparent; color: {on_surface}; font-size: {body}; {font} }}
window.gitup.plain {{ background: {surface}; }}
.gitup label, .gitup image {{ -gtk-icon-shadow: none; text-shadow: none; }}
.scrim {{ background: rgba(0, 0, 0, 0.45); }}

.panel {{ background: {surface}; border: 1px solid {outline}; border-radius: {r_panel}; }}
.plain .panel {{ border: none; border-radius: 0; }}
.sidebar {{ background: {low}; border-right: 1px solid {outline}; padding: {space_m}; }}
.overlay .sidebar {{ border-radius: {r_panel_inner} 0 0 {r_panel_inner}; }}
.page {{ padding: {space_l}; }}

.brand {{ font-size: {header}; font-weight: 700; }}
.title {{ font-size: {display}; font-weight: 700; }}
.heading {{ font-size: {title}; font-weight: 700; }}
.dim {{ color: {variant}; }}
.caption {{ font-size: {caption}; color: {variant}; }}
button .caption {{ color: inherit; opacity: 0.75; }}
.section {{ font-size: {caption}; font-weight: 600; color: {variant}; }}
.accent {{ color: {primary}; }}
.good {{ color: {tertiary}; }}
.bad {{ color: {error}; }}

.card {{ background: {container}; border: 1px solid {card_border}; border-radius: {r_xl}; padding: {card}; }}
separator {{ background: {outline}; min-height: 1px; }}
.card separator {{ margin: {space_s} 0; }}

button {{
  background: {container}; color: {on_surface}; border: 1px solid {outline}; border-radius: {r_md};
  min-height: {control}; min-width: 0; padding: 0 {space_m};
  box-shadow: none; outline: none; font-weight: 500;
  transition: background {speed}, color {speed}, border-color {speed};
}}
button:hover {{ background: {hover}; color: {on_hover}; border-color: transparent; }}
button:active, button:checked {{ background: {primary}; color: {on_primary}; border-color: {primary}; }}
button:focus-visible {{ outline: 2px solid {secondary}; outline-offset: 1px; }}
button:disabled {{ opacity: 0.5; }}
.card button {{ background: {surface}; }}
.card button:hover {{ background: {hover}; color: {on_hover}; }}
.card button:active, .card button:checked {{ background: {primary}; color: {on_primary}; }}
button.primary, .card button.primary {{ background: {primary}; color: {on_primary}; border-color: transparent; font-weight: 600; }}
button.primary:hover, .card button.primary:hover {{ background: {hover}; color: {on_hover}; }}
button.danger, .card button.danger {{ background: {error}; color: {on_error}; border-color: transparent; }}
button.danger:hover, .card button.danger:hover {{ background: {hover}; color: {on_hover}; }}
button.ghost, .card button.ghost {{ background: transparent; border-color: transparent; }}
button.ghost:hover, .card button.ghost:hover {{ background: {hover}; color: {on_hover}; }}
button.icon {{ padding: 0; min-width: {control}; }}
button.nav {{ background: transparent; border-color: transparent; color: {variant}; padding: 0 {space_m}; }}
button.nav:hover {{ background: {hover}; color: {on_hover}; }}
button.nav:checked {{ background: {primary}; color: {on_primary}; }}
.compact button {{ padding: 0; min-width: {control_l}; }}
.sidebar button.tall {{ min-height: {control_l}; }}

.segments button {{ border-radius: 0; margin-left: -1px; padding: 0 {space_m}; }}
.segments button:first-child {{ border-radius: {r_md} 0 0 {r_md}; margin-left: 0; }}
.segments button:last-child {{ border-radius: 0 {r_md} {r_md} 0; }}

.narrow .segments button {{ padding: 0 {space_s}; font-size: {caption}; }}

switch {{
  background: {outline}; border: 1px solid {outline}; border-radius: {track}; outline: none;
  min-width: {switch_width}; min-height: {switch_height}; box-shadow: none; padding: 0;
  transition: background {speed};
}}
switch:hover {{ border-color: {hover}; }}
switch:checked {{ background: {primary}; border-color: {primary}; }}
switch:focus-visible {{ outline: 2px solid {secondary}; outline-offset: 1px; }}
switch > image {{ opacity: 0; min-width: 0; min-height: 0; }}
switch > slider {{
  background: {on_surface}; border: none; box-shadow: none; border-radius: {thumb_radius};
  min-width: {thumb}; min-height: {thumb}; margin: {inset};
}}
switch:checked > slider {{ background: {on_primary}; }}

entry, spinbutton {{
  background: {surface}; color: {on_surface}; border: 1px solid {outline}; border-radius: {r_md};
  min-height: {control}; padding: 0 {space_m}; box-shadow: none; outline: none; caret-color: {primary};
}}
entry:hover {{ border-color: {hover}; }}
entry:focus-within {{ border-color: {primary}; }}
entry selection, label > selection {{ background: {primary}; color: {on_primary}; }}

checkbutton {{ padding: {space_xs} 0; outline: none; }}
checkbutton > check {{
  background: {surface}; border: 1px solid {outline}; border-radius: {r_sm}; min-width: {thumb}; min-height: {thumb};
  box-shadow: none; color: transparent; margin-right: {space_s}; -gtk-icon-size: {thumb};
}}
checkbutton:hover > check {{ border-color: {hover}; }}
checkbutton > check:checked {{ background: {primary}; border-color: {primary}; color: {on_primary}; }}
checkbutton:focus-visible > check {{ outline: 2px solid {secondary}; outline-offset: 1px; }}

dropdown > button {{ padding: 0 {space_m}; }}
dropdown arrow {{ color: inherit; min-width: {space_l}; min-height: {space_l}; }}
popover > contents {{
  background: {container}; color: {on_surface}; border: 1px solid {outline}; border-radius: {r_lg};
  padding: {space_xs}; box-shadow: 0 2px 8px rgba(0, 0, 0, 0.35);
}}
popover > arrow {{ background: transparent; border: none; }}
popover listview {{ background: transparent; color: {on_surface}; }}
popover listview > row {{ border-radius: {r_md}; padding: {space_xs} {space_s}; min-height: {row}; }}
popover listview > row:hover {{ background: {hover}; color: {on_hover}; }}
popover listview > row:selected {{ background: {primary}; color: {on_primary}; }}
tooltip {{ background: {highest}; color: {on_surface}; border: 1px solid {outline}; border-radius: {r_md}; box-shadow: none; }}
tooltip label {{ padding: {space_xs}; }}

progressbar > trough {{ background: {highest}; border: none; border-radius: {bar_radius}; min-height: {bar}; min-width: 0; }}
progressbar > trough > progress {{ margin: 0; background: {primary}; border: none; border-radius: {bar_radius}; min-height: {bar}; min-width: 0; }}
progressbar.usage > trough > progress {{ background: {secondary}; }}
progressbar.full > trough > progress {{ background: {error}; }}

.terminal {{ background: {low}; border: 1px solid {card_border}; border-radius: {r_xl}; }}
.terminal textview, .terminal textview > text {{ background: transparent; color: {on_surface}; font-family: monospace; font-size: {caption}; }}
.terminal textview > text > selection {{ background: {primary}; color: {on_primary}; }}
.terminal .tasks {{ font-family: monospace; font-size: {caption}; padding: {space_s} {space_m}; border-bottom: 1px solid {card_border}; }}

list {{ background: transparent; }}
list > row {{ background: transparent; border-radius: {r_lg}; padding: 0; outline: none; }}
list > row:focus-visible {{ outline: 2px solid {secondary}; outline-offset: -2px; }}
.item {{ padding: {space_s} {space_m}; border-radius: {r_lg}; border: 1px solid transparent; }}
row:hover .item {{ background: {container}; }}
.item.open {{ background: {container}; border-color: {card_border}; }}
.badge {{ font-size: {mini}; font-weight: 600; color: {variant}; border: 1px solid {outline}; border-radius: {r_sm}; padding: 0 {space_xs}; }}
.badge.new, .badge.updated {{ color: {on_primary}; background: {primary}; border-color: {primary}; }}
.badge.kept {{ color: {secondary}; border-color: {secondary}; }}
.badge.stale {{ color: {on_error}; background: {error}; border-color: {error}; }}

.sheet {{ background: {surface}; border: 1px solid {outline}; border-radius: {r_panel}; padding: {space_xl}; }}
.code {{ font-family: monospace; font-size: {display}; font-weight: 700; color: {primary}; }}
.notice {{ background: {error_tint}; border: 1px solid {error}; border-radius: {r_md}; padding: {space_s} {space_m}; }}

scrollbar {{ background: transparent; border: none; }}
scrollbar slider {{ background: {outline}; border: none; border-radius: {bar_radius}; min-width: {scroll}; min-height: {scroll}; margin: 2px; }}
scrollbar slider:hover {{ background: {variant}; }}
scrolledwindow undershoot, scrolledwindow overshoot {{ background: none; }}
"#,
        on_surface = p.on_surface,
        surface = p.surface,
        outline = p.outline,
        low = p.surface_low,
        container = p.surface_container,
        highest = p.surface_highest,
        variant = p.on_surface_variant,
        primary = p.primary,
        on_primary = p.on_primary,
        secondary = p.secondary,
        tertiary = p.tertiary,
        error = p.error,
        on_error = p.on_error,
        hover = p.hover,
        on_hover = p.on_hover,
        error_tint = p.error.alpha(0.14),
        body = px(14.0),
        mini = px(11.0),
        caption = px(13.0),
        title = px(16.0),
        header = px(20.0),
        display = px(26.0),
        space_xs = px(4.0),
        space_s = px(8.0),
        space_m = px(12.0),
        space_l = px(20.0),
        space_xl = px(24.0),
        card = px(14.0),
        control = px(34.0),
        control_l = px(42.0),
        row = px(26.0),
        r_sm = radius(3.0),
        r_md = radius(6.0),
        r_lg = radius(9.0),
        r_xl = radius(12.0),
        r_panel = radius(16.0),
        r_panel_inner = radius(15.0),
        track = pill(12.0),
        thumb = px(16.0),
        thumb_radius = pill(8.0),
        inset = px(3.0),
        switch_width = px(40.0),
        switch_height = px(22.0),
        bar = px(6.0),
        bar_radius = pill(3.0),
        scroll = px(5.0),
    )
}
