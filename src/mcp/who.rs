//! Which program is on the other end of a connection, as Windows knows it. What an AI app calls itself is only
//! a claim; this isn't.

use std::net::SocketAddr;

use crate::collector::{parent_pid, program_of};
use crate::net::conns;
use crate::net::model::{Conn, TcpState};

/// Programs that only start others: the one that started them is the interesting one.
const SHELLS: [&str; 8] = ["cmd.exe", "powershell.exe", "pwsh.exe", "conhost.exe", "openconsole.exe", "bash.exe", "sh.exe", "windowsterminal.exe"];

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Glassbox itself (the bridge runs from the same exe).
pub fn is_glassbox(path: &str) -> bool {
    let me = std::env::current_exe().ok().map(|e| e.to_string_lossy().into_owned());
    me.is_some_and(|me| me.eq_ignore_ascii_case(path)) || file_name(path).to_ascii_lowercase().starts_with("glassbox")
}

/// The file name of the program that opened the connection from `peer` to our `local` end. For the bridge, the
/// app that started it.
pub fn program(peer: SocketAddr, local: SocketAddr) -> Option<String> {
    let pid = conns::snapshot().ok()?.iter().find(|c| c.local == peer && c.remote == Some(local)).map(|c| c.pid)?;
    let path = program_of(pid)?;
    if !is_glassbox(&path) || pid == std::process::id() {
        return Some(file_name(&path).to_owned());
    }
    starter(pid)
}

/// Who started `pid`, looking past command prompts.
fn starter(mut pid: u32) -> Option<String> {
    for _ in 0..5 {
        pid = parent_pid(pid)?;
        let path = program_of(pid)?;
        let name = file_name(&path);
        if !SHELLS.contains(&name.to_ascii_lowercase().as_str()) {
            return Some(name.to_owned());
        }
    }
    None
}

/// Does `pid` run in this Windows session? With fast user switching, several people's programs run side by side.
pub fn same_session(pid: u32) -> bool {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let of = |pid: u32| {
        let mut id = 0u32;
        // SAFETY: writes one u32.
        (unsafe { ProcessIdToSessionId(pid, &mut id) } != 0).then_some(id)
    };
    of(pid).is_some_and(|s| Some(s) == of(std::process::id()))
}

/// The process that listens on 127.0.0.1:`port`.
pub fn listener(port: u16) -> Option<u32> {
    let hit = |c: &&Conn| c.state == Some(TcpState::Listen) && c.local.port() == port && c.local.is_ipv4() && (c.local.ip().is_loopback() || c.local.ip().is_unspecified());
    conns::snapshot().ok()?.iter().find(hit).map(|c| c.pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn finds_both_ends_of_a_connection() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let c = TcpStream::connect(addr).unwrap();
        let (_s, peer) = l.accept().unwrap();
        assert_eq!(peer, c.local_addr().unwrap());
        let me = file_name(&program_of(std::process::id()).unwrap()).to_owned();
        assert_eq!(program(peer, addr), Some(me));
        assert_eq!(listener(addr.port()), Some(std::process::id()));
        drop(l);
        assert!(program("127.0.0.1:1".parse().unwrap(), addr).is_none());
    }

    #[test]
    fn sessions() {
        assert!(same_session(std::process::id()));
        assert!(!same_session(u32::MAX));
        // System lives in session 0. Nobody signs in there, but tests that a service starts run there too.
        let service = std::env::var("SESSIONNAME").is_err() && same_session(4);
        assert!(service || !same_session(4));
    }

    #[test]
    fn knows_itself() {
        assert!(is_glassbox(r"C:\Apps\Glassbox.exe") && is_glassbox(r"D:\x\glassbox-new.exe"));
        assert!(!is_glassbox(r"C:\Glassbox\other.exe"));
    }
}
