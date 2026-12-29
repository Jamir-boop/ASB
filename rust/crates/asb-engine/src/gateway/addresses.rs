//! The addresses of this PC that a phone can reach, and the callers that a listener takes.

use std::io;
use std::net::{IpAddr, Ipv4Addr};

use asb_core::js;

/// The kind of an interface, in the order of the lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AddressKind {
    Lan,
    ZeroTier,
    Tailscale,
}

impl AddressKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::ZeroTier => "zerotier",
            Self::Tailscale => "tailscale",
        }
    }
}

/// An address that the owner can select.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneAddress {
    pub address: String,
    pub interface: String,
    pub kind: AddressKind,
}

/// One address of an interface that is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceAddress {
    pub interface: String,
    pub address: IpAddr,
}

/// `privateIPv4`
pub fn is_private_ipv4(address: &str) -> bool {
    address.parse().is_ok_and(|address: Ipv4Addr| address.is_private())
}

/// 100.64.0.0/10 is also carrier NAT and hotspot space, so it counts only on a Tailscale interface.
pub fn is_tailscale_ipv4(address: &str) -> bool {
    address.parse().is_ok_and(|address: Ipv4Addr| matches!(address.octets(), [100, 64..=127, ..]))
}

/// Linux names (`tailscale0`, `zt...`) and Windows adapter names (`Tailscale`, `ZeroTier One [...]`).
pub fn address_kind(interface: &str, address: &str) -> Option<AddressKind> {
    let starts_with = |start: &str| interface.get(..start.len()).is_some_and(|name| name.eq_ignore_ascii_case(start));
    if starts_with("tailscale") && is_tailscale_ipv4(address) {
        return Some(AddressKind::Tailscale);
    }
    let is_zerotier = starts_with("zt") || starts_with("zerotier");
    is_private_ipv4(address).then_some(if is_zerotier { AddressKind::ZeroTier } else { AddressKind::Lan })
}

/// `listPhoneAddresses(interfaces)`
pub fn phone_addresses(interfaces: &[InterfaceAddress]) -> Vec<PhoneAddress> {
    let mut found: Vec<PhoneAddress> = interfaces
        .iter()
        .filter(|item| item.address.is_ipv4())
        .filter_map(|InterfaceAddress { interface, address }| {
            let address = address.to_string();
            let kind = address_kind(interface, &address)?;
            Some(PhoneAddress { address, interface: interface.clone(), kind })
        })
        .collect();
    found.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| js::utf16_compare(&a.interface, &b.interface)));
    found
}

/// `listPhoneAddresses()`: the addresses of this PC now.
pub fn list_phone_addresses() -> io::Result<Vec<PhoneAddress>> {
    system::interfaces().map(|interfaces| phone_addresses(&interfaces)).map_err(|error| {
        let text = interface_error_text(error.raw_os_error().unwrap_or_default());
        io::Error::new(error.kind(), text)
    })
}

/// The text of Node.js for a failed `os.networkInterfaces()`. It gives the C `errno` to libuv, not the negative result of the call, and libuv has names
/// only for negative numbers. On Windows no C function sets that `errno`, so the number there means nothing; the port shows the one of Windows.
pub fn interface_error_text(number: i32) -> String {
    let code = format!("Unknown system error {number}");
    format!("A system error occurred: uv_interface_addresses returned {code} ({code})")
}

/// `os.hostname()`
pub fn host_name() -> io::Result<String> {
    system::host_name()
}

/// `isAllowedRemote(address, kind)`: only this PC and private addresses, and on a Tailscale address only its own network.
pub fn is_allowed_remote(address: &str, kind: AddressKind) -> bool {
    const MAPPED: &str = "::ffff:";
    let is_mapped = address.get(..MAPPED.len()).is_some_and(|start| start.eq_ignore_ascii_case(MAPPED));
    let ipv4 = if is_mapped { &address[MAPPED.len()..] } else { address };
    if kind == AddressKind::Tailscale {
        return is_tailscale_ipv4(ipv4) || is_private_ipv4(ipv4);
    }
    address == "::1" || ipv4 == "127.0.0.1" || is_private_ipv4(ipv4)
}

// The interface list and the host name: no used crate has a safe call for them.
#[cfg(unix)]
#[allow(unsafe_code)]
mod system {
    use std::ffi::CStr;
    use std::io;
    use std::net::{IpAddr, Ipv4Addr};
    use std::ptr;

