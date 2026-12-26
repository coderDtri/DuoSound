//! Smart network interface ranking (filters out virtual adapters like vgate0/WSL),
//! Windows Firewall rule checks + elevated Private/Public rule creation,
//! and dual discovery broadcasting (mDNS-SD + UDP LAN beacon fallback).

use crate::protocol::{DiscoveryBeacon, DEFAULT_BEACON_PORT};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCandidate {
    pub name: String,
    pub description: String,
    pub ip: Ipv4Addr,
    pub prefix_len: u8,
    pub is_wifi: bool,
    pub has_gateway: bool,
    pub is_virtual: bool,
    pub score: i32,
}

/// Returns true if the adapter name/description looks like a virtual/tunnel interface
/// that phones/tablets on the Wi-Fi hotspot cannot reach.
pub fn is_virtual_adapter(name: &str, description: &str) -> bool {
    let combined = format!("{} {}", name, description).to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "vgate",
        "vethernet",
        "wsl",
        "hyper-v",
        "virtualbox",
        "vmware",
        "docker",
        "vbox",
        "tailscale",
        "zerotier",
        "wireguard",
        "wintun",
        "tap-",
        "tun",
        "loopback",
        "bluetooth",
        "pseudo",
        "teredo",
        "isatap",
    ];
    PATTERNS.iter().any(|p| combined.contains(p))
}

/// Computes priority score so real Wi-Fi/Ethernet LAN IPs always rank ahead of virtual/link-local IPs.
pub fn score_adapter(ip: Ipv4Addr, is_wifi: bool, has_gateway: bool, is_virtual: bool) -> i32 {
    if ip.is_loopback() || ip.is_unspecified() {
        return -1000;
    }
    let octets = ip.octets();
    let is_link_local = octets[0] == 169 && octets[1] == 254;
    let is_private_lan = octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168);

    let mut score = 0;
    if is_wifi {
        score += 50;
    }
    if has_gateway {
        score += 40;
    }
    if is_private_lan {
        score += 20;
    }
    if is_link_local {
        score -= 80;
    }
    if is_virtual {
        score -= 100;
    }
    score
}

/// Compute directed subnet broadcast IPv4 address for a given IP and prefix length.
pub fn directed_broadcast(ip: Ipv4Addr, prefix_len: u8) -> Ipv4Addr {
    if prefix_len == 0 || prefix_len >= 32 {
        return Ipv4Addr::BROADCAST;
    }
    let mask = u32::MAX << (32 - prefix_len);
    let bcast = u32::from(ip) | !mask;
    Ipv4Addr::from(bcast)
}

#[cfg(windows)]
pub fn list_adapters() -> Vec<AdapterCandidate> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    const IF_TYPE_IEEE80211: u32 = 71;

    let mut out = Vec::new();
    let mut buf_len: u32 = 32 * 1024;
    // Use u64 backing buffer to guarantee 8-byte alignment for IP_ADAPTER_ADDRESSES_LH
    let mut buf: Vec<u64> = vec![0u64; (buf_len as usize).div_ceil(8)];

    unsafe {
        let mut rc = GetAdaptersAddresses(
            AF_INET.0 as u32,
            GAA_FLAG_INCLUDE_GATEWAYS,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if rc == 111 /* ERROR_BUFFER_OVERFLOW */ {
            buf.resize((buf_len as usize).div_ceil(8), 0);
            rc = GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
        }
        if rc != 0 {
            return out;
        }

        let mut curr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !curr.is_null() {
            let adapter = &*curr;
            if adapter.OperStatus == IfOperStatusUp {
                let name = adapter.FriendlyName.to_string().unwrap_or_default();
                let desc = adapter.Description.to_string().unwrap_or_default();
                let is_wifi = adapter.IfType == IF_TYPE_IEEE80211;
                let has_gateway = !adapter.FirstGatewayAddress.is_null();
                let is_virtual = is_virtual_adapter(&name, &desc);

                let mut uni = adapter.FirstUnicastAddress;
                while !uni.is_null() {
                    let u = &*uni;
                    let sa = u.Address.lpSockaddr;
                    if !sa.is_null() && (*sa).sa_family == AF_INET {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let raw = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                        let ip = Ipv4Addr::from(raw);
                        if !ip.is_loopback() && !ip.is_unspecified() {
                            let prefix_len = u.OnLinkPrefixLength;
                            let score = score_adapter(ip, is_wifi, has_gateway, is_virtual);
                            out.push(AdapterCandidate {
                                name: name.clone(),
                                description: desc.clone(),
                                ip,
                                prefix_len,
                                is_wifi,
                                has_gateway,
                                is_virtual,
                                score,
                            });
                        }
                    }
                    uni = u.Next;
                }
            }
            curr = adapter.Next;
        }
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
    out
}

#[cfg(not(windows))]
pub fn list_adapters() -> Vec<AdapterCandidate> {
    let ip = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("10.255.255.255:1")?;
            s.local_addr()
        })
        .ok()
        .and_then(|a| match a.ip() {
            std::net::IpAddr::V4(v4) => Some(v4),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::LOCALHOST);
    vec![AdapterCandidate {
        name: "Default".to_string(),
        description: "Primary Interface".to_string(),
        ip,
        prefix_len: 24,
        is_wifi: true,
        has_gateway: true,
        is_virtual: false,
        score: score_adapter(ip, true, true, false),
    }]
}

