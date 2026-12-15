# Mettere online il server di ICARO

Per guardare un film con amici che non sono nella tua rete serve un server raggiungibile
da Internet che faccia da "punto d'incontro": host e spettatori si scambiano lì il
codice della stanza e i dati per collegarsi. Audio e video **non** passano dal server,
vanno direttamente dall'host agli spettatori.

Se il collegamento diretto non è possibile, il server può fare anche da relay TURN:
in quel caso audio e video passano da lì (vedi più sotto).

**Server di casa** (per esempio un Intel NUC sempre acceso): segui
[casa/README.md](casa/README.md), che aggiunge DNS dinamico, porte del router e un
controllo della rete.

Il server è leggero: basta il VPS più piccolo di qualunque fornitore (1 CPU, 1-2 GB di
RAM, pochi euro al mese) o un computer di casa sempre acceso con le porte 80 e 443 aperte
verso Internet.

## Cosa serve

- Un server Linux con un indirizzo IPv4 pubblico e Docker installato
  (`curl -fsSL https://get.docker.com | sh`).
- Le porte TCP 80 e 443 aperte. La 80 serve solo per ottenere il certificato HTTPS.
- Un nome per il server. Se non hai un dominio puoi usare [sslip.io](https://sslip.io),
  che non richiede registrazione: per l'indirizzo `203.0.113.7` il nome è
  `203-0-113-7.sslip.io`.

## Avvio

```sh
git clone https://github.com/lodaci/KAAST.git
cd KAAST/deploy
KAAST_DOMAIN=203-0-113-7.sslip.io docker compose up -d --build
```

(con il relay: `KAAST_TURN_SECRET=... docker compose --profile relay up -d --build`)

La prima volta la compilazione dura qualche minuto. Caddy ottiene da solo il
certificato HTTPS e lo rinnova. Per controllare che tutto funzioni:

```sh
curl https://203-0-113-7.sslip.io/health   # risponde "ok"
```

## Usarlo

Host e spettatori indicano il server con `--server` oppure con la variabile `KAAST_SERVER`:

```sh
kaast-host film.mkv --server wss://203-0-113-7.sslip.io/ws
kaast-viewer ABCD-EFGH --server wss://203-0-113-7.sslip.io/ws
```

Ogni computer scopre il proprio indirizzo pubblico con STUN (server pubblici di
Cloudflare e Google, oppure quelli indicati in `KAAST_STUN`, separati da virgola).
Questo basta con la maggior parte dei router di casa.

## Relay TURN (consigliato)

Alcune reti non permettono il collegamento diretto: molti operatori mobili, reti
aziendali o universitarie, router con NAT "simmetrico". Per quei casi il server può
fare da relay con [coturn](https://github.com/coturn/coturn). Si attiva con un segreto
condiviso tra il server delle stanze e coturn:

```sh
export KAAST_DOMAIN=203-0-113-7.sslip.io
export KAAST_TURN_SECRET=$(openssl rand -hex 32)   # annotalo, serve a ogni riavvio
docker compose --profile relay up -d --build
```

Porte da aprire in più nel firewall del server: **UDP 3478** e **UDP 49160-49200**.

Il server delle stanze dà a host e spettatori credenziali che valgono 6 ore
(`KAAST_TURN_TTL` in secondi per cambiarle): nessuno può usare il relay senza essere
entrato in una stanza. Il relay rifiuta di inoltrare traffico verso reti private.

coturn rileva da solo l'indirizzo pubblico del server; se sbaglia (succede su alcuni
cloud), indicalo con `KAAST_PUBLIC_IP=203.0.113.7`.

Il relay si usa solo quando serve, ma allora tutto il video passa dal server: con 5
spettatori e un film a 8 Mbit/s sono circa 40 Mbit/s in uscita. I VPS economici
includono di solito 20 TB al mese, cioè molte centinaia di film.

Per provarlo da un computer: `kaast-host film.mkv --server wss://... --relay` usa
solo il relay. In alternativa, dal repository:

```sh
KAAST_TEST_TURN=203-0-113-7.sslip.io:3478 KAAST_TEST_TURN_SECRET=... \
  cargo test -p kaast-net --test turn -- --ignored
```

## Aggiornare

```sh
cd KAAST && git pull && cd deploy
KAAST_DOMAIN=203-0-113-7.sslip.io docker compose up -d --build
```

(con il relay: `KAAST_TURN_SECRET=... docker compose --profile relay up -d --build`)
