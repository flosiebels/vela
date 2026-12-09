# Vela

A small, fast, private launcher for macOS, written in Rust.

Press the hotkey, type a few letters, press Return.

![The launcher](docs/launcher.png)

- **Apps**: fuzzy search over everything in the Applications folders, most used first.
- **Commands**: Sleep, Turn Display Off, Restart, Shut Down, Log Out, Empty Trash, Toggle Dark Mode.
- **Calculator**: type `(12+30)*2`, press Return to copy the result.
- **13 languages**: English, Deutsch, Français, Español, Italiano, Português (Brasil and Portugal),
  Nederlands, Svenska, Dansk, Norsk, Suomi, Polski. Commands are also found by their English names.

## Install

```sh
./bundle.sh            # builds Vela.app (needs Rust: https://rustup.rs)
mv Vela.app /Applications/
open /Applications/Vela.app
```

Vela has no Dock icon. It lives behind its hotkey (⌥ Space by default) and a menu bar icon you can turn off.

## Keys

| Key | Does |
|---|---|
| ⌥ Space | Show or hide Vela (change it in Settings) |
| ↑ ↓, Tab, Page Up/Down | Move the selection |
| ↵ | Open the app, run the command, or copy the result |
| ⌘ ↵ | Show the selected app in Finder |
| ⌘ , | Settings |
| ⌘ A | Select the whole search text; typing or pasting then replaces it, ⌘ C / ⌘ X copy or cut it |
| ⌘ V | Paste into the search |
| Esc | Hide |

## Settings

![Settings](docs/settings.png)

Settings live in `~/Library/Application Support/Vela/settings`, a plain text file:

```
hotkey = alt+space        # ctrl, alt, shift, cmd + a key (a letter, digit, space, return, f1…f12, or #keycode)
theme = system            # system, light, dark
language =                # empty follows macOS; or en, de, fr, es, it, pt-BR, pt-PT, nl, sv, da, nb, fi, pl
history = yes             # remember how often each app is opened, and list the most used first
commands = yes            # show system commands
menu_icon = yes
```

## Privacy

Vela contains no network code at all: no telemetry, no update check, no crash reporter. Check it yourself:

```sh
nm -u target/release/vela | grep -iE 'socket|connect|getaddrinfo|CFNetwork|NSURLSession'   # prints nothing
```

All it writes is in `~/Library/Application Support/Vela`: the settings above, and `usage.tsv` with how
often you opened each app. Turn that off, or clear it, in Settings. It needs no Accessibility,
Screen Recording or Full Disk Access permission.

## Speed

Measured by `vela --bench` on the machine it was built on (Apple silicon, 131 apps):

| | Goal | Measured |
|---|---|---|
| Search per keystroke | p99 < 100 µs | p99 3 µs |
| Search over 10,000 entries | p99 < 1 ms | p99 0.11 ms |
| Keystroke → frame handed to the window server | p99 < 2 ms | p50 1.0 ms, p99 1.6–1.8 ms |
| Hotkey → window on screen | p99 < 5 ms | p50 0.5 ms, p99 1.2–3.3 ms |
| Hotkey → ready for typing | p99 < 5 ms | p50 1.2–2.2 ms, p99 2.6–5.2 ms |
| Launch → hotkey ready | < 50 ms | **55–70 ms** (missed: an empty AppKit app takes 52–60 ms here) |
| Idle | no timers, < 30 MB | 0.0 % CPU, no wakeups, 29 MB |
| Binary | < 1 MB | 0.66 MB |

The ranges are across runs; the upper ends come from runs while the machine was busy.
`vela --bench 100` types with 100 ms pauses instead of 16 ms, which is harder: the CPU has gone
to sleep in between.

How it gets there:

- No text field. The view takes key events itself and draws the query; a field editor costs more
  per keystroke than everything else combined. The price: the query is edited at its end only, and is
  selected all or not at all.
- No `drawRect:`. Each frame is drawn on the CPU straight into a buffer shared with the window
  server (an IOSurface), so nothing is copied or converted on the way to the screen.
- Everything that can be drawn twice is drawn once: icons, text lines, the selection and the
  footer are cached as bitmaps or laid-out lines.
- The window is built at launch and only ordered front on the hotkey; pixels first, keyboard focus after.

## Code

| File | |
|---|---|
| `src/main.rs` | startup |
| `src/ui.rs` | the launcher window |
| `src/settings.rs` | settings window, menu bar icon |
| `src/index.rs` | apps, commands, usage counts |
| `src/fuzzy.rs` | matching and ranking |
| `src/calc.rs` | calculator |
| `src/hotkey.rs` | the global hotkey |
| `src/config.rs` | the settings file |
| `src/lang.rs`, `lang/*.txt` | translations, one `English = Translation` line each |
| `src/bench.rs` | `--bench`, and `--shot file.png [query\|settings] [language] [theme]` for screenshots |

About 2,400 lines, with the `objc2` crates as the only dependencies. `cargo test` checks, among
other things, that every text in the code has a translation in every language.
