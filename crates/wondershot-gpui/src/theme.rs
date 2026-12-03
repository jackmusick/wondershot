//! Bifrost tokens from WonderShot 0.2.6, adapted to GPUI's style units.
use gpui::{prelude::*, *};

#[derive(Clone, Copy)]
pub struct Theme {
    pub canvas: u32,
    pub canvas_shadow: u32,
    pub paper: u32,
    pub toolbar: u32,
    pub shelf: u32,
    pub overlay: u32,
    pub muted_surface: u32,
    pub selection: u32,
    pub line: u32,
    pub line_strong: u32,
    pub ink: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_text: u32,
    pub danger: u32,
    pub danger_soft: u32,
}

impl Theme {
    pub const DARK: Self = Self {
        canvas: 0x0b0d10,
        canvas_shadow: 0x00000088,
        paper: 0x15181c,
        toolbar: 0x191c21,
        shelf: 0x111419,
        overlay: 0x22262b,
        muted_surface: 0x272c32,
        selection: 0x173034,
        line: 0x2b3138,
        line_strong: 0x454e58,
        ink: 0xf7f9fb,
        muted: 0xa5afb9,
        accent: 0x2fd4d4,
        accent_hover: 0x63e1e1,
        accent_text: 0x06222a,
        danger: 0xff727a,
        danger_soft: 0x321216,
    };
    pub const LIGHT: Self = Self {
        canvas: 0xf7f9fa,
        canvas_shadow: 0x16253438,
        paper: 0xffffff,
        toolbar: 0xffffff,
        shelf: 0xeef2f3,
        overlay: 0xffffff,
        muted_surface: 0xeef2f3,
        selection: 0xf4fbfb,
        line: 0xd7dfe3,
        line_strong: 0xaebbc2,
        ink: 0x101419,
        muted: 0x51606c,
        accent: 0x087f86,
        accent_hover: 0x056a70,
        accent_text: 0xffffff,
        danger: 0xb4232d,
        danger_soft: 0xfce9eb,
    };
}

pub const TITLE_HEIGHT: f32 = 32.;
pub const TOOLBAR_HEIGHT: f32 = 60.;
pub const INSPECTOR_WIDTH: f32 = 220.;
pub const STATUS_HEIGHT: f32 = 40.;
pub const FILMSTRIP_HEIGHT: f32 = 150.;
pub const CARD_WIDTH: f32 = 188.;
pub const CARD_HEIGHT: f32 = 116.;

pub fn icon(path: &'static str, size: f32, color: u32) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}

type OnClick = dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static;

pub fn toolbar_button(
    theme: Theme,
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
    width: f32,
    active: bool,
    emphatic: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let color = if active || emphatic {
        theme.accent
    } else {
        theme.muted
    };
    let hover = if active {
        theme.accent
    } else if emphatic {
        theme.accent_hover
    } else {
        theme.ink
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .debug_selector(move || label.to_string())
        .group(id)
        .flex_none()
        .w(px(width))
        .h(px(50.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .rounded(px(4.))
        .border_1()
        .border_color(if active || emphatic {
            rgb(theme.line_strong).into()
        } else {
            transparent_black()
        })
        .text_color(rgb(color))
        .when(active || emphatic, |button| button.bg(rgb(theme.selection)))
        .when(emphatic, |button| button.font_weight(FontWeight::SEMIBOLD))
        .when(enabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .hover(move |style| {
                    style.text_color(rgb(hover)).bg(rgb(if active || emphatic {
                        theme.selection
                    } else {
                        theme.muted_surface
                    }))
                })
                .focus(move |style| style.border_color(rgb(theme.accent)))
                .active(|style| style.opacity(0.6))
                .on_click(click)
        })
        .when(!enabled, |button| button.opacity(0.4))
        .child(icon(glyph, 18., color).group_hover(id, move |style| style.text_color(rgb(hover))))
        .child(div().text_size(px(12.)).line_height(px(12.)).child(label))
}

pub fn separator(theme: Theme) -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(22.))
        .mx(px(4.))
        .bg(rgb(theme.line_strong))
}

pub fn control(
    theme: Theme,
    id: impl Into<ElementId>,
    content: impl IntoElement,
    active: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    button(theme, id, content, active, false, enabled, click)
}

pub fn primary_button(
    theme: Theme,
    id: impl Into<ElementId>,
    content: impl IntoElement,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    button(theme, id, content, true, true, enabled, click)
}

fn button(
    theme: Theme,
    id: impl Into<ElementId>,
    content: impl IntoElement,
    active: bool,
    primary: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(28.))
        .h(px(28.))
        .px(px(8.))
        .bg(rgb(if primary {
            theme.accent
        } else if active {
            theme.selection
        } else {
            theme.muted_surface
        }))
        .text_color(rgb(if primary {
            theme.accent_text
        } else if active {
            theme.accent
        } else {
            theme.ink
        }))
        .text_size(px(12.))
        .border_1()
        .rounded(px(6.))
        .border_color(rgb(if active { theme.accent } else { theme.line }))
        .when(enabled, |control| {
            control
                .tab_index(0)
                .cursor_pointer()
                .hover(move |style| {
                    if primary {
                        style
                            .bg(rgb(theme.accent_hover))
                            .text_color(rgb(theme.accent_text))
                    } else {
                        style
                            .text_color(rgb(theme.accent))
                            .border_color(rgb(theme.line_strong))
                    }
                })
                .focus(move |style| {
                    style.border_color(rgb(if primary { theme.ink } else { theme.accent }))
                })
                .active(|style| style.opacity(0.6))
                .on_click(click)
        })
        .when(!enabled, |control| control.opacity(0.4))
        .child(content)
}

