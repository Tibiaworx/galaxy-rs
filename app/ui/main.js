const { invoke } = window.__TAURI__.core;

const $ = (id) => document.getElementById(id);
let games = [];
let userId = null;

function setStatus(text, isError = false) {
  $("status").textContent = text;
  $("status").classList.toggle("error", isError);
}

function setUser(id) {
  userId = id;
  $("user-label").textContent = id ? `User ${id}` : "Not logged in";
  $("auth-btn").textContent = id ? "Log out" : "Log in";
  $("refresh-btn").disabled = !id;
}

function platformText(p) {
  return [p.windows && "Windows", p.mac && "macOS", p.linux && "Linux"].filter(Boolean).join(" · ");
}

function render() {
  const q = $("search").value.trim().toLowerCase();
  const shown = q ? games.filter((g) => g.title.toLowerCase().includes(q)) : games;
  $("count").textContent = games.length ? `(${games.length})` : "";

  const grid = $("grid");
  grid.replaceChildren(
    ...shown.map((g) => {
      const card = document.createElement("div");
      card.className = "card";
      card.title = g.title;

      const cover = document.createElement("div");
      cover.className = "cover";
      if (g.image) cover.style.backgroundImage = `url("${g.image}")`;

      const title = document.createElement("div");
      title.className = "title";
      title.textContent = g.title;

      const plat = document.createElement("div");
      plat.className = "platforms";
      plat.textContent = platformText(g.platforms);

      card.append(cover, title, plat);
      return card;
    })
  );

  if (userId && games.length && !shown.length) setStatus("No games match your search.");
  else if (userId && games.length) setStatus("");
}

async function loadLibrary() {
  games = [];
  render();
  setStatus("Loading library…");
  try {
    games = await invoke("library");
    setStatus(games.length ? "" : "Your library is empty.");
  } catch (e) {
    setStatus(`Couldn't load library: ${e}`, true);
  }
  render();
}

async function onAuthClick() {
  const btn = $("auth-btn");
  btn.disabled = true;
  try {
    if (userId) {
      await invoke("logout");
      setUser(null);
      games = [];
      render();
      setStatus("Log in to see your GOG library.");
    } else {
      setStatus("Waiting for login…");
      setUser(await invoke("login"));
      await loadLibrary();
    }
  } catch (e) {
    setStatus(String(e), true);
  } finally {
    btn.disabled = false;
  }
}

$("auth-btn").addEventListener("click", onAuthClick);
$("refresh-btn").addEventListener("click", loadLibrary);
$("search").addEventListener("input", render);

(async () => {
  try {
    setUser(await invoke("session_status"));
  } catch (e) {
    setUser(null);
    setStatus(String(e), true);
    return;
  }
  if (userId) loadLibrary();
  else setStatus("Log in to see your GOG library.");
})();
