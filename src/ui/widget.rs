//! Each widget occupies one keyboard selection. When it's the only result,
//! Live and Minimal use the launcher's own surface.
use super::*;
use crate::widgets::{Action as WidgetAction, Clock, Kind as WidgetKind, Reading, Status};
use config::{WidgetAccent, WidgetTheme};
use gpui::PathBuilder;

const RADIUS: f32 = 12.0;
const INSET: f32 = 16.0;
pub(super) const FORECAST_H: f32 = 74.0;

fn accent(widget: &Widget, dark: bool) -> Hsla {
    use WidgetKind::*;
    let (light, night) = match widget.kind {
        Clock => (0x5842b4, 0xb6acff),
        Weather => (0x1265ad, 0x7ecaff),
        Currency => (0x007454, 0x63dfb5),
        Units => (0xa54801, 0xffb779),
        Music => (0xcf1749, 0xff7694),
        Spotify => (0x007441, 0x4bdd82),
        Color => (0x465269, 0xd0d5e0),
    };
    let (_, light, night) = match config::get().widget_accent {
        Some(WidgetAccent::Custom(value)) => return crate::color::readable(value, dark),
        Some(WidgetAccent::Preset(i)) => config::ACCENTS[i],
        None => ("", light, night),
    };
    rgb(if dark { night } else { light }).into()
}

