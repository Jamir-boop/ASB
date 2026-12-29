//! Connections to this PC on Windows.

use std::net::IpAddr;
use std::os::windows::io::AsRawSocket;
use std::ptr;

use windows_sys::Win32::Networking::WinSock::{
    SIO_TCP_INITIAL_RTO, SOCKET, TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS, TCP_INITIAL_RTO_PARAMETERS, WSAIoctl,
};

/// Call it before the connect. As in Node.js and Bun, a closed port of this PC then refuses at once: Windows itself tries again for 2 s. A fault
/// of the call only leaves the wait.
#[allow(unsafe_code)]
pub fn refuse_at_once(socket: &impl AsRawSocket, ip: IpAddr) {
    if !ip.is_loopback() {
        return;
    }
    // `u16::MAX` leaves the time as it is.
    let input = TCP_INITIAL_RTO_PARAMETERS {
        Rtt: u16::MAX,
        MaxSynRetransmissions: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
    };
    let mut count = 0;
    // std and tokio have no such option. The call reads `input` and writes `count`; both live until it ends, and it is not overlapped.
    unsafe {
        WSAIoctl(
            socket.as_raw_socket() as SOCKET,
            SIO_TCP_INITIAL_RTO,
            (&raw const input).cast(),
            size_of_val(&input) as u32,
            ptr::null_mut(),
            0,
            &mut count,
            ptr::null_mut(),
            None,
        );
    }
}
