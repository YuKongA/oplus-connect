use std::net::Ipv4Addr;
use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use std::process::Command;

/// Per-user configuration directory shared by the daemon and GUI.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "macos")]
    {
        home.join("Library").join("Application Support")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".config")
    }
}

/// Active Wi-Fi SSID of the machine, if any.
pub fn current_ssid() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("nmcli")
            .args(["-t", "-f", "active,ssid", "dev", "wifi"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(ssid) = line.strip_prefix("yes:") {
                let ssid = ssid.trim();
                if !ssid.is_empty() {
                    return Some(ssid.to_string());
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        // On macOS 14+, SSID is redacted unless Location Services is granted;
        // treat redacted or absent SSID as `None` without blocking.
        let out = Command::new("ipconfig")
            .args(["getsummary", "en0"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_macos_ipconfig_ssid(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_ipconfig_ssid(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        if key.trim() == "SSID" {
            let ssid = value.trim();
            if !ssid.is_empty() && ssid != "<redacted>" {
                return Some(ssid.to_string());
            }
        }
    }
    None
}

/// Local hostname used as the PC display name in the pairing payload.
pub fn hostname() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "Linux PC".to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable memory of length `buf.len()`.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
            if !name.is_empty() {
                return name;
            }
        }
        "Mac".to_string()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        "PC".to_string()
    }
}

/// Protocol device id used in SDP (`PDID`) and in the pairing QR (`dvd`).
/// The phone prints/stores it as 12 uppercase hex characters.
pub fn pdid() -> String {
    std::env::var("OPLUS_PDID")
        .unwrap_or_else(|_| local_device_id().trim_start_matches("pc_").to_string())
        .to_uppercase()
}

/// Stable-ish local device id derived from the machine-id or hardware UUID.
pub fn local_device_id() -> String {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/etc/machine-id")
            .or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id"))
            .unwrap_or_default();
        let hex: String = raw
            .trim()
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect();
        if hex.len() >= 12 {
            format!("pc_{}", &hex[..12])
        } else {
            "pc_linux_000000000000".to_string()
        }
    }
    #[cfg(target_os = "macos")]
    {
        let uuid = Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| parse_ioreg_platform_uuid(&String::from_utf8_lossy(&out.stdout)));
        if let Some(hex) = uuid {
            format!("pc_{hex}")
        } else {
            "pc_macos_000000000000".to_string()
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        "pc_000000000000".to_string()
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_ioreg_platform_uuid(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("\"IOPlatformUUID\"") else {
            continue;
        };
        let Some((_, value)) = rest.split_once('=') else {
            continue;
        };
        let hex: String = value
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if hex.len() >= 12 {
            return Some(hex[..12].to_string());
        }
    }
    None
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy)]
struct Ipv4Interface {
    addr: Ipv4Addr,
    prefix: u8,
    broadcast: Option<Ipv4Addr>,
}

#[cfg(any(target_os = "macos", test))]
fn ipv4_prefix_from_compact_sockaddr(bytes: &[u8]) -> u8 {
    // BSD/macOS compact `sockaddr_in` netmasks omit trailing zero octets
    // (e.g. `sa_len == 7` for `/24`: 4 header bytes + `[255, 255, 255]`).
    let mut octets = [0u8; 4];
    if bytes.len() > 4 {
        let count = (bytes.len() - 4).min(4);
        octets[..count].copy_from_slice(&bytes[4..4 + count]);
    }
    u32::from_be_bytes(octets).leading_ones() as u8
}

#[cfg(target_os = "macos")]
fn macos_ipv4_interfaces() -> Vec<Ipv4Interface> {
    use std::ptr;

    let mut head: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: `getifaddrs` allocates a linked list and writes its head to `head`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a valid node in the list returned by `getifaddrs`.
        let ifa = unsafe { &*cursor };
        cursor = ifa.ifa_next;

        let flags = ifa.ifa_flags as i32;
        if (flags & libc::IFF_UP) == 0 || (flags & libc::IFF_LOOPBACK) != 0 {
            continue;
        }
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points to a valid `sockaddr`.
        if i32::from(unsafe { (*ifa.ifa_addr).sa_family }) != libc::AF_INET {
            continue;
        }
        // SAFETY: family checked as `AF_INET`, so `sockaddr_in` layout matches.
        let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
        let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
        if addr.is_loopback() {
            continue;
        }

        let prefix = if !ifa.ifa_netmask.is_null() {
            // SAFETY: `ifa_netmask` is non-null; `sa_len` gives its exact byte length.
            let sa_len = usize::from(unsafe { (*ifa.ifa_netmask).sa_len });
            let family = i32::from(unsafe { (*ifa.ifa_netmask).sa_family });
            if (family == 0 || family == libc::AF_INET) && sa_len >= 4 {
                // SAFETY: `sa_len` bytes starting at `ifa_netmask` are valid to read.
                let raw =
                    unsafe { std::slice::from_raw_parts(ifa.ifa_netmask.cast::<u8>(), sa_len) };
                ipv4_prefix_from_compact_sockaddr(raw)
            } else {
                32
            }
        } else {
            32
        };

        let broadcast = if (flags & libc::IFF_BROADCAST) != 0
            && !ifa.ifa_dstaddr.is_null()
            && usize::from(unsafe { (*ifa.ifa_dstaddr).sa_len })
                >= std::mem::size_of::<libc::sockaddr_in>()
            && i32::from(unsafe { (*ifa.ifa_dstaddr).sa_family }) == libc::AF_INET
        {
            // SAFETY: family and `sa_len` checked for `sockaddr_in`.
            let brd_in = unsafe { &*(ifa.ifa_dstaddr as *const libc::sockaddr_in) };
            Some(Ipv4Addr::from(u32::from_be(brd_in.sin_addr.s_addr)))
        } else if prefix > 0 && prefix <= 32 {
            let mask = u32::MAX << (32 - prefix);
            Some(Ipv4Addr::from(u32::from(addr) | !mask))
        } else {
            None
        };

        result.push(Ipv4Interface {
            addr,
            prefix,
            broadcast,
        });
    }

    // SAFETY: `head` was allocated by `getifaddrs` above.
    unsafe { libc::freeifaddrs(head) };
    result
}

/// Best-effort discovery of the local IPv4 address inside the same subnet as `peer_ip`.
pub fn local_ip_for(peer_ip: Option<&str>) -> Option<String> {
    let candidates: Vec<(Ipv4Addr, u8, String)> = {
        #[cfg(target_os = "macos")]
        {
            macos_ipv4_interfaces()
                .into_iter()
                .map(|iface| (iface.addr, iface.prefix, iface.addr.to_string()))
                .collect()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let output = Command::new("ip")
                .args(["-4", "-o", "addr", "show"])
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&output.stdout);

            let mut list = Vec::new();
            for line in text.lines() {
                // 2: enp14s0    inet 192.168.1.5/24 brd 192.168.1.255 scope global dynamic enp14s0
                let mut it = line.split_whitespace();
                let _idx = it.next();
                let _ifname = it.next();
                if it.next() != Some("inet") {
                    continue;
                }
                let Some(cidr) = it.next() else { continue };
                let Some((addr_s, prefix_s)) = cidr.split_once('/') else {
                    continue;
                };
                let (Ok(addr), Ok(prefix)) = (addr_s.parse::<Ipv4Addr>(), prefix_s.parse::<u8>())
                else {
                    continue;
                };
                if addr.is_loopback() {
                    continue;
                }
                list.push((addr, prefix, addr_s.to_string()));
            }
            list
        }
    };

    if let Some(peer) = peer_ip.and_then(|ip| ip.parse::<Ipv4Addr>().ok()) {
        let peer_bits = u32::from(peer);
        for (addr, prefix, s) in &candidates {
            if *prefix == 0 || *prefix > 32 {
                continue;
            }
            let mask = if *prefix == 32 {
                u32::MAX
            } else {
                !((1u32 << (32 - *prefix)) - 1)
            };
            if (u32::from(*addr) & mask) == (peer_bits & mask) {
                return Some(s.clone());
            }
        }
    }

    candidates.first().map(|(_, _, s)| s.clone())
}

