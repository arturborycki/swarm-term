//! Processes and the TCP ports they listen on, read from `/proc` on Linux:
//! the daemon lists sessions' ports with it, `swarmctl ports --free` finds
//! what holds one.

#[cfg(any(target_os = "linux", test))]
use std::collections::HashMap;

/// A process: its parent and its name.
#[derive(Clone, Debug)]
pub struct Proc {
    pub ppid: u32,
    pub name: String,
}

/// A listening socket held by `pid`.
#[derive(Clone, Debug, PartialEq)]
pub struct Listener {
    pub pid: u32,
    pub port: u16,
    pub loopback: bool,
}

/// `/proc/PID/stat`: "PID (NAME) STATE PPID ...". NAME may hold spaces and
/// parentheses, so it ends at the last ')'.
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_stat(stat: &str) -> Option<Proc> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_string();
    let mut rest = stat.get(close + 1..)?.split_whitespace();
    let _state = rest.next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some(Proc { ppid, name })
}

/// The listening sockets `pids` hold; a process that can't be read has none.
/// An error means the system's table of sockets couldn't be read.
#[cfg(target_os = "linux")]
pub fn listeners_of(pids: impl IntoIterator<Item = u32>) -> std::io::Result<Vec<Listener>> {
    // Listening sockets by inode, then the inodes each process holds.
    let mut by_inode = parse_proc_net_tcp(&std::fs::read_to_string("/proc/net/tcp")?, false);
    // Absent where IPv6 is off.
    if let Ok(table) = std::fs::read_to_string("/proc/net/tcp6") {
        by_inode.extend(parse_proc_net_tcp(&table, true));
    }
    let mut out = Vec::new();
    if by_inode.is_empty() {
        return Ok(out);
    }
    for pid in pids {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else { continue };
            let Some(inode) = target
                .to_str()
                .and_then(|t| t.strip_prefix("socket:["))
                .and_then(|t| t.strip_suffix(']'))
                .and_then(|t| t.parse::<u64>().ok())
            else {
                continue;
            };
            if let Some(&(port, loopback)) = by_inode.get(&inode) {
                out.push(Listener { pid, port, loopback });
            }
        }
    }
    Ok(out)
}

/// Who listens on `port`: (pid, program), one of this user's processes. Where
/// several share the socket, the one with the lowest pid, usually the parent.
#[cfg(target_os = "linux")]
pub fn own_listener(port: u16) -> std::io::Result<Option<(u32, String)>> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::getuid() };
    let mine = std::fs::read_dir("/proc")?.flatten().filter_map(|entry| {
        let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
        (entry.metadata().ok()?.uid() == uid).then_some(pid)
    });
    let Some(pid) = listeners_of(mine)?.into_iter().filter(|l| l.port == port).map(|l| l.pid).min() else {
        return Ok(None);
    };
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    Ok(Some((pid, parse_proc_stat(&stat).map(|p| p.name).unwrap_or_default())))
}

/// Listening sockets in a `/proc/net/tcp` or `tcp6` table, by inode:
/// (port, bound to loopback only).
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_net_tcp(table: &str, v6: bool) -> HashMap<u64, (u16, bool)> {
    const LISTEN: &str = "0A";
    let mut out = HashMap::new();
    for line in table.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || f[3] != LISTEN {
            continue;
        }
        let Some((addr, port)) = f[1].split_once(':') else { continue };
        let (Ok(port), Ok(inode)) = (u16::from_str_radix(port, 16), f[9].parse::<u64>()) else { continue };
        if inode == 0 {
            continue;
        }
        out.insert(inode, (port, hex_addr_is_loopback(addr, v6)));
    }
    out
}

/// The kernel prints addresses as 32-bit words in host order (little-endian
/// on every platform Swarm runs on).
#[cfg(any(target_os = "linux", test))]
fn hex_addr_is_loopback(addr: &str, v6: bool) -> bool {
    let words: Option<Vec<[u8; 4]>> = (0..addr.len() / 8)
        .map(|i| addr.get(i * 8..i * 8 + 8).and_then(|w| u32::from_str_radix(w, 16).ok()).map(u32::to_le_bytes))
        .collect();
    let Some(words) = words else { return false };
    if !v6 {
        return words.first().is_some_and(|w| w[0] == 127);
    }
    let bytes: Vec<u8> = words.concat();
    let Ok(octets) = <[u8; 16]>::try_from(bytes) else { return false };
    let ip = std::net::Ipv6Addr::from(octets);
    ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_names_may_hold_spaces_and_parens() {
        let p = parse_proc_stat("4242 (my: server (x)) S 1 4242 4242 0 -1").unwrap();
        assert_eq!(p.name, "my: server (x)");
        assert_eq!(p.ppid, 1);
    }

    #[test]
    fn proc_net_tcp_finds_listeners_and_loopback() {
        let v4 = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1111 1 0 100 0 0 10 0
   1: 00000000:1F40 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2222 1 0 100 0 0 10 0
   2: 0100007F:0BB8 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 3333 1 0 100 0 0 10 0";
        let got = parse_proc_net_tcp(v4, false);
        assert_eq!(got.get(&1111), Some(&(3000, true)));
        assert_eq!(got.get(&2222), Some(&(8000, false)));
        assert!(!got.contains_key(&3333), "an established connection isn't a listener");

        let v6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4444 1 0 100 0 0 10 0
   1: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5555 1 0 100 0 0 10 0
   2: 0000000000000000FFFF00000100007F:0BB9 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 6666 1 0 100 0 0 10 0";
        let got = parse_proc_net_tcp(v6, true);
        assert_eq!(got.get(&4444), Some(&(3000, true)), "::1");
        assert_eq!(got.get(&5555), Some(&(3000, false)), "::");
        assert_eq!(got.get(&6666), Some(&(3001, true)), "::ffff:127.0.0.1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn own_listener_finds_this_process() {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        assert_eq!(own_listener(port).unwrap().map(|(pid, _)| pid), Some(std::process::id()));
        drop(socket);
        assert_eq!(own_listener(port).unwrap(), None);
    }
}
