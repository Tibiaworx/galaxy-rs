const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let games = [];
let installed = [];
let userId = null;
let view = "library";
/** Per installed game: { text, cls } shown under its name. */
const syncStatus = new Map();
/** Installed game ids with an operation in progress (sync / playing). */
const busy = new Set();
/** { linux, protons, settings } from runner_options; null until loaded. */
let runners = null;
/** Installs started this session, by id: { name, image, state, progress, error }.
 *  state: "running" | "done" | "failed" | "cancelled". */
const installs = new Map();
/** Games installed by GOG Galaxy for Windows in Proton prefixes (see galaxy_imports). */
let galaxyImports = [];
/** Games whose SD card or drive isn't connected: { id, name, path }. */
let missing = [];
/** Available updates by game id: { current_version, new_version, new_dlc }. */
const updates = new Map();
/** From app_settings: { auto_update, notifications }. */
let settings = { auto_update: true, notifications: true };
/** How often to look for game updates while the app is open. */
const UPDATE_CHECK_EVERY = 6 * 60 * 60 * 1000;
/** Owned-games sort order (see #lib-sort). */
let librarySort = "title";
try {
  librarySort = localStorage.getItem("librarySort") || "title";
} catch {
  // Storage can be unavailable; the default is fine.
}

function el(tag, props = {}, ...children) {
  const { dataset, ...rest } = props;
  const node = Object.assign(document.createElement(tag), rest);
  if (dataset) Object.assign(node.dataset, dataset);
  node.append(...children);
  return node;
}

function setStatus(text, isError = false) {
  $("status").textContent = text;
  $("status").classList.toggle("error", isError);
}

function setUser(id) {
  userId = id;
  $("user-label").textContent = id ? `User ${id}` : "Not logged in";
  $("auth-btn").textContent = id ? "Log out" : "Log in";
}

function platformText(p) {
  return [p.windows && "Windows", p.mac && "macOS", p.linux && "Linux"].filter(Boolean).join(" · ");
}

function coverFor(id) {
  return games.find((g) => g.id === id)?.image ?? "";
}

function query() {
  return $("search").value.trim().toLowerCase();
}

// ---------- Modal ----------

/** Show a dialog; resolves with the clicked button's value (null on Escape).
 *  With `countdown: { seconds, value }`, picks that button by itself when
 *  time runs out (nobody may be there to tap, e.g. launched from Steam). */
