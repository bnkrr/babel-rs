//! Build one complete local origin set for startup, reload and address changes.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;

use babel_protocol::RouteKey;
use futures::TryStreamExt;
use netlink_packet_route::address::{AddressAttribute, AddressFlags, AddressMessage, AddressScope};
use netlink_packet_route::link::{LinkAttribute, LinkFlags};

use crate::config::{Config, RedistributionMetric};

pub async fn snapshot(config: &Config) -> Result<Vec<(RouteKey, u16)>, Box<dyn std::error::Error>> {
    let mut origins = BTreeMap::new();
    if !config.redistribute.is_empty() {
        // Use a separate dump socket so this cannot interrupt the exporter's route dumps.
        let (connection, handle, _) = rtnetlink::new_connection()?;
        tokio::spawn(connection);
        let metrics: HashMap<_, _> = config
            .redistribute
            .iter()
            .flat_map(|section| section.interfaces.iter().map(|name| (name, section.metric)))
            .collect();
        let mut links = handle.link().get().execute();
        let mut active = HashMap::new();
        while let Some(link) = links.try_next().await? {
            if link.header.flags.contains(LinkFlags::Up) {
                for attr in &link.attributes {
                    if let LinkAttribute::IfName(name) = attr
                        && let Some(&metric) = metrics.get(name)
                    {
                        active.insert(link.header.index, metric);
                    }
                }
            }
        }
        let mut addresses = handle.address().get().execute();
        while let Some(address) = addresses.try_next().await? {
            if let Some(&policy) = active.get(&address.header.index)
                && let Some((ip, metric)) = address_origin(&address, policy)
            {
                let key = RouteKey::new(ip.into(), None).expect("ordinary host route");
                let best = origins.entry(key).or_insert(metric);
                *best = (*best).min(metric);
            }
        }
    }
    // Explicit origins always win for the same (destination, source).
    for origin in &config.origins {
        origins.insert(origin.key()?, origin.metric);
    }
    Ok(origins.into_iter().collect())
}

fn address_origin(message: &AddressMessage, policy: RedistributionMetric) -> Option<(IpAddr, u16)> {
    if message.header.scope != AddressScope::Universe {
        return None;
    }
    let mut flags = AddressFlags::from_bits_retain(message.header.flags.bits().into());
    let mut local = None;
    let mut address = None;
    let mut priority = 0;
    for attr in &message.attributes {
        match attr {
            AddressAttribute::Flags(value) => flags |= *value,
            AddressAttribute::CacheInfo(info) if info.ifa_valid == 0 => return None,
            AddressAttribute::Local(ip) => local = Some(*ip),
            AddressAttribute::Address(ip) => address = Some(*ip),
            AddressAttribute::RoutePriority(value) => priority = *value,
            _ => {}
        }
    }
    if flags.intersects(AddressFlags::Tentative | AddressFlags::Dadfailed) {
        return None;
    }
    // On point-to-point links IFA_ADDRESS can be the peer, IFA_LOCAL is ours.
    let ip = local.or(address)?;
    if ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() {
        return None;
    }
    // IFA_RT_PRIORITY is a u32. Never wrap a high priority into a preferred route.
    let metric = match policy {
        RedistributionMetric::Fixed(value) => value,
        RedistributionMetric::Address if priority < u32::from(babel_protocol::INFINITY) => {
            priority as u16
        }
        RedistributionMetric::Address => return None,
    };
    match ip {
        IpAddr::V4(v4) if v4.is_link_local() || matches!(v4.octets()[0], 0 | 240..=255) => None,
        IpAddr::V6(v6) if v6.is_unicast_link_local() || v6.to_ipv4_mapped().is_some() => None,
        _ => Some((ip, metric)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netlink_packet_route::address::{AddressHeaderFlags, CacheInfo};

    fn message(value: &str) -> AddressMessage {
        let mut msg = AddressMessage::default();
        msg.attributes
            .push(AddressAttribute::Address(value.parse().unwrap()));
        msg
    }

    fn usable_address(message: &AddressMessage) -> Option<IpAddr> {
        address_origin(message, RedistributionMetric::Address).map(|(ip, _)| ip)
    }

    #[test]
    fn address_priority_is_opt_in_and_must_fit_a_finite_metric() {
        use RedistributionMetric::{Address, Fixed};
        let mut msg = message("192.0.2.1");
        let ip = "192.0.2.1".parse().unwrap();
        assert_eq!(address_origin(&msg, Address), Some((ip, 0)));
        for priority in [1, 2048, 65534, 65535, 65536] {
            msg.attributes
                .push(AddressAttribute::RoutePriority(priority));
            let expected = (priority < 65535).then_some((ip, priority as u16));
            assert_eq!(address_origin(&msg, Address), expected);
            assert_eq!(address_origin(&msg, Fixed(96)), Some((ip, 96)));
            msg.attributes.pop();
        }
    }

    #[test]
    fn only_usable_unicast_addresses() {
        for value in [
            "0.0.0.0",
            "127.0.0.2",
            "169.254.1.2",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:192.0.2.1",
            "fe80::1",
            "ff02::1",
        ] {
            assert_eq!(usable_address(&message(value)), None, "{value}");
        }
        for value in ["10.0.0.1", "fd00::1234", "2001:db8::1234"] {
            let mut msg = message(value);
            assert_eq!(usable_address(&msg), Some(value.parse().unwrap()));
            msg.header.scope = AddressScope::Host;
            assert_eq!(usable_address(&msg), None);
        }
    }

    #[test]
    fn address_flags_lifetime_and_point_to_point_local() {
        let mut msg = message("2001:db8::1");
        let local = "2001:db8::2".parse().unwrap();
        msg.attributes.push(AddressAttribute::Local(local));
        assert_eq!(usable_address(&msg), Some(local));
        msg.header.flags = AddressHeaderFlags::Tentative;
        assert_eq!(usable_address(&msg), None);
        msg.header.flags = AddressHeaderFlags::empty();
        msg.attributes
            .push(AddressAttribute::Flags(AddressFlags::Dadfailed));
        assert_eq!(usable_address(&msg), None);
        msg.attributes.pop();
        msg.attributes
            .push(AddressAttribute::CacheInfo(CacheInfo::default()));
        assert_eq!(usable_address(&msg), None);
    }
}
