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
| Recommendations | Vela favors whole words, then the beginnings of words. Searching for `word` puts Microsoft Word ahead of 1Password. With “Learn from what I open” enabled, your selections rank similar matches across apps, commands, settings panes and files. Older choices carry less weight as you make new ones. |
| Files | Searches everything Spotlight has indexed. Type `project folder`, `dossier projet` or `carpeta proyecto` to see matching folders first. While you’re typing `project folde`, matching filenames appear above suggested folders. Keywords in all 13 supported locales work for folders, files, PDFs, documents, images, videos, audio, spreadsheets and presentations. Quote a keyword or use it alone to search for it literally. |
| Web links | Type `youtube.com` or paste an HTTP or HTTPS link and press Return to open it in your default browser. Vela uses HTTPS when you leave out the scheme. |
| Clipboard history | Search up to 200 copied texts. Pause capture, remove individual entries, and choose whether to save new copies between launches. |
| Window management | Move the active window to the previous (⌃⌥⇧←) or next (⌃⌥⇧→) display, snap it to half the screen, maximize or center it, or undo the last move. |
| Hotkeys | Global shortcuts for the launcher, the clipboard and each window action, all configurable. |
| System | Opens System Settings panes directly; sleep, restart, shut down, empty trash, toggle dark mode. |
| Calculator | Math expressions and unit conversions, copied with Return. |
| [Search widgets](#search-widgets) | Check the forecast, compare world clocks, convert units, currencies and colors, or control playback. Widgets appear only for matching searches. |
| Updates | Keeps itself up to date, as much on its own as you let it. |
| Languages | English, German, French, Spanish, Italian, Portuguese (Brazil and Portugal), Dutch, Swedish, Danish, Norwegian, Finnish, Polish. |

## Install

Download `Vela.dmg` from the [latest release](https://github.com/flosiebels/vela/releases/latest), open it and drag Vela to Applications. From there on it keeps itself up to date. It runs on macOS 12 or later, on Apple Silicon and Intel.

## Search widgets

Each widget is one keyboard selection. Press Return to copy a reading and close Vela. With no search text selected, ⌘C copies the reading and keeps the launcher open.

<img src="docs/weather.png" width="726" alt="The weather in Berlin with a moonlit sky and controls for hourly and daily forecasts">

| Try typing | What you can do |
| --- | --- |
| `weather Berlin` | Choose **Look up**. In the Live theme, ⌘E opens the next eight hours and ⌘D opens the next six days. Press the same shortcut again to collapse the forecast. Click a time or use ⌘1 through ⌘8 to select a column. ⌘0 returns to now. ⌘F switches between °C and °F. |
| `time New York, London, Tokyo` | Compare up to three clocks, including their local dates and UTC offsets. Use `time` for the local clock or a macOS time zone name such as `time Europe/Berlin`. |
| `5 km to mi` or `20 USD to EUR` | Click the arrows or press ⌘R to swap the units and keep the amount. Currency conversion needs **Look up** once. Swapping reuses the same rates. |
| `#278AC5`, `rgb(39, 138, 197)` or `hsl(200, 60%, 50%)` | Click HEX, RGB or HSL to copy it. Use ⌘1, ⌘2 or ⌘3 to choose which format Return copies. ⌘U uses the color as your widget accent. Press it again on the same color to restore Automatic. |
| `music` or `spotify controls` | Return plays or pauses. ⌘[ and ⌘] skip tracks. Click the timeline or use ⌘J and ⌘L to seek ten seconds when the track duration is known. You can also search for `music next` or `spotify previous`. |

Choose **Live**, **Glass** or **Minimal** and a widget color in Settings → Appearance. Live follows the weather and local time of the selected place. Reduce Motion freezes the sky. Glass, Minimal and Reduce Transparency use a static three-day forecast.

Clocks, colors and units work offline. Weather and exchange rates require choosing **Look up** with Return or a click. Vela sends the place to [Open-Meteo](https://open-meteo.com/) and uses its coordinates to request current conditions and a forecast. For currency it downloads the [European Central Bank reference rates](https://www.ecb.europa.eu/stats/policy_and_exchange_rates/euro_reference_exchange_rates/html/index.en.html) and calculates the amount locally. These services see your IP address. Vela never sends text as you type.

The first playback command may request macOS Automation access. Once allowed, Vela reads the track and artist from the running player while the music search is open.

## Network

Official builds contact GitHub for updates. By default, Vela checks at launch and every 15 minutes and downloads newer versions. It backs off after failed attempts. GitHub sees your IP address when you connect. Update checks send no search terms, clipboard contents, file names, analytics or crash reports. Opening a web link hands it to your default browser.

Choose how updates work in Settings under Updates.

| | |
| --- | --- |
| Install automatically | Looks, downloads and installs, restarting while no window of Vela's is open. |
| Download automatically | Looks and downloads. The update waits as the first row of the launcher until you press Return on it. |
| Check automatically | Only looks. Return on the row downloads and installs. |
| Check manually | Checks for updates only when you run "Check for Updates". |

An update is installed only if it is newer and signed by the same developer as the Vela you have. Source builds omit the updater by default. Weather and currency lookups remain available on request.

macOS's own `curl` does the asking and the downloading, so the binary still links no networking code:

```sh
nm -u target/release/vela | grep -E '_socket$|_connect$|_getaddrinfo|CFNetwork|NSURLSession'   # prints nothing
```

## Permissions

Vela starts without asking for Full Disk Access or Accessibility. File search uses Spotlight. If protected folders are missing from your results, Settings → Privacy links to the Full Disk Access pane in System Settings. Vela uses generic icons for learned files in Desktop, Documents and Downloads to avoid accessing those folders while building the index.

Window controls request Accessibility when you first use them. You can also review access in Settings → Privacy. Clipboard history works without this permission.

## Local data

Vela keeps its settings, learned selections and any saved clipboard history in `~/Library/Application Support/Vela`. These files are plain text. New writes use owner-only permissions. A downloaded update waits in the same folder. Settings → Privacy shows which features are active and opens the folder in Finder. [See an example of the Privacy page in a source build](docs/privacy.png).

If Vela can’t read the settings file, it leaves the file alone and starts with learning, file search, clipboard history, window controls and automatic updates off. Preference changes last until you quit. If saved clipboard history can’t be read, new copies stay in memory. Back up or repair the affected file and restart Vela before clearing history or turning off saving.

### Search history

On a new installation, **Learn from what I open** ranks results using your selections. Vela stores identifiers for apps, commands and settings panes, along with file paths and extensions. **Remember search text** starts off. Existing installations keep their previous search behavior.

In Settings → Search, turn on **Remember search text** to learn shortcuts from your searches and recall up to 30 previous searches with ↑ in the empty launcher. Vela records a search only when you open a result that contributes to ranking. Turning this option off removes both the saved searches and the shortcuts learned from them. Your rankings stay intact.

Turning off learning pauses it and hides earlier choices. Turning off file search hides learned files and their shortcuts. Use **Clear history** in Settings → Search to delete all saved selections and search text.

### Clipboard history

On a new installation, turn on **Clipboard history** in Settings → Clipboard to start recording. Copies stay in memory until Vela quits. **Save between launches** writes only new copies to disk. Turning that option off removes the saved file and keeps the current list in memory. **Paste on Return** is a separate choice and needs Accessibility access. Upgrading preserves the previous behavior for anyone already using saved history.

Press **⌃⌥V** to open [clipboard history](docs/clipboard.png). Search words can appear in any order in the first 2,000 characters of each entry. A preview highlights matching words and shows a color swatch for a hex code like `#278AC5` or `#39C`. Vela never fetches a preview of a copied link.

Vela skips blank text, copies larger than 100,000 UTF-8 bytes and items marked concealed, transient or auto-generated. Some apps leave sensitive text unmarked. Pause before copying anything you want to keep out of history.

| Shortcut in clipboard history | Action |
| --- | --- |
| ⌘P | Pause or resume capture. The choice survives a restart. Copies made while paused stay out of history. |
| ⇧⌘⌫ | Remove the selected entry from Vela, leaving the system clipboard alone. |
| ⌘C | Copy the entry without pasting. Selected search text takes precedence. |
| Return | Copy the entry. With **Paste on Return** enabled and Accessibility allowed, also paste it if the previous app is still active and the clipboard is unchanged. |

Turning history off or choosing **Clear clipboard history** clears Vela’s list and its saved file. Neither action clears the macOS clipboard.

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

### Previewing the interface

The `--shot` command uses `~/Library/Application Support/Vela Preview` for settings and sample history. It only lists system apps and skips Spotlight, live clipboard access and global shortcut registration. It exports sRGB images without the display’s own color profile. Use fictional data in this profile. Anything visible in the window, including your search text, can appear in the image.

To generate sample images and check the history controls in a disposable profile, run this from a logged-in macOS session with a Latin keyboard layout.

```sh
VELA_KEEP_PREVIEWS=1 cargo test --locked --test preview -- --ignored --nocapture
```

The test prints the directory containing the PNGs. Omit `VELA_KEEP_PREVIEWS` to discard them after the checks.

For an offline weather preview, use a WMO condition code and optionally `night`. The sample cities are in Germany. The preview also accepts `VELA_WIDGET=pending` and `VELA_WIDGET=failed` to show the lookup states.

```sh
VELA_WIDGET=sample:0:night target/debug/vela --shot /tmp/vela-night.png 'weather Berlin' en 2
VELA_WIDGET=sample:2 target/debug/vela --shot /tmp/vela-hourly.png 'weather Berlin⌘e' en 1
```

## Translations

Edit English wording in `lang/en.txt`. For example, in `settings.tab.general.title = General`, change only the value after ` = `. All languages use the same stable keys. Missing translations fall back to English.

For new text, add the key to each file in `lang/` and use `t("settings.tab.general.title")` with the appropriate key in Rust. Keep any `{}` placeholders in each translation. Run `cargo test lang::` to check the catalogs.

For file searches, each `files.hint.*` value lists comma-separated keywords. A keyword can contain spaces, as in `hoja de cálculo`. All locales are active together. Case and accents are ignored when matching keywords. Run `cargo test files::` to check them.

## Credits

- [GPUI](https://www.gpui.rs)
- [objc2](https://github.com/madsmtm/objc2)

## License

[MIT](LICENSE)
