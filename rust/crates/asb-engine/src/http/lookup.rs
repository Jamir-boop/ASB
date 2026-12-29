//! `dns.lookup(host, { all: true, hints: ADDRCONFIG })`, as `net.connect` of Node.js calls it.

use std::io;
use std::net::IpAddr;

use asb_core::runtime_text::lookup_code;

/// The addresses of a name, in the order of the system, or the code of the error.
pub(super) async fn look_up(host: &str) -> Result<Vec<IpAddr>, String> {
    // `lookup_code` has the limit of libuv, which then asks no name service.
    if host.len() > 255 {
        return Err(lookup_code(&io::ErrorKind::InvalidInput.into(), host));
    }
    let host = host.to_owned();
    tokio::task::spawn_blocking(move || addresses(&host)).await.unwrap_or_else(|error| Err(error.to_string()))
}

/// Node.js asks for no hint on Windows. No part of ASB asks for a name on macOS.
#[cfg(not(target_os = "linux"))]
fn addresses(host: &str) -> Result<Vec<IpAddr>, String> {
    use std::net::ToSocketAddrs;
    let found = (host, 0).to_socket_addrs().map_err(|error| lookup_code(&error, host))?;
    Ok(found.map(|address| address.ip()).collect())
}

/// The library of std gives also the IPv6 addresses of a name on a PC that has no IPv6 address, and says only the text of an error.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn addresses(host: &str) -> Result<Vec<IpAddr>, String> {
    use std::ffi::{CString, c_char, c_int, c_uint};
    use std::ptr;

    /// `struct addrinfo` of glibc and musl.
    #[repr(C)]
    struct Info {
        flags: c_int,
        family: c_int,
        kind: c_int,
        protocol: c_int,
        address_size: c_uint,
        address: *const u8,
        canonical_name: *const c_char,
        next: *mut Info,
    }

    unsafe extern "C" {
        fn getaddrinfo(
            node: *const c_char,
            service: *const c_char,
            hints: *const Info,
            result: *mut *mut Info,
        ) -> c_int;
        fn freeaddrinfo(list: *mut Info);
    }

    const ADDRCONFIG: c_int = 0x20;
    const STREAM: c_int = 1;
    const INET: c_int = 2;
    const INET6: c_int = 10;

    let node = CString::new(host).map_err(|_| "ENOTFOUND")?;
    let hints = Info {
        flags: ADDRCONFIG,
        family: 0,
        kind: STREAM,
        protocol: 0,
        address_size: 0,
        address: ptr::null(),
        canonical_name: ptr::null(),
        next: ptr::null_mut(),
    };
    let mut first: *mut Info = ptr::null_mut();
    // SAFETY: `node` ends with a zero, `hints` has the form of the C library, and `first` gets a list that is freed below.
    let status = unsafe { getaddrinfo(node.as_ptr(), ptr::null(), &hints, &mut first) };
    match status {
        0 => {}
        -3 => return Err("EAI_AGAIN".into()),
        -4 => return Err("EAI_FAIL".into()),
        -10 => return Err("EAI_MEMORY".into()),
        // EAI_SYSTEM: the reason is in `errno`.
        -11 => return Err(lookup_code(&io::Error::last_os_error(), host)),
        _ => return Err("ENOTFOUND".into()),
    }
    let mut found = Vec::new();
    let mut next = first;
    // SAFETY: each item of the list and its address stay until `freeaddrinfo`, and `address_size` gives the bytes of the address.
    while let Some(info) = unsafe { next.as_ref() } {
        let bytes = unsafe { std::slice::from_raw_parts(info.address, info.address_size as usize) };
        // `sockaddr_in` has the address after the family and the port, and `sockaddr_in6` also after the flow.
        let address = match info.family {
            INET => bytes.get(4..8).and_then(|part| <[u8; 4]>::try_from(part).ok()).map(IpAddr::from),
            INET6 => bytes.get(8..24).and_then(|part| <[u8; 16]>::try_from(part).ok()).map(IpAddr::from),
            _ => None,
        };
        found.extend(address);
        next = info.next;
    }
    // SAFETY: the list came from `getaddrinfo`, and nothing uses it any more.
    unsafe { freeaddrinfo(first) };
    Ok(found)
}
