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
| Apps | Fuzzy search that handles typos and finds apps by their name in any of your system languages. |
| Files | Searches everything Spotlight has indexed. |
| Clipboard history | Your last 200 copied texts, searchable and pasted straight into the app you are using. |
| Window management | Snap the active window to a half of the screen, maximize or center it, or undo the last move. |
| Hotkeys | Global shortcuts for the launcher, the clipboard and each window action, all configurable. |
| System | Opens System Settings panes directly; sleep, restart, shut down, empty trash, toggle dark mode. |
| Calculator | Math expressions and unit conversions, copied with Return. |
| Languages | English, German, French, Spanish, Italian, Portuguese (Brazil and Portugal), Dutch, Swedish, Danish, Norwegian, Finnish, Polish. |

## Network

None. No telemetry, no update checks, no crash reports. The binary does not link any networking code:

```sh
nm -u target/release/vela | grep -E '_socket$|_connect$|_getaddrinfo|CFNetwork|NSURLSession'   # prints nothing
```

Settings, history and the clipboard are stored as plain text in `~/Library/Application Support/Vela`.

## Build

```sh
./bundle.sh /Applications   # needs Rust: https://rustup.rs
open /Applications/Vela.app
```

## Credits

- [GPUI](https://www.gpui.rs)
- [objc2](https://github.com/madsmtm/objc2)
