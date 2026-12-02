# Isolated discovery spike

No root workspace dependencies, daemon changes, containers, or workload control. See
[`docs/06.discovery-spike.md`](../../docs/06.discovery-spike.md) for evidence and the two-machine Wi-Fi validation checklist.

```sh
cargo build --locked --manifest-path tools/discovery-spike/Cargo.toml
cargo fmt --manifest-path tools/discovery-spike/Cargo.toml -- --check
cargo test --locked --manifest-path tools/discovery-spike/Cargo.toml
cargo clippy --locked --manifest-path tools/discovery-spike/Cargo.toml --all-targets -- -D warnings

# Choose your actual LAN interface; keep this ID across runs on THIS machine only.
UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')
tools/discovery-spike/target/debug/localbyte-discovery-spike \
  --node-id "$UUID" --name workstation-a --interface wlp3s0 --port 19140 --seconds 60
```

Advertises/browses `_localbyte._tcp.local.`. TXT carries `node_id`, `name`,
`api_version`; DNS-SD SRV carries the actual bound TCP port. `--port 0` selects an
available port. `--interface` is mandatory to avoid accidental VPN/container
advertisements. Only the chosen interface is enabled; addresses are automatic.
An invalid/down interface can result in no advertisements: inspect `DAEMON` output
and packet capture rather than interpreting `START` as network success.

The tiny IPv4 HTTP server returns a **spike-only**, three-field JSON snapshot at
`/api/v1/local/snapshot`, not the complete localbyte API. It defaults to binding
`0.0.0.0`; consider `--bind <LAN IPv4>` to restrict TCP exposure too. Selecting the
mDNS interface does not restrict HTTP binding. Only use on a trusted network.

Output:
- `RESOLVED`: untrusted metadata and scoped IPv4/IPv6 addresses, **not online**.
- `PEER`: one UUID key; repeated/address-update events replace the same instance.
- `CONFLICT`: multiple instances claim one UUID; refuse online classification.
- `PROBE_OK`: snapshot fetched, UUID and API major checked; reachable at that instant,
  **not authenticated**. No proxies, redirects, or browser-supplied URLs.
- `PROBE_FAILED`: discovery can work while TCP/application access fails.
- `REMOVED`: goodbye/cache expiration removed an instance; retain other instances.
- `DAEMON`: socket/interface errors and announcements for diagnostics.

Probes repeat every ~3 seconds after the preceding serial pass. Each peer gets a
2-second total request budget, 500ms connection timeout, at most eight unique IPv4
addresses, and a 16KiB response limit. IPv6 is displayed with scope but not probed.
This is deliberately not the production peer scheduler: no three-failure stale
state, backoff/jitter, persistence, global peer/cache limit, or concurrent probing.
Many peers can delay event processing and shutdown by roughly 2 seconds per peer.
The tiny HTTP server is serial/bounded and not a production HTTP parser.

The instance/hostname has a random process token, separate from the explicit node
UUID, allowing duplicate UUID detection including a collision with self. Distinct
instances with the same UUID are conservatively conflicts; restart overlap may
briefly look like a conflict until the old announcement expires. A malicious peer
can still impersonate an existing identity. No authentication is provided.

Run duration is capped at one day; expiry or Ctrl-C unregisters, waits for goodbye
transmission, and shuts down the daemon/HTTP thread. SIGKILL cannot send goodbye;
cache expiry and independent health probes must handle that case. No scripts kill
unrelated processes or change system networking.
