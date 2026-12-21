# galaxy-rs

An open-source GOG client written in Rust, with a [Tauri](https://tauri.app) desktop UI
that keeps the look and feel of GOG Galaxy. The goal is a native client that runs
equally well on **Linux** and Windows.

> Unofficial project. Not affiliated with or endorsed by GOG / CD PROJEKT. It talks to
> GOG's public web APIs the same way other community clients do (Heroic, Minigalaxy,
> lgogdownloader); it contains no code from the official Galaxy client.

## Screenshots

| | |
|---|---|
| ![Owned games library](docs/screenshots/1-library.png) | ![Installed games](docs/screenshots/2-installed.png) |
| *Owned-games library — covers, sort and search across the whole collection.* | *Installed view — per-game Proton/Wine choice, Play, cloud-save sync and Manage.* |

## Status

| Feature | State |
|---|---|
| Log in with your GOG account (OAuth, incl. 2FA) | ✅ Working |
| Remember login, auto-refresh tokens | ✅ Working |
| Owned-games library with covers, search, platform info | ✅ Working |
| Sort owned games (title, purchase date, release date, rating, genre, installed) | ✅ Working |
| Store: browse, search, sort, prices in your currency, product pages | ✅ Working (buying opens GOG.com) |
| Detect installed games (GOG Galaxy installs + added folders) | ✅ Working |
| Cloud saves, synced before launch and after exit like Galaxy | ✅ Working |
| Launch games (waits for launcher + child processes) | ✅ Windows; Linux via Proton (or Wine) |
| Download / install / uninstall games (v2 depots, resumable, owned DLC) | ✅ Working |
| Update installed games (only changed files), verify, install older builds | ✅ Working |
| Automatic game updates (or ask first), update before play, notifications | ✅ Working |
| Add games to Steam (Steam Deck), syncing GOG cloud saves around play | ✅ Working |
| Choose install language; install owned DLC, incl. DLC bought later | ✅ Working |
| Several game locations (SD card, other drives); games found in each, missing ones listed | ✅ Working |
| Import games installed by GOG Galaxy for Windows under Proton (in place, same prefix) | ✅ Working |
| Works without Steam; downloads GE-Proton when no Proton or Wine is installed | ✅ Working |
| App menu and desktop shortcuts for games | ✅ Working |
| Redistributables (VC++, PhysX, OpenAL, …) installed into prefixes on first launch | ✅ Working |
| Proton on Linux: per-game prefix and Proton version, Steam Linux Runtime | ✅ Working |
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
│   │   ├── libraries.rs  Game locations (SD cards, drives), scanning, missing games
│   │   ├── import.rs  Take over games from GOG Galaxy for Windows in Proton prefixes
│   │   ├── ge_proton.rs  Download GE-Proton (no Steam / no Proton)
│   │   ├── desktop.rs App menu and desktop shortcuts
│   │   ├── content.rs Build manifests → each game's own client id/secret
│   │   ├── install.rs Download + install games from v2 depots
│   │   ├── proton.rs  Finds Proton, per-game runner and prefix
│   │   ├── steam.rs   Non-Steam shortcuts (shortcuts.vdf) + artwork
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
   A save folder that is empty or missing while the last sync saw files there (a new or
   deleted prefix, a moved Wine prefix) is treated as a first sync: files are downloaded
   from the cloud and nothing is deleted there.

Uploads and downloads run 8 at a time; a first sync of ~60 Witcher 3 saves takes about 20 s,
and later syncs about 1 s.

### Installing games

Installs use GOG's content system, like Galaxy:

1. The newest non-beta **v2 Windows build** of the game is picked
   (`content-system.gog.com/products/<id>/os/windows/builds?generation=2`). On Linux the
   Windows build is what runs under Proton. Games with only older (v1) builds can't be
   installed yet.
2. From its manifest, galaxy-rs takes the depots for the base game and **any DLC you own**,
   in your language (English, else the first language the game has), 64-bit where both exist.
   A small GOG depot provides `goggame-<id>.info`, which says how to launch the game.
   There's one per language, and only the one for your language is installed.
