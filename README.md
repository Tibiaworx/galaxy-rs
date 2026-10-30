# galaxy-rs

An open-source GOG client written in Rust, with a [Tauri](https://tauri.app) desktop UI
that keeps the look and feel of GOG Galaxy. The goal is a native client that runs
equally well on **Linux** and Windows.

> Unofficial project. Not affiliated with or endorsed by GOG / CD PROJEKT. It talks to
> GOG's public web APIs the same way other community clients do (Heroic, Minigalaxy,
> lgogdownloader); it contains no code from the official Galaxy client.

## Status

| Feature | State |
|---|---|
| Log in with your GOG account (OAuth, incl. 2FA) | ✅ Working |
| Remember login, auto-refresh tokens | ✅ Working |
| Owned-games library with covers, search, platform info | ✅ Working |
| Download / install / update games (v2 depots) | 🚧 Next |
| Launch Windows games on Linux via Wine/Proton | 📋 Planned |
| Cloud saves | 📋 Planned |
| Galaxy SDK service (achievements, multiplayer) | 📋 Planned |

## How it works

```
galaxy-rs/
├── crates/
│   ├── gog-core/      Rust library: all GOG logic, no UI
│   │   ├── auth.rs    OAuth2 login + token refresh (auth.gog.com)
│   │   ├── library.rs Owned games (embed.gog.com, paginated)
│   │   └── store.rs   Saves the login to the config dir
│   └── gog-cli/       `galaxy-rs` command-line tool built on gog-core
└── app/
    ├── src-tauri/     Tauri desktop app (Rust side, exposes gog-core as commands)
    └── ui/            Front end: plain HTML/CSS/JS, Galaxy-style dark theme
```

- **Login.** The app opens GOG's own login page in a separate window. When GOG
  redirects to `embed.gog.com/on_login_success?code=…`, the app intercepts the
  redirect, swaps the code for access/refresh tokens and closes the window. That
  login window has no access to the app's internal commands.
- **Tokens** are stored in `%APPDATA%\galaxy-rs\auth.json` (Windows) or
  `~/.config/galaxy-rs/auth.json` (Linux), and refreshed automatically when they
  expire. They are currently stored in plain text. Moving them to the OS keychain is on the
  to-do list.
- **Library.** Fetched from `embed.gog.com/account/getFilteredProducts` and sorted by
  title. Cover art comes from GOG's image CDN.

Everything GOG-specific lives in `gog-core`, so the CLI and the desktop app share
the same code. A future Linux-only front end could reuse it too.

## Using it

### Desktop app
Download the installer from the **Releases** page, or build it yourself (below).
Click **Log in**, sign in with GOG, and your library appears.

### CLI
```sh
galaxy-rs login            # prints a URL; paste back the redirect URL after logging in
galaxy-rs library          # table of owned games (W/M/L = Windows/macOS/Linux)
galaxy-rs library --json   # same, as JSON
galaxy-rs logout
```

## Building

Requirements: Rust (stable), Node.js 18+, and the
[Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS.
On Linux that means `webkit2gtk-4.1`, `libayatana-appindicator3` and `librsvg2`.

```sh
cargo test --workspace            # unit tests
cargo run -p gog-cli -- library   # run the CLI

cd app
npm install
npm run dev                       # run the desktop app in dev mode
npm run build                     # release installers in target/release/bundle/
```

## License

GPL-3.0-or-later
