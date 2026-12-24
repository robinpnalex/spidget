# spidget

Spotify Desktop is such a scam. Run Spotify in your browser and launch this widget for an equivalent or better listening experience on desktop. Written in Rust (~10 MB RAM, no Electron or WebView).

## Install

**Linux & macOS**
```sh
curl -fsSL https://raw.githubusercontent.com/robinpnalex/spidget/main/install.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://raw.githubusercontent.com/robinpnalex/spidget/main/install.ps1 | iex
```

**From source** (requires Rust)
```sh
cargo install --git https://github.com/robinpnalex/spidget.git
```

## Run

```sh
spidget
```

Linux installs a desktop launcher entry; Windows adds a Start Menu shortcut.

## Supported Players

- **Linux:** Spotify and any MPRIS2 player (X11)
- **macOS:** Spotify and Apple Music
- **Windows:** Spotify and any Windows media session (SMTC)

## Controls

- **Drag** anywhere on the card to move; **drag edges/corners** to resize
- **Right-click** for options (always on top, sticky workspaces, lyrics panel, size presets)
- **Click** a synced lyric line to seek; **scroll** over lyrics to browse, or elsewhere to adjust volume
- **Keys:** `Space` play/pause, `n` / `p` next/prev, `←` / `→` seek ±5s, `↑` / `↓` volume, `l` toggle lyrics, `+` / `-` / `0` resize, `q` or `Esc` quit

## Uninstall

**Linux & macOS**
```sh
curl -fsSL https://raw.githubusercontent.com/robinpnalex/spidget/main/install.sh | sh -s -- --uninstall
```

**Windows (PowerShell)**
```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/robinpnalex/spidget/main/install.ps1))) -Uninstall
```

## License

MIT
