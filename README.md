<div align="center">
    <img src="docs/icon.png" width="128" alt="Vela icon">
    <h1>Vela</h1>
    <p>A fast, private launcher for macOS, written in Rust.</p>
    <br>
    <img src="docs/launcher.png" alt="The launcher">
</div>

## Features

| | |
| --- | --- |
| Apps | Search by name in any of your system languages, even with typos. Vela closes immediately and brings the selected app to the front, whether it's already running or just starting up. |
| Recommendations | With “Learn from what I open” enabled, Vela ranks direct matches by how often you select them in the launcher. Apps, commands, settings panes and files follow the same rules. Older choices carry less weight as you make new ones. |
| Files | Searches everything Spotlight has indexed. Type `project folder`, `dossier projet` or `carpeta proyecto` to see matching folders first. Keywords in all 13 supported locales work for folders, files, PDFs, documents, images, videos, audio, spreadsheets and presentations. Quote a keyword or use it alone to search for it literally. |
| Web links | Type `youtube.com` or paste an HTTP or HTTPS link and press Return to open it in your default browser. Vela uses HTTPS when you leave out the scheme. |
| Clipboard history | Your last 200 copied texts, searchable and pasted straight into the app you are using. |
| Window management | Move the active window to the previous (⌃⌥⇧←) or next (⌃⌥⇧→) display, snap it to half the screen, maximize or center it, or undo the last move. |
| Hotkeys | Global shortcuts for the launcher, the clipboard and each window action, all configurable. |
| System | Opens System Settings panes directly; sleep, restart, shut down, empty trash, toggle dark mode. |
| Calculator | Math expressions and unit conversions, copied with Return. |
| Updates | Keeps itself up to date, as much on its own as you let it. |
| Languages | English, German, French, Spanish, Italian, Portuguese (Brazil and Portugal), Dutch, Swedish, Danish, Norwegian, Finnish, Polish. |

## Install

Download `Vela.dmg` from the [latest release](https://github.com/flosiebels/vela/releases/latest), open it and drag Vela to Applications. From there on it keeps itself up to date. It runs on macOS 12 or later, on Apple Silicon and Intel.

## Network

One connection: Vela asks GitHub whether there is a newer version of it, when it starts and every 15 minutes, and downloads the one it finds. If GitHub does not answer or the download fails, it tries again, sooner at first and then less often. Nothing about you or your Mac is sent. No telemetry, no crash reports.

How much of that happens on its own is yours to say, in Settings under Updates:

| | |
| --- | --- |
| Install automatically | Looks, downloads and installs, restarting while no window of Vela's is open. |
| Download automatically | Looks and downloads. The update waits as the first row of the launcher until you press Return on it. |
| Check automatically | Only looks. Return on the row downloads and installs. |
| Check manually | Connects to nothing until you run "Check for Updates". |

An update is installed only if it is newer and signed by the same developer as the Vela you have. A copy you build yourself has no updater and connects to nothing.

macOS's own `curl` does the asking and the downloading, so the binary still links no networking code:

```sh
nm -u target/release/vela | grep -E '_socket$|_connect$|_getaddrinfo|CFNetwork|NSURLSession'   # prints nothing
```

Settings, history and the clipboard are stored as plain text in `~/Library/Application Support/Vela`. A downloaded update waits there too.

## Build

Run `cargo run` to test a development build alongside your installed copy. Press **⌥ Space** to open **Vela Test**. If your regular launcher uses the same shortcut, change its hotkey first. Quit the test copy from its **Vela Test** menu or press Ctrl+C in Terminal.

Vela Test keeps its own settings and history in `~/Library/Application Support/Vela Test`. Clipboard history and window shortcuts start disabled. To test an optimized build, use `cargo run --release -- --test-instance`.

To install a release build, run

```sh
./bundle.sh /Applications   # needs Rust: https://rustup.rs
open /Applications/Vela.app
```

`./dmg.sh` makes `Vela.dmg` of the app that `./bundle.sh` built: the disk image that opens as a window to drag Vela to Applications in.

`./release.sh` publishes the version in `Cargo.toml` as a release: signed with a Developer ID certificate, notarized, and uploaded to GitHub.

## Translations

Edit English wording in `lang/en.txt`. For example, in `settings.tab.general.title = General`, change only the value after ` = `. All languages use the same stable keys. Missing translations fall back to English.

For new text, add the key to each file in `lang/` and use `t("settings.tab.general.title")` with the appropriate key in Rust. Keep any `{}` placeholders in each translation. Run `cargo test lang::` to check the catalogs.

For file searches, each `files.hint.*` value lists comma-separated keywords. A keyword can contain spaces, as in `hoja de cálculo`. All locales are active together. Case and accents are ignored when matching keywords. Run `cargo test files::` to check them.

## Credits

- [GPUI](https://www.gpui.rs)
- [objc2](https://github.com/madsmtm/objc2)

## License

[MIT](LICENSE)
