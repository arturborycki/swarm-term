//! The TCP ports programs in each session listen on: a development server
//! started in a session shows up here, so the app can offer to open it (and,
//! on a remote host, forward it first). One sweep covers every session: read
//! the process table, take each session's process tree, then match the trees
//! against the system's listening sockets (`/proc` on Linux, `lsof` on macOS).
//! Programs that left the session's tree, such as daemons, aren't found.

use std::collections::{BTreeMap, HashMap, HashSet};

#[cfg(target_os = "linux")]
use swarm_proto::listen;
use swarm_proto::listen::{Listener, Proc};
use swarm_proto::{ListeningPort, SessionId, SessionInfo};

/// Listening ports for each running session in `sessions`.
pub fn session_ports(sessions: &[SessionInfo]) -> Vec<(SessionId, Vec<ListeningPort>)> {
    let roots: Vec<(SessionId, u32)> =
        sessions.iter().filter(|s| s.is_running() && s.pid > 0).map(|s| (s.id.clone(), s.pid)).collect();
    if roots.is_empty() {
        return Vec::new();
    }
    let procs = process_table();
    let trees: Vec<(SessionId, HashSet<u32>)> =
        roots.into_iter().map(|(id, pid)| (id, descendants(&procs, pid))).collect();
    let pids: HashSet<u32> = trees.iter().flat_map(|(_, t)| t.iter().copied()).collect();
    let listeners = listeners_of(&pids);
    assemble(&trees, &procs, &listeners)
}

/// `root` and every process below it.
pub(crate) fn descendants(procs: &HashMap<u32, Proc>, root: u32) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in procs {
        children.entry(p.ppid).or_default().push(pid);
    }
    let mut tree = HashSet::from([root]);
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for &child in children.get(&pid).into_iter().flatten() {
            // A pid can't be its own ancestor, but guard against odd tables.
            if tree.insert(child) {
                stack.push(child);
            }
        }
    }
    tree
}

