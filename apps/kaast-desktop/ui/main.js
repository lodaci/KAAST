const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const $ = (id) => document.getElementById(id);

let file = "";
let mode = null; // "host" o "viewer"
let viewers = new Map();
let lastState = null;

function formatTime(us) {
  const s = Math.max(0, Math.floor(us / 1e6));
  const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60, sec = s % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return (h > 0 ? `${h}:` : "") + `${mm}:${String(sec).padStart(2, "0")}`;
}

function log(line) {
  const el = $("log");
  el.textContent += line + "\n";
  if (el.textContent.length > 20000) el.textContent = el.textContent.slice(-15000);
  el.scrollTop = el.scrollHeight;
}

function showError(msg) {
  $("error").textContent = msg || "";
}

function settings() {
  return { server: $("server").value.trim(), lan: $("lan").checked };
}

function updateButtons() {
  $("host").disabled = !file || mode !== null;
  $("join").disabled = $("code").value.trim().length < 9 || mode !== null;
}

function showSession(role, title) {
  $("start").hidden = true;
  $("session").hidden = false;
  $("role").textContent = role;
  $("title").textContent = title;
  $("status").textContent = "Collegamento al server…";
  $("viewers").textContent = "";
  $("code-box").hidden = true;
  $("controls").hidden = mode !== "host";
}

function endSession(message) {
  mode = null;
  viewers = new Map();
  lastState = null;
  $("session").hidden = true;
  $("start").hidden = false;
  if (message) showError(message);
  updateButtons();
}

function renderViewers() {
  const connected = [...viewers.values()].filter((v) => v !== "left").length;
  $("viewers").textContent = connected === 0
    ? "Nessuno spettatore collegato."
    : `Spettatori collegati: ${connected}`;
}

function renderState(s) {
  lastState = s;
  const total = s.duration_us > 0 ? ` / ${formatTime(s.duration_us)}` : "";
  const what = s.paused ? (s.position_us === 0 && s.epoch === 0 ? "Pronto, in pausa" : "In pausa") : "In riproduzione";
  $("status").textContent = `${what} · ${formatTime(s.position_us)}${total}`;
  $("play").textContent = s.paused ? "Avvia" : "Pausa";
}

function onEvent(e) {
  switch (e.event) {
    case "room":
      $("title").textContent = e.title;
      $("room-code").textContent = e.code;
      $("code-box").hidden = false;
      $("status").textContent = "Stanza aperta: dai il codice agli amici, poi premi Avvia.";
      renderViewers();
      break;
    case "viewer":
      viewers.set(e.id, e.what);
      renderViewers();
      break;
    case "state":
      renderState(e.state);
      break;
    case "joined":
      $("title").textContent = e.title;
      $("status").textContent = `Entrato nella stanza ${e.code}: il film si apre in un'altra finestra.`;
      break;
    case "error":
      showError(e.message);
      break;
  }
}

async function init() {
  if (!invoke) {
    $("info").textContent = "Apri questa pagina dall'app ICARO.";
    return;
  }
  const info = await invoke("system_info");
  $("info").textContent = `ICARO ${info.version} · ${info.os} ${info.arch}`;

  $("server").value = localStorage.getItem("kaast-server") || "";
  $("lan").checked = localStorage.getItem("kaast-lan") === "1";
  $("server").addEventListener("change", () => localStorage.setItem("kaast-server", $("server").value.trim()));
  $("lan").addEventListener("change", () => localStorage.setItem("kaast-lan", $("lan").checked ? "1" : "0"));

  await tauri.event.listen("kaast-event", (ev) => onEvent(ev.payload));
  await tauri.event.listen("kaast-log", (ev) => log(ev.payload));
  await tauri.event.listen("kaast-exit", (ev) => {
    const code = ev.payload?.code;
    endSession(code && code !== 0 ? $("error").textContent || "La sessione si è chiusa con un errore: guarda il registro." : "");
  });

  $("pick").addEventListener("click", async () => {
    const chosen = await invoke("plugin:dialog|open", {
      options: {
        title: "Scegli il video da guardare insieme",
        multiple: false,
        directory: false,
        filters: [{ name: "Video", extensions: ["mkv", "mp4", "m4v", "mov", "webm", "ts", "m2ts", "avi"] }],
      },
    });
    if (typeof chosen === "string" && chosen) {
      file = chosen;
      $("file").textContent = file.split(/[\\/]/).pop();
      $("file").title = file;
    }
    updateButtons();
  });

  $("code").addEventListener("input", () => {
    let v = $("code").value.toUpperCase().replace(/[^A-Z0-9]/g, "");
    if (v.length > 4) v = v.slice(0, 4) + "-" + v.slice(4, 8);
    $("code").value = v;
    updateButtons();
  });

  $("host").addEventListener("click", async () => {
    showError("");
    mode = "host";
    showSession("Ospiti", file.split(/[\\/]/).pop());
    try {
      await invoke("start_host", { file, ...settings() });
    } catch (e) {
      endSession(String(e));
    }
  });

  $("join").addEventListener("click", async () => {
    showError("");
    mode = "viewer";
    showSession("Guardi", "");
    try {
      await invoke("join_room", { code: $("code").value, ...settings() });
    } catch (e) {
      endSession(String(e));
    }
  });

  $("stop").addEventListener("click", () => invoke("stop"));
  $("copy").addEventListener("click", () => navigator.clipboard?.writeText($("room-code").textContent));
  document.querySelectorAll("#controls button").forEach((b) =>
    b.addEventListener("click", () => invoke("host_command", { command: b.dataset.cmd }).catch((e) => showError(String(e)))),
  );
  updateButtons();
}

init();