/// All private IPv4 addresses of local network interfaces.
pub fn private_interface_ips() -> Vec<Ipv4Addr> {
    #[cfg(target_os = "macos")]
    {
        let mut ips = Vec::new();
        for iface in macos_ipv4_interfaces() {
            if iface.addr.is_private() && !ips.contains(&iface.addr) {
                ips.push(iface.addr);
            }
        }
        ips
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let Ok(output) = Command::new("ip")
            .args(["-4", "-o", "addr", "show"])
            .output()
        else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let mut ips = Vec::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let _ = fields.next();
            let _ = fields.next();
            if fields.next() != Some("inet") {
                continue;
            }
            let Some(address) = fields.next().and_then(|cidr| cidr.split('/').next()) else {
                continue;
            };
            if let Ok(ip) = address.parse::<Ipv4Addr>()
                && ip.is_private()
                && !ips.contains(&ip)
            {
                ips.push(ip);
            }
        }
        ips
    }
    #[cfg(windows)]
    {
        Vec::new()
    }
}

/// Most recent non-local IPv4 address that sent an SDP query.
///
/// Tunnelled or relayed sessions arrive with this machine's own address as
/// their peer; the SDP source is then the phone's real LAN address.
static LAST_LAN_PEER: std::sync::Mutex<Option<(Ipv4Addr, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// Records the source of an SDP query, ignoring loopback and local addresses.
pub fn remember_lan_peer(ip: Ipv4Addr) {
    if ip.is_loopback() || private_interface_ips().contains(&ip) {
        return;
    }
    if let Ok(mut slot) = LAST_LAN_PEER.lock() {
        *slot = Some((ip, std::time::Instant::now()));
    }
}

/// Last remembered LAN peer, if it was seen within `max_age`.
pub fn last_lan_peer(max_age: std::time::Duration) -> Option<Ipv4Addr> {
    let slot = LAST_LAN_PEER.lock().ok()?;
    let (ip, seen) = (*slot)?;
    (seen.elapsed() <= max_age).then_some(ip)
}

/// Private IPv4 interface address paired with its directed broadcast address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivateIpv4Interface {
    pub addr: Ipv4Addr,
    pub broadcast: Option<Ipv4Addr>,
}