/// One entry per session and port, lowest port first; a port is loopback-only
/// when every socket on it is (a server often listens on both 127.0.0.1 and ::1).
pub(crate) fn assemble(
    trees: &[(SessionId, HashSet<u32>)],
    procs: &HashMap<u32, Proc>,
    listeners: &[Listener],
) -> Vec<(SessionId, Vec<ListeningPort>)> {
    let mut out = Vec::new();
    for (id, tree) in trees {
        let mut ports: BTreeMap<u16, ListeningPort> = BTreeMap::new();
        for l in listeners.iter().filter(|l| tree.contains(&l.pid)) {
            ports
                .entry(l.port)
                .and_modify(|p| p.loopback_only &= l.loopback)
                .or_insert_with(|| ListeningPort {
                    port: l.port,
                    pid: l.pid,
                    program: procs.get(&l.pid).map(|p| p.name.clone()).unwrap_or_default(),
                    loopback_only: l.loopback,
                });
        }
        if !ports.is_empty() {
            out.push((id.clone(), ports.into_values().collect()));
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn process_table() -> HashMap<u32, Proc> {
    let mut procs = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return procs };
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        if let Some(p) = listen::parse_proc_stat(&stat) {
            procs.insert(pid, p);
        }
    }
    procs
}

#[cfg(target_os = "linux")]
fn listeners_of(pids: &HashSet<u32>) -> Vec<Listener> {
    listen::listeners_of(pids.iter().copied()).unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn process_table() -> HashMap<u32, Proc> {
    let mut procs = HashMap::new();
    let Ok(out) = std::process::Command::new("/bin/ps").args(["-A", "-o", "pid=,ppid=,comm="]).output() else {
        return procs;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut f = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (f.next().and_then(|v| v.parse().ok()), f.next().and_then(|v| v.parse().ok()))
        else {
            continue;
        };
        // comm is the program's path and may hold spaces.
        let comm = f.collect::<Vec<_>>().join(" ");
        let name = comm.rsplit('/').next().unwrap_or(&comm).to_string();
        procs.insert(pid, Proc { ppid, name });
    }
    procs
}

#[cfg(target_os = "macos")]
fn listeners_of(pids: &HashSet<u32>) -> Vec<Listener> {
    if pids.is_empty() {
        return Vec::new();
    }
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    // lsof exits 1 when nothing matches; its output is still read.
    let Ok(out) = std::process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p", &list, "-Fpn"])
        .output()
    else {
        return Vec::new();
    };
    parse_lsof(&String::from_utf8_lossy(&out.stdout))
}

/// `lsof -Fpn` output: a "p<pid>" line, then "n<address>:<port>" per socket
/// ("n*:3000", "n127.0.0.1:3000", "n[::1]:3000"); other fields are skipped.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_lsof(output: &str) -> Vec<Listener> {
    let mut out = Vec::new();
    let mut pid = None;
    for line in output.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
        } else if let (Some(name), Some(pid)) = (line.strip_prefix('n'), pid) {
            let Some((host, port)) = name.rsplit_once(':') else { continue };
            let Ok(port) = port.parse::<u16>() else { continue };
            let host = host.trim_start_matches('[').trim_end_matches(']');
            let loopback = host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
            out.push(Listener { pid, port, loopback });
        }
    }
    out
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_table() -> HashMap<u32, Proc> {
    HashMap::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn listeners_of(_pids: &HashSet<u32>) -> Vec<Listener> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[(u32, u32, &str)]) -> HashMap<u32, Proc> {
        rows.iter().map(|&(pid, ppid, name)| (pid, Proc { ppid, name: name.to_string() })).collect()
    }

    #[test]
    fn descendants_follow_the_whole_tree() {
        let procs = table(&[(10, 1, "zsh"), (11, 10, "npm"), (12, 11, "node"), (20, 1, "other"), (21, 20, "node")]);
        assert_eq!(descendants(&procs, 10), HashSet::from([10, 11, 12]));
    }

    #[test]
    fn ports_go_to_the_session_whose_tree_holds_them() {
        let procs = table(&[(10, 1, "zsh"), (12, 10, "node"), (20, 1, "zsh"), (21, 20, "python3")]);
        let trees = vec![
            (SessionId::from("a"), descendants(&procs, 10)),
            (SessionId::from("b"), descendants(&procs, 20)),
            (SessionId::from("c"), descendants(&procs, 30)),
        ];
        let listeners = vec![
            Listener { pid: 12, port: 3000, loopback: true },
            Listener { pid: 12, port: 3000, loopback: false },
            Listener { pid: 12, port: 9229, loopback: true },
            Listener { pid: 21, port: 8000, loopback: true },
            Listener { pid: 99, port: 5432, loopback: false },
        ];
        let got = assemble(&trees, &procs, &listeners);
        assert_eq!(got.len(), 2, "session c has no ports and isn't listed");
        assert_eq!(got[0].0, SessionId::from("a"));
        let a: Vec<(u16, bool, &str)> = got[0].1.iter().map(|p| (p.port, p.loopback_only, p.program.as_str())).collect();
        assert_eq!(a, vec![(3000, false, "node"), (9229, true, "node")]);
        assert_eq!(got[1].1[0].port, 8000);
        assert_eq!(got[1].1[0].program, "python3");
    }

    #[test]
    fn lsof_output_gives_pid_port_and_loopback() {
        let out = "p501\nf20\nn127.0.0.1:3000\nf21\nn[::1]:3000\np502\nf7\nn*:8080\n";
        assert_eq!(
            parse_lsof(out),
            vec![
                Listener { pid: 501, port: 3000, loopback: true },
                Listener { pid: 501, port: 3000, loopback: true },
                Listener { pid: 502, port: 8080, loopback: false },
            ]
        );
    }
}
