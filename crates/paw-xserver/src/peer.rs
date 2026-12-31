//! Which program a client is, for the activity monitor.

use paw_core::activity::Party;

#[cfg(unix)]
pub fn of_unix(stream: &std::os::unix::net::UnixStream) -> Party {
    paw_x11::process::at_other_end(stream).map_or_else(Party::default, paw_x11::process::party)
}

/// Nobody here connects over TCP: clients are told of the Unix socket.
#[cfg(not(windows))]
pub fn of_tcp(_: &std::net::TcpStream) -> Party {
    Party::default()
}

/// The system's table of connections says whose the other end is.
#[cfg(windows)]
pub fn of_tcp(stream: &std::net::TcpStream) -> Party {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows::Win32::Networking::WinSock::AF_INET;

    let (Ok(theirs), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
        return Party::default();
    };
    let mut table: Vec<u32> = Vec::new();
    let mut len = 0u32;
    for _ in 0..4 {
        let room = (!table.is_empty()).then_some(table.as_mut_ptr().cast());
        // SAFETY: the table has room for `len` bytes, as it is told.
        let code = unsafe {
            GetExtendedTcpTable(
                room,
                &mut len,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if code == 0 && !table.is_empty() {
            break;
        }
        // It grows meanwhile.
        table = vec![0; len as usize / 4 + 64];
        len = table.len() as u32 * 4;
    }
    let count = table.first().map_or(0, |n| *n as usize);
    let row = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    let pid = table.get(1..).and_then(|rows| {
        let mut rows = rows.chunks_exact(row).take(count);
        // State, local address and port, remote address and port, process;
        // ports in network order.
        let port = |v: u32| u16::from_be(v as u16);
        rows.find(|r| port(r[2]) == theirs.port() && port(r[4]) == ours.port())
            .map(|r| r[5])
    });
    let Some(pid) = pid else {
        return Party::default();
    };
    let program = paw_win32::process_image_path(pid);
    let name = (program.as_deref().and_then(|p| p.file_stem()))
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Party {
        pid,
        program,
        name,
        from: Vec::new(),
    }
}
