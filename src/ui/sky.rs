//! A Retina sky and one transparent atmospheric layer, both rendered in Blender.
//! Decode only the requested scene, off the input thread.
use super::*;
use crate::widgets::{Action, Reading, weather::Condition};
use image::{Frame, ImageFormat, RgbaImage};
use std::io::Cursor;
use std::sync::Arc;

type WebP = &'static [u8];

macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!("../../assets/weather/", $name, ".webp")) as WebP
    };
}

fn panorama(condition: Condition, night: bool) -> Option<WebP> {
    use Condition::*;
    let (day, evening) = match condition {
        Clear => (asset!("clear"), asset!("night-clear")),
        Fair => (asset!("fair"), asset!("night-fair")),
        Overcast => (asset!("overcast"), asset!("night-overcast")),
        Fog => (asset!("fog"), asset!("night-fog")),
        Rain | Drizzle => (asset!("rain"), asset!("night-rain")),
        Snow => (asset!("snow"), asset!("night-snow")),
        Storm => (asset!("storm"), asset!("night-storm")),
        Unknown => return None,
    };
    Some(if night { evening } else { day })
}

type Decoder = image_webp::WebPDecoder<Cursor<WebP>>;

pub(super) struct Sky {
    backdrop: Sprite,
    frames: Vec<Sprite>,
    index: usize,
    opacity: f32,
}

// GPUI's sprite atlas expects unpremultiplied BGRA.
fn sprite(mut pixels: RgbaImage) -> Sprite {
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(gpui::RenderImage::new(vec![Frame::new(pixels)]))
}

fn next(decoder: &mut Decoder) -> Option<(Sprite, Duration)> {
    let (width, height) = decoder.dimensions();
    let mut pixels = RgbaImage::new(width, height);
    let delay = decoder.read_frame(&mut pixels).ok()?;
    Some((sprite(pixels), Duration::from_millis(delay.into())))
}

impl Sky {
    // Decode the first frame with the sky,
    // leaving subsequent frames for the first pass through the loop.
    fn open(condition: Condition, night: bool) -> Option<(Self, Decoder, Duration)> {
        use Condition::*;
        let plate = image::load_from_memory_with_format(panorama(condition, night)?, ImageFormat::WebP).ok()?;
        let backdrop = sprite(plate.into_rgba8());
        let (film, opacity) = match condition {
            Clear if night => (asset!("stars"), 1.0),
            Clear => (asset!("clouds"), 0.10),
            Fair => (asset!("clouds"), if night { 0.15 } else { 0.33 }),
            Overcast => (asset!("clouds"), if night { 0.21 } else { 0.42 }),
            Fog => (asset!("clouds"), if night { 0.30 } else { 0.48 }),
            Drizzle => (asset!("drizzle"), 0.85),
            Rain => (asset!("showers"), 0.92),
            Snow => (asset!("flakes"), 0.95),
            Storm => (asset!("lightning"), 1.0),
            Unknown => return None,
        };
        let mut decoder = Decoder::new(Cursor::new(film)).ok()?;
        if !decoder.is_animated() || !decoder.has_alpha() { return None; }
        let (frame, interval) = next(&mut decoder)?;
        // A slower, independent cadence keeps wisps and stars from racing
        // across the sky at the speed of raindrops.
        let interval = match condition {
            Clear | Fair | Overcast | Fog => interval * 2,
            _ => interval,
        };
        Some((Self { backdrop, frames: vec![frame], index: 0, opacity }, decoder, interval))
    }

    pub(super) fn scene(&self, full: bool) -> Div {
        // Anchor the moon and sun next to the reading as the forecast folds.
        // The native panel clips its own corners.
        let height = H - LIST_H + 2.0 * ROW_H + widget::FORECAST_H;
        let layer = |sprite: &Sprite| img(sprite.clone()).absolute().top(px(if full { 0.0 } else { -LIST_Y }))
            .left_0().w_full().h(px(height))
            .object_fit(gpui::ObjectFit::Cover);
        div().absolute().inset_0().overflow_hidden()
            .child(layer(&self.backdrop))
            .child(layer(&self.frames[self.index]).opacity(self.opacity))
    }
}