    use super::InterfaceAddress;

    /// The IPv4 half of `uv_interface_addresses`; a phone address is never IPv6.
    pub fn interfaces() -> io::Result<Vec<InterfaceAddress>> {
        let mut first = ptr::null_mut();
        // SAFETY: the call writes one pointer to `first`.
        if unsafe { libc::getifaddrs(&raw mut first) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut found = Vec::new();
        let mut next = first;
        // SAFETY: `next` is null or an entry of the list, which lives until `freeifaddrs`.
        while let Some(entry) = unsafe { next.as_ref() } {
            next = entry.ifa_next;
            let is_up = entry.ifa_flags & libc::IFF_UP as u32 != 0 && entry.ifa_flags & libc::IFF_RUNNING as u32 != 0;
            // SAFETY: the address is null or a complete `sockaddr`.
            let family = unsafe { entry.ifa_addr.as_ref() }.map(|address| i32::from(address.sa_family));
            if !is_up || family != Some(libc::AF_INET) {
                continue;
            }
            // SAFETY: an address of this family is a `sockaddr_in`, and the name is a text with an end.
            let (address, name) = unsafe {
                (ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_in>()), CStr::from_ptr(entry.ifa_name))
            };
            found.push(InterfaceAddress {
                interface: name.to_string_lossy().into_owned(),
                address: IpAddr::V4(Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes())),
            });
        }
        // SAFETY: the list of `getifaddrs`, which nothing uses any more.
        unsafe { libc::freeifaddrs(first) };
        Ok(found)
    }

    pub fn host_name() -> io::Result<String> {
        let mut name = [0_u8; 256];
        // SAFETY: the buffer has this size, and its last byte stays zero.
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let end = name.iter().position(|byte| *byte == 0).unwrap_or(name.len());
        Ok(String::from_utf8_lossy(&name[..end]).into_owned())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod system {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr};
    use std::ptr;

    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};

    use super::InterfaceAddress;

    /// The IPv4 half of `uv_interface_addresses`, with the names that Windows shows.
    pub fn interfaces() -> io::Result<Vec<InterfaceAddress>> {
        const FLAGS: u32 = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size = 16 * 1024_u32;
        // `u64` for the alignment of the entries.
        let list = loop {
            let mut list = vec![0_u64; size.div_ceil(8) as usize];
            // SAFETY: the buffer has at least `size` bytes.
            let result = unsafe {
                GetAdaptersAddresses(u32::from(AF_INET), FLAGS, ptr::null(), list.as_mut_ptr().cast(), &raw mut size)
            };
            match result {
                NO_ERROR => break list,
                ERROR_NO_DATA => return Ok(Vec::new()),
                // `size` has the new size.
                ERROR_BUFFER_OVERFLOW => {}
                code => return Err(io::Error::from_raw_os_error(code.cast_signed())),
            }
        };
        let mut found = Vec::new();
        let mut next: *const IP_ADAPTER_ADDRESSES_LH = list.as_ptr().cast();
        // SAFETY: each pointer is null or points into `list`.
        while let Some(adapter) = unsafe { next.as_ref() } {
            next = adapter.Next;
            if adapter.OperStatus != IfOperStatusUp {
                continue;
            }
            // SAFETY: the name is a UTF-16 text with an end, in `list`.
            let interface = unsafe {
                let length = (0..).take_while(|at| *adapter.FriendlyName.add(*at) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(adapter.FriendlyName, length))
            };
            let mut address = adapter.FirstUnicastAddress;
            // SAFETY: as above.
            while let Some(entry) = unsafe { address.as_ref() } {
                address = entry.Next;
                // SAFETY: the call asked only for this family, so each address is a `SOCKADDR_IN`.
                let bytes =
                    unsafe { ptr::read_unaligned(entry.Address.lpSockaddr.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
                let address = IpAddr::V4(Ipv4Addr::from(bytes.to_ne_bytes()));
                found.push(InterfaceAddress { interface: interface.clone(), address });
            }
        }
        Ok(found)
    }

    pub fn host_name() -> io::Result<String> {
        let mut name = [0_u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: the buffer has `length` units.
        if unsafe { GetComputerNameExW(ComputerNameDnsHostname, name.as_mut_ptr(), &raw mut length) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(String::from_utf16_lossy(&name[..length as usize]))
    }
}