fn caption(title: &str, detail: &str, colors: &Palette) -> Div {
    div().min_w_0().flex_1().flex().flex_col().gap(px(2.0))
        .child(div().truncate().text_size(px(18.0)).line_height(px(23.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_owned()))
        .child(div().truncate().text_size(px(13.0)).line_height(px(17.0)).text_color(colors.secondary).child(detail.to_owned()))
}

fn value(text: &str, size: f32) -> Div {
    div().truncate().text_size(px(size)).line_height(px(size + 6.0)).font_weight(FontWeight::SEMIBOLD).child(text.to_owned())
}

fn divider(height: f32, colors: &Palette) -> Div {
    div().flex_none().w(px(1.0)).h(px(height)).bg(colors.primary.opacity(0.16))
}

impl Launcher {
    pub(super) fn full_sky(&self) -> bool {
        self.rows() == 1 && matches!(&self.answer, Some(Row::Widget(w)) if self.live_weather(w))
    }

    pub(super) fn toggle_forecast(&mut self, mode: Forecast, cx: &mut Context<Self>) {
        if self.sel != self.notices() { return; }
        if let Some(Row::Widget(widget)) = &self.answer && self.live_weather(widget)
            && let Some(Row::Widget(widget)) = &mut self.answer
            && let WidgetAction::Copy(Reading::Weather(w)) = &mut std::sync::Arc::make_mut(widget).action
        {
            let previous = w.scene();
            if !w.toggle_forecast(mode) { return; }
            if w.scene() != previous { self.sky_task = None; }
            self.follow();
            later(cx, flush);
            cx.notify();
        }
    }

    pub(super) fn use_color(&self, cx: &mut Context<Self>) {
        if let Some(Row::Widget(widget)) = self.row(self.sel)
            && let WidgetAction::Copy(Reading::Color(color)) = &widget.action
        {
            let accent = WidgetAccent::Custom(color.rgb);
            config::update(|c| c.widget_accent = (c.widget_accent != Some(accent)).then_some(accent));
            settings::redraw(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_temperature(&mut self, cx: &mut Context<Self>) {
        if self.sel == self.notices() && let Some(Row::Widget(widget)) = &mut self.answer
            && let WidgetAction::Copy(Reading::Weather(w)) = &mut std::sync::Arc::make_mut(widget).action
        {
            w.fahrenheit = !w.fahrenheit;
            cx.notify();
        }
    }

    pub(super) fn swap_units(&mut self, cx: &mut Context<Self>) {
        if let Some(Row::Widget(widget)) = self.row(self.sel)
            && widget.status != Status::Pending && let Some(query) = widget.reverse()
        {
            self.put(0..self.query.len(), &query, cx);
            if let Some(Row::Widget(next)) = &mut self.answer {
                std::sync::Arc::make_mut(next).reuse_rates(&widget);
            }
            later(cx, flush);
        }
    }

    pub(super) fn widget(&mut self, widget: &Widget, y: f32, cx: &mut Context<Self>) -> Div {
        let selected = self.sel == self.notices();
        let gap = if self.rows() > self.notices() + 1 { 4.0 } else { 0.0 };
        let height = self.layout().height(self.notices()) - gap;
        if self.live_weather(widget) && let WidgetAction::Copy(Reading::Weather(w)) = &widget.action {
            let mut view = div().absolute().top(px(y)).left_0().w_full().h(px(height));
            if !self.full_sky() {
                view = view.bg(rgb(0x182338)).children(self.sky.as_ref().map(|sky| sky.scene(false)));
            }
            return view.text_color(white()).when(!selected, |d| d.opacity(0.88)).child(self.sky_weather(w, cx));
        }
        let theme = config::get().widget_theme;
        let mut palette = launcher_palette(self.dark, self.solid);
        palette.highlight = accent(widget, self.dark);
        let colors = &palette;
        // Keep the content and seek bar in the same position in every theme.
        let mut card = div().absolute().top(px(y)).left(px(PAD)).w(px(W - 2.0 * PAD))
            .h(px(height)).border_1().border_color(gpui::transparent_black());
        if theme == WidgetTheme::Glass {
            let face = if selected { colors.highlight.opacity(if self.dark { 0.13 } else { 0.08 }) } else { colors.faint };
            card = card.rounded(px(RADIUS)).bg(colors.window.blend(face))
                .border_color(colors.primary.opacity(if selected { 0.13 } else { 0.045 }));
            if selected && !self.solid {
                card = card.child(div().absolute().inset_0().rounded(px(RADIUS - 1.0))
                    .border_t_1().border_color(white().opacity(if self.dark { 0.10 } else { 0.88 })));
            }
        } else if selected && self.rows() > 1 {
            card = card.rounded(px(7.0)).bg(colors.selection);
        }
        if let WidgetAction::Copy(Reading::Weather(w)) = &widget.action {
            return card.child(self.weather_card(widget, w, colors, cx));
        }
        let content = div().size_full().flex().items_center().px(px(INSET)).gap(px(12.0));
        if let Some(bundle) = widgets::player::bundle(widget.kind) {
            return card.child(self.player(widget, bundle, colors, cx));
        }
        if let WidgetAction::Copy(Reading::Color(color)) = &widget.action {
            return card.child(self.color_card(content, color, colors, cx));
        }
        let content = match &widget.action {
            WidgetAction::Copy(Reading::Clocks(clocks)) => clocks_card(content, clocks, colors, theme != WidgetTheme::Minimal),
            WidgetAction::Copy(Reading::Conversion { result, .. }) => self.conversion(content, widget, result, colors, cx),
            WidgetAction::Rates { to, .. } => self.conversion(content, widget, to, colors, cx),
            _ => {
                let dark = self.dark;
                let icon = self.art("weather", || art::app_icon("com.apple.weather", 56.0).or_else(|| art::glyph("cloud.sun.fill", 32.0, 56.0, dark, 0.95)));
                content.children(icon.map(|icon| img(icon).size(px(56.0)).flex_none()))
                    .child(caption(&widget.title, &widget.detail, colors))
                    .children(status(widget, colors))
            }
        };
        if widget.status == Status::Pending || matches!(widget.action, WidgetAction::None) {
            card.child(content)
        } else {
            card.child(content.id("widget-action").cursor_pointer().active(|d| d.opacity(0.8))
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.sel == this.notices() { this.activate(cx); }
                })))
        }
    }

    fn conversion(&mut self, content: Div, widget: &Widget, target: &str, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let (symbol, tint) = if widget.kind == WidgetKind::Currency { ("banknote", 0x009a77) } else { ("ruler", 0xf57828) };
        let icon = if config::get().widget_theme == WidgetTheme::Minimal { None } else { self.art(symbol, || art::tile(symbol, tint, 50.0)) };
        let dark = self.dark;
        let arrow = self.art("convert", || art::glyph("arrow.left.arrow.right", 16.0, 24.0, dark, 0.78));
        let hover = colors.faint;
        let swap = div().id("swap-direction").size(px(34.0)).rounded_full().flex().items_center().justify_center()
            .when(widget.status != Status::Pending, |d| d.cursor_pointer().hover(move |d| d.bg(hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.swap_units(cx);
                })))
            .children(arrow.map(|icon| img(icon).size(px(24.0))));
        content.child(div().flex_1().min_w_0().flex().items_center().gap(px(10.0))
                .children(icon.map(|icon| img(icon).flex_none().size(px(50.0))))
                .child(caption(&widget.title, &widget.detail, colors)))
            .child(swap)
            .child(div().flex_1().min_w_0().flex().flex_col().items_end()
                .child(value(target, if target.len() > 17 { 18.0 } else { 25.0 }).text_color(colors.highlight).max_w_full()).children(status(widget, colors)))
    }

    fn color_card(&self, content: Div, color: &crate::color::Color, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let mut row = content.child(div().flex_none().size(px(52.0)).rounded(px(11.0)).bg(rgb(color.rgb))
            .border_1().border_color(colors.primary.opacity(0.25)));
        for (i, format) in ["HEX", "RGB", "HSL"].into_iter().enumerate() {
            let text = color.formats[i].clone();
            let hover = colors.highlight.opacity(if self.dark { 0.17 } else { 0.12 });
            let button = div().id(format).flex().flex_col().justify_center().gap(px(3.0)).px(px(10.0)).h(px(54.0))
                .when(i != 0, |d| d.flex_1()).when(i == 0, |d| d.w(px(109.0)))
                .rounded(px(8.0)).cursor_pointer()
                .hover(move |d| d.bg(hover)).active(|d| d.opacity(0.7))
                .child(div().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(format))
                .child(value(&text, 14.0).when(i == color.preferred, |d| d.text_color(colors.highlight).underline()))
                .on_click(cx.listener(move |_, _, _, cx| {
                    if !config::preview() && !native::UNSEEN.load(Ordering::Relaxed) && clipboard::copy(&text).is_some() { later(cx, hide); }
                }));
            row = row.child(button);
        }
        row
    }

    pub(super) fn live_weather(&self, widget: &Widget) -> bool {
        matches!(&widget.action, WidgetAction::Copy(Reading::Weather(w)) if w.has_sky())
            && !self.solid && config::get().widget_theme == WidgetTheme::Live
    }

    pub(super) fn choose_column(&mut self, number: usize, cx: &mut Context<Self>) {
        if self.sel != self.notices() { return; }
        let compact = matches!(&self.answer, Some(Row::Widget(w)) if !self.live_weather(w));
        if compact && number > 3 { return; }
        let Some(Row::Widget(widget)) = &mut self.answer else { return };
        match &mut std::sync::Arc::make_mut(widget).action {
            WidgetAction::Copy(Reading::Weather(w)) => {
                let previous = w.scene();
                let reveal = !compact && w.forecast.is_none() && number != 0;
                if reveal {
                    if number > w.hours.len() { return; }
                    w.toggle_forecast(Forecast::Hourly);
                }
                if !w.select(number) { return; }
                // Keep the previous sky visible during the first decode.
                if w.scene() != previous { self.sky_task = None; }
                if reveal {
                    self.follow();
                    later(cx, flush);
                }
            }
            WidgetAction::Copy(Reading::Color(c)) if (1..=3).contains(&number) => c.preferred = number - 1,
            _ => return,
        }
        cx.notify();
    }

    // One uninterrupted sky, with the current reading in the quiet centre.
    // The thin rule and fixed column widths keep the timeline steady as it updates.
    fn sky_weather(&mut self, w: &widgets::weather::Observation, cx: &mut Context<Self>) -> Div {
        let condition = w.description();
        let location = w.selected_date().unwrap_or(&w.region).to_uppercase();
        let headline = w.headline();
        let temperature = div().text_size(px(38.0)).line_height(px(41.0)).font_weight(FontWeight::LIGHT)
            .text_color(white().opacity(0.96)).ml(px(10.0)).child(headline);
        let label = |text: String, size, line| div().max_w(px(334.0)).truncate().text_size(px(size)).line_height(px(line)).child(text);
        let detail = w.high_low().map_or_else(|| condition.to_owned(), |range| format!("{condition}   ·   {range}"));
        let summary = div().id("current-weather").w_full().flex_1().flex().flex_col().items_center().justify_center()
            .child(label(location, 9.0, 11.0).font_weight(FontWeight::SEMIBOLD).text_color(white().opacity(0.85)))
            .child(label(w.city.clone(), 17.0, 20.0).font_weight(FontWeight::MEDIUM))
            .child(temperature)
            .child(label(detail, 12.0, 16.0).font_weight(FontWeight::MEDIUM).text_color(white().opacity(0.94)))
            .cursor_pointer().active(|d| d.opacity(0.82))
            .on_click(cx.listener(|this, _, _, cx| {
                if this.sel == this.notices() { this.activate(cx); }
            }));
        let view = div().size_full().flex().flex_col().items_center().px(px(20.0)).child(summary);
        if w.forecast.is_none() { return view; }
        let mut strip = div().flex().w_full().flex_none().mt(px(5.0)).h(px(FORECAST_H - 5.0)).border_t_1().border_color(white().opacity(0.19));
        let mut column = |number: usize, title: &str, name: &'static str, temperature: String| {
            let selected = if number == 0 { w.selected_date().is_none() } else { w.selected(number - 1) };
            let icon = self.weather_icon(name, 21.0, true);
            div().id(("forecast", number)).flex_1().min_w_0().flex().flex_col().items_center().justify_center().gap(px(2.0))
                .text_size(px(12.0)).line_height(px(16.0)).cursor_pointer()
                .text_color(white().opacity(if selected { 1.0 } else { 0.88 }))
                .hover(|style| style.text_color(white())).active(|style| style.opacity(0.67))
                .child(div().max_w_full().truncate().font_weight(if selected { FontWeight::BOLD } else { FontWeight::MEDIUM }).child(title.to_owned()))
                .child(icon)
                .child(div().whitespace_nowrap().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child(temperature))
                .when(selected, |cell| cell.child(div().absolute().bottom(px(1.0)).w(px(14.0)).h(px(2.0)).rounded_full().bg(white().opacity(0.9))))
                .on_click(cx.listener(move |this, _, _, cx| this.choose_column(number, cx)))
        };
        strip = strip.child(column(0, &w.now.label, w.now.symbol(), w.reading(&w.now)));
        if w.hourly() {
            for (i, hour) in w.hours.iter().enumerate() {
                strip = strip.child(column(i + 1, &hour.label, hour.symbol(), w.reading(hour)));
            }
        } else {
            for (i, day) in w.days.iter().enumerate() {
                strip = strip.child(column(i + 1, &day.weekday, day.symbol(), w.range(day)));
            }
        }
        view.child(strip)
    }

    fn weather_card(&mut self, widget: &Widget, w: &widgets::weather::Observation, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let detail = w.humidity_text().or_else(|| w.selected_date().map(str::to_owned)).unwrap_or_default();
        let current = div().flex().flex_1().min_w_0().items_center().gap(px(12.0))
            .child(self.weather_icon(w.symbol(), 50.0, self.dark))
            .child(caption(&widget.title, &widget.detail, colors))
            .child(div().flex_none().flex().flex_col().items_end()
                .child(value(&w.temperature(), 23.0).text_color(colors.highlight))
                .child(div().text_size(px(12.0)).text_color(colors.secondary).child(detail)));
        let row = div().size_full().flex().items_center().px(px(15.0)).gap(px(12.0)).justify_between()
            .child(current.id("current-weather").cursor_pointer().active(|d| d.opacity(0.82))
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.sel == this.notices() { this.activate(cx); }
                })));
        if w.days.is_empty() { return row; }
        let mut forecast = div().flex().items_center().flex_none();
        let hover = colors.highlight.opacity(0.12);
        for (i, day) in w.days.iter().take(3).enumerate() {
            let cell = div().id(("forecast", i)).flex().flex_col().items_center().justify_center().rounded(px(7.0))
                .w(px(72.0)).h(px(71.0)).text_size(px(12.0)).cursor_pointer()
                .when(w.selected(i), |cell| cell.text_color(colors.highlight).font_weight(FontWeight::BOLD)
                    .child(div().absolute().bottom(px(1.0)).w(px(14.0)).h(px(2.0)).rounded_full().bg(colors.highlight)))
                .when(!w.selected(i), |cell| cell.hover(move |style| style.bg(hover)))
                .active(|style| style.opacity(0.75))
                .child(day.weekday.clone()).child(self.weather_icon(day.symbol(), 27.0, self.dark))
                .child(div().whitespace_nowrap().font_weight(FontWeight::MEDIUM).child(w.range(day)))
                .on_click(cx.listener(move |this, _, _, cx| this.choose_column(i + 1, cx)));
            forecast = forecast.child(cell);
        }
        row.child(divider(48.0, colors)).child(forecast)
    }

    fn weather_icon(&mut self, symbol: &'static str, side: f32, dark: bool) -> Div {
        let icon = self.art.entry((symbol, dark)).or_insert_with(|| art::weather(symbol, dark)).clone();
        div().size(px(side)).flex_none().children(icon.map(|icon| img(icon).size(px(side))))
    }
}

