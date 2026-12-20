//! Read local playback state only for the requested player. No network or artwork downloads.
use super::{Control, Kind, capture};
use objc2::encode::{Encoding, RefEncode};
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSString;
use std::{process::Command, time::Instant};

#[derive(Clone, Debug)]
pub struct Playback {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub duration: u32,
    position: u32,
    sampled: Instant,
}

impl Playback {
    pub(crate) fn parse(json: &str) -> Option<Self> {
        let data: serde_json::Value = serde_json::from_str(json).ok()?;
        let text = |key: &str| data[key].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        let seconds = |key: &str| data[key].as_f64().unwrap_or_default().max(0.0) as u32;
        Some(Self {
            title: text("title"),
            artist: text("artist"),
            playing: data["playing"].as_bool()?,
            duration: seconds("duration"),
            position: seconds("position"),
            sampled: Instant::now(),
        })
    }

    pub fn elapsed(&self) -> u32 {
        let since = if self.playing { self.sampled.elapsed().as_secs() as u32 } else { 0 };
        self.position.saturating_add(since).min(self.duration)
    }
}

pub fn bundle(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Music => Some("com.apple.Music"),
        Kind::Spotify => Some("com.spotify.client"),
        _ => None,
    }
}

// Only borrow the address descriptor. Foundation owns its storage.
#[repr(C)]
struct AEDesc {
    _opaque: [u8; 0],
}

// SAFETY: matches the pointer returned by -[NSAppleEventDescriptor aeDesc].
unsafe impl RefEncode for AEDesc {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct(
        "AEDesc",
        &[Encoding::UInt, Encoding::Pointer(&Encoding::Pointer(&Encoding::Struct("OpaqueAEDataStorageType", &[])))],
    ));
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AEDeterminePermissionToAutomateTarget(target: *const AEDesc, class: u32, event: u32, prompt: u8) -> i32;
}

// Run off the main thread. Merely typing a query must neither launch a
// player nor bring up a macOS Automation prompt.
fn authorized(bundle: &str) -> bool {
    objc2::rc::autoreleasepool(|_| {
        let id = NSString::from_str(bundle);
        let any = u32::from_be_bytes(*b"****");
        // SAFETY: the retained descriptor owns the AEAddressDesc throughout the call.
        unsafe {
            let descriptor: Retained<AnyObject> = msg_send![class!(NSAppleEventDescriptor), descriptorWithBundleIdentifier: &*id];
            let address: *const AEDesc = msg_send![&descriptor, aeDesc];
            !address.is_null()
                && NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).count() != 0
                && AEDeterminePermissionToAutomateTarget(address, any, any, 0) == 0
        }
    })
}

pub fn read(kind: Kind, command: Option<Control>) -> Option<Playback> {
    let bundle = bundle(kind)?;
    if command.is_none() && !authorized(bundle) {
        return None;
    }
    let verb = match command {
        None => "status".to_string(),
        Some(Control::Previous) => "previous".to_string(),
        Some(Control::Toggle) => "toggle".to_string(),
        Some(Control::Next) => "next".to_string(),
        Some(Control::Seek(seconds)) => seconds.to_string(),
    };
    let output = capture(Command::new("/usr/bin/osascript").args(["-l", "JavaScript", "-e", include_str!("player.js"), bundle, &verb]))?;
    Playback::parse(&output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_player_needs_no_automation() {
        assert!(!authorized("example.invalid.absent-player"));
    }

    #[test]
    fn track_and_progress() {
        let paused = Playback::parse(r#"{"playing":false,"title":"Side A\nLive","artist":"One · Two","position":45.7,"duration":62}"#).unwrap();
        assert_eq!(paused.title, "Side A Live");
        assert_eq!(paused.artist, "One · Two");
        assert_eq!(paused.elapsed(), 45);
        let mut playing = Playback::parse(r#"{"playing":true,"duration":60,"position":59}"#).unwrap();
        playing.sampled -= std::time::Duration::from_secs(3);
        assert_eq!(playing.elapsed(), 60);
        assert_eq!(Playback::parse(r#"{"playing":true}"#).unwrap().elapsed(), 0);
        assert!(Playback::parse("{}").is_none());
    }
}
