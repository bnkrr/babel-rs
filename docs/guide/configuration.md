# Configuration

The standalone daemon reads strict TOML: unknown fields and invalid values are
rejected. Start from the [annotated example](../../examples/babel-rs.toml) and edit
interface names, origins, and export ownership for the host. Check the file
without starting routing:

```sh
babel-rs check --config babel-rs.toml
```

Use `target/release/babel-rs` when running from a source build. A reload through
`babel-rs reload` or SIGHUP validates a complete candidate before committing it;
an invalid candidate leaves the current configuration active. Runtime interface
and kernel changes then converge asynchronously. Identity, state-file path,
route-selection settings, resource limits, and export protocol require a restart.

## Host networking and export tables

The host creates and addresses interfaces, provides routes to the configured
origins, and enables forwarding and firewall policy for transit traffic.
Declaring an origin advertises reachability; it does not create that reachability.
Omit `router_id` to generate and persist a unique identity, or supply a stable
identity that is unique within the routing domain.

The example sends ordinary learned routes to dedicated table 20000. The daemon
rejects reserved table IDs 0, 253, 254 (main), and 255 (local). It owns only
routes/rules with its configured `export.protocol` in the current network
namespace. Reserve that protocol for this daemon and avoid sharing managed
source tables with another route manager.

The host must make Linux look up the ordinary table.
`manage_rules = true` creates source-specific rules; it does not create a
catch-all rule for an ordinary view. For example, if ordinary routes use table
20000, an otherwise conventional host can query it before the main table with:

```sh
sudo ip -4 rule add priority 20000 table 20000
sudo ip -6 rule add priority 20000 table 20000
```

Choose available table IDs and priorities that fit existing policy. These two
rules belong to the host and are removed by the host when no longer needed;
they must not carry the daemon's ownership protocol. Persist them using the
host's network configuration if needed. To remove exactly these example rules:

```sh
sudo ip -4 rule del priority 20000 table 20000
sudo ip -6 rule del priority 20000 table 20000
```

Source views and their ordering are described in [SADR](sadr.md).

## Redistributing local addresses

Use `[[redistribute]]` to advertise the local addresses of selected Linux
interfaces. For example, a service manager can add an address to `svc0` while
the service is healthy and remove it on failure.

```toml
[[redistribute]]
interfaces = ["node0"]
metric = 0

[[redistribute]]
interfaces = ["svc0", "svc1"]
metric = "address"
```

Each section needs at least one exact interface name. List each name once
across all sections. A numeric metric applies to every address in the section
and defaults to zero. The finite range is 0 through 65534.
Omitting the sections disables address redistribution. Only `[[interfaces]]`
selects links for Babel packets and neighbors.

With `metric = "address"`, the daemon reads each address's Linux
`IFA_RT_PRIORITY` (`ip addr ... metric`). A missing priority gives metric 0.
An address with priority 65535 or higher is excluded from this source.
The address attribute works with `noprefixroute` and does not require an
entry in the main table. Changing it updates the origin without a reload.

For example, a service can increase its cost while degraded, then restore
the preferred cost with the same command and `metric 1`. Use nonzero values
for both states because Linux can leave an existing IPv6 priority unchanged
when replacing it with zero.

```sh
ip -4 addr replace 192.0.2.53/32 dev svc0 metric 2048 noprefixroute
ip -6 addr replace 2001:db8::53/128 dev svc0 metric 2048 noprefixroute
```

The daemon advertises individual IPv4 `/32` and IPv6 `/128` routes, even for
addresses assigned with shorter prefixes. It uses the local side of a
point-to-point address. Addresses must be valid, global-scope unicast on
administratively up interfaces. Private IPv4 and IPv6 ULA addresses qualify.
Link-local, loopback, tentative, expired and failed-DAD addresses are excluded.
A deprecated address remains eligible until its valid lifetime ends.

The daemon reads the current addresses on startup and reload, monitors link
and address events, and rescans every two seconds. Missing interfaces are
allowed. Removing an address or losing the interface withdraws that origin
unless another configured interface or an explicit `[[origins]]` entry still
provides it. An explicit ordinary host origin wins, followed by the lowest
metric among interfaces. Source-specific origins remain independent.
`policy.announce` applies to these hosts as locally originated routes.
Multiple nodes can advertise the same host for anycast. A higher cost lets
peers prefer another path. The originating host still delivers locally and
advertises its own address. On failure, remove that address so Linux can
forward traffic to the remaining node.

## Route policies

Policies are optional. By default the daemon accepts protocol-valid routes,
announces according to the protocol, and installs the complete selected routing
view. Accepted backup candidates are not all installed. Fixed protocol and
forwarding-capability checks apply regardless of user rules.