3. Files are downloaded in chunks (4 files × 4 chunks at a time) through signed CDN links
   from `secure_link`, and each chunk's MD5 is checked. Files are written as `*.part` and
   renamed when complete, so a cancelled or failed install **resumes** where it stopped.
   Running the install again also repairs it: files under 1 MiB are re-checked by MD5,
   larger ones by size.
4. Games go into `~/Games/GOG/<game>` by default, or any other **game location** (see below). A `.galaxy-rs-install.json` file marks the folder as
   installed by galaxy-rs. Only such folders can be **uninstalled** (deleted) from the app.
   Uninstalling also removes the game's Steam shortcut, launch script and artwork (offering
   to restart Steam if it's running), and can delete its Proton prefix (local saves,
   settings, runtimes; `--delete-prefix` in the CLI). Cloud saves stay on GOG.

In the app: open a game from **Owned games** and press **Install**. Progress shows on the
game page, its library cover and in **Downloads**. Once it's installed, choose the Proton
version on the **Installed** tab and press **Play**.

**Updates.** galaxy-rs looks for game updates (and newly bought DLC) when it starts and every
6 hours while it's open. **Settings** chooses what happens next:

- *Update automatically* (default): updates download by themselves, one game at a time
  (not while you're playing it), with a desktop notification when each one is done.
- *Ask before updating*: you get one notification per update, an **Update** badge on the
  game's cover, a count on **Installed** in the sidebar, and an **Update** button.

Pressing **Play** (or starting the game from Steam) checks that game first. With automatic
updates it updates before the game starts (from Steam it says so for 5 seconds, so you can
choose to play without updating); in ask mode it asks, and when started from Steam it plays
without updating if nobody answers within 10 seconds. If an update doesn't finish, you're
told the game may not start until it's resumed (in **Downloads**). Offline, it just plays.

The **Installed** tab shows what's available on each game. An update compares the installed build's manifest with the new one:
unchanged files are kept without being read, changed files are downloaded (or kept if an
interrupted update already wrote them), and files the new build dropped are deleted. Only
paths from the old manifest are ever deleted, so saves or mods in the folder are safe.
`galaxy-rs verify ID` checks every file against the build, and `galaxy-rs install ID
--build VERSION` installs an older build.

**Game locations (SD cards, other drives).** Like Steam's library folders, galaxy-rs can
keep games in several folders; **Settings → Game locations** lists them with their free
space. SD cards and USB/external drives that are mounted (`/run/media/…`, `/media/…`) are
offered with one click (`<drive>/Games/GOG`), or add any folder. One location is the
default; the install dialog lets you pick another. Every location is scanned for GOG games
(any folder with a `goggame-*.info`), so games already on a card show up, even ones
installed on another device. If a card or drive is removed, its games stay listed under
**Not connected** (and on their covers) instead of disappearing, and come back when it's
inserted; starting one from Steam says to insert the card. Locations and game folders are
compared by where they really are, so on Fedora Atomic systems such as Bazzite, where `/home` is
a link to `/var/home`, the same folder isn't counted twice. Proton prefixes, and so local
saves and settings, stay on internal storage. CLI: `galaxy-rs locations [add PATH
[--default] | remove PATH | default PATH | drives]`, `install ID --dir PATH`.

**Install scripts.** Some games ship a `goggame-<id>.script` that Galaxy runs after installing,
for example to set the registry key Fallout 3's launcher looks for. Before launch, galaxy-rs
runs these with GOG's own script interpreter (the `ISI` dependency), once per build in each
prefix. Games imported from Galaxy already had theirs run. `galaxy-rs redist ID --force` runs
them again.

**Language.** The install dialog lists the languages the game comes in (English is picked
by default) and re-plans the download when you change it (`galaxy-rs install ID --lang
de-DE`). Updates keep the language the game was installed in.

**DLC.** DLC you own is included when a game is installed. DLC you buy later is detected
on the **Installed** tab (*New DLC: …*) and installed with **Install DLC** (or `galaxy-rs
update ID`), which downloads only the DLC's files.

**Redistributables.** Builds list the runtimes they need (Visual C++, PhysX, OpenAL, XNA,
.NET Core/Desktop Runtime, UE4 prerequisites…). Before a game's first launch galaxy-rs
downloads them from GOG's dependency repository, once, into `~/.local/share/galaxy-rs/redist`,
and runs their silent installers in the game's prefix. The prefix records what was
installed (`galaxy-rs-redist.json`), so this happens once per prefix. Skipped: DirectX
(Proton ships those DLLs), the .NET Framework (wine-mono stands in for it), and Galaxy's own
internal tools. `galaxy-rs redist ID [--force]` runs this on demand.

### Importing from GOG Galaxy for Windows (under Proton)

If the Windows GOG Galaxy client has been running under Proton (for example on a Steam Deck
set up with NonSteamLaunchers), its games can be taken over where they are. galaxy-rs finds
them in every Steam Proton prefix (`steamapps/compatdata/*`) from the entries Galaxy writes in
the prefix's registry (`GOG.com\Games\<id>`: path, build id, version, language; older
installers' upper-case variants too), and offers them in a banner on the **Installed** tab
(CLI: `galaxy-rs import [ID… | --all]`).

Importing a game:
- leaves it where it is (no download), and writes galaxy-rs's install record into its folder,
  so it can be updated, verified, uninstalled and added to Steam like any galaxy-rs install;
- keeps running it **in Galaxy's prefix**, with the Proton build that made the prefix, so its
  local saves, settings and installed runtimes carry over and cloud saves sync from the same
  files (runtimes Galaxy installed are recorded, so they aren't installed again);
- never deletes that shared prefix when the game is uninstalled.

Imported games aren't updated automatically until you've updated them once yourself
(**Update** on the Installed tab); after that they follow the update setting like any other
game. Games installed by older GOG installers record no build id: they show *Version
unknown → Repair*, which checks every file against GOG's current build and downloads the
ones that differ (it asks first, and never runs by itself).

Don't keep using the Windows client for imported games: both would update the same files.

### Without Steam (or without any Proton or Wine)

galaxy-rs doesn't need Steam. Without it, Proton runs directly on the system (no Steam Linux
Runtime container); Proton's Steam-client path points at an empty stand-in folder.

If neither Proton nor Wine is installed, **Play** says so and offers to download the newest
**GE-Proton** (about 0.5 GB) from its GitHub releases; so does **Settings → Proton**, which also
lists every Proton found and removes the ones galaxy-rs downloaded. Downloads:
- pick the archive for this machine (releases also carry ARM builds),
- are checked against the release's SHA-512 sum before unpacking,
- are unpacked beside their final place and moved in, so nothing half-unpacked is left,
- go to `~/.local/share/galaxy-rs/compatibilitytools.d`, linked into Steam's
  `compatibilitytools.d` when Steam is installed so Steam can use them too.

CLI: `galaxy-rs proton install`, `galaxy-rs proton remove NAME`.

### App menu and desktop shortcuts

**Manage… → Add to app menu / Add to desktop** (CLI: `galaxy-rs shortcut ID menu|desktop
[--remove]`) creates a launcher (`galaxy-rs-<id>.desktop`) that starts the game like the Steam
shortcut does: sync GOG cloud saves, play, sync again. It uses the game's own icon. Desktop
launchers are marked trusted for GNOME. Uninstalling the game removes them.

### Steam / Steam Deck

**Manage… → Add to Steam** (or `galaxy-rs steam-add ID`) adds an installed game to Steam
as a non-Steam game, with GOG's cover, banner and logo as its artwork. On a Steam Deck that
puts it in Game Mode like any other game.

- Steam runs a small launch script, `~/.local/share/galaxy-rs/steam/<id>.sh`, which starts
  galaxy-rs in **play mode** (`galaxy-app --play <id>`, or the AppImage). Play mode shows a
  small window that syncs GOG cloud saves, starts the game with Proton, and when the game
  closes, syncs the saves back to GOG and quits. Save conflicts get the usual
  *Use cloud / Use local* choice. You can tap it on the Deck.
- Steam only reads its shortcuts when it starts. If Steam is running, galaxy-rs offers to
  restart it: `steam -shutdown`, add the shortcut, start Steam again. A backup of
  `shortcuts.vdf` is kept next to it (`shortcuts.vdf.galaxy-rs.bak`), and existing
  shortcuts are left as they are. Adding the same game again updates its shortcut.
- In Game Mode, gamescope finds the game's window by the `SteamGameId` Steam sets, so
  galaxy-rs passes it through unchanged and gives Proton the game's id in `SteamAppId`.
- **Controller.** The play-mode window (and the app) can be driven with a controller: D-pad
  or left stick move a highlight between buttons, **A** presses, **B** cancels. Presses are
  ignored while a game is running.
- **Offline** (no network on the go), play mode doesn't wait for a tap: if the save sync
  fails it starts the game anyway after 10 seconds, and if the sync after playing fails it
  closes after 8 seconds. Saves sync the next time you play online. A save *conflict*
  still asks, since that's a real choice.
- On the Deck, use the AppImage and add games from Desktop Mode. If you move the AppImage,
  add the game again so the script points to the new location.

### Proton (Linux)

Windows builds run through Proton, the same way Steam runs them:

- **Finding Proton.** galaxy-rs looks in every Steam library's `steamapps/common`
  (Proton 9.0, Proton Experimental, …) and in `compatibilitytools.d`
  (`~/.steam/root/compatibilitytools.d`, `/usr/share/steam/compatibilitytools.d`, or
  `$STEAM_EXTRA_COMPAT_TOOLS_PATHS`) for GE-Proton and other custom builds. Steam has to
  be installed, but doesn't need to be running.
- **Runtime.** If a Proton build asks for the Steam Linux Runtime (sniper) in its
  `toolmanifest.vdf` and that runtime is installed, Proton runs inside it, as in Steam.
- **Prefixes.** Each game gets its own prefix in `~/.local/share/galaxy-rs/prefixes/<id>`
  (the Wine prefix is its `pfx` folder; the Windows user is `steamuser`). Cloud saves
  are synced in that prefix.
- **Game fixes.** Each GOG game is looked up once in the [umu database](https://umu.openwinecomponents.org)
  (as Heroic and Lutris do; cached in `~/.config/galaxy-rs/umu.json`). If it's also a Steam
  game (`umu-<Steam app id>`), that app id is passed to Proton, so GE-Proton's
  *protonfixes* and Valve Proton's per-game settings apply. Alan Wake, for example,
  only starts with the `d3dcompiler_47` that GE-Proton installs for it.
- **Choosing.** By default (*Auto*), native Linux builds run directly and Windows builds
  use the newest **GE-Proton** if one is installed (its fixes cover games bought outside
  Steam), else the newest Proton, else system Wine. You can pick a Proton
  version, system Wine or native per game (the dropdown on the **Installed** tab, or
  `galaxy-rs runner`), and change the default for all games. Choices are saved in
  `~/.config/galaxy-rs/runners.json`.
- **Waiting.** Games run with Proton's `waitforexitandrun`, so **Play** only finishes, and
  saves only sync, once everything in the game's prefix has exited.
- **Moving saves.** If a game's save folder changes (say you switch it from Wine to
  Proton), the next sync treats that folder as new: it downloads from the cloud and asks
  about differences. It never treats the empty folder as deleted saves.

Everything GOG-specific lives in `gog-core`, so the CLI and the desktop app share
the same code. A future Linux-only front end could reuse it too.

## Using it

### Desktop app
Download the installer from the **Releases** page, or build it yourself (below).
Click **Log in**, sign in with GOG, and your library appears (sort it with the menu
next to the search box). Open a game and press **Install** to download it. **Store** browses the GOG
catalog; click any game, in the store or your library, to open its page. The **Installed** tab
lists games installed by GOG Galaxy (Windows) plus any folder you add with
**Add game folder**. Use **Play** or **Sync saves** from there.

### CLI
```sh
galaxy-rs login            # prints a URL; paste back the redirect URL after logging in
galaxy-rs library          # table of owned games (W/M/L = Windows/macOS/Linux)
galaxy-rs library --json   # same, as JSON
galaxy-rs library --sort purchased|released|rating|title
galaxy-rs install ID       # download + install (--dir ROOT, --lang de-DE, --dry-run); Ctrl-C, re-run to resume
galaxy-rs uninstall ID     # delete a game galaxy-rs installed + its Steam shortcut (--delete-prefix)
galaxy-rs install-dir [DIR]            # show / set the default game location
galaxy-rs import [ID…|--all]           # list / take over games from GOG Galaxy for Windows (Proton)
galaxy-rs locations        # game locations (add PATH [--default] | remove PATH | default PATH | drives)
galaxy-rs updates          # installed games with a newer build
galaxy-rs update ID        # update (downloads only what changed; Ctrl-C, re-run to resume)
galaxy-rs verify ID        # check a galaxy-rs install's files
galaxy-rs redist ID        # install the game's redistributables into its prefix now (--force: redo)
galaxy-rs steam-add ID     # add to Steam as a non-Steam game (Steam must be closed)
galaxy-rs steam-remove ID  # remove its Steam shortcut (Steam must be closed)
galaxy-rs shortcut ID menu|desktop [--remove]   # app menu / desktop launcher
galaxy-rs installed        # installed games
galaxy-rs add-install DIR  # register a game folder (one containing goggame-*.info)
galaxy-rs save-info ID     # save folders + files in the cloud
galaxy-rs sync ID          # sync saves (stops on conflict)
galaxy-rs sync ID --dry-run            # show what would change
galaxy-rs sync ID --keep local|cloud   # resolve a conflict
galaxy-rs play ID          # sync, play, sync (like Galaxy)
galaxy-rs store [SEARCH]   # browse the store (--sort trending|bestselling|new|discounted, --page N, --json)
galaxy-rs product ID       # a store product page (--json)
galaxy-rs proton           # installed Proton versions + the default runner (install | remove NAME)
galaxy-rs runner ID [auto|proton|proton:NAME|wine|native|reset]   # show / set a game's runner
galaxy-rs runner default [auto|proton|proton:NAME|wine|native]    # show / set the default
galaxy-rs prefix-run ID winecfg        # run a program in the game's prefix
galaxy-rs logout
```

## Building

Requirements: Rust (stable), Node.js 18+, and the
[Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS.
On Linux that means `webkit2gtk-4.1`, `libayatana-appindicator3` and `librsvg2`
(Ubuntu/Debian: `sudo apt install libwebkit2gtk-4.1-dev build-essential libxdo-dev
libssl-dev libayatana-appindicator3-dev librsvg2-dev`). To play Windows games galaxy-rs
uses Proton (from Steam, or GE-Proton it downloads itself) or Wine.

```sh
cargo test --workspace            # unit tests
cargo run -p gog-cli -- library   # run the CLI

cd app
npm install
npm run dev                       # run the desktop app in dev mode
npm run build                     # release installers in target/release/bundle/
                                  # (Linux: .deb, .rpm and .AppImage)
```

### Release AppImage

Programs galaxy-rs starts (Proton, Wine, Steam, games) get the system's environment, not the
AppImage's (which points at its bundled libraries and Python and would break Proton).

An AppImage only runs where glibc is at least as new as the one it was built with, so
`npm run build` on a recent distro makes an AppImage that won't start on older systems
(or SteamOS). Release AppImages are built on Ubuntu 22.04 (glibc 2.35) in Docker:

```sh
scripts/build-appimage.sh         # sudo if you're not in the docker group
# -> target/jammy/release/bundle/appimage/galaxy-rs_<version>_amd64.AppImage
```

The image is defined in `packaging/appimage/Dockerfile`; Cargo downloads are cached in the
`galaxy-rs-cargo-registry` Docker volume.

## License

galaxy-rs is licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`, as
declared in `Cargo.toml`) — see the [LICENSE](LICENSE) file for the full text.

Copyright (C) 2026 Tibiaworx. You may use, modify, and distribute this software (including
commercially), but any distributed derivative work must also be released as open source under the GPL.
