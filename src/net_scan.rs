use anyhow::{Result, anyhow};
use std::collections::{BTreeSet, HashSet};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

const LAN_CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const SSH_BANNER_TIMEOUT: Duration = Duration::from_millis(600);
const MAX_CONCURRENT_PROBES: usize = 64;

#[derive(Debug, Clone)]
pub struct DiscoveredSsh {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub banner: Option<String>,
}

pub fn parse_ports(input: &str) -> Vec<u16> {
    let mut set = BTreeSet::new();
    for part in input.split(|c: char| c == ',' || c.is_whitespace() || c == ';') {
        let trimmed = part.trim();
        if let Ok(p) = trimmed.parse::<u16>() {
            if p > 0 {
                set.insert(p);
            }
        }
    }
    if set.is_empty() {
        vec![22]
    } else {
        set.into_iter().collect()
    }
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

fn is_scannable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !is_cgnat(ip)
}

fn is_virtual_or_vpn_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let prefixes = [
        "docker",
        "br-",
        "veth",
        "virbr",
        "cni",
        "flannel",
        "podman",
        "kube",
        "lxc",
        "lxd",
        "tailscale",
        "wg",
        "utun",
        "tun",
        "tap",
        "zt",
        "vboxnet",
        "vmnet",
    ];
    if prefixes.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    let substrings = [
        "cloudflare",
        "warp",
        "vethernet (wsl",
        "vethernet (default switch",
    ];
    substrings.iter().any(|s| lower.contains(s))
}

fn subnet_hosts(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<(String, Vec<Ipv4Addr>)> {
    let mask_u32 = u32::from(netmask);
    let prefix = mask_u32.leading_ones();
    // Skip /32 point-to-point tunnels (e.g. Cloudflare WARP, Tailscale), /31, and invalid masks.
    if prefix == 0 || prefix >= 31 {
        return None;
    }

    if prefix >= 24 {
        let network = u32::from(ip) & mask_u32;
        let broadcast = network | !mask_u32;
        if broadcast <= network + 1 {
            return None;
        }
        let hosts = ((network + 1)..broadcast).map(Ipv4Addr::from).collect();
        let label = format!("{}/{prefix}", Ipv4Addr::from(network));
        Some((label, hosts))
    } else {
        // For larger networks (/16, /20, /22, etc.), scan the local /24 around this host.
        let [a, b, c, _] = ip.octets();
        let hosts = (1..=254).map(|d| Ipv4Addr::new(a, b, c, d)).collect();
        let label = format!("{a}.{b}.{c}.0/24");
        Some((label, hosts))
    }
}

pub fn detect_local_ipv4() -> Result<Ipv4Addr> {
    // Prefer private-LAN probe targets first so a VPN default route (e.g. Cloudflare WARP)
    // or offline internet does not hijack or fail local IP detection.
    for target in ["192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80", "8.8.8.8:80"] {
        if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
            if socket.connect(target).is_ok() {
                if let Ok(addr) = socket.local_addr() {
                    if let std::net::IpAddr::V4(ip) = addr.ip() {
                        if is_scannable_ipv4(ip) {
                            return Ok(ip);
                        }
                    }
                }
            }
        }
    }
    Err(anyhow!("could not detect local IPv4 address"))
}

pub fn discover_local_subnets() -> Result<Vec<(String, Vec<Ipv4Addr>)>> {
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut seen_labels = HashSet::new();

    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if !is_scannable_ipv4(v4.ip) {
                    continue;
                }
                if let Some((label, hosts)) = subnet_hosts(v4.ip, v4.netmask) {
                    if !seen_labels.insert(label.clone()) {
                        continue;
                    }
                    if is_virtual_or_vpn_interface(&iface.name) {
                        secondary.push((label, hosts));
                    } else {
                        primary.push((label, hosts));
                    }
                }
            }
        }
    }

    if !primary.is_empty() {
        return Ok(primary);
    }
    if !secondary.is_empty() {
        return Ok(secondary);
    }

    // Fallback if interface enumeration returned nothing usable.
    let local_ip = detect_local_ipv4()?;
    let [a, b, c, _] = local_ip.octets();
    let label = format!("{a}.{b}.{c}.0/24");
    let hosts = (1..=254).map(|d| Ipv4Addr::new(a, b, c, d)).collect();
    Ok(vec![(label, hosts)])
}

fn parse_proc_net_arp(content: &str) -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // Skip incomplete entries (flags == 0x0 or all-zero MAC)
        if cols[2] == "0x0" || cols[3] == "00:00:00:00:00:00" {
            continue;
        }
        if let Ok(ip) = cols[0].parse::<Ipv4Addr>() {
            if is_scannable_ipv4(ip) {
                ips.push(ip);
            }
        }
    }
    ips
}

fn read_arp_neighbors() -> Vec<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/proc/net/arp") {
            return parse_proc_net_arp(&content);
        }
    }
    Vec::new()
}

