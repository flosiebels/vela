# Vela

A small, fast, private launcher for macOS, written in Rust.

Press the hotkey, type a few letters, press Return.

![The launcher](docs/launcher.png)

- **Apps**: fuzzy search over everything in the Applications folders, most used first. Apps carry
  the names of your language and are found in every language your Mac is set to, and in English:
  `settings` and `einstellungen` both find Systemeinstellungen. Accents do not matter, a word
  inside a name is enough, and one wrong, missing or swapped letter is forgiven (`safsri`).
- **It learns**: what you open for what you type. Open Spotify once after typing `sp`, and `sp`
  means Spotify; so does `s`, until you pick something else for `s` more often. What you use a lot
  and lately comes before what you used once, months ago. A file you opened through Vela is found
  like an app from then on: at once, without waiting for Spotlight, and by a few of its letters.
  If a slip of the finger (`mial`) led you to the right thing, the slip works from then on.
  ↑ in the empty field brings back your last searches.
- **System Settings**: every pane, such as Wi-Fi, Bluetooth, Displays or Battery, opens directly.
- **Files and folders**: anything Spotlight knows on this Mac, by name, the likeliest first:
  documents (PDF, Word, Excel, Pages, text…) and folders before pictures and archives, those
  before everything else; what you opened lately or often, in any app, before what you did not;
  and the kinds of files you open through Vela before other kinds.
  Files that programs keep for themselves (in a Library, a hidden folder, `node_modules`, inside an app) come last.
- **Clipboard history**: the last 200 texts you copied. Search them, press Return to paste one
  into the app you are using (or to copy it, if Vela may not press keys there).
- **Window controls**: put the window you are using on the left, right, top or bottom half of
  its screen, make it fill the screen or sit in its middle, or do what the three buttons in its
  corner do: full screen, minimize, close. Vela remembers where a window was before it put it
  somewhere: ⌃ ⌥ ⌫ puts it back, and pressed again, back to where it was before that. Each has a command in the launcher (`left half`,
  `close window`, or just `window`) and can have a global shortcut; choose them in Settings.
- **Commands**: Sleep, Turn Display Off, Restart, Shut Down, Log Out, Empty Trash, Toggle Dark Mode.
- **Where you want it**: drag the search field (anywhere but on the text) to move Vela. It locks
  in at the edges and in the middle of the screen, with a tick on a trackpad, and stays there.
  `reset position` in the launcher, or the button in Settings, puts it back.
- **Vela's own settings**, from the launcher: type `compact`, `dark`, `menu bar`, `login`… and press
  Return to switch. The row shows whether the setting is on.
- **Calculator**: `(12+30)*2`, `120 + 19%`, `20% of 80`, `2^10`, `sqrt(2)`, `sin(30°)`, `5!`, `2pi`,
  `0xff + 1`; and conversions: `5 km in mi`, `72 f in c`, `2 h in min`, `1 gb in mb`, `255 in hex`.
  Return copies the result.
- **Compact**: until you type, the window is just the search field. Turn that off in Settings to see your
  most used apps right away.
- **Light and dark**, following macOS or fixed.
- **13 languages**: English, Deutsch, Français, Español, Italiano, Português (Brasil and Portugal),
  Nederlands, Svenska, Dansk, Norsk, Suomi, Polski.

![Before you type](docs/compact.png)

## Install

```sh
./bundle.sh /Applications   # builds Vela.app there (needs Rust: https://rustup.rs); run it again to update
open /Applications/Vela.app
```

Vela has no Dock icon. It lives behind its hotkey (⌥ Space by default) and a menu bar icon you can turn off.

## Keys

| Key | Does |
|---|---|
| ⌥ Space | Show or hide the launcher (change it in Settings) |
| ⌃ ⌥ V | Show or hide the clipboard history (change it in Settings) |
| ⌃ ⌥ ← → ↑ ↓ | Put the window in front on that half of its screen |
| ⌃ ⌥ ↵, ⌃ ⌥ C | Make it fill the screen; put it in the middle |
| ⌃ ⌥ ⌫ | Put it back where it was before; again goes further back |
| ↑ ↓, Tab, Page Up/Down | Move the selection |
| ↑ in the empty field | Bring back the last search, selected; ↑ again goes further back |
| ↵ | Open the app, file or pane, run the command, switch the setting, copy the result, paste the copied text |
| ⌘ ↵ | Show the selected app or file in Finder |
| ← →, ⌥ ← →, ⌘ ← → | Move the caret by a letter, by a word, to either end; with ⇧ they select |
| ⌫, ⌥ ⌫, ⌘ ⌫ | Delete a letter, a word, everything before the caret |
| ⌘ A, ⌘ C, ⌘ X, ⌘ V | Select all, copy, cut, paste |
| ⌘ , | Settings |
| Esc | Hide |

