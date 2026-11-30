use std::time::Duration;

use gpui::{prelude::*, *};

pub fn show_countdown(
    seconds: u32,
    parent: &Window,
    cx: &mut App,
) -> gpui::Result<(WindowHandle<Countdown>, async_channel::Receiver<bool>)> {
    let (result, receiver) = async_channel::bounded(1);
    let display_id = parent.display(cx).map(|display| display.id());
    let bounds = parent.window_bounds().get_bounds();
    let handle = cx.open_window(
        WindowOptions {
            titlebar: None,
            window_bounds: Some(WindowBounds::Fullscreen(bounds)),
            display_id,
            window_background: WindowBackgroundAppearance::Transparent,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| Countdown::new(seconds, result, window, cx)),
    )?;
    Ok((handle, receiver))
}

pub struct Countdown {
    remaining: u32,
    focus: FocusHandle,
    result: async_channel::Sender<bool>,
}

impl Countdown {
    fn new(
        seconds: u32,
        result: async_channel::Sender<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |entity, cx| {
            for remaining in (0..seconds).rev() {
                executor.timer(Duration::from_secs(1)).await;
                if entity
                    .update_in(cx, |overlay, window, cx| {
                        if remaining == 0 {
                            overlay.finish(true, window);
                        } else {
                            overlay.remaining = remaining;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        Self {
            remaining: seconds,
            focus,
            result,
        }
    }

    fn finish(&self, start: bool, window: &mut Window) {
        let _ = self.result.try_send(start);
        window.remove_window();
    }
}

impl Drop for Countdown {
    fn drop(&mut self) {
        let _ = self.result.try_send(false);
    }
}

impl Render for Countdown {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("recording-countdown")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .font_family("Inter")
            .text_color(rgb(0xffffff))
            .on_key_down(cx.listener(|overlay, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    overlay.finish(false, window);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(|overlay, _, window, _| overlay.finish(false, window)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .px(px(28.))
                    .py(px(14.))
                    .rounded(px(10.))
                    .bg(rgba(0x101419dd))
                    .child(
                        div()
                            .text_size(px(64.))
                            .font_weight(FontWeight::BOLD)
                            .child(self.remaining.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0xc3cbd4))
                            .child("Esc to cancel"),
                    ),
            )
    }
}
