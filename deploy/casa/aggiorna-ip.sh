#!/bin/sh
# Server di casa: comunica a DuckDNS l'indirizzo pubblico attuale e, se è cambiato,
# riavvia il relay TURN con quello nuovo. Da eseguire ogni 5 minuti con cron:
#
#   */5 * * * * /percorso/KAAST/deploy/casa/aggiorna-ip.sh >> /tmp/kaast-ip.log 2>&1
#
# Legge KAAST_DUCKDNS_DOMAIN e KAAST_DUCKDNS_TOKEN da deploy/.env.
set -eu

cd "$(dirname "$0")/.."
set -a
. ./.env
set +a

: "${KAAST_DUCKDNS_DOMAIN:?manca KAAST_DUCKDNS_DOMAIN in deploy/.env}"
: "${KAAST_DUCKDNS_TOKEN:?manca KAAST_DUCKDNS_TOKEN in deploy/.env}"

# Senza "ip=" DuckDNS usa l'indirizzo da cui arriva la richiesta; con "verbose" lo
# restituisce: OK, IP, (vuoto), UPDATED o NOCHANGE.
reply=$(curl -fsS --max-time 20 \
  "https://www.duckdns.org/update?domains=${KAAST_DUCKDNS_DOMAIN%.duckdns.org}&token=${KAAST_DUCKDNS_TOKEN}&verbose=true")
status=$(printf '%s\n' "$reply" | sed -n 1p)
ip=$(printf '%s\n' "$reply" | sed -n 2p)
if [ "$status" != "OK" ] || [ -z "$ip" ]; then
  echo "$(date '+%F %T') DuckDNS ha risposto: $status (dominio o token sbagliati?)" >&2
  exit 1
fi

last=$(cat .ip-pubblico 2>/dev/null || true)
if [ "$ip" != "$last" ]; then
  echo "$(date '+%F %T') indirizzo pubblico: ${last:-nessuno} -> $ip"
  printf '%s\n' "$ip" > .ip-pubblico
  # Il relay annuncia l'indirizzo pubblico agli spettatori: va riavviato con quello nuovo.
  if docker compose --profile relay ps --services --status running | grep -qx turn; then
    KAAST_PUBLIC_IP="$ip" docker compose --profile relay up -d --force-recreate turn
  fi
fi
