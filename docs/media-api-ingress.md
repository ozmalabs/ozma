# Ozma controller API ingress

The controller's HTTP listener on port 7380 is an upstream for Nginx Proxy
Manager. Remote browsers, receivers, and nodes should use the configured HTTPS
origin. This optional host guard keeps the listener on loopback and the trusted
reverse-proxy network while dropping direct IPv4 and IPv6 access to port 7380.
The controller still listens on `0.0.0.0`; the independent nftables input chain
enforces the boundary without changing container or mesh networking rules.

## Install

Read the `proxy-tier` network CIDR and confirm that it contains the NPM
container's address:

```sh
sudo podman network inspect proxy-tier
sudo podman inspect nginx-proxy-manager-app-1
```

Install the guard and set `OZMA_API_PROXY_CIDR` to that private IPv4 subnet:

```sh
sudo install -D -m 0755 scripts/ozma_api_ingress_guard.py /usr/local/libexec/ozma-api-ingress-guard
sudo install -D -m 0644 deploy/systemd/ozma-api-ingress-guard.service /etc/systemd/system/ozma-api-ingress-guard.service
sudo install -m 0600 /dev/null /etc/ozma-api-ingress.env
sudoedit /etc/ozma-api-ingress.env
```

For the current deployment, the environment file contains:

```ini
OZMA_API_PROXY_CIDR=10.89.5.0/24
```

Apply it and verify the controller's loopback and HTTPS proxy health checks:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now ozma-api-ingress-guard.service
sudo systemctl status ozma-api-ingress-guard.service
curl --fail http://127.0.0.1:7380/health
curl --fail https://ozma.hrdwrbob.net/health
```

Check direct access from another LAN device; it should time out. Before
installation, make sure remote clients use HTTPS and that any Ozma nodes
register through the advertised HTTPS origin. The guard permits the entire
proxy-tier subnet because NPM's dynamically assigned container address is not
reserved in its network definition.

## Roll back

Stopping the unit removes only its dedicated nftables table. The listener is
then reachable directly again:

```sh
sudo systemctl disable --now ozma-api-ingress-guard.service
sudo rm /etc/systemd/system/ozma-api-ingress-guard.service /etc/ozma-api-ingress.env
sudo rm /usr/local/libexec/ozma-api-ingress-guard
sudo systemctl daemon-reload
```