`policy.import` controls received finite candidates. `policy.announce` controls
finite announcements on outgoing interfaces, including local origins. A filter
on `export.views` selects finite learned routes for that table before source
precedence is resolved. These policies are independent: omitting an install
filter needs no duplicate of the import rules, and filtering a table never
implicitly changes admission or announcement.

```toml
[policy.import]
default = "allow"

# Reject ordinary IPv4 default routes, while accepting source-specific defaults.
[[policy.import.rules]]
action = "deny"
source = { prefix = "0.0.0.0/0", match = "exact" }
destination = { prefix = "0.0.0.0/0", match = "exact" }

[policy.announce]
default = "allow"

# Only local origins may be announced on these interfaces.
[[policy.announce.rules]]
action = "deny"
interfaces = ["uplink*"]
locally_originated = false
```

Rules run in order; the first matching rule decides `allow` or `deny`. If none
matches, `default` applies (omitted means `allow`). Conditions in one rule are
ANDed; patterns inside `interfaces` are ORed and use the interface glob syntax.
An empty rule condition matches every route. An omitted condition is unrestricted.

| Condition | Meaning / supported stages |
| --- | --- |
| `source`, `destination` | Route-prefix match; all three stages |
| `interfaces` | Receiving interface for import, outgoing interface for announce |
| `neighbor` | Exact address of the sending Babel speaker; import only |
| `locally_originated` | Whether this node originated the announcement; announce only |

Prefix conditions require `prefix` and `match`: `exact` compares canonical
prefixes, while `within` includes that prefix and its more-specific subnets.
They match route attributes, not packet addresses, and never rewrite a route.
Ordinary routes have an effective source of `0.0.0.0/0` or `::/0`; use an exact
zero-source match to select them. Leaving `source` out matches both ordinary
and source-specific routes. IPv4 and IPv6 conditions never match each other.
Unknown fields, contradictory address families and unsupported stage conditions
fail configuration validation.

