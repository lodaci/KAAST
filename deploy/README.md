# Mettere online il server di KAAST

Per guardare un film con amici che non sono nella tua rete serve un server raggiungibile
da Internet che faccia da "punto d'incontro": host e spettatori si scambiano lì il
codice della stanza e i dati per collegarsi. Audio e video **non** passano dal server,
vanno direttamente dall'host agli spettatori.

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
Questo basta con la maggior parte dei router di casa. Il relay TURN, per le reti in cui
il collegamento diretto non è possibile, è il prossimo passo.

## Aggiornare

```sh
cd KAAST && git pull && cd deploy
KAAST_DOMAIN=203-0-113-7.sslip.io docker compose up -d --build
```
