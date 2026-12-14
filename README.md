# KAAST

App open source per guardare video insieme a distanza (watch party). Chi ospita condivide un file video locale, inviato così com'è alla qualità originale, oppure schermo e audio del sistema; fino a 5 amici li vedono e sente in sincrono, fluidi e alla qualità originale, fino a 4K nell'MVP e 8K in seguito.

> Stato: scheletro del progetto. La cattura e la codifica reali arrivano con il prototipo della Fase 0.

## Struttura

| Percorso | Contenuto |
| --- | --- |
| `crates/kaast-core` | tipi condivisi: modalità *Fluida* e *Fedele*, codec, configurazione dello stream, codici di sessione |
| `crates/kaast-capture` | interfacce di cattura video e audio, sorgente di prova, segnaposto per Windows (WGC, WASAPI) e Linux (portale, PipeWire) |
| `crates/kaast-codec` | scelta del codec in base alla GPU (AV1 o HEVC 4:2:0 per i video, HEVC 4:4:4 per il desktop), interfaccia degli encoder e piano della modalità file (invio diretto o ricodifica) |
| `crates/kaast-signal` | server di segnalazione WebSocket: stanze con codice, inoltro di offerte e candidati WebRTC |
| `apps/kaast-desktop` | app desktop Tauri 2 (UI in `ui/`, core Rust in `src-tauri/`) |

## Requisiti

- Rust stabile (1.80 o successivo).
- Per l'app desktop su Linux: `webkit2gtk-4.1` e le altre [dipendenze di Tauri](https://v2.tauri.app/start/prerequisites/). Su Fedora:
  `sudo dnf install webkit2gtk4.1-devel openssl-devel libappindicator-gtk3-devel librsvg2-devel libxdo-devel`.
  Su Bazzite conviene lavorare in un container Distrobox Fedora.
- Per l'app desktop su Windows: WebView2 (già presente in Windows 10/11) e gli strumenti di build di Visual Studio.

## Comandi

```sh
cargo test                       # core, cattura, codec, segnalazione
cargo run -p kaast-signal        # server di segnalazione su 0.0.0.0:8787
cargo run -p kaast-desktop       # app desktop
```

Il server di segnalazione legge `KAAST_SIGNAL_ADDR` (indirizzo di ascolto) e `KAAST_MAX_VIEWERS` (spettatori per stanza, predefinito 5).

### Protocollo di segnalazione

Messaggi JSON su `ws://<host>:8787/ws`:

- dall'app: `{"type":"host"}`, `{"type":"join","code":"ABCD-EFGH"}`, `{"type":"signal","to":2,"payload":{...}}`;
- dal server: `hosted`, `joined`, `peer-joined`, `peer-left`, `signal`, `room-closed`, `error`.

Il server non vede mai audio o video: inoltra solo i messaggi che servono ad aprire la connessione WebRTC diretta.

## Roadmap

1. **Fase 0, prototipo (Windows):** cattura WGC e WASAPI, codifica AV1 o HEVC in GPU, riproduzione locale con audio sincronizzato.
2. **Fase 1, MVP:** modalità file (video locale senza ricodifica, audio in Opus, play/pausa/salto sincronizzati), Windows e Linux Fedora/Bazzite, un host e più spettatori, TURN e segnalazione, Flatpak e installer.
3. **Fase 2, qualità:** SFU self-hostable, 4K HDR e 8K, modalità *Fedele* 4:4:4, bitrate adattivo.
4. **Fase 3, prodotto:** macOS, audio 5.1, chat e reazioni, aggiornamenti automatici.

Il piano completo è in [docs/piano.md](docs/piano.md).

## Licenza

KAAST è distribuito con licenza [GPL-3.0-or-later](LICENSE): chiunque può usarlo, studiarlo e modificarlo, e le versioni modificate distribuite devono restare open source.
