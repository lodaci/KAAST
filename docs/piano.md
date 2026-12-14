# Piano di KAAST

Il piano dettagliato (requisiti, architettura, scelte tecnologiche, banda, fasi e rischi) è mantenuto come documento condiviso:
[Piano dell'app desktop di screen sharing](https://claude.ai/artifact/Ew4w5nLgiNrT7yCg2Mhmdo).

## Decisioni prese

| Tema | Decisione |
| --- | --- |
| Nome | KAAST |
| Uso principale | watch party: video e audio fluidi visti insieme |
| Piattaforme MVP | Windows per il prototipo, poi Linux Fedora e Bazzite; macOS dopo |
| Controllo remoto | non previsto |
| Distribuzione | open source; eventuale opzione a pagamento solo se serve a garantire la qualità |
| Budget server | fino a circa 10 € al mese |
| Spettatori | massimo 5 per sessione |
| Contenuti | soprattutto video locali; lo schermo nero dei servizi con DRM non è una priorità |
| Licenza | GPL-3.0-or-later |

## Scelte tecniche principali

- Core in Rust, interfaccia con Tauri 2, rendering con wgpu.
- Cattura: Windows Graphics Capture e WASAPI su Windows; xdg-desktop-portal ScreenCast e PipeWire su Linux.
- Codec: AV1 o HEVC 4:2:0 a 10 bit in hardware per i video (modalità *Fluida*), HEVC 4:4:4 per testo e desktop (modalità *Fedele*). Audio Opus 48 kHz.
- Trasporto: WebRTC con str0m; P2P quando l'upload dell'host basta, SFU self-hostable come ripiego.
- Distribuzione: Flatpak su Flathub per Linux, installer firmato per Windows.
