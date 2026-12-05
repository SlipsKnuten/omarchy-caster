//! Google Cast discovery, independent of UI and capture backend.
use crate::storage::{self, Directory};
use anyhow::Result;
pub use caster_core::Receiver;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How long a receiver stays listed after it was last seen. Multicast over
/// Wi-Fi drops packets, and a TV can miss every query in one scan; Cast
/// senders keep receivers until they expire or say goodbye.
const MEMORY: Duration = Duration::from_secs(10 * 60);
const MEMORY_FILE: &str = "receivers-seen.json";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Seen {
    receiver: Receiver,
    /// mDNS instance name, to recognise its goodbye.
    instance: String,
    /// Unix time in seconds.
    seen: u64,
}

/// What one scan observed.
#[derive(Default)]
struct Scan {
    found: Vec<Seen>,
    /// Instances that announced they are leaving.
    gone: BTreeSet<String>,
}

pub struct GoogleCastDiscovery;

impl caster_core::adapters::ReceiverDiscovery for GoogleCastDiscovery {
    fn id(&self) -> &'static str {
        "google-cast-mdns"
    }

    fn discover(&self) -> caster_core::adapters::AdapterResult<Vec<Receiver>> {
        receivers().map_err(|error| {
            caster_core::adapters::AdapterError::new("receiver.discovery", format!("{error:#}"))
        })
    }
}

const CAST_SERVICE: &str = "_googlecast._tcp.local.";

/// Receivers seen now or recently, sorted by name.
pub fn receivers() -> Result<Vec<Receiver>> {
    let path = storage::directory(Directory::Runtime)?.join(MEMORY_FILE);
    let previous: Vec<Seen> = if path.exists() {
        storage::read(&path).unwrap_or_default()
    } else {
        Vec::new()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let remembered = merge(previous, scan(now)?, now);
    storage::write(&path, &remembered)?;
    Ok(remembered.into_iter().map(|seen| seen.receiver).collect())
}

/// Combine a scan with what earlier scans saw: fresh sightings replace old
/// ones, goodbyes and expired entries drop out.
fn merge(previous: Vec<Seen>, scan: Scan, now: u64) -> Vec<Seen> {
    let mut by_id: BTreeMap<String, Seen> = previous
        .into_iter()
        .filter(|seen| now.saturating_sub(seen.seen) <= MEMORY.as_secs())
        .filter(|seen| !scan.gone.contains(&seen.instance))
        .map(|seen| (seen.receiver.id.clone(), seen))
        .collect();
    for seen in scan.found {
        by_id.insert(seen.receiver.id.clone(), seen);
    }
    let mut result: Vec<Seen> = by_id.into_values().collect();
    result.sort_by_key(|seen| seen.receiver.name.to_lowercase());
    result
}

fn scan(now: u64) -> Result<Scan> {
    let daemon = ServiceDaemon::new()?;
    let events = daemon.browse(CAST_SERVICE)?;
    let end = Instant::now() + Duration::from_secs(4);
    let mut found = BTreeMap::new();
    let mut gone = BTreeSet::new();
    while Instant::now() < end {
        match events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                // Prefer IPv4 on the LAN; scoped IPv6 needs interface-aware endpoints.
                let host = info
                    .get_addresses()
                    .iter()
                    .filter(|a| a.is_ipv4())
                    .min()
                    .map(ToString::to_string);
                if let (Some(host), Some(id)) = (host, info.get_property_val_str("id")) {
                    gone.remove(info.get_fullname());
                    let receiver = Receiver {
                        id: id.to_owned(),
                        name: info
                            .get_property_val_str("fn")
                            .unwrap_or(info.get_fullname())
                            .to_owned(),
                        host,
                        port: info.get_port(),
                        model: info
                            .get_property_val_str("md")
                            .unwrap_or("Unknown")
                            .to_owned(),
                    };
                    found.insert(
                        id.to_owned(),
                        Seen {
                            receiver,
                            instance: info.get_fullname().to_owned(),
                            seen: now,
                        },
                    );
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, instance)) => {
                found.retain(|_, seen: &mut Seen| seen.instance != instance);
                gone.insert(instance);
            }
            Err(_) => break,
            _ => {}
        }
    }
    let _ = daemon.stop_browse(CAST_SERVICE);
    let _ = daemon.shutdown();
    Ok(Scan {
        found: found.into_values().collect(),
        gone,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: &str, name: &str, at: u64) -> Seen {
        Seen {
            receiver: Receiver {
                id: id.into(),
                name: name.into(),
                host: "192.168.1.78".into(),
                port: 8009,
                model: "4K Google TV Stick".into(),
            },
            instance: format!("{id}._googlecast._tcp.local."),
            seen: at,
        }
    }

    #[test]
    fn a_missed_scan_keeps_recent_receivers() {
        let kept = merge(
            vec![seen("tv", "Family room TV", 1_000)],
            Scan::default(),
            1_060,
        );
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn receivers_expire_after_the_memory_window() {
        let gone = merge(
            vec![seen("tv", "Family room TV", 1_000)],
            Scan::default(),
            1_000 + MEMORY.as_secs() + 1,
        );
        assert!(gone.is_empty());
    }

    #[test]
    fn goodbyes_remove_receivers_at_once() {
        let mut scan = Scan::default();
        scan.gone.insert("tv._googlecast._tcp.local.".into());
        assert!(merge(vec![seen("tv", "Family room TV", 1_000)], scan, 1_001).is_empty());
    }

    #[test]
    fn fresh_sightings_replace_old_details() {
        let mut moved = seen("tv", "Family room TV", 2_000);
        moved.receiver.host = "192.168.1.90".into();
        let scan = Scan {
            found: vec![moved, seen("b", "Bedroom", 2_000)],
            gone: BTreeSet::new(),
        };
        let merged = merge(vec![seen("tv", "Family room TV", 1_000)], scan, 2_000);
        let names: Vec<_> = merged.iter().map(|s| s.receiver.name.as_str()).collect();
        assert_eq!(names, ["Bedroom", "Family room TV"]);
        assert_eq!(merged[1].receiver.host, "192.168.1.90");
        assert_eq!(merged[1].seen, 2_000);
    }
}
