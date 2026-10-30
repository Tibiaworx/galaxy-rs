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
| Store: browse, search, sort, prices in your currency, product pages | ✅ Working (buying opens GOG.com) |
| Detect installed games (GOG Galaxy installs + added folders) | ✅ Working |
| Cloud saves, synced before launch and after exit like Galaxy | ✅ Working |
| Launch games (waits for launcher + child processes) | ✅ Windows; Linux via `wine` (basic) |
| Download / install / update games (v2 depots) | 🚧 Next |
| Proper Wine/Proton prefix management on Linux | 📋 Planned |
| Galaxy SDK service (achievements, multiplayer) | 📋 Planned |

## How it works

```
galaxy-rs/
├── crates/
│   ├── gog-core/      Rust library: all GOG logic, no UI
│   │   ├── auth.rs    OAuth2 login + token refresh (auth.gog.com)
│   │   ├── library.rs Owned games (embed.gog.com, paginated)
│   │   ├── catalog.rs Store catalog + product pages (catalog.gog.com, api.gog.com)
│   │   ├── installed.rs  Finds installed games (goggame-*.info, registry)
│   │   ├── content.rs Build manifests → each game's own client id/secret
│   │   ├── saves/     Cloud saves: locations, cloud storage API, sync engine
│   │   ├── launch.rs  Starts a game and waits until it has really exited
│   │   └── store.rs   Login, sync state and backups in the config dir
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

- **Store.** The catalog comes from `catalog.gog.com/v1/catalog` (Trending, Bestsellers,
  New, On sale, or search), priced for your account's country and currency
  (`embed.gog.com/userData.json`). Product pages come from `api.gog.com/v2/games/<id>`:
  screenshots, videos, description, system requirements, languages and details.
  Store descriptions are publisher-written HTML, so they're sanitized (scripts, styles
  and event handlers removed) before the UI shows them. **Buy on GOG.com** and any
  links open in your browser; the app only opens gog.com and youtube.com addresses.

### Cloud saves

Works the same way as GOG Galaxy, and uses the same cloud storage, so saves move
freely between galaxy-rs and the official client on other machines.

1. **Where are the saves?** Each game's Galaxy config
   (`remote-config.gog.com/components/galaxy_client/clients/<client id>`) lists its save
   folders as templates such as `<?DOCUMENTS?>\The Witcher 3`. These are resolved to
   real folders: your Windows known folders, or the matching folders inside a Wine
   prefix on Linux (`$WINEPREFIX`, default `~/.wine`). Games that use the Galaxy SDK's
   own storage save to `%LOCALAPPDATA%\GOG.com\Galaxy\Applications\<client id>\Storage\Shared\Files`.
2. **Access.** Cloud storage only accepts a token issued to the *game's* client. Its
   id and secret come from the game's build manifest (content-system.gog.com), and the
   token is obtained with your normal login's refresh token.
3. **Sync.** Files are stored at `cloudstorage.gog.com/v1/<user>/<client id>/<location>/<path>`,
   gzip-compressed, the same way Galaxy stores them. After every sync, galaxy-rs
   records a snapshot of each file (local MD5 + cloud hash) in
   `galaxy-rs/saves/<game id>.json`. On the next sync, for each file:
   - changed only locally → upload (or delete from cloud if deleted locally)
   - changed only in the cloud → download (or delete locally)
   - changed on both sides → if the contents are identical nothing happens, otherwise
     it's a **conflict**: nothing is touched and you choose
     *Use cloud saves* or *Use local saves*, as in Galaxy's dialog.
4. **When.** Pressing **Play** syncs first, starts the game, waits until the game and
   any processes it started from its install folder have exited, then syncs again.
   **Sync saves** syncs on demand.
5. **Safety.** Before a local save is overwritten or deleted, it is copied to
   `galaxy-rs/saves/backups/<game id>/<timestamp>/`. The last 10 backups are kept.

Uploads and downloads run 8 at a time; a first sync of ~60 Witcher 3 saves takes about 20 s,
and later syncs about 1 s.

Everything GOG-specific lives in `gog-core`, so the CLI and the desktop app share
the same code. A future Linux-only front end could reuse it too.

## Using it

### Desktop app
Download the installer from the **Releases** page, or build it yourself (below).
Click **Log in**, sign in with GOG, and your library appears. **Store** browses the GOG
catalog; click any game, in the store or your library, to open its page. The **Installed** tab
lists games installed by GOG Galaxy (Windows) plus any folder you add with
**Add game folder**. Use **Play** or **Sync saves** from there.

### CLI
```sh
galaxy-rs login            # prints a URL; paste back the redirect URL after logging in
galaxy-rs library          # table of owned games (W/M/L = Windows/macOS/Linux)
galaxy-rs library --json   # same, as JSON
galaxy-rs installed        # installed games
galaxy-rs add-install DIR  # register a game folder (one containing goggame-*.info)
galaxy-rs save-info ID     # save folders + files in the cloud
galaxy-rs sync ID          # sync saves (stops on conflict)
galaxy-rs sync ID --dry-run            # show what would change
galaxy-rs sync ID --keep local|cloud   # resolve a conflict
galaxy-rs play ID          # sync, play, sync (like Galaxy)
galaxy-rs store [SEARCH]   # browse the store (--sort trending|bestselling|new|discounted, --page N, --json)
galaxy-rs product ID       # a store product page (--json)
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
