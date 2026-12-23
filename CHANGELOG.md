# Changelog

## 0.8.6

- `[[redistribute]]` accepts `metric = "address"` to follow live Linux IPv4
  and IPv6 address priorities. Omitted and numeric metrics stay fixed.
  Changes to an address metric update its host route without a daemon reload.
  Priorities of 65535 or higher exclude that address from redistribution.

**Upgrade and rollback.** Existing configurations need no changes. To enable
[per-address metrics](docs/guide/configuration.md#redistributing-local-addresses),
set `metric = "address"` on selected interfaces. Restore a numeric metric
before downgrading to a daemon without this option.

## 0.8.5

- Add optional `[[redistribute]]` sections to advertise and withdraw local
  IPv4 and IPv6 host addresses on named Linux interfaces. The daemon tracks
  address expiry, interface removal and recreation. Multiple nodes may
  advertise the same service address for anycast.

**Upgrade and rollback.** Existing configurations work unchanged. To enable
[address redistribution](docs/guide/configuration.md#redistributing-local-addresses),
list the source interfaces explicitly. Remove these sections before downgrading.

## 0.8.4

- Validate policy rule priorities only when the daemon manages those rules.
  An external rule manager remains responsible for source prefix ordering.
- Allow automatic source tables across the nonreserved 32-bit ID space.
  Allocation skips reserved and explicitly configured tables and reports
  exhaustion before wrapping. Managed rule priorities are checked against
  the prefix offsets actually used.

**Upgrade and rollback.** Existing configurations work unchanged. When using
a custom priority range, place source rules before the host's ordinary lookups.
Before downgrading, restore table and priority settings accepted by the older
binary, including any dormant priority fields.

## 0.8.3

- Reserve origin sequence numbers in blocks of 32 so repeated crashes can
  resume ahead of the last advertisement, including across 16-bit wraparound.
  Reservations run in the background. If storage is slow or unavailable,
  routing continues and the writer retries the latest reservation.
- Add optional daemon log rotation with `--log-file` or `BABEL_RS_LOG_FILE`.
  The current and previous files each hold up to 1 MiB. With no file selected,
  service managers can continue capturing the daemon's standard output.
- Allow a daemon to start with no interface selectors. Reconcile interface
  addresses in the background and keep route cleanup within the shutdown budget
  when checkpoint storage is slow.

**Upgrade and rollback.** Existing daemon configurations work unchanged. The
daemon reads older identity and checkpoint files and writes version 3 of
`state_file`. Before upgrading, keep a copy of the old file if you may need to
roll back. Version 0.8.2 rejects the new file. Restore the old file with the
daemon stopped when downgrading. Peers may need time to accept a stale sequence.

**Embedding.** `SequenceStore` gains an optional `sequence_changed` callback
with a default implementation. On shutdown, the final `persist` call can run
concurrently with exporter cleanup. Embedders relying on their previous order
must account for that overlap.

## 0.8.2

- When a node withdraws a local origin and its alternate path leads back
  through a split-horizon interface, promptly retract the old advertisement
  on that interface. Neighbors with a backup exit can switch immediately.
- Keep advertising a local origin when a learned route to the same prefix
  expires. This prevents a second interruption after traffic switches to the
  backup exit. Sequence-number requests also use the active local origin.

Migration from 0.8.1 requires only a binary or library upgrade. Existing
configuration files and public APIs are compatible.

## 0.8.1

- Add independent daemon `policy.import`, `policy.announce`, and per-view
  `filter` rules using source/destination prefixes with exact or subnet matches.
  Defaults preserve complete selected-route export; optional interface,
  sending-neighbor and local-origin conditions apply at the relevant protocol
  stages. Protocol admission and announcement remain independent of which
  selected routes each Linux table installs.
- Preserve protocol withdrawal holds across install filtering, and persist
  expired recovery identities when import/export policy changes so a second
  crash before kernel cleanup cannot revive rejected routes.
- Add dual-stack daemon policy reload regressions and scope-change crash tests.
- Isolate shutdown recovery scenarios so the stalled-journal regression uses
  the same export scope as the seeded route.

Migration from 0.7: released configurations remain valid. Omitting the new rules
keeps protocol routes allowed and export views complete. Filtering an export
table alone does not stop accepting or advertising a route; configure protocol
policy separately when restricting participation. Source-view filters match
the original Babel source prefix before Linux projection. Review the
[policy configuration](docs/guide/configuration.md#route-policies) and
[selective-export limits](docs/guide/sadr.md) before deploying filtered views.

## 0.7.0

- Add `shutdown_policy = "retain"` for planned restarts. Retain checkpoints
  sequence state and leaves forwarding entries in place without withdrawing
  local announcements. Normal shutdown still defaults to `clear`; critical
  daemon failures preserve forwarding state and exit unsuccessfully.
- Recover eligible owned IPv4/IPv6 kernel routes and associated source rules
  during startup. Fresh routes replace them; unconfirmed entries expire after
  `restart_recovery_seconds` (default 240). Persisted deadlines survive repeated
  crashes. Recovered kernel entries never enter the protocol RIB or get advertised.
- Expose recovery progress in export status and add `RouterHandle::request_restart`
  and the optional `RouteExporter::retain` hook for embedded runtimes.
- Normalize kernel route identities and skip unchanged route writes, including
  IPv6 unreachable entries. Continue stale-route cleanup when a next-hop
  replacement has already removed the previous entry.
- Restart route-switch hysteresis when the current path improves but an
  alternate remains better. Periodic ticks complete the new wait even when
  subsequent updates are unchanged, avoiding a persistent suboptimal path.
- Add kernel reconciliation and failure-recovery regressions covering retained
  forwarding, source rules, repeated crashes, configuration scope and stalled I/O.

Migration from 0.6: existing configurations remain valid. Startup now temporarily
retains eligible old FIB entries; set `restart_recovery_seconds = 0` to disable
that behavior. Changing this value requires a daemon restart. Retain is opt-in
and does not pause remote Babel timers or guarantee uninterrupted forwarding.
Keep the state file and its adjacent recovery journal writable and persistent.
See [configuration](docs/guide/configuration.md) and
[embedding](docs/guide/embedding.md) for the new controls.

## 0.6.0

- Separate automated publication: `vX.Y.Z` runs full checks and produces a GitHub
  Release from this changelog with static Linux x86_64/ARM64 bundles and checksums;
  `publish/vX.Y.Z` independently publishes the three crates from the same commit.
  Manual workflow runs are rehearsals only. Trusted Publishing now uses
  `publish.yml`; see the [release guide](docs/development/releasing.md).
- Implement optional RFC 8967 MAC authentication (HMAC-SHA256/BLAKE2s-128),
  RFC 9467 split replay counters, challenge/restart handling, and live key rotation.
  Add safe UDP packet-info reception/source-pinned transmission and MTU reservation.
- Support overlapping IPv4/IPv6 SADR sources through inherited destination tables,
  automatic source-view allocation, withdrawal holds, and unsupported-source
  filtering in static configurations. Source rule priorities now follow prefix
  specificity; existing overrides must be migrated as described in [SADR](docs/guide/sadr.md).
- Add independent digest/babeld interop, MAC rotation/restart, destination-first
  oracle, and actual source-specific transit forwarding regressions. DTLS is deferred.
- The daemon example generates its Router-ID and uses generic interfaces.
  Installation documents the host-owned lookup rules for ordinary export tables.
- VM test wrappers honor the caller's Cargo environment and target directory.

Migration from 0.5: overlapping source views no longer need disjoint prefixes.
Automatic source views are enabled when the daemon manages rules; review table
allocation and source-rule priorities in [SADR](docs/guide/sadr.md). MAC is optional;
keyed interfaces start in strict mode, and changing keys reattaches the affected
interface. Existing ordinary export tables continue to work when their host-owned
lookup rules are configured.

## 0.5.0 — 2026-09-10

- Add read-only `RoutePolicy` import/export hooks, defaulting to `AllowAllRoutes`.
  Explicit engine/runtime replacement reevaluates candidates, retracts denied
  announcements, requests newly allowed routes and preserves feasibility history.
  Invalidate old queued/pending sends before replacement output. Add a packaged
  interactive example and real-socket runtime/FIB policy transition regression.

- Repair the RFC audit defects: compressed-prefix panic/ignore behavior,
  specific/sequence request replies, unicast feasibility history, urgent
  selected-origin changes, timestamp group packetization and SADR tombstone order.
- Add per-interface IPv4 control transport, backend IPv4-via-IPv6 capability
  gating, microsecond receive timestamps and independent processing time.
- Repeat important announcements, suppress insignificant/sequence-only triggers,
  retain local withdrawals through the advertised lifetime, and export hold expiry.
- Use RTT per-sample alpha 0.836 by default, retain time-based smoothing as an
  explicit override, and use the recommended 200 ms urgent timeout. Preserve
  sequence numbers on withdrawals and protect infinity with custom metric algebras.
- MAC, DTLS and general SADR are deferred to the next version.

- Rename the core package and Rust import from `babel-proto` / `babel_proto` to
  `babel-protocol` / `babel_protocol`: the original registry name belongs to a
  different project. No ownership or compatibility with that crate is claimed.

- Default to ordinary IPv4 advertisements with an explicit IPv4 next hop on
  numbered interfaces. Add per-interface `ipv4_next_hop = auto|ipv4|ipv6`, live
  address refresh, status of the effective mode, and immediate policy updates.
  Forced IPv4 without an address retracts IPv4 routes while IPv6 continues.
- Add explicit runtime `start`, `wait`, and owner `shutdown().await`. Start
  acknowledges initial engine configuration; origin/withdraw commands now wait
  for engine application. `build`/`run` remain aliases. The synchronous handle
  `shutdown` remains a compatibility alias of `request_shutdown`.
- Dropping the runtime owner or its wait future now cancels owned tasks.
  Explicit shutdown is required for asynchronous route cleanup. Reconcile and
  final cleanup are ordered; the overall shutdown deadline defaults to five
  seconds and is configurable/reloadable. Checkpoint, cleanup and deadline
  failures are returned instead of reporting successful cleanup.
- Declare Linux runtime support separately from the OS-independent engine.
  Package README/license files and the daemon configuration example, and add
  archive-consumer/install checks and a host-owned checkpoint example.
- Add shared-LAN dual-stack, policy/address transition and asymmetric-loss
  regressions alongside public lifecycle and wire-decoded policy tests.

Migration: add `control_transport: ControlTransport::Ipv6` and
`ipv4_next_hop: Ipv4NextHop::Auto` to existing `InterfacePolicy` literals. Set
`EngineConfig::ipv4_via_ipv6` according to host forwarding capability. Add
`route_policy: Arc::new(AllowAllRoutes)` to `EngineConfig` literals (or start
from `recommended`). Direct hosts must handle `Event::ReplaceRoutePolicy` and
execute `Action::InvalidatePendingSends` by cancelling older queued output. Custom
exporters must opt in via `supports_ipv4_via_ipv6()` to select those routes. Keep the owning `BabelRouter` (or its `wait` future) alive;
dropping it no longer leaves routing running. Handle shutdown requests do not
wait: use the owner's `shutdown().await` or request then await `wait`. Expect
`originate`/`withdraw` to wait for engine application. Handle the newly surfaced
shutdown error variants; `RouterError` is non-exhaustive. Interfaces with IPv4
addresses now prefer IPv4 gateways; use `ipv6` to retain RFC 9229 behavior.
Exhaustive `Event` matches must handle `InterfaceAddressesChanged` and
`PacketReceivedWithTimestamp`; `RouterInterfaceStatus::local_addresses` now
contains `IpAddr` rather than `Ipv6Addr`, and includes `control_transport`.
`RouterInterfaceStatus` also exposes the configured mode and selected IPv4 address.

## 0.4.2

Avoid redundant sequence requests through worse/equal infeasible alternates;
expose Linux export progress and add combined-failure and mixed-daemon endless
testing. Published as a repository release, not a crates.io release.