fn status(widget: &Widget, colors: &Palette) -> Option<Div> {
    let label = match widget.status {
        Status::Ready => return None,
        Status::Pending => t("widget.loading"),
        Status::Failed => t("widget.failed"),
    };
    Some(div().flex_none().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(colors.secondary).child(label))
}

fn clocks_card(mut content: Div, clocks: &[Clock], colors: &Palette, show_dials: bool) -> Div {
    if let [clock] = clocks {
        return content.when(show_dials, |d| d.child(dial(clock.seconds, 56.0)))
            .child(caption(&clock.name, &clock.date, colors))
            .child(value(&clock.time, 31.0).flex_none().text_color(colors.highlight));
    }
    for (i, clock) in clocks.iter().enumerate() {
        if i > 0 {
            content = content.child(divider(48.0, colors));
        }
        let small = clocks.len() == 3;
        let labels = div().min_w_0().flex_1().flex().flex_col()
            .child(div().truncate().text_size(px(14.0)).line_height(px(18.0)).font_weight(FontWeight::MEDIUM).child(clock.name.clone()))
            .child(value(&clock.time, if small { 20.0 } else { 23.0 }).text_color(colors.highlight))
            .child(div().truncate().text_size(px(12.0)).line_height(px(16.0)).text_color(colors.secondary).child(clock.date.clone()));
        content = content.child(div().flex_1().min_w_0().flex().items_center().gap(px(10.0))
            .when(show_dials, |d| d.child(dial(clock.seconds, if small { 44.0 } else { 54.0 }))).child(labels));
    }
    content
}