Reload reevaluates candidates and announcements using the new policy. Import
denial does not remove local origins; announcement denial does not remove local
selected routes. Relaxing import rules requests fresh updates. Retractions and
unreachable withdrawal holds bypass filters so filtering cannot suppress cleanup
or prematurely permit fallback through a shorter route. Kernel changes converge
asynchronously; reload acknowledgement is not a kernel transaction or forwarding
barrier. See [embedding](embedding.md#route-admission-and-announcement-policy) for
the corresponding library API and [SADR](sadr.md) for per-table filters.

## Systemd installation

The supplied [unit](../../packaging/systemd/babel-rs.service) expects the binary at
`/usr/bin/babel-rs` and configuration at `/etc/babel-rs.toml`. After building and
editing/validating `babel-rs.toml`:

```sh
sudo install -m 0755 target/release/babel-rs /usr/bin/babel-rs
sudo install -m 0600 babel-rs.toml /etc/babel-rs.toml
sudo install -m 0644 packaging/systemd/babel-rs.service /etc/systemd/system/babel-rs.service
sudo systemctl daemon-reload
sudo systemctl enable --now babel-rs
```

The unit creates `/run/babel-rs` and `/var/lib/babel-rs`, limits filesystem writes
and capabilities, and uses the control socket for reload and shutdown. Use it
when systemd owns the daemon instance; an embedding application's supervisor
should manage its own instance. Inspect with `journalctl -u babel-rs` and
`sudo babel-rs status`. Adjust the unit's paths if installing elsewhere.

## Shutdown and resource limits

The top-level `shutdown_timeout_ms` sets the daemon's total cleanup budget in
milliseconds (default `5000`, nonzero 32-bit unsigned integer). It is reloadable
and appears in `status`. Place it before any TOML table headers:

```toml
shutdown_timeout_ms = 5000
```

The timer begins when the daemon handles a stop signal, accepts a control
shutdown request, or starts cleanup after a critical task failure. Response
flush, route retractions, the sequence checkpoint, Linux route/rule cleanup and
service completion share that single deadline. Expiry logs the unfinished
stage, cancels pending router/service tasks and exits nonzero. A supervisor's
forced-stop timeout should leave room beyond this budget.

`shutdown_policy = "clear"` is the default: SIGINT, SIGTERM and the control
shutdown command retract local origins and remove owned routes/rules. Set
`shutdown_policy = "retain"` to checkpoint the sequence and leave forwarding
state in place without sending deliberate origin retractions. Critical service
failures also retain forwarding state and exit nonzero. SIGKILL cannot run any
cleanup. The policy is reloadable.

`restart_recovery_seconds = 240` sets the startup FIB recovery window (0 disables
it; maximum 86400; changing it requires a restart). Before processing snapshots,
the daemon adopts eligible finite routes on configured interfaces in its owned
protocol and export tables, including automatic source tables and their rules.
The protocol RIB starts empty: retained routes are never advertised as learned
routes. A newly selected finite route replaces the old entry; unconfirmed entries
are removed on expiry by the two-second exporter reconciliation loop. Explicit
export or import-policy changes revoke recovery; excluded interfaces lose retained routes.

The adjacent `<state_file>.fib-recovery.json` journal records per-route deadlines
using boot time and namespace identity. Repeated crashes do not extend an
unconfirmed route's deadline. Keep this journal across daemon restarts together
with the state file. A corrupt/unwritable journal fails startup instead of silently
resetting the window. IPv4 and IPv6 use the same policy. Expiry requires the daemon
to run; if it never restarts, an external supervisor must retire its resources.
This is local forwarding retention, not a wire-protocol graceful-restart extension;
remote peers still apply normal Babel timers.

Recovery also records the startup export/import scope. A changed scope rejects
old entries conservatively because kernel routes do not retain their full Babel
admission context. Rejected identities keep expired deadlines until cleanup, so
a second crash cannot restore their eligibility. After a live scope change, the
next restart conservatively skips retention once, even for freshly learned routes.
An announcement-only policy change does not invalidate forwarding recovery.

Optional `[limits]` controls global neighbors, global candidates, and candidates
per neighbor. It uses built-in defaults when omitted and requires a restart to
change. See [Capacity](capacity.md) for all defaults and overload behavior.

## Interface rules

Use an explicit top-level `interfaces = []` to run with no Babel interfaces.
Reload the interface rules to attach links or detach the last one.

Interface rules are evaluated in file order and the first matching rule owns
the interface. Exact names, `*`, and `?` patterns are supported. An unmatched
interface is not enabled; a rule with no current matches remains valid so that
the interface supervisor can attach future devices.

Only structured `[[interfaces]]` rules are accepted. Metric overrides belong
to the matching rule under `[interfaces.metric]`.

```toml
[[interfaces]]
match = ["tun-special-*"]
link_type = "tunnel"
hello_interval_ms = 1000

[[interfaces]]
match = ["tun-*", "wg*"]
link_type = "tunnel"
```

There is no cross-rule merge or inheritance. Resolution is:

```text
explicit interface value > link_type preset > common built-in default
```

`link_type` affects only the default metric and split-horizon behaviour:

| `link_type` | Metric preset | Split horizon |
|---|---|---|
| `wired` (default) | RFC 8966 wired: cost 96, 2 of 3 Hellos | enabled |
| `wireless` | RFC 8966 ETX, window 6 | disabled |
| `tunnel` | RFC 9616 RTT over the wired preset | enabled |

The RTT preset probes every 2000 ms, uses per-sample EMA alpha 0.836, maps 10–120 ms
to a maximum penalty of 150, and uses the wired preset as its base. An explicit
`[interfaces.metric]` table replaces the complete metric preset; it is never
deep-merged. Set `half_life_ms` to opt into elapsed-time smoothing instead.
`split_horizon` may also be set explicitly.

`control_transport = "ipv6"` (default) uses IPv6 link-local multicast;
`"ipv4"` uses multicast 224.0.0.111 with an IPv4 interface address. IPv4 mode
works without IPv6. A configuration reload that changes the control family
reattaches the interface and acquires fresh neighbors. Metric/timing changes
remain live; MAC-key changes also reattach the affected interface.
This is separate from `ipv4_next_hop`, which controls announced route next hops.
On IPv4 control links, an IPv6 route or IPv4-via-IPv6 announcement requires an
explicit local IPv6 link-local next hop; otherwise that announcement is retracted.

The common Hello interval is 4000 ms. The Update interval defaults to four
times the effective Hello interval, so it is 16000 ms unless Hello is
overridden. `hello_interval_ms` and `update_interval_ms` accept nonzero
multiples of 10 up to 655350 ms. IHU uses three times the effective Hello
interval and is not separately configurable.

The `interfaces` control command reports the resolved metric, Hello and Update
intervals, and split-horizon value for every attached interface, in addition to
its live MTU and payload budget.

## Metrics and route selection

Use `[interfaces.metric]` immediately after the interface rule it configures.
An explicit table replaces that rule's entire metric preset. For example:

```toml
[[interfaces]]
match = ["tun0"]
link_type = "tunnel"

[interfaces.metric]
type = "rtt"
probe_interval_ms = 2000
min_rtt_ms = 10
max_rtt_ms = 120
max_penalty = 150
# half_life_ms = 6000 # optional elapsed-time smoothing instead of sample EMA

[interfaces.metric.base]
type = "wired"
```

RTT extends a wired or ETX base. Its default per-sample EMA weight is 0.836;
setting `half_life_ms` explicitly selects elapsed-time smoothing. Timestamp
exchange is compatible with peers without the extension, where routing uses
the base metric. Each adjacency has its own samples; the resulting link cost
is shared by routes learned through that neighbor. ETX uses `type = "etx"` with
an optional `window` in 1..=16, default 6.

The daemon-wide route-switch policy is independent of link-cost smoothing:

```toml
[route_selection]
switch_margin_percent = 5
switch_margin_metric = 8
better_for_ms = 8000
```

Once a path has remained selected for a full dwell interval, an alternative
must beat both margins for the full `better_for_ms` interval. Falling below
either margin or choosing a different alternative resets that interval.
Recovery of the current path by the same margins from its worst metric during the pending switch also resets it. Initial
discovery and loss of the selected candidate bypass the delay. These settings
require a restart. [Architecture](../development/architecture.md#route-selection-and-export)
explains how metric observations, selection and route export fit together.

## Router identity and restart state

`state_file` stores the Router-ID and `resume_seqno`, the 16-bit origin sequence
to use on the next start. An explicit `router_id` takes precedence. Give each
daemon its own state file. Changes to either setting require a restart.

The daemon reserves sequence numbers in blocks of 32. At startup and on the last
number of each block, a background writer saves the following restart point.
Hello packets and periodic route advertisements do not advance the origin
sequence or write this file. SIGINT, SIGTERM and control shutdown save the
current sequence plus one, modulo 65536. The final checkpoint runs concurrently
with network cleanup and has a one-second limit inside the total shutdown budget.

Advertisements continue during slow or failed writes. The writer coalesces
pending reservations and retries failures after five seconds. A crash before
a reservation becomes durable can reuse a sequence already seen by peers.
If the stored history is stale or missing, recovery can take minutes. A freshly
generated Router-ID must be saved once before use. Configured IDs and existing
IDs can start routing while the reservation is written.

Version 1 and 2 checkpoints resume at the saved sequence plus one. Older files
containing only an identity start with a random sequence. Losing the whole
file also loses the identity unless `router_id` is configured. The new format
is version 3. Older daemons such as v0.8.2 reject it on downgrade.
See [Architecture](../development/architecture.md#persistence-and-failure).

## Cleanup after an interrupted exit

Startup reconciles from an empty RIB and continues retrying export failures
periodically. It enumerates IPv4/IPv6 routes and policy rules carrying the
configured `export.protocol` across all tables in the current network namespace,
including tables no longer present in `export.views`. Obsolete entries are
removed; currently desired source rules are retained or recreated. Changing
`manage_rules` to false also removes leftover rules owned by this protocol.

The ownership token is the namespace plus `export.protocol`. Other protocols
and namespaces are untouched. Changing either token on restart does not clean
the previous ownership scope automatically. Every manager must use its own
protocol number within a namespace, including an external policy-rule manager.

## IPv4 next-hop policy

Each `[[interfaces]]` accepts `ipv4_next_hop = "auto"` (default), `"ipv4"`,
or `"ipv6"`, independently of link type. `auto` follows RFC 9229's compatibility
recommendation: use ordinary IPv4 with an explicit usable interface IPv4 address,
otherwise use an IPv6 next hop. Multiple usable IPv4 addresses are ordered
numerically for deterministic selection. Loopback, multicast, broadcast and
unspecified IPv4 addresses are excluded.

`ipv4` never silently falls back. Without a usable IPv4 address it retracts IPv4
advertisements on that interface while IPv6 continues. `ipv6` always uses RFC
9229, even on numbered interfaces. Control traffic uses the separately configured `control_transport`.
These policies select outbound advertisements; they do not filter inbound forms.

The runtime refreshes addresses every two seconds without discarding neighbors
or the RIB. Address changes and policy reloads trigger updated advertisements.
Status reports the configured mode, effective mode (`ipv4`, `ipv6`, `unavailable`)
and the chosen IPv4 next-hop address. UDP loss can delay remote observation until
a later update; the local mode is not a remote delivery acknowledgement.

## Authentication and source-specific routing

See [MAC](mac.md) for per-interface `[interfaces.mac]`, key files and rotation,
and [SADR](sadr.md) for automatic/explicit source tables and rule priorities.