pub async fn scan_local_subnet(ports: &[u16]) -> Result<(String, Vec<DiscoveredSsh>)> {
    let subnets = discover_local_subnets()?;
    let subnet_label = subnets
        .iter()
        .map(|(label, _)| label.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    let mut targets = BTreeSet::new();
    for (_, hosts) in subnets {
        targets.extend(hosts);
    }
    targets.extend(read_arp_neighbors());

    let ips: Vec<Ipv4Addr> = targets.into_iter().collect();
    let found = scan_targets(&ips, ports, LAN_CONNECT_TIMEOUT).await;
    Ok((subnet_label, found))
}

pub async fn scan_targets(
    ips: &[Ipv4Addr],
    ports: &[u16],
    connect_timeout: Duration,
) -> Vec<DiscoveredSsh> {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES));
    let mut handles = Vec::with_capacity(ips.len() * ports.len());

    for &ip in ips {
        for &port in ports {
            let permit_sem = sem.clone();
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                probe_ssh(ip, port, connect_timeout).await
            }));
        }
    }

    let mut results = Vec::new();
    for handle in handles {
        if let Ok(Some(found)) = handle.await {
            results.push(found);
        }
    }

    results.sort_by_key(|r| (r.ip, r.port));
    results
}

async fn probe_ssh(ip: Ipv4Addr, port: u16, connect_timeout: Duration) -> Option<DiscoveredSsh> {
    let addr = SocketAddr::from((ip, port));
    let mut stream = tokio::time::timeout(connect_timeout, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;

    // Try reading the SSH banner briefly (SSH servers send "SSH-2.0-..." immediately on connect).
    let mut buf = [0u8; 128];
    let banner = match tokio::time::timeout(SSH_BANNER_TIMEOUT, stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => {
            let text = String::from_utf8_lossy(&buf[..n]);
            let first_line = text.lines().next().unwrap_or("").trim().to_string();
            if first_line.is_empty() {
                None
            } else {
                Some(first_line)
            }
        }
        _ => None,
    };

    Some(DiscoveredSsh { ip, port, banner })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[test]
    fn parses_ports_with_defaults_and_dedup() {
        assert_eq!(parse_ports(""), vec![22]);
        assert_eq!(parse_ports("22, 2222, 22, abc, 2200"), vec![22, 2200, 2222]);
    }

    #[test]
    fn subnet_hosts_handles_masks_and_skips_p2p_tunnels() {
        // /32 tunnel (like Cloudflare WARP or Tailscale) must be skipped
        assert!(subnet_hosts(Ipv4Addr::new(172, 16, 0, 2), Ipv4Addr::new(255, 255, 255, 255)).is_none());

        // /24 LAN
        let (label, hosts) =
            subnet_hosts(Ipv4Addr::new(192, 168, 2, 55), Ipv4Addr::new(255, 255, 255, 0)).unwrap();
        assert_eq!(label, "192.168.2.0/24");
        assert_eq!(hosts.len(), 254);
        assert_eq!(hosts[0], Ipv4Addr::new(192, 168, 2, 1));
        assert_eq!(*hosts.last().unwrap(), Ipv4Addr::new(192, 168, 2, 254));

        // /25 subnet
        let (label25, hosts25) =
            subnet_hosts(Ipv4Addr::new(192, 168, 2, 200), Ipv4Addr::new(255, 255, 255, 128)).unwrap();
        assert_eq!(label25, "192.168.2.128/25");
        assert_eq!(hosts25.len(), 126);
        assert_eq!(hosts25[0], Ipv4Addr::new(192, 168, 2, 129));
        assert_eq!(*hosts25.last().unwrap(), Ipv4Addr::new(192, 168, 2, 254));

        // /16 network falls back to local /24
        let (label16, hosts16) =
            subnet_hosts(Ipv4Addr::new(10, 42, 7, 15), Ipv4Addr::new(255, 255, 0, 0)).unwrap();
        assert_eq!(label16, "10.42.7.0/24");
        assert_eq!(hosts16.len(), 254);
    }

    #[test]
    fn filters_vpn_and_virtual_interfaces() {
        assert!(is_virtual_or_vpn_interface("CloudflareWARP"));
        assert!(is_virtual_or_vpn_interface("tailscale0"));
        assert!(is_virtual_or_vpn_interface("docker0"));
        assert!(is_virtual_or_vpn_interface("wg0"));
        assert!(is_virtual_or_vpn_interface("vEthernet (WSL (Hyper-V firewall))"));

        assert!(!is_virtual_or_vpn_interface("wlan0"));
        assert!(!is_virtual_or_vpn_interface("eth0"));
        assert!(!is_virtual_or_vpn_interface("en0"));
        assert!(!is_virtual_or_vpn_interface("Wi-Fi"));
        assert!(!is_virtual_or_vpn_interface("Ethernet"));
    }

    #[test]
    fn parses_linux_arp_table_entries() {
        let sample = "\
IP address       HW type     Flags       HW address            Mask     Device
192.168.2.27     0x1         0x2         22:15:5c:05:1c:9a     *        wlan0
192.168.2.99     0x1         0x0         00:00:00:00:00:00     *        wlan0
127.0.0.1        0x1         0x2         00:00:00:00:00:01     *        lo
192.168.2.1      0x1         0x2         84:93:b2:a7:b5:31     *        wlan0
";
        let ips = parse_proc_net_arp(sample);
        assert_eq!(
            ips,
            vec![Ipv4Addr::new(192, 168, 2, 27), Ipv4Addr::new(192, 168, 2, 1)]
        );
    }

    #[tokio::test]
    async fn detects_local_mock_ssh_banner_fast() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let _ = sock.write_all(b"SSH-2.0-OpenSSH_Test\r\n").await;
            }
        });

        let found = scan_targets(
            &[Ipv4Addr::LOCALHOST],
            &[port],
            Duration::from_millis(300),
        )
        .await;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].port, port);
        assert_eq!(found[0].banner.as_deref(), Some("SSH-2.0-OpenSSH_Test"));
    }
}