/// Private-network IPv4 interfaces with their directed broadcast addresses.
///
/// Multi-homed hosts need per-interface `IP_MULTICAST_IF` and directed
/// broadcasts so discovery traffic reaches Wi-Fi / LAN subnets rather than
/// leaving only through a default or VPN route.
pub fn private_ipv4_interfaces() -> Vec<PrivateIpv4Interface> {
    #[cfg(windows)]
    {
        return windows_private_ipv4_interfaces();
    }

    #[cfg(target_os = "macos")]
    {
        let mut interfaces = Vec::new();
        for iface in macos_ipv4_interfaces() {
            if iface.addr.is_private()
                && !interfaces
                    .iter()
                    .any(|existing: &PrivateIpv4Interface| existing.addr == iface.addr)
            {
                interfaces.push(PrivateIpv4Interface {
                    addr: iface.addr,
                    broadcast: iface.broadcast,
                });
            }
        }
        interfaces
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let Ok(output) = Command::new("ip")
            .args(["-4", "-o", "addr", "show"])
            .output()
        else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&output.stdout);
        parse_private_ipv4_interfaces(&text)
    }
}

#[cfg(windows)]
fn windows_private_ipv4_interfaces() -> Vec<PrivateIpv4Interface> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-NetIPAddress -AddressFamily IPv4 | ForEach-Object { \"$($_.IPAddress)/$($_.PrefixLength)\" }",
        ])
        .output()
        .ok();
    let Some(output) = output else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_cidr_private_interfaces(&text)
}

