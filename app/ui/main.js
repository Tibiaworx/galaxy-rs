const { invoke } = window.__TAURI__.core;

const $ = (id) => document.getElementById(id);
let games = [];
let installed = [];
let userId = null;
let view = "library";
/** Per installed game: { text, cls } shown under its name. */
const syncStatus = new Map();
/** Installed game ids with an operation in progress (sync / playing). */
const busy = new Set();

function el(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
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

/** Show a dialog; resolves with the clicked button's value (null on Escape). */
function showModal(title, body, buttons) {
  $("modal-title").textContent = title;
  $("modal-body").replaceChildren(...body);
  return new Promise((resolve) => {
    const close = (value) => {
      $("modal").hidden = true;
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const onKey = (e) => e.key === "Escape" && close(null);
    document.addEventListener("keydown", onKey);
    $("modal-buttons").replaceChildren(
      ...buttons.map((b) => {
        const btn = el("button", { className: `btn ${b.primary ? "" : "ghost"}`, textContent: b.label });
        btn.addEventListener("click", () => close(b.value));
        return btn;
      })
    );
    $("modal").hidden = false;
    $("modal-buttons").querySelector("button")?.focus();
  });
}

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

// ---------- Owned games ----------

function renderLibrary() {
  const q = query();
  const shown = q ? games.filter((g) => g.title.toLowerCase().includes(q)) : games;
  $("count").textContent = games.length ? `(${games.length})` : "";

  $("grid").replaceChildren(
    ...shown.map((g) => {
      const cover = el("div", { className: "cover" });
      if (g.image) cover.style.backgroundImage = `url("${g.image}")`;
      return el(
        "div",
        { className: "card", title: g.title },
        cover,
        el("div", { className: "title", textContent: g.title }),
        el("div", { className: "platforms", textContent: platformText(g.platforms) })
      );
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
    games = await invoke("library");
    setStatus(games.length ? "" : "Your library is empty.");
  } catch (e) {
    setStatus(`Couldn't load library: ${e}`, true);
  }
  render();
}

// ---------- Installed games ----------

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

      return el(
        "div",
        { className: "row" },
        thumb,
        el(
          "div",
          { className: "info" },
          el("div", { className: "name", textContent: g.name }),
          el("div", { className: "path", textContent: g.path }),
          el("div", { className: `sync ${st.cls}`, textContent: st.text })
        ),
        el("div", { className: "actions" }, play, sync)
      );
    })
  );

  if (!installed.length) setStatus("No installed games found. Use “Add game folder” to add one.");
  else if (!shown.length) setStatus("No games match your search.");
  else setStatus(userId ? "" : "Log in to sync saves and play.");
}

function setGameStatus(id, text, cls = "", extra = {}) {
  syncStatus.set(id, { ...(syncStatus.get(id) ?? {}), text, cls, ...extra });
  if (view === "installed") renderInstalled();
}

async function loadInstalled() {
  try {
    installed = await invoke("installed_games");
  } catch (e) {
    setStatus(`Couldn't list installed games: ${e}`, true);
    return;
  }
  render();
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

/** Like Galaxy: sync, play, and sync again once the game has exited. */
async function playGame(game) {
  busy.add(game.id);
  try {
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
          ]
        );
      }
      if (!ok) return;
    }

    setGameStatus(game.id, "Playing…", "ok");
    try {
      await invoke("play_game", { id: game.id });
    } catch (e) {
      setGameStatus(game.id, `Couldn't start the game: ${e}`, "error");
      return;
    }

    if (cloud) {
      try {
        await syncWithPrompt(game);
      } catch (e) {
        setGameStatus(game.id, `Sync after playing failed: ${e}`, "error");
      }
    } else {
      setGameStatus(game.id, "Game closed");
    }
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

// ---------- Views ----------

function render() {
  $("grid").hidden = view !== "library";
  $("installed").hidden = view !== "installed";
  $("add-btn").hidden = view !== "installed";
  $("view-title").textContent = view === "library" ? "Owned games" : "Installed";
  if (view === "library") renderLibrary();
  else renderInstalled();
}

function switchView(next) {
  view = next;
  document.querySelectorAll(".nav-item[data-view]").forEach((b) => b.classList.toggle("active", b.dataset.view === next));
  render();
  if (next === "installed") loadInstalled();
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
  } catch (e) {
    setStatus(String(e), true);
  } finally {
    btn.disabled = false;
  }
}

$("auth-btn").addEventListener("click", onAuthClick);
$("refresh-btn").addEventListener("click", () => (view === "library" ? loadLibrary() : (syncStatus.clear(), loadInstalled())));
$("add-btn").addEventListener("click", addInstall);
$("search").addEventListener("input", render);
document.querySelectorAll(".nav-item[data-view]").forEach((b) => b.addEventListener("click", () => switchView(b.dataset.view)));

(async () => {
  try {
    setUser(await invoke("session_status"));
  } catch (e) {
    setUser(null);
    setStatus(String(e), true);
    return;
  }
  if (userId) loadLibrary();
  else render();
})();
