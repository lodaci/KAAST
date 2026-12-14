# Server di KAAST a casa (Intel NUC o simili)

Questa guida mette il server delle stanze e il relay TURN su un piccolo computer di casa
sempre acceso, per esempio un Intel NUC7i5BNH. Basta e avanza: il server usa pochi MB di
RAM e il relay inoltra i pacchetti senza decodificare il video.

Rispetto a un VPS cambiano tre cose:

- l'indirizzo pubblico di casa di solito cambia ogni tanto, quindi serve un **DNS
  dinamico** (DuckDNS, gratuito) che lo segua;
- il router deve **inoltrare alcune porte** al NUC;
- l'operatore non deve metterti dietro **CGNAT** (indirizzo pubblico condiviso con altri
  clienti): in quel caso da fuori non ti raggiunge nessuno.

Il limite vero è la **velocità in upload** della linea, e solo quando qualcuno passa dal
relay (succede solo se il collegamento diretto non riesce). Ogni spettatore in relay usa
in upload quanto il film: con la fibra FTTH (100 Mbit/s o più) non ci sono problemi, con
la FTTC (spesso 20 Mbit/s) uno o due spettatori in relay saturano la linea.

## 1. Preparare il NUC

1. Installa **Ubuntu Server 24.04 LTS** (chiavetta creata con
   [Ubuntu](https://ubuntu.com/download/server) e balenaEtcher o Rufus). Durante
   l'installazione attiva "Install OpenSSH server": poi lo gestisci dal tuo PC con
   `ssh utente@IP_DEL_NUC`.
2. Collegalo al router **con il cavo**, non in Wi-Fi.
3. Nel router, dai al NUC un **indirizzo fisso** (si chiama "prenotazione DHCP" o
   "IP statico", di solito in Rete locale → DHCP). Fai lo stesso per il PC da cui ospiti
   le visioni.
4. Sul NUC installa Docker e gli strumenti usati dagli script:

   ```sh
   curl -fsSL https://get.docker.com | sudo sh
   sudo usermod -aG docker $USER      # poi esci e rientra
   sudo apt install -y git iputils-tracepath
   ```

Ubuntu installa da solo gli aggiornamenti di sicurezza.

## 2. Il nome del server (DuckDNS)

1. Vai su [duckdns.org](https://www.duckdns.org) ed entra con un account Google o GitHub.
2. Scegli un nome libero, per esempio `mio-kaast`: il server sarà
   `mio-kaast.duckdns.org`.
3. Copia il **token** che compare in alto nella pagina.

## 3. Scaricare KAAST e configurarlo

```sh
git clone https://github.com/lodaci/KAAST.git
cd KAAST/deploy
cp casa/env.esempio .env
openssl rand -hex 32            # copia il risultato in KAAST_TURN_SECRET
nano .env                       # nome DuckDNS, token, segreto, IP del tuo PC
./casa/aggiorna-ip.sh           # registra subito l'indirizzo su DuckDNS
./casa/controlla-rete.sh        # primi controlli, prima di aprire le porte
```

Se il punto 2 di `controlla-rete.sh` segnala il **CGNAT**, fermati qui: chiedi
all'operatore un indirizzo IP pubblico (spesso è gratis, a volte un'opzione a pagamento)
e poi riprendi.

## 4. Aprire le porte nel router

Nella sezione del router chiamata "Port forwarding", "Inoltro porte" o "Virtual server",
inoltra verso l'indirizzo fisso del NUC:

| Protocollo | Porte         | A cosa serve                              |
|------------|---------------|-------------------------------------------|
| TCP        | 80            | ottenere e rinnovare il certificato HTTPS |
| TCP        | 443           | server delle stanze (wss)                 |
| UDP        | 3478          | relay TURN                                |
| UDP        | 49160-49200   | relay TURN, una porta per partecipante    |

Non aprire altre porte, in particolare non la 22 (SSH).

### Se il router accetta solo porte alte (Iliad e simili)

Alcuni operatori, tra cui Iliad, dividono lo stesso indirizzo pubblico tra più clienti
e a ciascuno lasciano solo una fascia di porte: il router rifiuta 80, 443 e 3478 e
chiede una porta maggiore di 49152. KAAST funziona lo stesso con porte alte. Aggiungi
in `deploy/.env`:

```
KAAST_TLS=duckdns
KAAST_HTTPS_PORT=50443
KAAST_TURN_PORT=50478
```

Con `KAAST_TLS=duckdns` il certificato HTTPS si ottiene dimostrando a Let's Encrypt
di controllare il nome su DuckDNS (con lo stesso token), quindi la porta 80 non serve.
Le porte da inoltrare al NUC diventano:

| Protocollo | Porte         | A cosa serve                              |
|------------|---------------|-------------------------------------------|
| TCP        | 50443         | server delle stanze (wss)                 |
| UDP        | 50478         | relay TURN                                |
| UDP        | 49160-49200   | relay TURN, una porta per partecipante    |

e l'indirizzo del server contiene la porta: `wss://mio-kaast.duckdns.org:50443/ws`
(anche nella prova dal telefono: `https://mio-kaast.duckdns.org:50443/health`).

In alternativa puoi chiedere all'operatore un indirizzo IPv4 tutto tuo (Iliad lo
chiama "full stack"): con quello valgono le porte normali della tabella sopra.

## 5. Avvio

```sh
docker compose --profile relay up -d --build
```

La prima volta la compilazione dura qualche minuto. I container ripartono da soli
quando il NUC si riaccende.

Perché l'indirizzo segua i cambi di IP, aggiungi lo script a cron (`crontab -e`):

```
*/5 * * * * $HOME/KAAST/deploy/casa/aggiorna-ip.sh >> /tmp/kaast-ip.log 2>&1
```

Ogni 5 minuti avvisa DuckDNS e, se l'indirizzo è cambiato, riavvia il relay con quello
nuovo (gli spettatori collegati in quel momento perdono il collegamento e devono
rientrare; capita di rado).

## 6. Controllo finale

```sh
./casa/controlla-rete.sh
```

Poi, dal **telefono con il Wi-Fi spento**, apri `https://mio-kaast.duckdns.org/health`:
deve comparire `ok`. È la prova che il server è raggiungibile da fuori casa.

## 7. Usarlo

Tu e gli amici indicate il server così:

```sh
kaast-host film.mkv --server wss://mio-kaast.duckdns.org/ws
kaast-viewer ABCD-EFGH --server wss://mio-kaast.duckdns.org/ws
```

oppure impostate una volta la variabile `KAAST_SERVER` con lo stesso indirizzo.

### Se dal tuo PC di casa non si collega

Il tuo PC sta nella stessa rete del NUC e lo raggiunge attraverso l'indirizzo pubblico:
il router deve "girare" la richiesta verso l'interno. Si chiama **NAT loopback** (o
"hairpin NAT") e quasi tutti i router recenti lo fanno; se il punto 5 di
`controlla-rete.sh` è verde, il tuo funziona.

Se non lo fa:

- cerca nelle impostazioni del router "NAT loopback" o "NAT reflection" e attivalo;
- in alternativa, sul tuo PC aggiungi al file hosts
  (`C:\Windows\System32\drivers\etc\hosts` su Windows, `/etc/hosts` su Linux) la riga
  `192.168.1.20 mio-kaast.duckdns.org`, con l'indirizzo del NUC. Il collegamento
  al server delle stanze funziona; resta però il limite che, se un amico ha bisogno
  del relay, il tuo PC non lo raggiunge dall'interno.

### Sicurezza

- Il relay accetta solo chi ha credenziali valide, che il server delle stanze dà a chi
  entra in una stanza e che scadono dopo 6 ore.
- Il relay non inoltra traffico verso la rete di casa, tranne verso il PC indicato in
  `KAAST_TURN_ALLOW_PEER` (quello da cui ospiti).
- Il server non vede né salva audio o video: passano dal relay cifrati (DTLS-SRTP).

## Aggiornare

```sh
cd ~/KAAST && git pull && cd deploy
docker compose --profile relay up -d --build
```
