# ICARO

**ICARO** sta per *Io CAsto ROba*. Il progetto si chiamava KAAST: la repo, i comandi (`kaast-host`, `kaast-viewer`, `kaast-signal`, `kaast-file`), i crate e le variabili `KAAST_*` mantengono per ora il vecchio nome.

App open source per guardare video insieme a distanza (watch party). Chi ospita condivide un file video locale, inviato così com'è alla qualità originale, oppure schermo e audio del sistema; fino a 5 amici guardano e ascoltano in sincrono, fino a 4K nell'MVP e 8K in seguito.

> Stato: scheletro del progetto. La cattura e la codifica reali arrivano con il prototipo della Fase 0.

## Struttura

| Percorso | Contenuto |
| --- | --- |
| `crates/kaast-core` | tipi condivisi: modalità *Fluida* e *Fedele*, codec, configurazione dello stream, codici di sessione |
| `crates/kaast-capture` | interfacce di cattura video e audio, sorgente di prova, segnaposto per Windows (WGC, WASAPI) e Linux (portale, PipeWire) |
| `crates/kaast-codec` | scelta del codec in base alla GPU (AV1 o HEVC 4:2:0 per i video, HEVC 4:4:4 per il desktop), interfaccia degli encoder e piano della modalità file (invio diretto o ricodifica) |
| `crates/kaast-media` | modalità file: legge un video locale con FFmpeg, passa il video senza ricodifica, converte l'audio in Opus mantenendo la sincronia, invia il film con pausa e salti comuni; strumento `kaast-file` |
| `crates/kaast-player` | player dello spettatore: decodifica video in GPU (D3D11VA, VAAPI, CUDA, con ripiego software), audio Opus come orologio, finestra wgpu; strumenti `kaast-host` (chi ospita, che guarda insieme agli altri) e `kaast-viewer` |
| `crates/kaast-net` | trasporto WebRTC (str0m): una connessione diretta dall'host a ogni spettatore, video senza ricodifica e audio Opus; client del server di segnalazione |
| `crates/kaast-signal` | server di segnalazione WebSocket: stanze con codice, inoltro di offerte e candidati WebRTC |
| `apps/kaast-desktop` | app desktop Tauri 2 (UI in `ui/`, core Rust in `src-tauri/`) |

## Requisiti

