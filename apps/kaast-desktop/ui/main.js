const invoke = window.__TAURI__?.core?.invoke;

async function init() {
  if (!invoke) {
    document.getElementById("info").textContent = "Apri questa pagina dall'app KAAST.";
    return;
  }
  const info = await invoke("system_info");
  document.getElementById("info").textContent = `KAAST ${info.version} · ${info.os} ${info.arch}`;

  document.getElementById("host").addEventListener("click", async () => {
    const fedele = document.getElementById("fedele").checked;
    const code = await invoke("preview_session_code");
    const cfg = await invoke("recommended_config", { width: 3840, height: 2160, fps: 60, fedele });
    const mbit = (cfg.bitrate_kbps / 1000).toFixed(0);
    document.getElementById("host-result").textContent =
      `Codice di prova ${code} · ${cfg.codec.toUpperCase()} ${cfg.bit_depth} bit, circa ${mbit} Mbit/s a 4K60`;
  });
}

init();
