#!/bin/sh
# Server di casa: controlla che il NUC sia raggiungibile da Internet.
#   ./casa/controlla-rete.sh            (dalla cartella deploy)
# Si può lanciare anche prima di avviare i container: i primi controlli valgono già.
set -u

cd "$(dirname "$0")/.."
if [ -f .env ]; then
  set -a
  . ./.env
  set +a
fi

ok() { printf '  \033[32m✓\033[0m %s\n' "$1"; }
no() { printf '  \033[31m✗\033[0m %s\n' "$1"; problems=$((problems + 1)); }
info() { printf '    %s\n' "$1"; }
problems=0
https_port=${KAAST_HTTPS_PORT:-443}
turn_port=${KAAST_TURN_PORT:-3478}
if [ "$https_port" = 443 ]; then base="https://${KAAST_DOMAIN:-?}"; else base="https://${KAAST_DOMAIN:-?}:$https_port"; fi

# Vero se $1 è un IPv4 in 100.64.0.0/10 (spazio riservato al CGNAT degli operatori).
is_cgnat() {
  case "$1" in
    100.6[4-9].* | 100.[7-9][0-9].* | 100.1[01][0-9].* | 100.12[0-7].*) return 0 ;;
  esac
  return 1
}

echo "1. Indirizzo pubblico"
public=$(curl -4 -fsS --max-time 10 https://api.ipify.org 2>/dev/null || true)
if [ -n "$public" ]; then
  ok "visto da Internet: $public"
else
  no "impossibile scoprirlo: il NUC è collegato a Internet?"
fi

echo "2. CGNAT (indirizzo condiviso con altri clienti dell'operatore)"
if command -v tracepath >/dev/null 2>&1; then
  hops=$(tracepath -4 -n -m 4 1.1.1.1 2>/dev/null | awk '$2 ~ /^[0-9.]+$/ {print $2}' | sort -u)
  cgnat=""
  for h in $hops; do
    if is_cgnat "$h"; then cgnat="$h"; fi
  done
  if [ -n "$cgnat" ]; then
    no "subito dopo il router c'è $cgnat: quasi certamente sei dietro CGNAT"
    info "Da fuori nessuno può raggiungere il NUC. Chiedi all'operatore un IP pubblico"
    info "(spesso basta una chiamata o un'opzione nell'area clienti)."
  else
    ok "nessun segno di CGNAT nei primi passaggi verso Internet"
    info "Per esserne certo: l'indirizzo WAN nella pagina del router deve essere ${public:-quello pubblico}"
  fi
else
  info "tracepath non c'è (sudo apt install iputils-tracepath): confronta a mano"
  info "l'indirizzo WAN nella pagina del router con ${public:-quello pubblico}: devono coincidere."
fi

echo "3. Nome del server"
if [ -z "${KAAST_DOMAIN:-}" ]; then
  no "KAAST_DOMAIN non è impostato in deploy/.env"
else
  resolved=$(getent ahostsv4 "$KAAST_DOMAIN" 2>/dev/null | awk 'NR == 1 {print $1}')
  if [ -z "$resolved" ]; then
    no "$KAAST_DOMAIN non esiste ancora: lancia casa/aggiorna-ip.sh"
  elif [ -z "$public" ] || [ "$resolved" = "$public" ]; then
    ok "$KAAST_DOMAIN punta a $resolved"
  else
    no "$KAAST_DOMAIN punta a $resolved invece di $public: lancia casa/aggiorna-ip.sh"
  fi
fi

echo "4. Servizi sul NUC"
if [ "${KAAST_TLS:-http}" = duckdns ]; then
  info "certificato via DuckDNS (KAAST_TLS=duckdns): la porta 80 non serve"
  tcp_ports=$https_port
else
  tcp_ports="80 $https_port"
fi
for port in $tcp_ports; do
  if ss -lnt "sport = :$port" 2>/dev/null | grep -q LISTEN; then
    ok "TCP $port in ascolto"
  else
    no "TCP $port non in ascolto: i container sono avviati?"
  fi
done
if ss -lnu "sport = :$turn_port" 2>/dev/null | grep -q "$turn_port"; then
  ok "UDP $turn_port in ascolto (relay TURN)"
else
  no "UDP $turn_port non in ascolto: avvia con --profile relay"
fi

echo "5. Raggiungibile dall'indirizzo pubblico"
if [ -n "${KAAST_DOMAIN:-}" ] && curl -fsS --max-time 10 "$base/health" >/dev/null 2>&1; then
  ok "$base/health risponde anche da dentro casa"
  info "Il router inoltra le porte e fa il \"loopback\": anche i PC di casa possono"
  info "usare wss://${base#https://}/ws."
else
  no "$base/health non risponde da dentro casa"
  info "Prova dal telefono con il Wi-Fi spento. Se lì risponde, le porte sono giuste ma"
  info "il router non fa il loopback (vedi la guida). Se non risponde nemmeno lì,"
  info "controlla l'inoltro delle porte TCP ($tcp_ports) verso il NUC."
fi

echo
if [ "$problems" -eq 0 ]; then
  echo "Tutto a posto."
else
  echo "Problemi trovati: $problems."
fi