pub fn preferred_lan_adapter() -> Option<AdapterCandidate> {
    list_adapters().into_iter().find(|a| !a.is_virtual && a.score > 0)
        .or_else(|| list_adapters().into_iter().next())
}

pub fn preferred_lan_ip() -> Ipv4Addr {
    preferred_lan_adapter()
        .map(|a| a.ip)
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallStatus {
    Configured,
    Missing,
    Unknown(String),
}

#[cfg(windows)]
fn system_netsh_path() -> std::path::PathBuf {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    std::path::PathBuf::from(sys_root).join("System32").join("netsh.exe")
}

/// Checks whether inbound Windows Firewall rules exist for DuoSound v2.
#[cfg(windows)]
pub fn check_firewall_rules(tcp_port: u16, udp_port: u16) -> FirewallStatus {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let netsh = system_netsh_path();

    let output = Command::new(&netsh)
        .args(["advfirewall", "firewall", "show", "rule", "name=DuoSound v2 TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let tcp_port_str = tcp_port.to_string();
    let udp_port_str = udp_port.to_string();
    let tcp_ok = match output {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            o.status.success() && text.lines().any(|l| l.trim().ends_with(&tcp_port_str))
        }
        Err(e) => return FirewallStatus::Unknown(e.to_string()),
    };
    let udp_ok = Command::new(&netsh)
        .args(["advfirewall", "firewall", "show", "rule", "name=DuoSound v2 UDP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            o.status.success() && text.lines().any(|l| l.trim().ends_with(&udp_port_str))
        })
        .unwrap_or(false);

    if tcp_ok && udp_ok {
        FirewallStatus::Configured
    } else {
        FirewallStatus::Missing
    }
}

#[cfg(not(windows))]
pub fn check_firewall_rules(_tcp_port: u16, _udp_port: u16) -> FirewallStatus {
    FirewallStatus::Unknown("non-Windows platform".to_string())
}

/// Builds the netsh rule arguments (NO shell / cmd.exe interpolation) allowing BOTH
/// Private and Public profiles (mobile hotspots often classify Wi-Fi as Public).
pub fn firewall_fix_script(exe_path: &str, tcp_port: u16, udp_port: u16, beacon_port: u16) -> String {
    let safe_exe = exe_path.replace(['"', '%', '&', '|', '^', '<', '>'], "");
    format!(
        "advfirewall firewall add rule name=\"DuoSound v2 TCP\" dir=in action=allow protocol=TCP localport={tcp_port} profile=private,public program=\"{safe_exe}\" enable=yes | \
         advfirewall firewall add rule name=\"DuoSound v2 UDP\" dir=in action=allow protocol=UDP localport={udp_port} profile=private,public program=\"{safe_exe}\" enable=yes | \
         advfirewall firewall add rule name=\"DuoSound v2 Beacon\" dir=in action=allow protocol=UDP localport={beacon_port} profile=private,public program=\"{safe_exe}\" enable=yes"
    )
}

/// Elevates the absolute System32\netsh.exe directly (NO cmd.exe shell) ONLY on explicit user click.
#[cfg(windows)]
pub fn request_firewall_fix(tcp_port: u16, udp_port: u16, beacon_port: u16) -> anyhow::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe()?;
    let exe_str = exe.to_string_lossy().replace('"', "");
    let netsh = system_netsh_path();
    let netsh_w: Vec<u16> = format!("{}\0", netsh.to_string_lossy()).encode_utf16().collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();

    let rules = [
        format!("advfirewall firewall add rule name=\"DuoSound v2 TCP\" dir=in action=allow protocol=TCP localport={tcp_port} profile=private,public program=\"{exe_str}\" enable=yes"),
        format!("advfirewall firewall add rule name=\"DuoSound v2 UDP\" dir=in action=allow protocol=UDP localport={udp_port} profile=private,public program=\"{exe_str}\" enable=yes"),
        format!("advfirewall firewall add rule name=\"DuoSound v2 Beacon\" dir=in action=allow protocol=UDP localport={beacon_port} profile=private,public program=\"{exe_str}\" enable=yes"),
    ];
    for rule in rules {
        let params: Vec<u16> = format!("{rule}\0").encode_utf16().collect();
        let h = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(netsh_w.as_ptr()),
                PCWSTR(params.as_ptr()),
                None,
                SW_HIDE,
            )
        };
        if (h.0 as isize) <= 32 {
            anyhow::bail!("UAC firewall update was cancelled or failed (code {})", h.0 as isize);
        }
    }
    Ok(())
}