The search field also takes clicks, double clicks and dragging, dead keys and input methods.
In the clipboard history, ⌫ in the empty field leads back to the normal search.

The window shortcuts work in every app. Each can be changed or removed in Settings, under Windows,
where full screen, minimize and close can be given shortcuts too: click one and press the new
keys, or ⌫ for none.

![Clipboard history](docs/clipboard.png)

## Settings

![Settings](docs/settings.png)

![The window controls and their shortcuts](docs/windows.png)

Settings live in `~/Library/Application Support/Vela/settings`, a plain text file:

```
hotkey = alt+space        # ctrl, alt, shift, cmd + a key (a letter, digit, space, return, f1…f12, or #keycode)
theme = system            # system, light, dark
language =                # empty follows macOS; or en, de, fr, es, it, pt-BR, pt-PT, nl, sv, da, nb, fi, pl
history = yes             # learn from what is opened and what was typed to find it
commands = yes            # show system commands
menu_icon = yes
compact = yes             # show results only once something is typed
files = yes               # search files and folders, not only apps
clipboard = yes           # keep a history of copied text
clipboard_hotkey = ctrl+alt+v
asked_disk = yes          # Vela asked for Full Disk Access, which it does once, at its first launch
drag = yes                # the search field can be dragged to move Vela
position = 0.5000,0.8000  # the middle of its top edge, as parts of the screen's width and height from the bottom left
windows = yes             # the window controls: their shortcuts and their commands in the launcher
window_left = ctrl+alt+left         # a hotkey each, written like the one above; empty for none
window_right = ctrl+alt+right
window_top = ctrl+alt+up
window_bottom = ctrl+alt+down
window_maximize = ctrl+alt+return
window_center = ctrl+alt+c
window_back = ctrl+alt+delete
window_fullscreen =
window_minimize =
window_close =
```

## Privacy

Vela never connects to anything: no telemetry, no update check, no crash reporter. The binary calls
neither `socket` nor `connect` nor a name lookup, and links no networking framework. Check it yourself:

```sh
nm -u target/release/vela | grep -E '_socket$|_connect$|_getaddrinfo|CFNetwork|NSURLSession'   # prints nothing
```

(GPUI, the UI framework, can load pictures from the web if an app gives it an HTTP client. Vela gives it none.)

All it writes is in `~/Library/Application Support/Vela`:

- `settings`, the file above.
- `learned`, readable by you only: what you opened through Vela (apps, panes, commands, files), how
  much and how lately, of which kinds the files were (`pdf`), what you had typed to find each,
  and your last 30 searches. It is plain
  text; have a look. Turn learning off, or clear all of it, in Settings under Search.
- `clipboard`: the clipboard history, readable by you only. Text that a password manager marks as
  secret is never recorded. Turning the history off in Settings deletes the file.

Files are found through Spotlight's index: Vela reads no file and opens none until you press Return,
and what Spotlight is told to leave out is not found.

### Permissions

![The Privacy tab](docs/privacy.png)

Vela asks for two. The first time it starts it asks, once, for Full Disk Access: without that it
does not work properly, and for as long as it is missing the first row of the results says so
and leads to where it is given. The Privacy tab in Settings shows which permissions Vela has
and says what it does with them.

| Permission | What for | How it is given |
|---|---|---|
| Full Disk Access | finding files wherever macOS guards them | only by you, in System Settings; the question at the first launch, the first row of the results and the Privacy tab lead there. Vela has to be reopened afterwards |
| Accessibility | pressing ⌘V for you, to paste a clipboard entry; moving, resizing and closing the window in front for the window controls | macOS asks at the first launch; without it the entry is copied, and the window controls lead to the Privacy tab instead of moving anything |

Vela never looks into Desktop, Documents or Downloads itself, so macOS does not ask about each
of those folders: one permission, given once, instead of three questions.

The window controls ask a window where it is and tell it where to go. Vela never reads what a
window shows, and with the window controls switched off it does not ask about windows at all.
Where windows were before Vela moved them (the last twenty places of the last forty windows) is
kept in memory only, and gone when Vela quits.

macOS ties these to the app's signature. `./bundle.sh` signs with the first "Apple Development"
certificate in your keychain (or the one named in `VELA_SIGN`), so that a new build is the same
app to macOS and keeps its permissions. Without a certificate it signs for this Mac only, and
every new build has to be allowed again.

## Speed

