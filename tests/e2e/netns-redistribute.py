#!/usr/bin/env python3
"""Origin lifecycle and anycast failover through a former local origin."""
import importlib.util
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("rfc_lab", Path(__file__).with_name("netns-rfc-boundaries.py"))
rfc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rfc)


def main(daemon):
    with rfc.Lab(daemon, "redistribute", 3) as lab:
        lab.link(0, 1, right="lan0")
        lab.link(1, 2, left="lan1")
        service4 = "198.51.100.53/32"
        service6 = "2001:db8:53::1/128"
        blocked = "198.51.100.54/32"
        section = '[[redistribute]]\ninterfaces = ["svc", "missing"]\n'
        policy = f'''[[policy.announce.rules]]
action = "deny"
locally_originated = true
destination = {{ prefix = "{blocked}", match = "exact" }}
'''

        def create(node):
            lab.ip(node, "link", "add", "svc", "type", "dummy")
            lab.ip(node, "link", "set", "svc", "up")
            lab.ip(node, "addr", "add", "198.51.100.53/24", "dev", "svc", "noprefixroute")
            lab.ip(node, "-6", "addr", "add", "2001:db8:53::1/64", "dev", "svc", "nodad", "noprefixroute")

        def routes(node=0):
            return {r["destination"]: r for r in lab.control(node, "routes")["routes"]}

        def both():
            current = routes()
            return service4 in current and service6 in current

        def neither():
            current = routes()
            return service4 not in current and service6 not in current

        def ping():
            return lab.exec(0, "ping", "-n", "-c", "1", "-W", "1", "-I", "198.51.100.1",
                            "198.51.100.53", check=False).returncode == 0

        def reload(extra):
            path.write_text(base + extra)
            lab.control(1, "reload")

        create(1)
        lab.ip(1, "addr", "add", blocked, "dev", "svc")
        lab.ip(0, "addr", "add", "198.51.100.1/32", "dev", "lo")
        for node in range(3):
            lab.ip(node, "rule", "add", "priority", "1000", "lookup", "201")
            lab.config(node, origin=node == 0)
            if node:
                with (lab.root / f"{node}.toml").open("a") as config:
                    config.write(policy + section)
            lab.start(node)
        path = lab.root / "1.toml"
        base = path.read_text().removesuffix(section)

        lab.wait("startup-hosts-only", lambda: both() and ping())
        assert set(routes()) == {service4, service6}, routes()
        assert {i["name"] for i in lab.control(1, "interfaces")} == {"lan0", "lan1"}
        lab.ip(1, "link", "set", "svc", "down")
        lab.wait("interface-down", neither)
        lab.ip(1, "link", "set", "svc", "up")
        lab.wait("interface-up", lambda: service4 in routes())
        lab.ip(1, "link", "del", "svc")
        lab.wait("missing-interface", neither)
        create(1)
        lab.wait("recreated-interface", both)

        reload("")
        lab.wait("reload-removes-redistribution", neither)
        reload(section)
        lab.wait("reload-restores-redistribution", both)
        normal = routes()[service4]["metric"]

        def set_metrics(v4, v6):
            lab.ip(1, "addr", "replace", "198.51.100.53/24", "dev", "svc",
                   "metric", str(v4), "noprefixroute")
            lab.ip(1, "-6", "addr", "replace", "2001:db8:53::1/64", "dev", "svc",
                   "metric", str(v6), "nodad", "noprefixroute")

        def metrics():
            current = routes()
            return tuple(current[p]["metric"] - normal for p in (service4, service6)
                         if p in current)

        set_metrics(1, 2048)
        reload(section + 'metric = "address"\n')
        lab.wait("address-metrics-on-reload", lambda: metrics() == (1, 2048))
        set_metrics(2048, 1)
        lab.wait("live-address-metrics", lambda: metrics() == (2048, 1))
        set_metrics(1, 1)
        lab.wait("address-metrics-recovered", lambda: metrics() == (1, 1))
        reload(section + 'metric = 7\n')
        lab.wait("fixed-metric-ignores-priority", lambda: metrics() == (7, 7))

        reload(section + f'[[origins]]\ndestination = "{service4}"\nmetric = 100\n')
        lab.wait("explicit-origin-wins", lambda: routes()[service4]["metric"] == normal + 100)
        lab.ip(1, "addr", "del", "198.51.100.53/24", "dev", "svc")
        reload(section)
        lab.wait("only-v6-remains", lambda: service4 not in routes() and service6 in routes())
        lab.ip(1, "addr", "add", service4, "dev", "svc", "valid_lft", "5", "preferred_lft", "5")
        lab.wait("leased-address", both)
        lab.wait("lease-expired", lambda: service4 not in routes(), seconds=12)

        lab.ip(1, "addr", "add", service4, "dev", "svc")
        lab.wait("local-origin-back", lambda: both() and ping())
        first = routes()[service4]["router_id"]
        create(2)
        lab.wait("backup-learned", lambda: service4 in routes(1) and service6 in routes(1))
        assert routes()[service4]["router_id"] == first
        lab.ip(1, "link", "del", "svc")
        lab.wait("forward-through-former-origin", lambda: both()
                 and all(route["router_id"] != first for route in routes().values()) and ping())
        lab.ip(2, "link", "del", "svc")
        lab.wait("last-origin-withdrawn", neither)
        create(1)
        lab.wait("recover-after-last-withdrawal", lambda: both() and ping())


if __name__ == "__main__":
    main(str(Path(sys.argv[1]).resolve()))