/// Advertises DuoSound v2 via BOTH mDNS-SD (`_duosound._tcp.local.`) and UDP broadcast beacon
/// (critical on mobile hotspots that drop multicast packets).
pub struct DiscoveryBroadcaster {
    mdns: Option<ServiceDaemon>,
    stop: Arc<AtomicBool>,
}

impl DiscoveryBroadcaster {
    pub fn start(
        hostname: String,
        host_ip: Ipv4Addr,
        prefix_len: u8,
        tcp_port: u16,
        udp_port: u16,
        cert_fp: String,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mdns = match ServiceDaemon::new() {
            Ok(daemon) => {
                let service_type = "_duosound._tcp.local.";
                let instance = format!("DuoSound-{}", hostname.chars().take(24).collect::<String>());
                let host_fqdn = format!("{}.local.", hostname.replace(' ', "-"));
                let props = [
                    ("v", "2".to_string()),
                    ("udp", udp_port.to_string()),
                    ("name", hostname.clone()),
                ];
                match ServiceInfo::new(service_type, &instance, &host_fqdn, std::net::IpAddr::V4(host_ip), tcp_port, &props[..]) {
                    Ok(info) => {
                        if let Err(e) = daemon.register(info) {
                            warn!("mDNS registration failed (UDP beacon remains active): {e}");
                        } else {
                            info!("mDNS advertising {service_type} at {host_ip}:{tcp_port}");
                        }
                    }
                    Err(e) => warn!("mDNS ServiceInfo error: {e}"),
                }
                Some(daemon)
            }
            Err(e) => {
                warn!("mDNS daemon unavailable (UDP beacon remains active): {e}");
                None
            }
        };

        let stop_clone = Arc::clone(&stop);
        let bcast_ip = directed_broadcast(host_ip, prefix_len);
        std::thread::Builder::new()
            .name("duosound-beacon".to_string())
            .spawn(move || {
                let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
                    return;
                };
                let _ = sock.set_broadcast(true);
                let beacon = DiscoveryBeacon {
                    v: 2,
                    name: hostname,
                    host: host_ip.to_string(),
                    port: tcp_port,
                    udp_port,
                    cert_fp,
                };
                let Ok(payload) = serde_json::to_vec(&beacon) else {
                    return;
                };
                let targets = [
                    SocketAddrV4::new(bcast_ip, DEFAULT_BEACON_PORT),
                    SocketAddrV4::new(Ipv4Addr::BROADCAST, DEFAULT_BEACON_PORT),
                ];
                while !stop_clone.load(Ordering::Relaxed) {
                    for target in targets {
                        let _ = sock.send_to(&payload, target);
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            })
            .ok();

        Self { mdns, stop }
    }
}

impl Drop for DiscoveryBroadcaster {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(d) = self.mdns.take() {
            let _ = d.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_wifi_above_virtual_adapters() {
        let vgate = score_adapter(Ipv4Addr::new(172, 30, 254, 208), false, false, is_virtual_adapter("vgate0", "Virtual"));
        let wsl = score_adapter(Ipv4Addr::new(172, 19, 176, 1), false, false, is_virtual_adapter("vEthernet (WSL (Hyper-V firewall))", "Hyper-V Virtual Ethernet"));
        let wifi = score_adapter(Ipv4Addr::new(10, 221, 154, 79), true, true, is_virtual_adapter("Wi-Fi", "Intel Wi-Fi 6 AX201"));
        assert!(wifi > 0);
        assert!(wifi > vgate);
        assert!(wifi > wsl);
        assert!(vgate < 0);
        assert!(wsl < 0);
    }

    #[test]
    fn computes_directed_broadcast() {
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(10, 221, 154, 79), 24),
            Ipv4Addr::new(10, 221, 154, 255)
        );
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(192, 168, 1, 5), 24),
            Ipv4Addr::new(192, 168, 1, 255)
        );
    }

    #[test]
    fn firewall_script_allows_private_and_public_profiles() {
        let s = firewall_fix_script("C:\\DuoSound.exe", 65530, 65531, 65532);
        assert!(s.contains("profile=private,public"));
        assert!(s.contains("localport=65530"));
        assert!(s.contains("localport=65531"));
        assert!(s.contains("localport=65532"));
    }
}
