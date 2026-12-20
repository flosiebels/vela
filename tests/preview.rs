//! Offscreen checks for a logged-in macOS session. All profiles are disposable.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
#[ignore = "requires a macOS window server and a Latin keyboard layout"]
fn preview_isolated_history_controls() {
    let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let output = std::env::temp_dir().join(format!("vela-previews-{}-{}", std::process::id(), start.as_nanos()));
    fs::DirBuilder::new().mode(0o700).create(&output).unwrap();
    let home = output.join("home");
    let support = home.join("Library/Application Support");
    let preview = support.join("Vela Preview");
    let regular = support.join("Vela");
    fs::create_dir_all(&preview).unwrap();
    fs::create_dir(&regular).unwrap();

    let settings = "files = no\nwindows = no\nhistory = yes\nclipboard = yes\nclipboard_save = yes\nclipboard_paste = no\nupdates = manual\nmenu_icon = no\n";
    let learned = "use\t5\tcommand.settings\npick\t5\tworkshop\tcommand.settings\nquery\tWorkshop\n";
    let samples = [
        "Design review · Thursday at 10",
        "https://example.com/field-notes",
        "Updated the design checklist",
        "A short guide to native plants",
        "#278AC5",
        "Add keyboard shortcuts to the design notes",
        "https://example.org/workshop",
        "Bring pencils and tracing paper",
    ];
    let clips: String = samples.iter().enumerate().map(|(i, text)| format!("{}\t{text}\n", start.as_secs() - i as u64 * 780)).collect();
    for profile in [&preview, &regular] {
        fs::write(profile.join("settings"), settings).unwrap();
        fs::write(profile.join("learned"), learned).unwrap();
        fs::write(profile.join("clipboard"), &clips).unwrap();
    }

    let shot = |name: &str, subject: &str, theme: &str| {
        let image = output.join(format!("{name}.png"));
        let status = Command::new(env!("CARGO_BIN_EXE_vela"))
            .env("HOME", &home)
            .env_remove("VELA_SEEN")
            .env_remove("VELA_UPDATE")
            .env("VELA_WIDGET", "sample:2:night")
            .arg("--shot").arg(&image).args([subject, "en", theme])
            .status().unwrap();
        assert!(status.success(), "failed to render {name}");
        let png = fs::read(image).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        // A window capture can inherit a machine-specific display profile.
        // Check the metadata chunks, leaving the compressed pixels alone.
        let mut chunks = &png[8..];
        let mut srgb = false;
        while !chunks.is_empty() {
            let size = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
            let kind = &chunks[4..8];
            assert_ne!(kind, b"iCCP");
            srgb |= kind == b"sRGB";
            chunks = &chunks[size + 12..];
        }
        assert!(srgb);
        u32::from_be_bytes(png[20..24].try_into().unwrap())
    };
    let read = |file: &str| fs::read_to_string(preview.join(file)).unwrap();
    shot("clipboard", "clipboard:", "2");
    shot("matches", "clipboard:notes design", "1");
    shot("removed", "clipboard:design↓⌘⇧⌫", "2");
    let remaining = read("clipboard");
    assert_eq!(remaining.lines().count(), samples.len() - 1);
    for (i, sample) in samples.iter().enumerate() {
        assert_eq!(remaining.contains(sample), i != 2);
    }
    shot("paused", "clipboard:⌘p", "2");
    assert!(read("settings").contains("clipboard_paused = yes"));
    shot("resumed", "clipboard:⌘p", "1");
    assert!(read("settings").contains("clipboard_paused = no"));

    // Click the Search tab and its recall switch. Relaunch before pressing ↑.
    let expanded = shot("recalled", "↑", "1");
    shot("search", "settings@84,185@646,277", "1");
    assert!(read("settings").contains("remember_queries = no"));
    assert_eq!(read("learned"), "use\t5.0000\tcommand.settings\n");
    assert!(shot("compact", "↑", "1") * 2 < expanded);
    for file in ["clipboard", "learned", "settings"] {
        assert_eq!(fs::metadata(preview.join(file)).unwrap().permissions().mode() & 0o077, 0);
    }

    // Turn off saving in Clipboard settings. Only the preview may change.
    shot("clipboard-settings", "settings@84,224@646,218", "1");
    assert!(read("settings").contains("clipboard_save = no"));
    assert!(!preview.join("clipboard").exists());
    shot("privacy", "settings@84,301", "2");

    // Sample data stays inside the preview. Exercise the same keyboard and
    // appearance controls as a real lookup, including saving a custom color.
    let folded = shot("today", "weather Berlin", "1");
    let weather = shot("forecast", "weather Berlin⌘8⌘f", "2");
    assert_eq!(shot("daily", "weather Berlin⌘d⌘3", "1"), weather);
    assert_eq!(shot("folded", "weather Berlin⌘e⌘4⌘e", "2"), folded);
    assert_eq!(shot("clocks", "time New York, Tokyo, London", "1"), folded);
    shot("units", "5 km to mi⌘r", "2");
    shot("rates", "25 USD to EUR⌘r", "1");
    shot("player", "spotify controls⌘l", "2");
    shot("color", "#278AC5⌘3⌘u", "1");
    assert!(read("settings").contains("widget_accent = #278AC5"));
    shot("automatic", "#278AC5⌘u", "2");
    assert!(read("settings").contains("widget_accent = auto"));
    shot("appearance", "settings@84,147@568,343@564,388", "1");
    assert!(read("settings").contains("widget_theme = glass"));
    assert!(read("settings").contains("widget_accent = rose"));
    // Reduce Transparency also uses the compact forecast in the Live theme.
    assert!(shot("glass", "weather Berlin⌘1⌘0", "1") <= weather);

    // A read error must not be treated as a fresh profile or an empty list.
    let damaged = b"invalid \xff";
    fs::write(preview.join("settings"), settings).unwrap();
    fs::write(preview.join("clipboard"), damaged).unwrap();
    shot("history-error", "settings@84,224", "1");
    assert_eq!(fs::read(preview.join("clipboard")).unwrap(), damaged);
    fs::write(preview.join("settings"), damaged).unwrap();
    shot("settings-error", "settings@84,224@646,132", "2");
    assert_eq!(fs::read(preview.join("settings")).unwrap(), damaged);
    assert_eq!(fs::read(preview.join("clipboard")).unwrap(), damaged);
    assert_eq!(fs::read_to_string(regular.join("clipboard")).unwrap(), clips);
    assert_eq!(fs::read_to_string(regular.join("learned")).unwrap(), learned);
    assert_eq!(fs::read_to_string(regular.join("settings")).unwrap(), settings);
    assert_eq!(fs::read_dir(regular).unwrap().count(), 3);

    fs::remove_dir_all(home).unwrap();
    if std::env::var_os("VELA_KEEP_PREVIEWS").is_some() {
        println!("Previews saved in {}", output.display());
    } else {
        fs::remove_dir_all(output).unwrap();
    }
}
