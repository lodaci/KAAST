# Caddy con il modulo DuckDNS: permette di ottenere il certificato HTTPS con la prova
# via DNS (DNS-01), senza aprire le porte 80 e 443. Serve ai server di casa dietro
# operatori che non le lasciano inoltrare (Iliad, per esempio).
#   docker build -f deploy/caddy.Dockerfile -t kaast-caddy deploy
FROM caddy:2-builder AS build
RUN xcaddy build --with github.com/caddy-dns/duckdns

FROM caddy:2
COPY --from=build /usr/bin/caddy /usr/bin/caddy