- Rust stabile (1.89 o successivo).
- Per l'app desktop su Linux: `webkit2gtk-4.1` e le altre [dipendenze di Tauri](https://v2.tauri.app/start/prerequisites/). Su Fedora:
  `sudo dnf install webkit2gtk4.1-devel openssl-devel libappindicator-gtk3-devel librsvg2-devel libxdo-devel`.
  Su Bazzite conviene lavorare in un container Distrobox Fedora (vedi [Compilare su Bazzite](#compilare-su-bazzite)).
- Per `kaast-player` su Linux servono anche gli header di ALSA (`alsa-lib-devel` su Fedora, `libasound2-dev` su Ubuntu); l'audio passa comunque da PipeWire. Per la decodifica in GPU su Linux serve il driver VAAPI (su Fedora per AMD `mesa-va-drivers-freeworld` di RPM Fusion, perché quello di Fedora non decodifica H.264 e HEVC; per Intel `intel-media-driver`; Bazzite li ha già, ma un container Distrobox no). Con `vainfo` (pacchetto `libva-utils`) si controlla che compaia `VAProfileH264High`.
- Per `kaast-media`: le librerie di sviluppo di FFmpeg (6 o successivo) e clang. Su Fedora serve FFmpeg di [RPM Fusion](https://rpmfusion.org) (quello di Fedora, `ffmpeg-free`, non decodifica H.264 e HEVC): `sudo dnf install --allowerasing ffmpeg ffmpeg-devel clang`; su Ubuntu: `sudo apt install libavformat-dev libavcodec-dev libavutil-dev libswresample-dev libswscale-dev libavfilter-dev libavdevice-dev clang`. Per i test serve anche la CLI `ffmpeg` con libx264 e libx265. Su Windows il supporto arriverà con FFmpeg tramite vcpkg.
- Per l'app desktop su Windows: WebView2 (già presente in Windows 10/11) e gli strumenti di build di Visual Studio.

### Compilare su Bazzite

Bazzite è un sistema immutabile: ICARO si compila in un container [Distrobox](https://distrobox.it) Fedora, che condivide con il sistema la cartella home, la finestra, l'audio e la GPU.

```sh
distrobox create --name kaast --image quay.io/fedora/fedora:latest   # con NVIDIA aggiungi --nvidia
distrobox enter kaast
sudo dnf install -y https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm
sudo dnf install -y --allowerasing ffmpeg ffmpeg-devel clang gcc git gh pkgconf-pkg-config alsa-lib-devel pipewire-alsa
sudo dnf install -y webkit2gtk4.1-devel openssl-devel libappindicator-gtk3-devel librsvg2-devel libxdo-devel   # per l'app desktop
sudo dnf install -y mesa-va-drivers-freeworld   # GPU AMD (H.264 e HEVC in VAAPI); per Intel: intel-media-driver
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && source ~/.cargo/env
gh auth login && gh repo clone lodaci/KAAST && cd KAAST
cargo build --release -p kaast-signal -p kaast-media -p kaast-player
```

Prova sullo stesso PC, in tre terminali (ognuno con `distrobox enter kaast` e `cd KAAST`):

```sh
./target/release/kaast-signal
./target/release/kaast-host ~/Video/film.mkv --lan
./target/release/kaast-viewer CODICE --lan
```

`pipewire-alsa` porta l'audio del container a PipeWire; il driver VAAPI del container serve per la decodifica in GPU (il titolo della finestra dello spettatore dice se è attiva).

## Comandi

```sh
cargo test                       # core, cattura, codec, segnalazione, trasporto WebRTC
cargo run -p kaast-signal        # server di segnalazione su 0.0.0.0:8787
cargo run -p kaast-desktop       # app desktop
cargo test -p kaast-media        # modalità file (richiede FFmpeg)
```

### Provare la modalità file su un tuo video

```sh
cargo run -p kaast-media --bin kaast-file -- probe film.mkv --viewers 5 --upload-mbit 100
cargo run -p kaast-media --bin kaast-file -- run film.mkv --out verifica.mkv
```

`probe` mostra codec, tracce audio, bitrate di picco e se il video può essere inviato senza ricodifica.
`run` elabora tutto il file come farebbe l'host e stampa bitrate e sincronia dell'audio; con `--out` scrive un MKV con il video originale e l'audio in Opus, da aprire in un lettore per controllare a occhio e a orecchio. `--realtime` lo fa alla velocità di riproduzione.

### Guardare un video insieme in rete locale

Su un computer della rete avvia il server di segnalazione, poi su quello con il film l'host:

```sh
cargo run --release -p kaast-signal
cargo run --release -p kaast-player --bin kaast-host -- film.mkv --server ws://IP_DEL_SERVER:8787/ws
```

L'host stampa un codice tipo `ABCD-EFGH`. Ogni spettatore (fino a 5) entra con:

```sh
cargo run --release -p kaast-player --bin kaast-viewer -- ABCD-EFGH --server ws://IP_DEL_SERVER:8787/ws
```

L'host apre la sua finestra del film, in pausa: quando gli spettatori sono collegati premi Spazio (oppure usa `--wait N` per partire con N spettatori). Chi ospita guarda nella sua finestra insieme agli altri, con gli stessi frame che riceve ogni spettatore. Il video arriva così com'è (H.264, HEVC o AV1), l'audio in Opus.

Comandi, uguali nelle finestre di host e spettatori:

| Tasto | Azione |
| --- | --- |
| Spazio o K | pausa e ripresa per tutti |
| ← → (o J, L) | 10 secondi indietro o avanti |
| ↑ ↓ | 1 minuto avanti o indietro |
| F o doppio clic | schermo intero (Esc per uscire) |
| Q | chiude la finestra |

Decide sempre l'host: le richieste degli spettatori arrivano a lui, che le applica e avvisa tutti. Un salto riparte dal keyframe più vicino (in avanti per i salti in avanti). Dal terminale dell'host funzionano anche Invio o `p` (pausa), `+30` e `-30` (salti in secondi), `vai 1:23:45` e `q`. `--no-window` trasmette senza riprodurre sul computer dell'host, ad esempio da un server.

Lo spettatore apre una finestra: il video è decodificato in GPU quando possibile (il titolo della finestra dice dove) ed è sincronizzato sull'audio. F o doppio clic per lo schermo intero, Esc per uscirne, Q per chiudere. `--out ricevuto.mkv` salva anche quello che arriva; `--no-window` riceve e salva soltanto. `KAAST_HWDEC=0` forza la decodifica software.
Su Windows il firewall chiede di consentire il traffico alla prima esecuzione.

### Con l'app desktop

L'app (`apps/kaast-desktop`) fa le stesse cose senza terminale: scegli il video e apri la stanza, oppure inserisci il codice ed entra. Mostra il codice da dare agli amici, gli spettatori collegati, la posizione nel film e i pulsanti per avviare, mettere in pausa e saltare; il film si apre nella sua finestra, come con gli strumenti da terminale. L'indirizzo del server delle stanze si scrive una volta e resta salvato.

Per ora l'app usa `kaast-host` e `kaast-viewer` che si trovano nella sua stessa cartella (altrimenti nel `PATH`, o in `KAAST_BIN_DIR`), quindi vanno compilati insieme:

```sh
cargo build --release -p kaast-player -p kaast-desktop
./target/release/kaast-desktop
```

### Pacchetti

La CI li costruisce a ogni modifica di `main` (o a mano, da Actions > CI > Run workflow), tra gli artifact della sua esecuzione su GitHub Actions:

- `icaro-installer-windows`: installer di ICARO per Windows (NSIS, per l'utente corrente), con `kaast-host`, `kaast-viewer` e le librerie di FFmpeg;
- `icaro-x86_64.flatpak` (artifact del job «Flatpak di ICARO»): da installare con `flatpak install --user icaro.flatpak`, poi `flatpak run io.github.lodaci.kaast`. Si costruisce anche in locale con `flatpak-builder --user --install --force-clean build packaging/flatpak/io.github.lodaci.kaast.yml`.

Non sono ancora firmati né pubblicati su Flathub.

### Guardare insieme via Internet

Serve un server delle stanze raggiungibile da Internet: la guida è in [deploy/README.md](deploy/README.md) (Docker, HTTPS automatico), e per un computer di casa sempre acceso in [deploy/casa/README.md](deploy/casa/README.md). Host e spettatori lo indicano con `--server wss://NOME_DEL_SERVER/ws`. Ogni computer scopre il proprio indirizzo pubblico con STUN, che basta con la maggior parte dei router di casa. Quando il collegamento diretto non riesce (alcuni operatori mobili, reti aziendali), audio e video passano dal relay TURN del server, se è stato attivato. `--lan` resta in rete locale, `--relay` usa solo il relay.

Il server di segnalazione legge `KAAST_SIGNAL_ADDR` (indirizzo di ascolto) e `KAAST_MAX_VIEWERS` (spettatori per stanza, predefinito 5).

#### Statistiche di rete

Per capire come va una visione, host e spettatori possono salvare le statistiche di ogni connessione con `--stats FILE.csv` (oppure la variabile `KAAST_STATS=FILE.csv`):

```sh
kaast-host film.mkv --server wss://... --stats host.csv
kaast-viewer CODICE --server wss://... --stats spettatore.csv
```

Ogni secondo, per ogni connessione, il file riceve una riga con percorso (`diretto` o `relay`) e indirizzi, RTT, banda in invio e in ricezione, perdita di pacchetti (in uscita secondo i rapporti dello spettatore, in entrata misurata), richieste di ritrasmissione (`nack`) e di keyframe (`pli`), pacchetti video, coda e velocità del pacing. Ogni 5 secondi un riepilogo compare anche sulla console, per esempio `[rete 2] invio diretto, rtt 24 ms, 21.3 Mbit/s, perdita 0.3%, nack +12`. Il CSV si apre con qualsiasi foglio di calcolo.

### Protocollo di segnalazione

Messaggi JSON su `ws://<host>:8787/ws`:

- dall'app: `{"type":"host"}`, `{"type":"join","code":"ABCD-EFGH"}`, `{"type":"signal","to":2,"payload":{...}}`;
- dal server: `hosted`, `joined`, `peer-joined`, `peer-left`, `signal`, `room-closed`, `error`.

Il `payload` di `signal` è `{"kind":"offer","sdp":"...","info":{...}}` dall'host (con codec, risoluzione e titolo) e `{"kind":"answer","sdp":"..."}` dallo spettatore. Gli SDP contengono già i candidati ICE, quindi basta uno scambio.

Il server non vede mai audio o video: inoltra solo i messaggi che servono ad aprire la connessione WebRTC diretta.

Pausa e salti viaggiano sulla connessione diretta, in un canale dati WebRTC (`kaast-control`) con messaggi JSON: l'host manda `{"type":"state","paused":...,"epoch":...,"position_us":...,"duration_us":...}` a ogni cambiamento, gli spettatori chiedono con `{"type":"request","action":"toggle-pause"}` o `{"type":"request","action":"seek-by","delta_us":...}`. Ogni salto apre un nuovo tratto (`epoch`), indicato anche in ogni pacchetto RTP accanto al tempo di presentazione: chi riceve svuota le code e riparte dal nuovo punto.

## Roadmap

1. **Fase 0, prototipo (Windows):** cattura WGC e WASAPI, codifica AV1 o HEVC in GPU, riproduzione locale con audio sincronizzato.
2. **Fase 1, MVP:** modalità file (video locale senza ricodifica, audio in Opus, play/pausa/salto sincronizzati), Windows e Linux Fedora/Bazzite, un host e più spettatori, TURN e segnalazione, Flatpak e installer.
3. **Fase 2, qualità:** SFU self-hostable, 4K HDR e 8K, modalità *Fedele* 4:4:4, bitrate adattivo.
4. **Fase 3, prodotto:** macOS, audio 5.1, chat e reazioni, aggiornamenti automatici.

Il piano completo è in [docs/piano.md](docs/piano.md).

## Licenza

ICARO è distribuito con licenza [GPL-3.0-or-later](LICENSE): chiunque può usarlo, studiarlo e modificarlo, e le versioni modificate distribuite devono restare open source.