function showModal(title, body, buttons, { countdown } = {}) {
  $("modal-title").textContent = title;
  $("modal-body").replaceChildren(...body);
  return new Promise((resolve) => {
    let timer = null;
    const close = (value) => {
      clearInterval(timer);
      $("modal").hidden = true;
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const onKey = (e) => e.key === "Escape" && close(null);
    document.addEventListener("keydown", onKey);
    const nodes = buttons.map((b) => {
      const btn = el("button", { className: `btn ${b.primary ? "" : "ghost"}`, textContent: b.label });
      btn.addEventListener("click", () => close(b.value));
      return btn;
    });
    $("modal-buttons").replaceChildren(...nodes);
    if (countdown) {
      const i = buttons.findIndex((b) => b.value === countdown.value);
      let left = countdown.seconds;
      const tick = () => {
        if (i >= 0) nodes[i].textContent = `${buttons[i].label} (${left})`;
        if (left-- <= 0) close(countdown.value);
      };
      tick();
      timer = setInterval(tick, 1000);
    }
    $("modal").hidden = false;
    $("modal-buttons").querySelector("button")?.focus();
  });
}

const inPlayMode = () => document.body.classList.contains("play-mode");

// ---------- Controller navigation (Steam Deck) ----------

/** Games running right now: the controller belongs to them, not to us. */
let gameRunning = 0;

/** What the controller can move between: the open dialog, else the play
 *  screen, else the whole window. */
function padTargets() {
  const root = !$("modal").hidden ? $("modal") : inPlayMode() ? $("play") : document.body;
  return [...root.querySelectorAll("button, select, input, .card, .store-card")].filter(
    (e) => !e.disabled && e.offsetParent !== null && !e.closest("[hidden]")
  );
}

/** The nearest target in a direction from the focused one. */
function padMove(items, cur, dir) {
  const r = cur.getBoundingClientRect();
  const cx = r.left + r.width / 2;
  const cy = r.top + r.height / 2;
  const horizontal = dir === "left" || dir === "right";
  let best = null;
  let bestScore = Infinity;
  for (const e of items) {
    if (e === cur) continue;
    const q = e.getBoundingClientRect();
    const dx = q.left + q.width / 2 - cx;
    const dy = q.top + q.height / 2 - cy;
    const ahead = { right: dx > 4, left: dx < -4, down: dy > 4, up: dy < -4 }[dir];
    if (!ahead) continue;
    // Prefer straight ahead over diagonal.
    const score = horizontal ? Math.abs(dx) + 2 * Math.abs(dy) : Math.abs(dy) + 2 * Math.abs(dx);
    if (score < bestScore) {
      bestScore = score;
      best = e;
    }
  }
  return best;
}

function onPad(press) {
  if (gameRunning) return;
  // In the normal window, only while it's the active one.
  if (!inPlayMode() && !document.hasFocus()) return;
  document.body.classList.add("pad-nav");
  const items = padTargets();
  if (!items.length) return;
  const cur = items.includes(document.activeElement) ? document.activeElement : null;
  if (press === "b") {
    if (!$("modal").hidden) document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    else if (view === "product") goBack();
    return;
  }
  if (!cur) {
    // First press: highlight the main choice (dialogs focus their first button).
    (items.find((e) => e.classList.contains("btn") && !e.classList.contains("ghost")) ?? items[0]).focus();
    return;
  }
  if (press === "a") {
    cur.click();
    return;
  }
  // Left/right change a focused dropdown's value (its list can't be opened with a pad).
  if (cur.tagName === "SELECT" && (press === "left" || press === "right")) {
    const i = cur.selectedIndex + (press === "right" ? 1 : -1);
    if (i >= 0 && i < cur.options.length) {
      cur.selectedIndex = i;
      cur.dispatchEvent(new Event("change"));
    }
    return;
  }
  const next = padMove(items, cur, press);
  if (next) {
    next.focus();
    next.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
}

listen("gamepad", ({ payload }) => onPad(payload));
// Back to mouse/touch: hide the controller highlight.
document.addEventListener("mousedown", () => document.body.classList.remove("pad-nav"));

function fmtTime(iso, exists) {
  if (!exists) return "deleted";
  if (!iso) return "unknown";
  return new Date(iso).toLocaleString();
}

/** Galaxy-style conflict prompt. Resolves to "keep_local", "keep_cloud" or null. */
function askConflict(game, report) {
  const rows = report.conflicts.map((c) =>
    el(
      "tr",
      {},
      el("td", { className: "file", textContent: `${c.location}/${c.path}` }),
      el("td", { textContent: fmtTime(c.local_modified, c.local_exists) }),
      el("td", { textContent: fmtTime(c.cloud_modified, c.cloud_exists) })
    )
  );
  const table = el(
    "table",
    { className: "conflicts" },
    el("thead", {}, el("tr", {}, el("th", { textContent: "File" }), el("th", { textContent: "This computer" }), el("th", { textContent: "Cloud" }))),
    el("tbody", {}, ...rows)
  );
  return showModal(
    `Save conflict: ${game.name}`,
    [
      el("p", {
        textContent:
          "Your saves changed both on this computer and in the cloud since they were last synced. " +
          "Choose which version to keep. The other version will be overwritten (local files are backed up first).",
      }),
      table,
    ],
    [
      { label: "Use cloud saves", value: "keep_cloud", primary: true },
      { label: "Use local saves", value: "keep_local" },
      { label: "Cancel", value: null },
    ]
  );
}

// ---------- Installing ----------

function gib(bytes) {
  return bytes >= 1 << 30 ? `${(bytes / (1 << 30)).toFixed(1)} GB` : `${Math.max(1, Math.round(bytes / (1 << 20)))} MB`;
}

/** Show what an install involves and ask where; then install. */
/** "de-DE" → "German (Germany)", falling back to the code. */
function languageName(code) {
  try {
    return new Intl.DisplayNames(["en"], { type: "language" }).of(code) || code;
  } catch {
    return code;
  }
}

/** Show what an install involves, let the user pick language and folder; then install. */
async function startInstall(id, name, image) {
  if (installs.get(id)?.state === "running") return switchView("downloads");
  let info;
  let language = null;
  let root = null;
  const fetchInfo = async () => {
    info = await invoke("install_info", { id, language, root });
    language = info.plan.language;
    root = info.root;
  };
  setStatus("Preparing install…");
  try {
    await fetchInfo();
    setStatus("");
  } catch (e) {
    setStatus("");
    await showModal(`Can't install ${name}`, [el("p", { textContent: String(e) })], [{ label: "OK", value: null, primary: true }]);
    return;
  }
  for (;;) {
    const low = info.free != null && info.free < info.plan.disk_size;
    const body = [el("p", { textContent: `Version ${info.plan.version}` })];
    let picked = null;
    if (info.plan.languages.length > 1) {
      const select = el(
        "select",
        { className: "select", title: "Language" },
        ...info.plan.languages.map((l) => el("option", { value: l, textContent: languageName(l) }))
      );
      select.value = info.plan.language;
      select.addEventListener("change", () => {
        picked = select.value;
        // Re-plan in the new language (sizes and files differ).
        document.querySelector("#modal-buttons button")?.click();
      });
      body.push(el("p", { className: "field" }, el("span", { textContent: "Language " }), select));
    } else {
      body.push(el("p", { className: "muted", textContent: `Language: ${languageName(info.plan.language)}` }));
    }
    if (info.plan.dlc.length) {
      body.push(el("p", { textContent: `Includes your DLC: ${info.plan.dlc.map(([, n]) => n).join(", ")}` }));
    }
    body.push(el("p", { textContent: `Download ${gib(info.plan.download_size)}, ${gib(info.plan.disk_size)} on disk.` }));
    let pickedRoot = null;
    const usable = info.locations.filter((l) => l.available);
    if (usable.length > 1) {
      const where = el(
        "select",
        { className: "select", title: "Location" },
        ...usable.map((l) => el("option", { value: l.path, textContent: `${l.path} (${locationLabel(l)})` }))
      );
      where.value = info.root;
      where.addEventListener("change", () => {
        pickedRoot = where.value;
        document.querySelector("#modal-buttons button")?.click();
      });
      body.push(el("p", { className: "field" }, el("span", { textContent: "Install to" }), where));
    }
    body.push(el("p", { className: "muted" }, "Folder: ", el("code", { textContent: info.target })));
    if (info.free != null) {
      body.push(el("p", { className: low ? "error-text" : "muted", textContent: `${gib(info.free)} free${low ? " — not enough space" : ""}` }));
    }
    if (runners?.linux || runners === null) {
      body.push(el("p", { className: "muted", textContent: "The Windows version is installed and played with Proton." }));
    }
    const choice = await showModal(`Install ${info.plan.name}`, body, [
      { label: "Install", value: "install", primary: true },
      { label: "Add location…", value: "folder" },
      { label: "Cancel", value: null },
    ]);
    if (pickedRoot) {
      // The location select closed the dialog; show it again for that location.
      root = pickedRoot;
      try {
        await fetchInfo();
      } catch (e) {
        setStatus(`Couldn't use that location: ${e}`, true);
      }
      continue;
    }
    if (picked) {
      // The language select closed the dialog to re-plan; show it again.
      language = picked;
      try {
        await fetchInfo();
      } catch (e) {
        setStatus(`Couldn't change the language: ${e}`, true);
      }
      continue;
    }
    if (choice === "folder") {
      try {
        const dir = await invoke("pick_location");
        if (dir) {
          await invoke("add_location", { path: dir, makeDefault: false });
          root = dir;
          await fetchInfo();
        }
      } catch (e) {
        setStatus(`Couldn't add that location: ${e}`, true);
      }
      continue;
    }
    if (choice === "install") runInstall(id, info.plan.name, image, language, root);
    return;
  }
}

async function runInstall(id, name, image, language = null, root = null) {
  installs.set(id, { name, image, state: "running", progress: null, error: null, language, root });
  updateInstallViews(id);
  try {
    const game = await invoke("install_game", { id, language, root });
    installs.set(id, { ...installs.get(id), state: "done" });
    installed = await invoke("installed_games");
    setStatus(`${game.name} is installed.`);
  } catch (e) {
    const cancelled = String(e) === "cancelled";
    installs.set(id, { ...installs.get(id), state: cancelled ? "cancelled" : "failed", error: cancelled ? null : String(e) });
  }
  updateInstallViews(id, true);
}

/** Updates that wait for the user even with automatic updates on. */
const needsConfirmation = (u) => u.imported || u.unknown_build;

function updateText(u) {
  const parts = [];
  if (u.unknown_build) parts.push(`Version unknown (${u.current_version}): can repair to ${u.new_version}`);
  else if (u.current_version !== u.new_version) parts.push(`Update available: ${u.current_version} → ${u.new_version}`);
  if (u.new_dlc.length) parts.push(`New DLC: ${u.new_dlc.join(", ")}`);
  if (u.imported && !u.unknown_build) parts.push("imported from GOG Galaxy: update when you're ready");
  return parts.join(" · ");
}

/** Update a game. Resolves to "done", "cancelled" or "failed". If it's
 *  already updating, waits for that instead of starting another. */
function runUpdate(game, { auto = false } = {}) {
  const running = installs.get(game.id);
  if (running?.state === "running" && running.promise) return running.promise;
  const u = updates.get(game.id);
  const image = coverFor(game.id);
  const job = { name: game.name, image, state: "running", progress: null, error: null, kind: "update", version: u?.new_version };
  job.promise = (async () => {
    installs.set(game.id, job);
    updateInstallViews(game.id, true);
    let result;
    try {
      await invoke("update_game", { id: game.id });
      Object.assign(job, { state: "done" });
      updates.delete(game.id);
      setStatus(`${game.name} is updated${u ? ` to ${u.new_version}` : ""}.`);
      if (auto) notify(`${game.name} updated`, u && u.current_version !== u.new_version ? `Now on version ${u.new_version}.` : "New DLC installed.");
      result = "done";
    } catch (e) {
      const cancelled = String(e) === "cancelled";
      Object.assign(job, { state: cancelled ? "cancelled" : "failed", error: cancelled ? null : String(e) });
      result = cancelled ? "cancelled" : "failed";
    }
    updateBadges();
    updateInstallViews(game.id, true);
    return result;
  })();
  return job.promise;
}

function notify(title, body) {
  if (!settings.notifications) return;
  invoke("notify", { title, body }).catch(() => {
    // No notification daemon: the badges still show it.
  });
}

/** Updates already announced: this session, plus earlier ones when storage allows. */
const notified = new Set();
try {
  for (const k of JSON.parse(localStorage.getItem("notifiedUpdates") || "[]")) notified.add(k);
} catch {
  // Without storage, earlier sessions' updates may be announced again; harmless.
}

/** Notify about each update once. */
function notifyNewUpdates(list) {
  const key = (u) => `${u.id}:${u.new_version}:${u.new_dlc.join(",")}`;
  const fresh = list.filter((u) => !notified.has(key(u)));
  if (!fresh.length) return;
  for (const u of fresh) notified.add(key(u));
  // With automatic updates, only the ones that wait for the user are announced.
  const announce = settings.auto_update ? fresh.filter(needsConfirmation) : fresh;
  const names = announce.map((u) => installed.find((g) => g.id === u.id)?.name ?? `Game ${u.id}`);
  if (announce.length) {
    notify(
      announce.length === 1 ? `Update available for ${names[0]}` : `${announce.length} game updates available`,
      announce.length === 1 ? updateText(announce[0]) : names.join(", ")
    );
  }
  try {
    localStorage.setItem("notifiedUpdates", JSON.stringify([...notified].slice(-200)));
  } catch {
    // See above.
  }
}

/** Sidebar count and library badges for available updates. */
function updateBadges() {
  const n = updates.size;
  $("upd-count").hidden = !n;
  $("upd-count").textContent = n ? String(n) : "";
  if (view === "library") renderLibrary();
}

let checkingUpdates = false;
/** Look for game updates; with automatic updates on, install them one by one. */
async function refreshUpdates() {
  if (checkingUpdates || !userId) return;
  checkingUpdates = true;
  try {
    if (!installed.length) installed = await invoke("installed_games");
    if (!installed.some((g) => g.managed)) return;
    const list = await invoke("check_updates");
    updates.clear();
    for (const u of list) updates.set(u.id, u);
    updateBadges();
    if (view === "installed") renderInstalled();
    notifyNewUpdates(list);
    if (settings.auto_update) {
      // Imported games and unknown builds wait for the user.
      for (const u of list.filter((x) => !needsConfirmation(x))) {
        const g = installed.find((x) => x.id === u.id);
        // Not while it's being played or otherwise busy; next check gets it.
        if (g && !busy.has(g.id)) await runUpdate(g, { auto: true });
      }
    }
  } catch {
    // Offline: try again at the next check.
  } finally {
    checkingUpdates = false;
  }
}

/** The installed build isn't known: "updating" checks every file. */
function confirmRepair(game, u) {
  return showModal(
    `Repair ${game.name}?`,
    [
      el("p", { textContent: `galaxy-rs doesn't know which build of ${game.name} is installed (version ${u.current_version}, from an older GOG installer).` }),
      el("p", {
        textContent: `Repairing checks every file against GOG's current build (${u.new_version}) and downloads the ones that differ. That can be a large download.`,
      }),
    ],
    [
      { label: "Repair", value: true, primary: true },
      { label: "Cancel", value: null },
    ]
  );
}

/** Before playing: update first (or ask), so you don't start an old version.
 *  Returns false if the player chose not to play. */
async function updateBeforePlay(game) {
  if (!game.managed) return true;
  setGameStatus(game.id, "Checking for updates…");
  let u = null;
  try {
    u = await invoke("check_update", { id: game.id });
  } catch {
    // Offline: play what's installed.
  }
  if (!u) {
    updates.delete(game.id);
    updateBadges();
    return true;
  }
  updates.set(game.id, u);
  // Not a real update (unknown build): offered as Repair on the Installed tab only.
  if (u.unknown_build && !u.new_dlc.length) return true;
  // Imported games wait for the user even with automatic updates.
  const auto = settings.auto_update && !needsConfirmation(u);
  const go = await showModal(
    auto ? `Updating ${game.name}` : `Update ${game.name}?`,
    [el("p", { textContent: updateText(u) }), el("p", { className: "muted", textContent: auto ? "The update installs before the game starts." : "Updating first is recommended." })],
    [
      { label: "Update and play", value: true, primary: true },
      { label: "Play without updating", value: false },
    ],
    // Launched from Steam: nobody may be there to answer. Follow the setting.
    inPlayMode() ? { countdown: { seconds: auto ? 5 : 10, value: auto } } : auto ? { countdown: { seconds: 3, value: true } } : {}
  );
  if (go === null) return false;
  if (!go) return true;
  const result = await runUpdate(game);
  if (result === "done") return true;
  // A half-finished update can leave old and new files mixed.
  const anyway = await showModal(
    "The update didn't finish",
    [el("p", { textContent: "The game may not start until the update is finished (Resume it in Downloads)." })],
    [
      { label: "Play anyway", value: true, primary: true },
      { label: "Cancel", value: false },
    ],
    inPlayMode() ? { countdown: { seconds: 10, value: true } } : {}
  );
  return Boolean(anyway);
}

// ---------- Proton downloads ----------

/** The GE-Proton download in progress: { progress } or null. */
let protonJob = null;
/** Called on every progress event (Settings and play status register here). */
const protonWatchers = new Set();

listen("proton-progress", ({ payload }) => {
  if (protonJob) protonJob.progress = payload;
  for (const f of protonWatchers) f(payload);
});

/** Download the newest GE-Proton; `onProgress` gets progress events.
 *  Resolves to the installed version, or throws. */
async function downloadProton(onProgress) {
  if (protonJob) throw "already downloading";
  protonJob = { progress: null };
  protonWatchers.add(onProgress);
  try {
    const version = await invoke("install_ge_proton");
    runners = await invoke("runner_options").catch(() => runners);
    return version;
  } finally {
    protonWatchers.delete(onProgress);
    protonJob = null;
  }
}

/** Nothing can run a Windows game: offer to download GE-Proton.
 *  Resolves true once it's installed. */
async function offerProton(game) {
  let rel = null;
  try {
    rel = await invoke("ge_proton_latest");
  } catch {
    // Offline: say so below.
  }
  const ok = await showModal(
    "Proton is needed",
    [
      el("p", { textContent: `${game.name} is a Windows game, and no Proton or Wine is installed to run it.` }),
      rel
        ? el("p", { textContent: `galaxy-rs can download ${rel.name} (${gib(rel.size)}), a Proton build made for games bought outside Steam. It's kept in galaxy-rs's own folder.` })
        : el("p", { className: "error-text", textContent: "Couldn't reach GitHub to download GE-Proton. Check the connection, or install Wine or Steam with Proton." }),
    ],
    rel
      ? [
          { label: "Download GE-Proton", value: true, primary: true },
          { label: "Cancel", value: null },
        ]
      : [{ label: "OK", value: null, primary: true }]
  );
  if (!ok) return false;
  try {
    await downloadProton((p) => setGameStatus(game.id, `Downloading ${rel.name}… ${pct(p)}% · ${gib(p.done)} of ${gib(p.total)}`));
    setGameStatus(game.id, `${rel.name} is ready`, "ok");
    return true;
  } catch (e) {
    setGameStatus(game.id, String(e) === "cancelled" ? "Download cancelled" : `Couldn't download GE-Proton: ${e}`, "error");
    return false;
  }
}

/** Before playing: make sure something can run the game. */
async function ensureRunner(game) {
  try {
    await invoke("runner_ready", { id: game.id });
    return true;
  } catch (e) {
    if (String(e) === "no-runner") return offerProton(game);
    // Other problems (e.g. a chosen Proton was removed) show when starting.
    return true;
  }
}

/** The Proton list in Settings: download the newest GE-Proton, remove downloaded ones. */
function protonEditor() {
  const box = el("div", { className: "locations" });
  const draw = async () => {
    let versions = [];
    try {
      versions = await invoke("proton_versions");
    } catch {
      // Keep what's shown.
    }
    const rows = versions.map((v) => {
      const actions = [];
      if (v.managed) {
        actions.push(el("span", { className: "tag", textContent: "Downloaded" }));
        const rm = el("button", { className: "btn ghost small", textContent: "Remove" });
        rm.addEventListener("click", async () => {
          try {
            await invoke("remove_proton", { name: v.name });
            runners = await invoke("runner_options").catch(() => runners);
          } catch (e) {
            setStatus(String(e), true);
          }
          draw();
        });
        actions.push(rm);
      }
      return el(
        "div",
        { className: "location" },
        el("div", { className: "where" }, el("code", { textContent: v.name }), el("small", { className: "muted", textContent: v.has_fixes ? "Includes game fixes (GE-Proton)" : "Valve Proton" })),
        el("div", { className: "loc-actions" }, ...actions)
      );
    });
    if (!versions.length) rows.push(el("p", { className: "muted", textContent: runners?.wine ? "No Proton found; Windows games use system Wine." : "No Proton or Wine found: Windows games can't run yet." }));
    const status = el("small", { className: "muted" });
    const get = el("button", { className: "btn small", textContent: "Download latest GE-Proton" });
    const cancel = el("button", { className: "btn ghost small", textContent: "Cancel", hidden: true });
    cancel.addEventListener("click", () => invoke("cancel_ge_proton"));
    const show = (p) => {
      status.textContent = `${pct(p)}% · ${gib(p.done)} of ${gib(p.total)}`;
    };
    get.addEventListener("click", async () => {
      get.disabled = true;
      cancel.hidden = false;
      status.textContent = "Starting…";
      try {
        const v = await downloadProton(show);
        status.textContent = `${v.name} installed`;
      } catch (e) {
        status.textContent = String(e) === "cancelled" ? "Cancelled" : `Failed: ${e}`;
      }
      draw();
    });
    if (protonJob) {
      get.disabled = true;
      cancel.hidden = false;
      protonWatchers.add(show);
    }
    box.replaceChildren(...rows, el("div", { className: "loc-add" }, get, cancel, status));
  };
  draw();
  return box;
}

function locationLabel(l) {
  const free = l.free != null ? `${gib(l.free)} free` : "";
  return [l.label, free].filter(Boolean).join(", ");
}

/** The "Game locations" list in Settings: change default, remove, add folders or drives. */
function locationsEditor() {
  const box = el("div", { className: "locations" });
  const act = async (fn) => {
    try {
      await fn();
    } catch (e) {
      setStatus(String(e), true);
    }
    await draw();
  };
  const draw = async () => {
    let locs = [];
    let drives = [];
    try {
      [locs, drives] = await Promise.all([invoke("game_locations"), invoke("drives")]);
    } catch {
      // Keep what's shown.
    }
    const rows = locs.map((l) => {
      const buttons = [];
      if (l.default) buttons.push(el("span", { className: "tag", textContent: "Default" }));
      else {
        const def = el("button", { className: "btn ghost small", textContent: "Make default", disabled: !l.available });
        def.addEventListener("click", () => act(() => invoke("set_default_location", { path: l.path })));
        const rm = el("button", { className: "btn ghost small", textContent: "Remove", title: "Stop using this location. Its games stay on disk." });
        rm.addEventListener("click", () => act(() => invoke("remove_location", { path: l.path })));
        buttons.push(def, rm);
      }
      return el(
        "div",
        { className: `location ${l.available ? "" : "off"}` },
        el("div", { className: "where" }, el("code", { textContent: l.path }), el("small", { className: "muted", textContent: l.available ? locationLabel(l) : "Not connected" })),
        el("div", { className: "loc-actions" }, ...buttons)
      );
    });
    const add = el("button", { className: "btn ghost small", textContent: "Add folder…" });
    add.addEventListener("click", () =>
      act(async () => {
        const dir = await invoke("pick_location");
        if (dir) await invoke("add_location", { path: dir, makeDefault: false });
      })
    );
    // SD cards and drives that don't have a location yet.
    const offers = drives
      .filter((d) => !locs.some((l) => l.path.startsWith(d.mount)))
      .map((d) => {
        const b = el("button", { className: "btn small", textContent: `Use ${d.label}${d.free != null ? ` (${gib(d.free)} free)` : ""}` });
        b.title = `Install games in ${d.suggested}`;
        b.addEventListener("click", () => act(() => invoke("add_location", { path: d.suggested, makeDefault: false })));
        return b;
      });
    box.replaceChildren(...rows, el("div", { className: "loc-add" }, ...offers, add));
  };
  draw();
  return box;
}

async function openSettings() {
  try {
    settings = await invoke("app_settings");
  } catch {
    // Show what we have.
  }
  const mode = el(
    "select",
    { className: "select" },
    el("option", { value: "auto", textContent: "Update automatically" }),
    el("option", { value: "ask", textContent: "Ask before updating" })
  );
  mode.value = settings.auto_update ? "auto" : "ask";
  const [notifyRow, notifyBox] = checkbox("Desktop notifications for game updates", settings.notifications);
  const ok = await showModal(
    "Settings",
    [
      el("p", { className: "field" }, el("span", { textContent: "Game updates" }), mode),
      notifyRow,
      ...(runners?.linux || runners === null
        ? [
            el("h3", { className: "modal-section", textContent: "Proton" }),
            el("p", { className: "muted", textContent: "Runs Windows games. Without Steam, download GE-Proton here." }),
            protonEditor(),
          ]
        : []),
      el("h3", { className: "modal-section", textContent: "Game locations" }),
      el("p", { className: "muted", textContent: "Folders games are installed in, e.g. on an SD card. Games in any of them show up in Installed." }),
      locationsEditor(),
    ],
    [
      { label: "Save", value: true, primary: true },
      { label: "Cancel", value: null },
    ]
  );
  // Location changes apply right away; reflect them.
  if (view === "installed") loadInstalled();
  if (!ok) return;
  settings = { auto_update: mode.value === "auto", notifications: notifyBox.checked };
  try {
    await invoke("set_app_settings", { autoUpdate: settings.auto_update, notifications: settings.notifications });
    if (settings.auto_update) refreshUpdates();
  } catch (e) {
    setStatus(`Couldn't save settings: ${e}`, true);
  }
}

/** Refresh whatever shows install state, cheaply (progress events are frequent). */
function updateInstallViews(id, full = false) {
  const running = [...installs.values()].filter((j) => j.state === "running").length;
  $("dl-count").textContent = running ? `(${running})` : "";
  // Updating right before playing: show progress where the game's status is.
  const job = installs.get(id);
  if (busy.has(id) && job?.kind === "update" && job.state === "running") {
    setGameStatus(id, `Updating… ${progressText(job.progress)}`);
  }
  if (view === "downloads") renderDownloads();
  else if (view === "library") {
    if (full) return renderLibrary();
    const badge = document.querySelector(`[data-badge="${id}"]`);
    if (badge) badge.textContent = badgeText(id);
    else renderLibrary();
  } else if (view === "product" && currentProduct?.id === id) {
    const box = document.querySelector(".buybox");
    if (box) box.replaceWith(buyBox(currentProduct));
  } else if (view === "installed" && full) loadInstalled();
}

listen("prepare-status", ({ payload }) => setGameStatus(payload.id, payload.text));

listen("install-progress", ({ payload }) => {
  const job = installs.get(payload.id);
  if (!job) return;
  job.progress = payload;
  updateInstallViews(payload.id);
});

function progressBar(p) {
  const bar = el("div", { className: "progress" }, el("div", { className: "fill" }));
  bar.firstChild.style.width = `${p ? pct(p) : 0}%`;
  return bar;
}

function progressText(p) {
  if (!p) return "Starting…";
  return `${pct(p)}% · ${gib(p.done)} of ${gib(p.total)} · ${p.files_done}/${p.files_total} files`;
}

function renderDownloads() {
  const jobs = [...installs.entries()].reverse();
  $("count").textContent = "";
  $("downloads").replaceChildren(
    ...jobs.map(([id, job]) => {
      const thumb = el("div", { className: "thumb" });
      if (job.image) thumb.style.backgroundImage = `url("${job.image}")`;
      const actions = el("div", { className: "actions" });
      let line;
      if (job.state === "running") {
        line = progressText(job.progress);
        const cancel = el("button", { className: "btn ghost", textContent: "Cancel" });
        cancel.addEventListener("click", () => invoke("cancel_install", { id }));
        actions.append(cancel);
      } else if (job.state === "done") {
        line = job.kind === "update" ? `Updated${job.version ? ` to ${job.version}` : ""}` : "Installed";
        const play = el("button", { className: "btn", textContent: "Play", disabled: !userId });
        play.addEventListener("click", () => {
          const g = installed.find((x) => x.id === id);
          switchView("installed");
          if (g) playGame(g);
        });
        actions.append(play);
      } else {
        line = job.state === "cancelled" ? "Cancelled — finished files are kept, so resuming continues from here" : `Failed: ${job.error}`;
        const retry = el("button", { className: "btn", textContent: "Resume" });
        retry.addEventListener("click", () => {
          const g = installed.find((x) => x.id === id);
          if (job.kind === "update" && g) runUpdate(g);
          else runInstall(id, job.name, job.image, job.language ?? null, job.root ?? null);
        });
        actions.append(retry);
      }
      return el(
        "div",
        { className: "row" },
        thumb,
        el(
          "div",
          { className: "info" },
          el("div", { className: "name", textContent: job.kind === "update" ? `${job.name} — update` : job.name }),
          job.state === "running" ? progressBar(job.progress) : el("div"),
          el("div", { className: `sync ${job.state === "failed" ? "error" : job.state === "done" ? "ok" : ""}`, textContent: line })
        ),
        actions
      );
    })
  );
  setStatus(jobs.length ? "" : "No downloads. Install a game from its page in Owned games.");
}

function checkbox(label, checked, note) {
  const input = el("input", { type: "checkbox", checked });
  const row = el("label", { className: "check" }, input, el("span", {}, label, note ? el("small", { className: "muted", textContent: note }) : ""));
  return [row, input];
}

async function confirmUninstall(g) {
  let info = { prefix: null, prefix_size: 0, in_steam: false };
  try {
    info = await invoke("uninstall_info", { id: g.id });
  } catch {
    // Offer the plain uninstall.
  }
  const body = [el("p", {}, "This deletes ", el("code", { textContent: g.path }), ".")];
  const [steamRow, steamBox] = checkbox("Remove it from Steam", true);
  if (info.in_steam) body.push(steamRow);
  const [prefixRow, prefixBox] = checkbox(
    `Also delete its Proton prefix (${gib(info.prefix_size)})`,
    false,
    "Local saves, settings and installed runtimes. Cloud saves stay on GOG and come back if you reinstall."
  );
  if (info.prefix) body.push(prefixRow);
  else body.push(el("p", { className: "muted", textContent: "Cloud saves stay on GOG." }));

  const ok = await showModal(`Uninstall ${g.name}?`, body, [
    { label: "Uninstall", value: true, primary: true },
    { label: "Cancel", value: null },
  ]);
  if (!ok) return;
  const args = {
    id: g.id,
    deletePrefix: Boolean(info.prefix && prefixBox.checked),
    removeFromSteam: Boolean(info.in_steam && steamBox.checked),
    restartSteam: false,
  };
  for (;;) {
    try {
      setGameStatus(g.id, args.restartSteam ? "Restarting Steam…" : "Uninstalling…");
      await invoke("uninstall_game", args);
      break;
    } catch (e) {
      if (String(e) === "steam-running") {
        const restart = await showModal(
          "Steam needs to restart",
          [el("p", { textContent: "To remove the game from Steam, galaxy-rs will close Steam and start it again." })],
          [
            { label: "Restart Steam", value: "restart", primary: true },
            { label: "Keep it in Steam", value: "keep" },
            { label: "Cancel", value: null },
          ]
        );
        if (!restart) return setGameStatus(g.id, "");
        if (restart === "keep") args.removeFromSteam = false;
        else args.restartSteam = true;
        continue;
      }
      return setGameStatus(g.id, `Couldn't uninstall: ${e}`, "error");
    }
  }
  installs.delete(g.id);
  updates.delete(g.id);
  syncStatus.delete(g.id);
  await loadInstalled();
  setStatus(`${g.name} was uninstalled.`);
}

/** Take over games installed by GOG Galaxy for Windows, where they are. */
async function importGalaxyGames() {
  const choices = galaxyImports.filter((g) => !g.imported);
  const boxes = new Map();
  const list = el(
    "div",
    { className: "import-list" },
    ...choices.map((g) => {
      const [row, box] = checkbox(g.name, g.available, g.available ? `Version ${g.version}` : "Not connected (SD card removed?)");
      box.disabled = !g.available;
      boxes.set(g.id, box);
      return row;
    })
  );
  const ok = await showModal(
    "Import from GOG Galaxy for Windows",
    [
      el("p", {
        textContent:
          "The games stay where they are and keep running in Galaxy's Proton prefix, so their local saves and settings carry over. " +
          "galaxy-rs then plays, updates and syncs them, and can add them to Steam.",
      }),
      el("p", { className: "muted", textContent: "Don't use GOG Galaxy for Windows for these games afterwards: both would update the same files." }),
      list,
    ],
    [
      { label: "Import", value: true, primary: true },
      { label: "Cancel", value: null },
    ]
  );
  if (!ok) return;
  const ids = choices.filter((g) => boxes.get(g.id)?.checked).map((g) => g.id);
  if (!ids.length) return;
  setStatus(`Importing ${ids.length} game${ids.length === 1 ? "" : "s"}…`);
  try {
    const results = await invoke("import_galaxy_games", { ids });
    const failed = results.filter((r) => r.error);
    await loadInstalled();
    setStatus(
      failed.length
        ? `Imported ${results.length - failed.length}; couldn't import ${failed.map((r) => `${r.name} (${r.error})`).join(", ")}`
        : `Imported ${results.length} game${results.length === 1 ? "" : "s"} from GOG Galaxy.`,
      failed.length > 0
    );
  } catch (e) {
    setStatus(`Import failed: ${e}`, true);
  }
}

/** Less common actions for an installed game. */
async function manageGame(g) {
  const linux = runners?.linux;
  const shortcuts = linux ? await invoke("game_shortcuts", { id: g.id }).catch(() => ({})) : {};
  const buttons = [];
  if (linux) buttons.push({ label: "Add to Steam", value: "steam", primary: true });
  if (linux) buttons.push({ label: shortcuts.menu ? "Remove from app menu" : "Add to app menu", value: "menu" });
  if (linux) buttons.push({ label: shortcuts.desktop ? "Remove from desktop" : "Add to desktop", value: "desktop" });
  if (linux) buttons.push({ label: "Wine settings", value: "winecfg" });
  if (g.managed) buttons.push({ label: "Uninstall", value: "uninstall" });
  buttons.push({ label: "Close", value: null });
  const body = [el("p", {}, el("code", { textContent: g.path }))];
  if (linux) {
    body.push(
      el("p", {
        className: "muted",
        textContent:
          "Add to Steam puts the game in your Steam library (and on a Steam Deck, in Game Mode); the app menu and desktop " +
          "shortcuts start it the same way: through galaxy-rs, which syncs your GOG cloud saves before and after you play.",
      })
    );
  }
  const choice = await showModal(g.name, body, buttons);
  if (choice === "steam") addToSteam(g);
  else if (choice === "menu" || choice === "desktop") {
    const on = !shortcuts[choice];
    try {
      await invoke("set_shortcut", { id: g.id, place: choice, on });
      const where = choice === "menu" ? "app menu" : "desktop";
      setGameStatus(g.id, on ? `Added to the ${where}` : `Removed from the ${where}`, "ok");
    } catch (e) {
      setGameStatus(g.id, `Couldn't change the shortcut: ${e}`, "error");
    }
  }
  else if (choice === "winecfg") openWinecfg(g);
  else if (choice === "uninstall") confirmUninstall(g);
}

async function addToSteam(g, restartSteam = false) {
  setGameStatus(g.id, restartSteam ? "Restarting Steam to add the game…" : "Adding to Steam…");
  try {
    const added = await invoke("add_to_steam", { id: g.id, restartSteam });
    setGameStatus(g.id, "Added to Steam", "ok");
    await showModal(
      `${g.name} is in Steam`,
      [
        el("p", {
          textContent: added.restarted
            ? "Steam was restarted and the game is in your library under Non-Steam games."
            : "Start Steam: the game is in your library under Non-Steam games.",
        }),
        el("p", {
          className: "muted",
          textContent: "Playing it from Steam syncs your GOG cloud saves before the game starts and after it closes.",
        }),
      ],
      [{ label: "OK", value: null, primary: true }]
    );
  } catch (e) {
    if (String(e) === "steam-running") {
      setGameStatus(g.id, "");
      const ok = await showModal(
        "Steam needs to restart",
        [
          el("p", { textContent: "Steam only picks up new non-Steam games when it starts." }),
          el("p", { className: "muted", textContent: "galaxy-rs will close Steam, add the game and start Steam again." }),
        ],
        [
          { label: "Restart Steam and add", value: true, primary: true },
          { label: "Cancel", value: null },
        ]
      );
      if (ok) addToSteam(g, true);
      return;
    }
    setGameStatus(g.id, `Couldn't add to Steam: ${e}`, "error");
  }
}

// ---------- Owned games ----------// ---------- Owned games ----------

const byTitle = (a, b) => a.title.localeCompare(b.title, undefined, { sensitivity: "base" });
/** Games without a date sort last either way. */
const byDate = (dir) => (a, b) => {
  if (!a.release_date || !b.release_date) return (a.release_date ? -1 : 0) + (b.release_date ? 1 : 0) || byTitle(a, b);
  return dir * a.release_date.localeCompare(b.release_date) || byTitle(a, b);
};
const isInstalled = (id) => installed.some((g) => g.id === id);
const LIBRARY_SORTS = {
  title: byTitle,
  title_desc: (a, b) => byTitle(b, a),
  purchased: (a, b) => a.purchase_order - b.purchase_order,
  purchased_old: (a, b) => b.purchase_order - a.purchase_order,
  released: byDate(-1),
  released_old: byDate(1),
  rating: (a, b) => b.rating - a.rating || byTitle(a, b),
  genre: (a, b) => (a.category || "~").localeCompare(b.category || "~") || byTitle(a, b),
  installed: (a, b) => isInstalled(b.id) - isInstalled(a.id) || byTitle(a, b),
};

/** Status text on a library card: installed, or install progress. */
function badgeText(id) {
  const job = installs.get(id);
  if (job?.state === "running") return job.progress?.total ? `${pct(job.progress)}%` : "Starting…";
  if (updates.has(id)) return "Update";
  if (isInstalled(id)) return "Installed";
  if (missing.some((m) => m.id === id)) return "Not connected";
  return "";
}

function pct(p) {
  return p.total ? Math.floor((p.done * 100) / p.total) : 100;
}

function renderLibrary() {
  const q = query();
  const filtered = q ? games.filter((g) => g.title.toLowerCase().includes(q)) : games;
  const shown = [...filtered].sort(LIBRARY_SORTS[librarySort] ?? byTitle);
  $("count").textContent = games.length ? `(${games.length})` : "";

  $("grid").replaceChildren(
    ...shown.map((g) => {
      const cover = el("div", { className: "cover" });
      if (g.image) cover.style.backgroundImage = `url("${g.image}")`;
      const badge = badgeText(g.id);
      const badgeCls = updates.has(g.id) ? "warn" : isInstalled(g.id) ? "ok" : "";
      if (badge) cover.append(el("span", { className: `badge ${badgeCls}`, textContent: badge, dataset: { badge: g.id } }));
      const card = el(
        "button",
        { className: "card", title: g.title },
        cover,
        el("div", { className: "title", textContent: g.title }),
        el("div", { className: "platforms", textContent: platformText(g.platforms) })
      );
      card.addEventListener("click", () => openProduct(g.id));
      return card;
    })
  );

  if (!userId) setStatus("Log in to see your GOG library.");
  else if (games.length && !shown.length) setStatus("No games match your search.");
  else if (games.length) setStatus("");
}

async function loadLibrary() {
  games = [];
  renderLibrary();
  if (!userId) return;
  setStatus("Loading library…");
  try {
    [games, installed, missing] = await Promise.all([
      invoke("library"),
      invoke("installed_games").catch(() => installed),
      invoke("missing_games").catch(() => missing),
    ]);
    setStatus(games.length ? "" : "Your library is empty.");
  } catch (e) {
    setStatus(`Couldn't load library: ${e}`, true);
  }
  render();
}

// ---------- Installed games ----------

/** Runner object <-> <select> value ("" = follow the default). */
function runnerValue(r) {
  if (!r) return "";
  return r.type === "proton" ? `proton:${r.name}` : r.type;
}

function runnerFromValue(v) {
  if (!v) return null;
  if (v.startsWith("proton:")) return { type: "proton", name: v.slice(7) };
  return { type: v };
}

function runnerLabel(r) {
  if (r.type === "proton") return `Proton: ${r.name}`;
  return { auto: "Auto (GE-Proton if installed)", wine: "System Wine", native: "Native" }[r.type];
}

/** Compatibility tool picker for a game (Linux only). */
function runnerControls(g, disabled) {
  const current = runners.settings.games[g.id] ?? null;
  const choices = [{ type: "auto" }, ...runners.protons.map((name) => ({ type: "proton", name })), { type: "wine" }, { type: "native" }];
  // Keep a saved Proton visible even if it has since been uninstalled.
  if (current && !choices.some((c) => runnerValue(c) === runnerValue(current))) choices.push(current);

  const select = el(
    "select",
    { className: "runner", title: "Compatibility tool", disabled },
    el("option", { value: "", textContent: `Default · ${runnerLabel(runners.settings.default)}` }),
    ...choices.map((c) => el("option", { value: runnerValue(c), textContent: runnerLabel(c) }))
  );
  select.value = runnerValue(current);
  select.addEventListener("change", () => setRunner(g, runnerFromValue(select.value)));
  return [select];
}

async function setRunner(game, runner) {
  try {
    await invoke("set_runner", { id: game.id, runner });
    if (runner) runners.settings.games[game.id] = runner;
    else delete runners.settings.games[game.id];
    // The save folders live in the prefix, so look them up again.
    syncStatus.delete(game.id);
    await loadInstalled();
  } catch (e) {
    setGameStatus(game.id, `Couldn't change compatibility tool: ${e}`, "error");
  }
}

async function openWinecfg(game) {
  busy.add(game.id);
  setGameStatus(game.id, "Wine settings open…");
  try {
    await invoke("open_winecfg", { id: game.id });
    setGameStatus(game.id, "");
    syncStatus.delete(game.id);
  } catch (e) {
    setGameStatus(game.id, `Couldn't open Wine settings: ${e}`, "error");
  } finally {
    busy.delete(game.id);
    renderInstalled();
  }
}

function renderInstalled() {
  const q = query();
  const shown = q ? installed.filter((g) => g.name.toLowerCase().includes(q)) : installed;
  $("count").textContent = installed.length ? `(${installed.length})` : "";

  $("installed").replaceChildren(
    ...shown.map((g) => {
      const thumb = el("div", { className: "thumb" });
      const img = coverFor(g.id);
      if (img) thumb.style.backgroundImage = `url("${img}")`;

      const st = syncStatus.get(g.id) ?? { text: "", cls: "" };
      const isBusy = busy.has(g.id);
      const play = el("button", { className: "btn", textContent: "Play", disabled: isBusy || !userId });
      play.addEventListener("click", () => playGame(g));
      const sync = el("button", { className: "btn ghost", textContent: "Sync saves", disabled: isBusy || !userId || st.cloud === false });
      sync.addEventListener("click", () => syncGame(g));
      const upd = updates.get(g.id);
      const downloading = installs.get(g.id)?.state === "running";
      const extra = [];
      const onlyDlc = upd && upd.current_version === upd.new_version;
      if (upd) {
        const label = downloading ? "Updating…" : upd.unknown_build ? "Repair" : onlyDlc ? "Install DLC" : "Update";
        const b = el("button", { className: "btn", textContent: label, disabled: isBusy || downloading || !userId });
        b.addEventListener("click", async () => {
          if (upd.unknown_build && !(await confirmRepair(g, upd))) return;
          runUpdate(g);
        });
        extra.push(b);
      }
      const manage = el("button", { className: "btn ghost", textContent: "Manage…", disabled: isBusy });
      manage.addEventListener("click", () => manageGame(g));

      return el(
        "div",
        { className: "row" },
        thumb,
        el(
          "div",
          { className: "info" },
          el("div", { className: "name", textContent: g.name }),
          el("div", { className: "path", textContent: g.path }),
          upd ? el("div", { className: "sync warn", textContent: updateText(upd) }) : "",
          el("div", { className: `sync ${st.cls}`, textContent: st.text })
        ),
        el("div", { className: "actions" }, ...(runners?.linux ? runnerControls(g, isBusy) : []), ...extra, play, sync, manage)
      );
    })
  );

  const windowsGames = installed.some((g) => g.play_tasks.some((t) => /\.(exe|bat|lnk)$/i.test(t.path)));
  if (runners?.linux && windowsGames && !runners.protons.length && !runners.wine) {
    const btn = el("button", { className: "btn", textContent: "Settings…" });
    btn.addEventListener("click", openSettings);
    $("installed").prepend(
      el("div", { className: "banner" }, el("span", { textContent: "No Proton or Wine is installed, so Windows games can't run. Download GE-Proton in Settings." }), btn)
    );
  }
  const importable = galaxyImports.filter((g) => !g.imported && g.available);
  if (importable.length) {
    const btn = el("button", { className: "btn", textContent: "Import…" });
    btn.addEventListener("click", importGalaxyGames);
    $("installed").prepend(
      el(
        "div",
        { className: "banner" },
        el("span", {
          textContent: `Found ${importable.length} game${importable.length === 1 ? "" : "s"} installed by GOG Galaxy for Windows (under Proton).`,
        }),
        btn
      )
    );
  }
  if (missing.length) {
    $("installed").append(
      el("h3", { className: "list-section", textContent: "Not connected (SD card or drive removed?)" }),
      ...missing.map((m) => {
        const thumb = el("div", { className: "thumb" });
        const img = coverFor(m.id);
        if (img) thumb.style.backgroundImage = `url("${img}")`;
        const forget = el("button", { className: "btn ghost", textContent: "Forget", title: "Stop listing it. Nothing is deleted." });
        forget.addEventListener("click", async () => {
          await invoke("forget_game", { path: m.path }).catch((e) => setStatus(String(e), true));
          loadInstalled();
        });
        return el(
          "div",
          { className: "row off" },
          thumb,
          el(
            "div",
            { className: "info" },
            el("div", { className: "name", textContent: m.name }),
            el("div", { className: "path", textContent: m.path }),
            el("div", { className: "sync", textContent: "Insert the SD card (or connect the drive) to play it." })
          ),
          el("div", { className: "actions" }, forget)
        );
      })
    );
  }
  if (!installed.length && !missing.length) setStatus("No installed games found. Use “Add game folder” to add one.");
  else if (!shown.length && q) setStatus("No games match your search.");
  else setStatus(userId ? "" : "Log in to sync saves and play.");
}

function setGameStatus(id, text, cls = "", extra = {}) {
  syncStatus.set(id, { ...(syncStatus.get(id) ?? {}), text, cls, ...extra });
  if (view === "installed") renderInstalled();
}

async function loadInstalled() {
  try {
    [installed, runners, missing, galaxyImports] = await Promise.all([
      invoke("installed_games"),
      invoke("runner_options"),
      invoke("missing_games").catch(() => []),
      invoke("galaxy_imports").catch(() => []),
    ]);
  } catch (e) {
    setStatus(`Couldn't list installed games: ${e}`, true);
    return;
  }
  render();
  refreshUpdates();
  if (!userId) return;
  // Look up cloud-save support one game at a time (cheap, and keeps the UI responsive).
  for (const g of installed) {
    if (syncStatus.has(g.id)) continue;
    try {
      const info = await invoke("save_info", { id: g.id });
      if (info.enabled) {
        const where = info.locations.map((l) => l.path).join(", ");
        setGameStatus(g.id, `Cloud saves on · ${where}`, "", { cloud: true });
      } else {
        setGameStatus(g.id, "This game doesn't support cloud saves", "", { cloud: false });
      }
    } catch (e) {
      setGameStatus(g.id, `Cloud saves unavailable: ${e}`, "warn", { cloud: false });
    }
  }
}

function describe(report) {
  if (report.status === "disabled") return ["No cloud saves for this game", ""];
  const n = report.changes.length;
  if (!n) return ["Saves are up to date", "ok"];
  const count = (a) => report.changes.filter((c) => c.action === a).length;
  const parts = [];
  if (count("upload")) parts.push(`${count("upload")} uploaded`);
  if (count("download")) parts.push(`${count("download")} downloaded`);
  const del = count("delete_cloud") + count("delete_local");
  if (del) parts.push(`${del} removed`);
  return [`Saves synced: ${parts.join(", ")}`, "ok"];
}

/** Sync with the conflict prompt. Returns true if saves are now in sync. */
async function syncWithPrompt(game) {
  setGameStatus(game.id, "Syncing saves…");
  let report = await invoke("sync_saves", { id: game.id, resolution: "ask" });
  if (report.status === "conflict") {
    setGameStatus(game.id, "Save conflict: waiting for your choice", "warn");
    const choice = await askConflict(game, report);
    if (!choice) {
      setGameStatus(game.id, "Save conflict not resolved", "warn");
      return false;
    }
    setGameStatus(game.id, "Syncing saves…");
    report = await invoke("sync_saves", { id: game.id, resolution: choice });
  }
  const [text, cls] = describe(report);
  setGameStatus(game.id, text, cls);
  return true;
}

async function syncGame(game) {
  busy.add(game.id);
  try {
    await syncWithPrompt(game);
  } catch (e) {
    setGameStatus(game.id, `Sync failed: ${e}`, "error");
  } finally {
    busy.delete(game.id);
    renderInstalled();
  }
}

/** Like Galaxy: sync, play, and sync again once the game has exited.
 *  Resolves to "ok", "cancelled", "start-failed" or "sync-after-failed". */
async function playGame(game) {
  busy.add(game.id);
  try {
    if (!(await ensureRunner(game))) return "cancelled";
    if (!(await updateBeforePlay(game))) {
      setGameStatus(game.id, "");
      return "cancelled";
    }
    const cloud = syncStatus.get(game.id)?.cloud !== false;
    if (cloud) {
      let ok;
      try {
        ok = await syncWithPrompt(game);
      } catch (e) {
        setGameStatus(game.id, `Sync failed: ${e}`, "error");
        ok = await showModal(
          "Couldn't sync saves",
          [el("p", { textContent: `${e}` }), el("p", { textContent: "Play anyway? Your saves will be synced after you quit." })],
          [
            { label: "Play anyway", value: true, primary: true },
            { label: "Cancel", value: false },
          ],
          // Offline on a handheld: don't wait for a tap.
          inPlayMode() ? { countdown: { seconds: 10, value: true } } : {}
        );
      }
      if (!ok) return "cancelled";
    }

    // First launch: install the redistributables the game needs (once per prefix).
    setGameStatus(game.id, "Getting ready…");
    const problem = await invoke("prepare_game", { id: game.id }).catch((e) => String(e));
    if (problem) setGameStatus(game.id, problem, "warn");

    setGameStatus(game.id, "Playing…", "ok");
    try {
      gameRunning += 1;
      try {
        await invoke("play_game", { id: game.id });
      } finally {
        gameRunning -= 1;
      }
    } catch (e) {
      setGameStatus(game.id, `Couldn't start the game: ${e}`, "error");
      return "start-failed";
    }

    if (cloud) {
      try {
        await syncWithPrompt(game);
      } catch (e) {
        setGameStatus(game.id, `Sync after playing failed: ${e}. Your saves will sync next time you play.`, "error");
        return "sync-after-failed";
      }
    } else {
      setGameStatus(game.id, "Game closed");
    }
    return "ok";
  } finally {
    busy.delete(game.id);
    renderInstalled();
  }
}

async function addInstall() {
  try {
    const game = await invoke("add_install");
    if (game) {
      syncStatus.delete(game.id);
      await loadInstalled();
    }
  } catch (e) {
    await showModal("Couldn't add game", [el("p", { textContent: `${e}` })], [{ label: "OK", value: null, primary: true }]);
  }
}

// ---------- Store ----------

const store = { sort: "trending", page: 0, pages: 0, total: 0, items: [], seq: 0, loading: false, loaded: false };
/** Every store tile seen so far, by id, so product pages can show its price. */
const storeItems = new Map();
let searchTimer = null;

function priceNodes(p) {
  if (p.coming_soon) return [el("span", { className: "price soon", textContent: "Coming soon" })];
  if (!p.price) return [];
  if (p.price.free) return [el("span", { className: "price", textContent: "Free" })];
  const out = [];
  if (p.price.discount) {
    out.push(
      el("span", { className: "discount", textContent: p.price.discount }),
      el("span", { className: "base", textContent: p.price.base_price })
    );
  }
  out.push(el("span", { className: "price", textContent: p.price.final_price }));
  return out;
}

function storeCard(p, owned) {
  const cover = el("div", { className: "cover" });
  if (p.cover) cover.style.backgroundImage = `url("${p.cover}")`;
  const price = owned ? [el("span", { className: "owned", textContent: "In library" })] : priceNodes(p);
  const card = el(
    "button",
    { className: "store-card", title: p.title },
    cover,
    el("div", { className: "title", textContent: p.title }),
    el("div", { className: "price-row" }, ...price)
  );
  card.addEventListener("click", () => openProduct(p.id));
  return card;
}

function renderStore() {
  const owned = new Set(games.map((g) => g.id));
  $("store-grid").replaceChildren(...store.items.map((p) => storeCard(p, owned.has(p.id))));
  $("more-btn").hidden = store.loading || store.page >= store.pages;
  $("count").textContent = store.total ? `(${store.total.toLocaleString()})` : "";
  document
    .querySelectorAll("#store-sorts button")
    .forEach((b) => b.classList.toggle("active", b.dataset.sort === store.sort && !query()));
}

/** Load the first page (reset) or the next one. Stale responses are dropped. */
async function loadStore(reset) {
  const seq = ++store.seq;
  if (reset) {
    Object.assign(store, { items: [], page: 0, pages: 0, total: 0 });
    $("store").scrollTop = 0;
  }
  store.loading = true;
  if (view === "store") {
    setStatus(reset ? "Loading store…" : "");
    renderStore();
  }
  try {
    const page = await invoke("store_catalog", {
      query: { search: $("search").value.trim() || null, sort: store.sort, page: store.page + 1 },
    });
    if (seq !== store.seq) return;
    page.products.forEach((p) => storeItems.set(p.id, p));
    store.items.push(...page.products);
    Object.assign(store, { page: store.page + 1, pages: page.pages, total: page.total, loaded: true });
    if (view === "store") setStatus(store.items.length ? "" : "Nothing in the store matches your search.");
  } catch (e) {
    if (seq === store.seq && view === "store") setStatus(`Couldn't load the store: ${e}`, true);
  } finally {
    if (seq === store.seq) {
      store.loading = false;
      if (view === "store") renderStore();
    }
  }
}

// ---------- Product page ----------

let prevView = "library";
let productSeq = 0;
/** The product shown on the product page, to redraw its buy box. */
let currentProduct = null;
const OS_NAMES = { windows: "Windows", osx: "macOS", linux: "Linux" };

function goBack() {
  view = prevView;
  render();
}

function backButton() {
  const btn = el("button", { className: "back-btn", textContent: "← Back" });
  btn.addEventListener("click", goBack);
  return btn;
}

async function openExternal(url) {
  try {
    await invoke("open_external", { url });
  } catch (e) {
    console.warn(e);
  }
}

function fmtDate(d) {
  return d ? new Date(`${d}T12:00:00`).toLocaleDateString(undefined, { year: "numeric", month: "long", day: "numeric" }) : "";
}

async function openProduct(id) {
  if (view !== "product") prevView = view;
  view = "product";
  const seq = ++productSeq;
  $("product").replaceChildren(backButton(), el("div", { className: "status", textContent: "Loading…" }));
  render();
  $("product").scrollTop = 0;
  if (!installed.length) {
    try {
      installed = await invoke("installed_games");
    } catch {
      // Only used for the Play button.
    }
  }
  try {
    const p = await invoke("store_product", { id });
    if (seq === productSeq) {
      currentProduct = p;
      $("product").replaceChildren(...productPage(p));
    }
  } catch (e) {
    if (seq === productSeq) {
      $("product").replaceChildren(backButton(), el("div", { className: "status error", textContent: `Couldn't load this game: ${e}` }));
    }
  }
}

function productPage(p) {
  const hero = el("div", { className: "hero" });
  if (p.background) hero.style.backgroundImage = `url("${p.background}")`;
  const year = p.release_date ? p.release_date.slice(0, 4) : "";
  hero.append(
    backButton(),
    el(
      "div",
      { className: "hero-inner" },
      el("h1", { textContent: p.title }),
      el("div", { className: "hero-meta", textContent: [p.developers.join(", "), year].filter(Boolean).join(" · ") })
    )
  );

  const desc = el("div", { className: "description" });
  // Sanitized by gog-core before it gets here.
  desc.innerHTML = p.description;

  const main = el(
    "div",
    { className: "product-main" },
    ...mediaViewer(p),
    el("h2", { textContent: "About this game" }),
    desc,
    ...requirements(p),
    p.copyrights ? el("p", { className: "copyright", textContent: p.copyrights }) : ""
  );
  const side = el("aside", { className: "product-side" }, buyBox(p), ...details(p));
  return [hero, el("div", { className: "product-body" }, main, side)];
}

function mediaViewer(p) {
  if (!p.screenshots.length && !p.videos.length) return [];
  const big = el("img", { className: "media-big", alt: "" });
  const strip = el("div", { className: "media-strip" });
  const select = (thumb, shot) => {
    big.src = shot.full;
    strip.querySelectorAll(".active").forEach((n) => n.classList.remove("active"));
    thumb.classList.add("active");
  };
  for (const v of p.videos) {
    const t = el(
      "button",
      { className: "thumb video", title: "Watch on YouTube" },
      el("img", { src: v.thumbnail, alt: "" }),
      el("span", { className: "play-icon", textContent: "▶" })
    );
    t.addEventListener("click", () => openExternal(`https://www.youtube.com/watch?v=${v.youtube_id}`));
    strip.append(t);
  }
  let first = null;
  for (const s of p.screenshots) {
    const t = el("button", { className: "thumb" }, el("img", { src: s.thumb, alt: "", loading: "lazy" }));
    t.addEventListener("click", () => select(t, s));
    strip.append(t);
    if (!first) first = () => select(t, s);
  }
  first?.();
  return [el("div", { className: "media" }, p.screenshots.length ? big : "", strip)];
}

function requirements(p) {
  const systems = p.systems.filter((s) => s.minimum.length || s.recommended.length);
  if (!systems.length) return [];
  const tabs = el("div", { className: "tabs" });
  const body = el("div");
  const show = (s, btn) => {
    tabs.querySelectorAll("button").forEach((b) => b.classList.toggle("active", b === btn));
    const rec = s.recommended.length > 0;
    const names = [...new Set([...s.minimum, ...s.recommended].map((r) => r.name))];
    const value = (list, name) => list.find((r) => r.name === name)?.value ?? "";
    body.replaceChildren(
      el(
        "table",
        { className: "reqs" },
        el("thead", {}, el("tr", {}, el("th"), el("th", { textContent: "Minimum" }), rec ? el("th", { textContent: "Recommended" }) : "")),
        el(
          "tbody",
          {},
          ...names.map((n) =>
            el(
              "tr",
              {},
              el("th", { textContent: n }),
              el("td", { textContent: value(s.minimum, n) }),
              rec ? el("td", { textContent: value(s.recommended, n) }) : ""
            )
          )
        )
      )
    );
  };
  let first = null;
  for (const s of systems) {
    const b = el("button", { textContent: OS_NAMES[s.os] ?? s.os });
    b.addEventListener("click", () => show(s, b));
    tabs.append(b);
    first ??= () => show(s, b);
  }
  first();
  return [el("h2", { textContent: "System requirements" }), systems.length > 1 ? tabs : "", body];
}

function buyBox(p) {
  const box = el("div", { className: "buybox" });
  const inst = installed.find((g) => g.id === p.id);
  const owned = inst || games.some((g) => g.id === p.id);
  const item = storeItems.get(p.id);
  const gogLink = (label, primary) => {
    const b = el("button", { className: `btn big ${primary ? "" : "ghost"}`, textContent: label });
    b.addEventListener("click", () => openExternal(p.store_link));
    return b;
  };

  if (inst) {
    const play = el("button", { className: "btn big", textContent: "Play", disabled: !userId || busy.has(inst.id) });
    play.addEventListener("click", () => {
      switchView("installed");
      playGame(inst);
    });
    box.append(el("div", { className: "owned", textContent: "Installed" }), play);
  } else if (owned) {
    box.append(el("div", { className: "owned", textContent: "In your library" }));
    const job = installs.get(p.id);
    if (job?.state === "running") {
      const cancel = el("button", { className: "btn big ghost", textContent: "Cancel install" });
      cancel.addEventListener("click", () => invoke("cancel_install", { id: p.id }));
      box.append(progressBar(job.progress), el("p", { className: "muted", textContent: progressText(job.progress) }), cancel);
    } else {
      const lib = games.find((g) => g.id === p.id);
      const label = job && job.state !== "done" ? "Resume install" : "Install";
      const install = el("button", { className: "btn big", textContent: label, disabled: !userId });
      install.addEventListener("click", () => startInstall(p.id, p.title, lib?.image ?? ""));
      box.append(install);
      if (job?.state === "failed") box.append(el("p", { className: "error-text", textContent: job.error }));
    }
  } else {
    if (item) box.append(el("div", { className: "price-row big" }, ...priceNodes(item)));
    if (p.store_link && (p.available_for_sale || item?.coming_soon)) {
      box.append(gogLink(item?.coming_soon ? "Pre-order on GOG.com" : "Buy on GOG.com", true));
    } else {
      box.append(el("p", { className: "muted", textContent: "Not sold separately." }));
    }
  }
  if (p.store_link && (owned || !(p.available_for_sale || item?.coming_soon))) box.append(gogLink("View on GOG.com", false));
  return box;
}

function details(p) {
  const rows = [
    ["Genre", p.tags.slice(0, 4).join(", ")],
    ["Works on", p.systems.map((s) => OS_NAMES[s.os] ?? s.os).join(", ")],
    ["Release date", fmtDate(p.release_date)],
    ["Developer", p.developers.join(", ")],
    ["Publisher", p.publisher],
    ["Series", p.series],
    ["Age rating", p.age_rating],
    ["Features", p.features.join(", ")],
  ].filter(([, v]) => v);
  const out = [el("dl", { className: "details" }, ...rows.flatMap(([k, v]) => [el("dt", { textContent: k }), el("dd", { textContent: v })]))];
  if (p.languages.length) {
    const mark = (on) => el("td", { className: "mark", textContent: on ? "✓" : "" });
    out.push(
      el("h3", { textContent: `Languages (${p.languages.length})` }),
      el(
        "table",
        { className: "langs" },
        el("thead", {}, el("tr", {}, el("th"), el("th", { textContent: "Audio" }), el("th", { textContent: "Text" }))),
        el("tbody", {}, ...p.languages.map((l) => el("tr", {}, el("td", { textContent: l.name }), mark(l.audio), mark(l.text))))
      )
    );
  }
  return out;
}

// ---------- Views ----------

const TITLES = { store: "Store", library: "Owned games", installed: "Installed", downloads: "Downloads" };

function render() {
  $("store").hidden = view !== "store";
  $("grid").hidden = view !== "library";
  $("installed").hidden = view !== "installed";
  $("downloads").hidden = view !== "downloads";
  $("play").hidden = view !== "play";
  $("product").hidden = view !== "product";
  $("lib-sort").hidden = view !== "library";
  $("search").hidden = view === "downloads";
  $("toolbar").hidden = view === "product" || view === "play";
  $("store-sorts").hidden = view !== "store";
  $("add-btn").hidden = view !== "installed";
  $("view-title").textContent = TITLES[view] ?? "";
  if (view === "store") renderStore();
  else if (view === "library") renderLibrary();
  else if (view === "installed") renderInstalled();
  else if (view === "downloads") renderDownloads();
  else setStatus("");
}

function switchView(next) {
  view = next;
  $("search").value = "";
  document.querySelectorAll(".nav-item[data-view]").forEach((b) => b.classList.toggle("active", b.dataset.view === next));
  render();
  if (next === "installed") loadInstalled();
  if (next === "store" && !store.loaded) loadStore(true);
}

function onSearch() {
  if (view !== "store") return render();
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => loadStore(true), 350);
}

function refresh() {
  if (view === "store") loadStore(true);
  else if (view === "library") loadLibrary();
  else {
    syncStatus.clear();
    loadInstalled();
  }
}

async function onAuthClick() {
  const btn = $("auth-btn");
  btn.disabled = true;
  try {
    if (userId) {
      await invoke("logout");
      setUser(null);
      games = [];
      syncStatus.clear();
      render();
    } else {
      setStatus("Waiting for login…");
      setUser(await invoke("login"));
      await loadLibrary();
      if (view === "installed") loadInstalled();
    }
    // Store prices follow the account's country.
    store.loaded = false;
    if (view === "store") loadStore(true);
  } catch (e) {
    setStatus(String(e), true);
  } finally {
    btn.disabled = false;
  }
}

$("auth-btn").addEventListener("click", onAuthClick);
$("settings-btn").addEventListener("click", openSettings);
$("refresh-btn").addEventListener("click", refresh);
$("add-btn").addEventListener("click", addInstall);
$("search").addEventListener("input", onSearch);
$("lib-sort").value = LIBRARY_SORTS[librarySort] ? librarySort : "title";
$("lib-sort").addEventListener("change", () => {
  librarySort = $("lib-sort").value;
  try {
    localStorage.setItem("librarySort", librarySort);
  } catch {
    // Not remembered; still applied.
  }
  renderLibrary();
});
$("more-btn").addEventListener("click", () => loadStore(false));
document.querySelectorAll("#store-sorts button").forEach((b) =>
  b.addEventListener("click", () => {
    store.sort = b.dataset.sort;
    $("search").value = "";
    loadStore(true);
  })
);
// Links (e.g. in store descriptions) open in the browser, never inside the app.
document.addEventListener("click", (e) => {
  const a = e.target.closest("a[href]");
  if (!a) return;
  e.preventDefault();
  if (/^https?:/i.test(a.href)) openExternal(a.href);
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && view === "product" && $("modal").hidden) goBack();
});
document.querySelectorAll(".nav-item[data-view]").forEach((b) => b.addEventListener("click", () => switchView(b.dataset.view)));