impl Launcher {
    pub(super) fn clear_sky(&mut self) {
        self.sky_task = None;
        self.retire_sky();
    }

    fn retire_sky(&mut self) {
        if let Some(sky) = self.sky.take() {
            self.stale.push(sky.backdrop);
            self.stale.extend(sky.frames);
        }
    }

    // Drop the timer, decoder and texture cache as soon as the card scrolls
    // out of view. Returning to it restarts the loop without another lookup.
    pub(super) fn sync_sky(&mut self, cx: &mut Context<Self>) {
        let Some(Row::Widget(widget)) = &self.answer else { return };
        let Action::Copy(Reading::Weather(w)) = &widget.action else { return };
        if !self.live_weather(widget) || w.scene().0 == Condition::Unknown || self.offset >= self.layout().top(self.notices() + 1) {
            self.clear_sky();
            return;
        }
        if self.sky_task.is_some() { return; }
        let (condition, night) = w.scene();
        let still = self.reduce_motion;
        // Refresh drops this task on edit, close or mode change. Only wake at
        // the loop's cadence, independent of the display refresh rate.
        self.sky_task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let Some((sky, mut decoder, interval)) = executor.spawn(async move { Sky::open(condition, night) }).await else { return };
            let loaded = this.update(cx, |this, cx| {
                this.retire_sky();
                this.sky = Some(sky);
                cx.notify();
            });
            if loaded.is_err() || still || interval.is_zero() { return; }
            let mut deadline = Instant::now() + interval;
            let count = decoder.num_frames() as usize;
            for step in 1usize.. {
                let frame = if step < count {
                    let Some((reader, sprite)) = executor.spawn(async move {
                        let (sprite, _) = next(&mut decoder)?;
                        Some((decoder, sprite))
                    }).await else { break };
                    decoder = reader;
                    Some(sprite)
                } else {
                    None
                };
                executor.timer(deadline.saturating_duration_since(Instant::now())).await;
                let active = this.update(cx, |this, cx| {
                    let Some(sky) = &mut this.sky else { return false };
                    sky.frames.extend(frame);
                    sky.index = step % count;
                    cx.notify();
                    true
                });
                if !active.unwrap_or(false) { break; }
                deadline = deadline.max(Instant::now()) + interval;
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_scenes_open_with_a_single_frame() {
        use Condition::*;
        for condition in [Clear, Fair, Overcast, Fog, Drizzle, Rain, Snow, Storm] {
            for night in [false, true] {
                let (still, decoder, interval) = Sky::open(condition, night).unwrap();
                assert_eq!(still.backdrop.size(0), size(1356.into(), 548.into()));
                assert_eq!(still.frames.len(), 1);
                assert_eq!(decoder.num_frames(), 64);
                let delay = if matches!(condition, Clear | Fair | Overcast | Fog) { 120 } else { 60 };
                assert_eq!(interval, Duration::from_millis(delay));
            }
        }
        assert!(Sky::open(Unknown, false).is_none());
    }

    #[test]
    fn animated_layers_have_transparent_moving_frames() {
        use Condition::*;
        for (condition, night) in [(Clear, true), (Fog, false), (Drizzle, false), (Rain, false), (Snow, false), (Storm, true)] {
            let (still, mut decoder, _) = Sky::open(condition, night).unwrap();
            let first = still.frames[0].as_bytes(0).unwrap();
            for _ in 1..decoder.num_frames() {
                let (frame, delay) = next(&mut decoder).unwrap();
                let pixels = frame.as_bytes(0).unwrap();
                assert!(pixels != first);
                assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 0));
                assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 30));
                assert_eq!(delay, Duration::from_millis(60));
            }
        }
    }
}