Measured by `VELA_UNSEEN=1 vela --bench` on the machine it was built on (Apple silicon, 185 apps,
panes and commands).
The goals were set for the first version, which drew its window by hand on the CPU; the window is
now drawn by [GPUI](https://www.gpui.rs), which costs some of them.

| | Goal | Measured |
|---|---|---|
| Search per keystroke | p99 < 100 µs | p99 10 µs |
| Search over 10,000 entries | p99 < 1 ms | p99 0.4–0.5 ms |
| Keystroke → frame handed to the window server | p99 < 2 ms | p50 1.7–2.2 ms, **p99 3.1 ms** (missed) |
| …the keystroke that makes the compact window grow | | **about 6 ms** |
| …a keystroke right after a file answer was drawn | | **up to 9 ms** |
| Files you opened in the last year, after a keystroke | | 7–10 ms, up to 50 ms for two letters |
| Other files whose name has a word starting like this | | 5–10 ms for letters asked about lately, 20–120 ms otherwise |
| Hotkey → window on screen | p99 < 5 ms | p50 0.7–1.0 ms, p99 1.2–3.3 ms |
| Launch → hotkey ready | < 50 ms | **117–140 ms** (missed) |
| Idle | no timers, < 30 MB | 0.0 % CPU, **2 wakeups a second** for the clipboard history, **34–41 MB** (missed) |
| Binary | < 1 MB | **5.3 MB** (missed) |
| Files for a query | | 0.1–0.6 s, in the background |

The ranges are across runs. Everything stays under one screen refresh (8 ms at 120 Hz). `vela --bench 100` types with 100 ms pauses instead of 16 ms,
which is harder: the CPU has gone to sleep in between.

How it gets there:

- The window is built at launch and only ordered front on the hotkey.
- After a key press the frame is drawn and handed over at once, not at the next screen refresh.
- The query is set in 17 point type: from 18 points up macOS lays the system font out five times slower.
- App icons are drawn once, on another thread, and kept; so are the icons for each type of file.
- The names of apps and panes in each language are read once, at launch, on two threads; what
  only macOS knows (permissions, "Open at login") is asked in the background after the window hides.
- Spotlight answers the sooner the fewer names it has to look at, so it is asked up to three
  times for one text, on other threads, and each answer is shown as it comes. At every key: the
  files opened in the last year (9 ms, whatever the letters), and a screenful of the names with
  a word that starts like this. 60 ms after the last key: the names that have it in the middle
  of a word, or, for letters too common for that, what was changed in the last month.
- The scroll animation asks for frames only while the list moves. The one timer at rest is the
  clipboard history looking for something new twice a second; macOS does not announce copies.

## Code

| File | |
|---|---|
| `src/main.rs` | startup |
| `src/ui.rs` | the launcher window and its search field |
| `src/settings.rs` | settings window, menu bar icon |
| `src/native.rs` | what GPUI leaves to AppKit: the panel, its size, drawing a frame now |
| `src/art.rs` | icons, symbols, the V |
| `src/index.rs` | apps, System Settings panes, commands, opened files, their names in each language, ranking |
| `src/learn.rs` | what is learned from use, and how it fades |
| `src/access.rs` | permissions: which Vela has, asking for them, pasting |
| `src/windows.rs` | the window controls: where a window goes, and telling it so |
| `src/files.rs` | files and folders, through Spotlight |
| `src/clipboard.rs` | the clipboard history |
| `src/fuzzy.rs` | matching and ranking |
| `src/calc.rs` | calculator and unit conversion |
| `src/hotkey.rs` | the global hotkeys: the launcher's, the clipboard history's, one per window control |
| `src/config.rs` | the settings file |
| `src/lang.rs`, `lang/*.txt` | translations, one `English = Translation` line each |
| `src/bench.rs` | `--bench`, `--icon file.png`, and `--shot file.png [query\|clipboard:query\|settings] [language] [theme]` for screenshots |

`--shot` and `VELA_UNSEEN=1 vela --bench` show their windows where no screen is, so nothing flashes
while you work. `vela --files text [list]` prints how many files each of Spotlight's answers has and how long it took,
`vela --apps text [language]` the same for apps, panes, commands and the calculator.
`vela --window [control [pid]]` prints where the window in front is and where each control would put
it, or does one of them (`left`, `maximize`, `close`…) to it.

About 5,700 lines on top of GPUI and the `objc2` crates. GPUI is built with its `runtime_shaders`
feature, so Xcode's Metal toolchain is not needed; the shaders are compiled at launch instead, which
is part of the launch time above. `cargo test` checks, among other things, that every text in the
code has a translation in every language.