// ---------- Play mode (started by a Steam shortcut: galaxy-app --play <id>) ----------

/** Sync, play, sync one game, then quit, so Steam sees the game end. */
async function playMode(id) {
  document.body.classList.add("play-mode");
  view = "play";
  render();
  const screen = $("play");
  const status = el("div", { className: "play-status", textContent: "Starting…" });
  const buttons = el("div", { className: "play-buttons" });
  const show = (game) => {
    const cover = el("div", { className: "play-cover" });
    const img = game && coverFor(game.id);
    if (img) cover.style.backgroundImage = `url("${img}")`;
    screen.replaceChildren(cover, el("div", { className: "play-info" }, el("h1", { textContent: game?.name ?? "galaxy-rs" }), status, buttons));
  };
  const quitButton = (label = "Quit") => {
    const b = el("button", { className: "btn big", textContent: label });
    b.addEventListener("click", () => invoke("quit"));
    return b;
  };

  try {
    installed = await invoke("installed_games");
  } catch (e) {
    installed = [];
  }
  const game = installed.find((g) => g.id === id);
  show(game);
  if (!game) {
    const gone = await invoke("missing_games").then((l) => l.find((m) => m.id === id)).catch(() => null);
    status.textContent = gone
      ? `${gone.name} is on an SD card or drive that isn't connected. Insert it, then start the game again.`
      : `Game ${id} isn't installed any more. Add it to Steam again from galaxy-rs.`;
    buttons.replaceChildren(quitButton());
    return;
  }
  try {
    games = userId ? await invoke("library") : [];
    show(game);
  } catch {
    // Only for the cover; offline is fine.
  }

  if (!userId) {
    // Saves can't sync without a login; offer to log in once.
    status.textContent = "Log in to GOG to sync your cloud saves.";
    const login = el("button", { className: "btn big", textContent: "Log in" });
    const skip = el("button", { className: "btn big ghost", textContent: "Play without syncing" });
    const choice = await new Promise((resolve) => {
      login.addEventListener("click", () => resolve("login"));
      skip.addEventListener("click", () => resolve("skip"));
      buttons.replaceChildren(login, skip, quitButton("Cancel"));
    });
    buttons.replaceChildren();
    if (choice === "login") {
      try {
        setUser(await invoke("login"));
      } catch (e) {
        status.textContent = `Login failed: ${e}`;
      }
    }
  }

  // playGame reports progress through setGameStatus; mirror it here.
  const mirror = setInterval(() => {
    const st = syncStatus.get(id);
    if (st?.text) {
      status.textContent = st.text;
      status.className = `play-status ${st.cls}`;
    }
  }, 200);
  let result = "ok";
  if (userId) {
    result = await playGame(game);
  } else {
    setGameStatus(id, "Getting ready…");
    await invoke("prepare_game", { id }).catch(() => null);
    setGameStatus(id, "Playing…", "ok");
    try {
      gameRunning += 1;
      try {
        await invoke("play_game", { id });
      } finally {
        gameRunning -= 1;
      }
    } catch (e) {
      setGameStatus(id, `Couldn't start the game: ${e}`, "error");
    }
  }
  clearInterval(mirror);
  const st = syncStatus.get(id);
  if (result === "start-failed") {
    // Worth reading: stay open until the player closes it.
    status.textContent = st?.text ?? "The game didn't start.";
    status.className = "play-status error";
    buttons.replaceChildren(quitButton());
    return;
  }
  if (result === "sync-after-failed" || result === "cancelled") {
    // Probably offline. Saves sync on the next launch, so don't hold Steam up.
    status.textContent = st?.text ?? "";
    status.className = "play-status warn";
    let left = 8;
    const quit = quitButton(`Close (${left})`);
    buttons.replaceChildren(quit);
    const t = setInterval(() => {
      left -= 1;
      quit.textContent = `Close (${left})`;
      if (left <= 0) {
        clearInterval(t);
        invoke("quit");
      }
    }, 1000);
    return;
  }
  status.textContent = "Done. Closing…";
  setTimeout(() => invoke("quit"), 1200);
}

(async () => {
  try {
    setUser(await invoke("session_status"));
  } catch (e) {
    setUser(null);
    setStatus(String(e), true);
    return;
  }
  settings = await invoke("app_settings").catch(() => settings);
  const playId = await invoke("launch_request").catch(() => null);
  if (playId) return playMode(playId);
  if (userId) {
    // Library first: update checks need to know which DLC you own.
    await loadLibrary();
    refreshUpdates();
  } else render();
  setInterval(refreshUpdates, UPDATE_CHECK_EVERY);
})();
