use anyhow::{Result, anyhow};
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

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

pub fn detect_local_ipv4() -> Result<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    // Does not send any packets; asks OS routing table for primary outbound interface.
    socket.connect("8.8.8.8:80")?;
    match socket.local_addr()?.ip() {
        std::net::IpAddr::V4(ip) => Ok(ip),
        _ => Err(anyhow!("could not detect local IPv4 address")),
    }
}

pub async fn scan_local_subnet(ports: &[u16]) -> Result<(String, Vec<DiscoveredSsh>)> {
    let local_ip = detect_local_ipv4()?;
    let [a, b, c, _] = local_ip.octets();
    let subnet_label = format!("{a}.{b}.{c}.0/24");

    let ips: Vec<Ipv4Addr> = (1..=254).map(|d| Ipv4Addr::new(a, b, c, d)).collect();
    let found = scan_targets(&ips, ports, Duration::from_millis(350)).await;
    Ok((subnet_label, found))
}

pub async fn scan_targets(
    ips: &[Ipv4Addr],
    ports: &[u16],
    connect_timeout: Duration,
) -> Vec<DiscoveredSsh> {
    let sem = Arc::new(Semaphore::new(128));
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
    let banner = match tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await
    {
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