pub fn menu_panel(theme: Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w(px(168.))
        .p_1()
        .bg(rgb(theme.overlay))
        .border_1()
        .border_color(rgb(theme.line_strong))
        .rounded(px(4.))
        .shadow_lg()
}

pub fn menu_item(
    theme: Theme,
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    glyph: Option<&'static str>,
    enabled: bool,
    danger: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = if danger {
        theme.danger_soft
    } else {
        theme.muted_surface
    };
    let title = title.into();
    div()
        .id(id)
        .role(Role::MenuItem)
        .aria_label(title.clone())
        .flex()
        .items_center()
        .min_h(px(34.))
        .px(px(10.))
        .gap_2()
        .rounded(px(6.))
        .text_color(rgb(if danger { theme.danger } else { theme.ink }))
        .when_some(glyph, |row, glyph| {
            row.child(icon(
                glyph,
                16.,
                if danger { theme.danger } else { theme.ink },
            ))
        })
        .child(title)
        .when(enabled, |row| {
            row.tab_index(0)
                .cursor_pointer()
                .hover(move |style| style.bg(rgb(hover)))
                .focus(move |style| style.bg(rgb(hover)).text_color(rgb(theme.accent)))
                .on_click(click)
        })
        .when(!enabled, |row| row.opacity(0.4))
}

pub fn window_titlebar(theme: Theme, close: Box<OnClick>) -> Div {
    let window_control = move |id, label, glyph, glyph_color, hover, action: Box<OnClick>| {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .tab_index(0)
            .w(px(46.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(theme.muted))
            .hover(move |style| style.bg(rgb(hover)).text_color(rgb(glyph_color)))
            .on_click(action)
            .child(icon(glyph, 12., theme.muted))
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(TITLE_HEIGHT))
        .border_b_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.shelf))
        .child(
            div()
                .flex()
                .items_center()
                .flex_1()
                .h_full()
                .pl(px(12.))
                .text_size(px(12.))
                .text_color(rgb(theme.muted))
                .on_mouse_down(MouseButton::Left, |event, window, _| {
                    if event.click_count == 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                })
                .child("Wondershot"),
        )
        .child(window_control(
            "minimize",
            "Minimize",
            "minimize",
            theme.ink,
            theme.muted_surface,
            Box::new(|_, window, _| window.minimize_window()),
        ))
        .child(window_control(
            "maximize",
            "Maximize or restore",
            "maximize",
            theme.ink,
            theme.muted_surface,
            Box::new(|_, window, _| window.zoom_window()),
        ))
        .child(window_control(
            "close", "Close", "close", 0xffffff, 0xc42b1c, close,
        ))
}