// Use the same instant as the digital readout. A clock app icon would show
// the same hands for every city.
fn dial(seconds: u32, side: f32) -> Div {
    let night = !(6 * 3600..18 * 3600).contains(&seconds);
    let ink = if night { white() } else { rgb(0x252044).into() };
    let face = if night { rgb(0x212040).into() } else { white() };
    let dial = canvas(|_, _, _| (), move |bounds, _, window, _| {
        let center = bounds.center();
        let radius = side / 2.0;
        let spot = |turn: f32, distance: f32| {
            let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
            center + point(px(sin * distance), px(-cos * distance))
        };
        let dot = |at, diameter| fill(Bounds::centered_at(at, size(px(diameter), px(diameter))), ink).corner_radii(px(diameter / 2.0));
        for i in 0..12 {
            window.paint_quad(dot(spot(i as f32 / 12.0, radius - 5.0), if i % 3 == 0 { 2.5 } else { 1.4 }));
        }
        let seconds = seconds as f32;
        let red = rgb(0xff4b56).into();
        for (period, length, width, color) in [(43200.0, 0.46, 2.8, ink), (3600.0, 0.70, 1.9, ink), (60.0, 0.82, 1.0, red)] {
            let turn = seconds % period / period;
            let mut hand = PathBuilder::stroke(px(width));
            hand.move_to(spot(turn, if period == 60.0 { -4.0 } else { 0.0 }));
            hand.line_to(spot(turn, radius * length));
            if let Ok(path) = hand.build() {
                window.paint_path(path, color);
            }
        }
        window.paint_quad(fill(Bounds::centered_at(center, size(px(4.0), px(4.0))), red).corner_radii(px(2.0)));
    });
    div().size(px(side)).flex_none().rounded_full().bg(face).shadow_sm().child(dial.size_full())
}