#[cfg(any(all(not(windows), not(target_os = "macos")), test))]
fn parse_private_ipv4_interfaces(text: &str) -> Vec<PrivateIpv4Interface> {
    let mut interfaces = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let _ = fields.next();
        let _ = fields.next();
        if fields.next() != Some("inet") {
            continue;
        }
        let Some(address) = fields.next().and_then(|cidr| cidr.split('/').next()) else {
            continue;
        };
        let Ok(addr) = address.parse::<Ipv4Addr>() else {
            continue;
        };
        if !addr.is_private()
            || interfaces
                .iter()
                .any(|existing: &PrivateIpv4Interface| existing.addr == addr)
        {
            continue;
        }
        let mut broadcast = None;
        while let Some(field) = fields.next() {
            if field == "brd" {
                broadcast = fields.next().and_then(|s| s.parse::<Ipv4Addr>().ok());
                break;
            }
        }
        interfaces.push(PrivateIpv4Interface { addr, broadcast });
    }
    interfaces
}

#[cfg(any(windows, test))]
fn parse_cidr_private_interfaces(text: &str) -> Vec<PrivateIpv4Interface> {
    let mut interfaces = Vec::new();
    for line in text.lines() {
        let Some((address, prefix)) = line.trim().split_once('/') else {
            continue;
        };
        let (Ok(addr), Ok(prefix)) = (address.parse::<Ipv4Addr>(), prefix.parse::<u8>()) else {
            continue;
        };
        if !addr.is_private()
            || prefix > 32
            || interfaces
                .iter()
                .any(|existing: &PrivateIpv4Interface| existing.addr == addr)
        {
            continue;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        let broadcast = Some(Ipv4Addr::from(u32::from(addr) | !mask));
        interfaces.push(PrivateIpv4Interface { addr, broadcast });
    }
    interfaces
}

/// IPv4 broadcast addresses for private-network interfaces.
///
/// Sending only to `255.255.255.250` can select a VPN route instead of the LAN
/// interface, so discovery also uses each local private subnet's directed
/// broadcast address.
pub fn private_broadcast_ips() -> Vec<Ipv4Addr> {
    #[cfg(windows)]
    {
        return windows_private_broadcast_ips();
    }

    #[cfg(target_os = "macos")]
    {
        let mut broadcasts = Vec::new();
        for iface in macos_ipv4_interfaces() {
            if iface.addr.is_private()
                && let Some(broadcast) = iface.broadcast
                && !broadcasts.contains(&broadcast)
            {
                broadcasts.push(broadcast);
            }
        }
        broadcasts
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        private_broadcast_ips_from_ip_command()
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn private_broadcast_ips_from_ip_command() -> Vec<Ipv4Addr> {
    let Ok(output) = Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_private_broadcast_ips(&text)
}

#[cfg(windows)]
fn windows_private_broadcast_ips() -> Vec<Ipv4Addr> {
    // `ip -4 -o addr show` is unavailable on a normal Windows installation.
    // Query the same address/prefix data through the built-in NetTCPIP cmdlet.
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-NetIPAddress -AddressFamily IPv4 | ForEach-Object { \"$($_.IPAddress)/$($_.PrefixLength)\" }",
        ])
        .output()
        .ok();
    let Some(output) = output else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_cidr_broadcast_ips(&text)
}

#[cfg(any(all(not(windows), not(target_os = "macos")), test))]
fn parse_private_broadcast_ips(text: &str) -> Vec<Ipv4Addr> {
    let mut broadcasts = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let _ = fields.next();
        let _ = fields.next();
        if fields.next() != Some("inet") {
            continue;
        }
        let Some(address) = fields.next().and_then(|cidr| cidr.split('/').next()) else {
            continue;
        };
        let Ok(address) = address.parse::<Ipv4Addr>() else {
            continue;
        };
        if !address.is_private() {
            continue;
        }
        while let Some(field) = fields.next() {
            if field == "brd" {
                if let Some(broadcast) = fields.next().and_then(|s| s.parse::<Ipv4Addr>().ok())
                    && !broadcasts.contains(&broadcast)
                {
                    broadcasts.push(broadcast);
                }
                break;
            }
        }
    }
    broadcasts
}

#[cfg(any(windows, test))]
fn parse_cidr_broadcast_ips(text: &str) -> Vec<Ipv4Addr> {
    let mut broadcasts = Vec::new();
    for line in text.lines() {
        let Some((address, prefix)) = line.trim().split_once('/') else {
            continue;
        };
        let (Ok(address), Ok(prefix)) = (address.parse::<Ipv4Addr>(), prefix.parse::<u8>()) else {
            continue;
        };
        if !address.is_private() || prefix > 32 {
            continue;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        let broadcast = Ipv4Addr::from(u32::from(address) | !mask);
        if !broadcasts.contains(&broadcast) {
            broadcasts.push(broadcast);
        }
    }
    broadcasts
}

#[cfg(test)]
mod tests {
    use super::{
        PrivateIpv4Interface, ipv4_prefix_from_compact_sockaddr, parse_cidr_broadcast_ips,
        parse_cidr_private_interfaces, parse_ioreg_platform_uuid, parse_macos_ipconfig_ssid,
        parse_private_broadcast_ips, parse_private_ipv4_interfaces,
    };
    use std::net::Ipv4Addr;

    #[test]
    fn selects_private_subnet_broadcasts_and_ignores_virtual_benchmark_network() {
        let input = concat!(
            "2: enp14s0 inet 192.168.1.5/24 brd 192.168.1.255 scope global dynamic enp14s0\n",
            "3: wlp15s0 inet 192.168.2.207/24 brd 192.168.2.255 scope global dynamic wlp15s0\n",
            "4: Sparkle inet 198.18.0.1/30 brd 198.18.0.3 scope global Sparkle\n",
            "5: lo inet 127.0.0.1/8 scope host lo\n",
        );

        assert_eq!(
            parse_private_broadcast_ips(input),
            vec![
                Ipv4Addr::new(192, 168, 1, 255),
                Ipv4Addr::new(192, 168, 2, 255),
            ]
        );
        assert_eq!(
            parse_private_ipv4_interfaces(input),
            vec![
                PrivateIpv4Interface {
                    addr: Ipv4Addr::new(192, 168, 1, 5),
                    broadcast: Some(Ipv4Addr::new(192, 168, 1, 255)),
                },
                PrivateIpv4Interface {
                    addr: Ipv4Addr::new(192, 168, 2, 207),
                    broadcast: Some(Ipv4Addr::new(192, 168, 2, 255)),
                },
            ]
        );
        assert_eq!(
            parse_cidr_private_interfaces("192.168.2.233/24\n127.0.0.1/8\n"),
            vec![PrivateIpv4Interface {
                addr: Ipv4Addr::new(192, 168, 2, 233),
                broadcast: Some(Ipv4Addr::new(192, 168, 2, 255)),
            }]
        );
    }

    #[test]
    fn computes_broadcasts_from_windows_cidr_output() {
        assert_eq!(
            parse_cidr_broadcast_ips("192.168.2.233/24\n192.168.1.5/24\n127.0.0.1/8\n"),
            vec![
                Ipv4Addr::new(192, 168, 2, 255),
                Ipv4Addr::new(192, 168, 1, 255),
            ]
        );
    }

    #[test]
    fn parses_macos_platform_uuid_and_ipconfig_ssid() {
        let ioreg = concat!(
            "+-o Root  <class IORegistryEntry>\n",
            "    \"IOPlatformUUID\" = \"A1B2C3D4-E5F6-7890-ABCD-EF1234567890\"\n",
        );
        assert_eq!(
            parse_ioreg_platform_uuid(ioreg).as_deref(),
            Some("a1b2c3d4e5f6")
        );
        assert_eq!(
            parse_macos_ipconfig_ssid("  SSID : MyHomeWiFi\n  BSSID : <redacted>\n").as_deref(),
            Some("MyHomeWiFi")
        );
        assert_eq!(parse_macos_ipconfig_ssid("  SSID : <redacted>\n"), None);
    }

    #[test]
    fn parses_compact_bsd_ipv4_netmasks_without_reading_past_sa_len() {
        assert_eq!(ipv4_prefix_from_compact_sockaddr(&[5, 2, 0, 0, 255]), 8);
        assert_eq!(
            ipv4_prefix_from_compact_sockaddr(&[7, 0, 0, 0, 255, 255, 255]),
            24
        );
        assert_eq!(
            ipv4_prefix_from_compact_sockaddr(&[8, 2, 0, 0, 255, 255, 255, 252]),
            30
        );
        assert_eq!(ipv4_prefix_from_compact_sockaddr(&[4, 0, 0, 0]), 0);
    }
}
