use super::*;
use crate::widgets::{Action as WidgetAction, Control, Status, player as playback};

const MARGIN: f32 = 14.0;
const EDGE: f32 = PAD + 1.0 + MARGIN;
const BUTTON: f32 = 38.0;
const GAP: f32 = 7.0;
const COLUMN: f32 = (W - 2.0 * EDGE - 3.0 * BUTTON - 2.0 * GAP) / 2.0;
const ART: f32 = 44.0;
const LABEL: f32 = COLUMN - ART - 9.0 - 12.0;

fn timestamp(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn shortcut(key: &str, track: Option<&playback::Playback>) -> Option<Control> {
    match key {
        "[" => Some(Control::Previous),
        "]" => Some(Control::Next),
        "j" | "l" => {
            let track = track.filter(|t| t.duration > 0)?;
            let seconds = track.elapsed().saturating_add_signed(if key == "j" { -10 } else { 10 });
            Some(Control::Seek(seconds.min(track.duration - 1)))
        }
        _ => None,
    }
}

impl Launcher {
    pub(super) fn player_row(&self, row: usize) -> bool {
        row == self.notices() && matches!(&self.answer, Some(Row::Widget(w)) if playback::bundle(w.kind).is_some())
    }

    pub(super) fn player_only(&self) -> bool {
        self.rows() == 1 && matches!(&self.answer, Some(Row::Widget(w)) if matches!(w.action, WidgetAction::Control(Control::Toggle)))
            && config::get().compact
    }

    // Only poll while a music search is on screen. An in-flight status read
    // must not replace a more recent button press, even for the same query.
    pub(super) fn watch_player(&self, cx: &mut Context<Self>) {
        if config::preview() || native::UNSEEN.load(Ordering::Relaxed) {
            return;
        }
        let asked = self.asked;
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(180)).await;
            let mut tick = 0;
            loop {
                let current = this.update(cx, |this, cx| {
                    if this.asked != asked {
                        return None;
                    }
                    let Some(Row::Widget(widget)) = &this.answer else { return None };
                    if widget.playback.as_ref().is_some_and(|track| track.playing) {
                        cx.notify();
                    }
                    Some(widget.clone())
                });
                let Ok(Some(widget)) = current else { break };
                if tick == 0 && widget.status != Status::Pending && matches!(widget.action, WidgetAction::Control(_)) {
                    let kind = widget.kind;
                    let status = executor.spawn(async move { playback::read(kind, None) }).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(Row::Widget(now)) = &mut this.answer
                            && std::sync::Arc::ptr_eq(now, &widget)
                            && (status.is_some() || now.playback.is_some())
                        {
                            let next = std::sync::Arc::make_mut(now);
                            next.playback = status;
                            next.status = Status::Ready;
                            cx.notify();
                        }
                    });
                }
                tick = (tick + 1) % 5;
                executor.timer(Duration::from_secs(1)).await;
            }
        })
        .detach();
    }

    pub(super) fn player_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(Row::Widget(widget)) = &self.answer
            && let Some(control) = shortcut(key, widget.playback.as_ref())
        {
            self.send_control(control, cx);
        }
    }

    fn send_control(&mut self, command: Control, cx: &mut Context<Self>) {
        if let Some(Row::Widget(widget)) = &self.answer
            && matches!(widget.action, WidgetAction::Control(_))
        {
            self.run_widget((**widget).clone(), Some(command), cx);
        }
    }

    fn transport(&mut self, playing: bool, colors: &Palette, cx: &mut Context<Self>) -> Div {
        use Control::*;
        let dark = self.dark;
        let mut group = div().flex().flex_none().items_center().gap(px(GAP));
        for (command, name) in [(Previous, "backward.end.fill"), (Toggle, if playing { "pause.fill" } else { "play.fill" }), (Next, "forward.end.fill")] {
            let primary = command == Toggle;
            let icon = self.art(name, || art::glyph(name, if primary { 15.0 } else { 14.0 }, 24.0, dark != primary, 1.0));
            let hover = if primary { colors.highlight.opacity(0.80) } else { colors.faint };
            let button = div()
                .id(name)
                .size(px(BUTTON))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(primary, |b| b.bg(colors.highlight).shadow_sm())
                .when(primary && !playing, |b| b.pl(px(2.0)))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .active(|style| style.opacity(0.65))
                .children(icon.map(|icon| img(icon).size(px(24.0))))
                .on_click(cx.listener(move |this, _, _, cx| this.send_control(command, cx)));
            group = group.child(button);
        }
        group
    }

    // The title and app link occupy equal columns so the transport doesn't
    // shift with track length, a translation, or an approaching track change.
    pub(super) fn player(&mut self, widget: &Widget, bundle: &'static str, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let dark = self.dark;
        let track = widget.playback.as_ref();
        let playing = track.is_some_and(|track| track.playing);
        let title = track.map(|track| track.title.as_str()).filter(|s| !s.is_empty()).unwrap_or(&widget.title);
        let artist = match widget.status {
            Status::Failed => t("widget.failed"),
            Status::Pending => "…",
            Status::Ready => track.map(|track| track.artist.as_str()).unwrap_or_default(),
        };
        let icon = self.art(bundle, || art::app_icon(bundle, ART.into()).or_else(|| art::glyph("waveform", 19.0, ART.into(), dark, 0.9)));
        let info = div().w(px(COLUMN)).flex_none().flex().items_center().gap(px(9.0)).children(icon.map(|icon| img(icon).size(px(ART)).flex_none())).child(
            div()
                .w(px(LABEL))
                .flex()
                .flex_col()
                .child(div().w(px(LABEL)).truncate().text_size(px(15.0)).line_height(px(21.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_owned()))
                .when(!artist.is_empty(), |d| {
                    d.child(div().w(px(LABEL)).truncate().text_size(px(13.0)).line_height(px(18.0)).text_color(colors.quiet).child(artist.to_owned()))
                }),
        );
        let arrow = self.art("open-player", || art::glyph("arrow.up.right", 11.0, 16.0, dark, 0.7));
        let hover = colors.primary.opacity(0.14);
        let link = div().flex_1().min_w_0().flex().justify_end().child(
            div()
                .id("open-player")
                .cursor_pointer()
                .rounded_full()
                .px(px(10.0))
                .h(px(28.0))
                .hover(move |style| style.bg(hover))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(12.0))
                .text_color(colors.secondary)
                .child(if track.is_some_and(|t| !t.title.is_empty()) { widget.title.clone() } else { t("action.open").to_string() })
                .children(arrow.map(|icon| img(icon).size(px(16.0))))
                .on_click(cx.listener(move |_, _, _, cx| {
                    if config::preview() || native::UNSEEN.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(path) =
                        NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle)).and_then(|url| url.path())
                    {
                        later(cx, move || {
                            hide();
                            native::open_app(&path.to_string());
                        });
                    }
                })),
        );
        let mut row = div()
            .size_full()
            .px(px(MARGIN))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.0))
            .child(div().flex().items_center().child(info).child(self.transport(playing, colors, cx)).child(link));
        if let Some(track) = track.filter(|t| t.duration > 0) {
            let (elapsed, duration) = (track.elapsed(), track.duration);
            let edge = EDGE + 48.0;
            let width = W - 2.0 * edge;
            let played = width * elapsed as f32 / duration as f32;
            let progress = div()
                .group("seek")
                .id("track-position")
                .w(px(width))
                .h(px(18.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .child(div().w_full().h(px(4.0)).rounded_full().bg(colors.primary.opacity(0.18)).child(div().h_full().rounded_full().w(px(played)).bg(colors.highlight)))
                .child(
                    div()
                        .absolute()
                        .left(px(played - 4.0))
                        .top(px(5.0))
                        .size(px(8.0))
                        .rounded_full()
                        .bg(colors.primary)
                        .opacity(0.0)
                        .group_hover("seek", |d| d.opacity(1.0)),
                )
                .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                    let ratio = ((f32::from(event.position().x) - edge) / width).clamp(0.0, 1.0);
                    this.send_control(Control::Seek(((ratio * duration as f32) as u32).min(duration - 1)), cx);
                }));
            let time = |value| div().w(px(48.0)).flex_none().text_size(px(11.0)).text_color(colors.quiet).child(timestamp(value));
            row = row.child(div().flex().items_center().child(time(elapsed).pl(px(4.0))).child(progress).child(time(duration).text_right().pr(px(4.0))));
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_seek_within_the_known_track() {
        let paused = playback::Playback::parse(r#"{"playing":false,"duration":13,"position":5}"#).unwrap();
        assert_eq!(shortcut("[", None), Some(Control::Previous));
        assert_eq!(shortcut("]", None), Some(Control::Next));
        assert_eq!(shortcut("j", Some(&paused)), Some(Control::Seek(0)));
        assert_eq!(shortcut("l", Some(&paused)), Some(Control::Seek(12)));
        assert_eq!(shortcut("l", None), None);
        let unknown = playback::Playback::parse(r#"{"playing":true}"#).unwrap();
        assert_eq!(shortcut("j", Some(&unknown)), None);
    }
}
