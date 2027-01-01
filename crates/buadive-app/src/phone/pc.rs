//! What Windows does in its own way: files only this user can read, a port nobody shares, and which network
//! this PC is on.
use super::net::{Network, Way, hardware_name, real_way};
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle};
use std::path::Path;
use tokio::net::TcpSocket;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetBestRoute2, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry, GetIpNetEntry2, MIB_IF_ROW2,
    MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW, MIB_IPNET_ROW2, ResolveIpNetEntry2,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NET_LUID_LH};
use windows::Win32::Networking::WinSock::{
    AF_INET, NlnsProbe, SO_EXCLUSIVEADDRUSE, SOCKADDR_INET, SOCKET, SOL_SOCKET, setsockopt,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR};

/// Fails when `file` exists. Only this user, administrators and Windows itself can open it, from the moment it exists.
pub(super) fn create_private(file: &Path) -> Result<File> {
    // P keeps the folder's own permissions out.
    let rules = HSTRING::from(format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{})", this_user()?));
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&rules, SDDL_REVISION_1, &mut descriptor, None)?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into(),
        };
        let made = CreateFileW(&HSTRING::from(file), FILE_GENERIC_WRITE.0, FILE_SHARE_NONE, Some(&security), CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL, HANDLE::default());
        LocalFree(HLOCAL(descriptor.0));
        Ok(File::from_raw_handle(made.with_context(|| format!("{} can't be made", file.display()))?.0))
    }
}

/// Not the file's owner: for an administrator that may be the whole group.
fn this_user() -> Result<String> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        user_of(&OwnedHandle::from_raw_handle(token.0))
    }
}

/// As Windows writes it in permissions.
pub(super) fn user_of(token: &OwnedHandle) -> Result<String> {
    unsafe {
        let token = HANDLE(token.as_raw_handle());
        let mut size = 0;
        // Only tells the size.
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        // u64 for the pointer inside.
        let mut user = vec![0u64; (size as usize).div_ceil(8)];
        GetTokenInformation(token, TokenUser, Some(user.as_mut_ptr().cast()), size, &mut size)?;
        ensure!(size as usize >= size_of::<TOKEN_USER>(), "Windows didn't say who the user is");
        let mut name = PWSTR::null();
        ConvertSidToStringSidW((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut name)?;
        let text = name.to_string();
        LocalFree(HLOCAL(name.0.cast()));
        Ok(text?)
    }
}

/// Takes `address` for Dive alone. Without this a program could share the port, and with it the phones' cookies.
pub(super) fn hold(address: SocketAddr) -> std::io::Result<TcpSocket> {
    let socket = TcpSocket::new_v4()?;
    if unsafe { setsockopt(SOCKET(socket.as_raw_socket() as usize), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&1i32.to_ne_bytes())) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    socket.bind(address)?;
    Ok(socket)
}

/// Its router stands for the network, as on the Mac: a Wi-Fi's name needs the location permission, and a cable has none.
pub(super) fn network() -> Option<Network> {
    let way = real_way(&ways()?)?;
    let router = SOCKADDR_INET::from(SocketAddrV4::new(way.gateway, 0));
    let adapter = NET_LUID_LH { Value: way.adapter };
    unsafe {
        let (mut route, mut own) = (MIB_IPFORWARD_ROW2::default(), SOCKADDR_INET::default());
        GetBestRoute2(Some(&adapter), 0, None, &router, 0, &mut route, &mut own).ok().ok()?;
        let mut entry = MIB_IPNET_ROW2 { Address: router, InterfaceLuid: adapter, ..Default::default() };
        // What Windows knows already comes first, because asking the router makes it forget that.
        let known = GetIpNetEntry2(&mut entry) == ERROR_SUCCESS && entry.State.0 >= NlnsProbe.0 && hardware(&entry).is_some();
        if !known {
            entry = MIB_IPNET_ROW2 { Address: router, InterfaceLuid: adapter, ..Default::default() };
            ResolveIpNetEntry2(&mut entry, None).ok().ok()?;
        }
        Some(Network { id: format!("{} {}", way.gateway, hardware(&entry)?), address: v4(&own)? })
    }
}

fn hardware(entry: &MIB_IPNET_ROW2) -> Option<String> {
    hardware_name(entry.PhysicalAddress.get(..entry.PhysicalAddressLength as usize)?)
}

fn v4(address: &SOCKADDR_INET) -> Option<Ipv4Addr> {
    unsafe { (address.si_family == AF_INET).then(|| Ipv4Addr::from(address.Ipv4.sin_addr)) }
}

/// Every default route.
fn ways() -> Option<Vec<Way>> {
    unsafe {
        let mut table = std::ptr::null_mut();
        GetIpForwardTable2(AF_INET, &mut table).ok().ok()?;
        let rows = std::slice::from_raw_parts((&raw const (*table).Table).cast::<MIB_IPFORWARD_ROW2>(), (*table).NumEntries as usize);
        let ways = rows.iter().filter(|r| r.DestinationPrefix.PrefixLength == 0).filter_map(way).collect();
        FreeMibTable(table.cast());
        Some(ways)
    }
}

fn way(route: &MIB_IPFORWARD_ROW2) -> Option<Way> {
    /// `HardwareInterface` and `ConnectorPresent`.
    const REAL: u8 = 0b101;
    unsafe {
        let mut adapter = MIB_IF_ROW2 { InterfaceLuid: route.InterfaceLuid, ..Default::default() };
        GetIfEntry2(&mut adapter).ok().ok()?;
        let mut ip = MIB_IPINTERFACE_ROW { Family: AF_INET, InterfaceLuid: route.InterfaceLuid, ..Default::default() };
        GetIpInterfaceEntry(&mut ip).ok().ok()?;
        Some(Way {
            gateway: v4(&route.NextHop)?,
            adapter: route.InterfaceLuid.Value,
            kind: adapter.Type,
            real: adapter.InterfaceAndOperStatusFlags._bitfield & REAL == REAL,
            up: adapter.OperStatus == IfOperStatusUp,
            metric: route.Metric.saturating_add(ip.Metric),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::DACL_SECURITY_INFORMATION;

    fn rules(file: &Path) -> String {
        unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            GetNamedSecurityInfoW(&HSTRING::from(file), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, &mut descriptor)
                .ok().unwrap();
            let mut text = PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, None).unwrap();
            text.to_string().unwrap()
        }
    }

    #[test]
    fn a_private_file_is_replaced_and_only_this_user_can_open_it() {
        let dir = std::env::temp_dir().join(format!("buadive-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("phones.json");
        std::fs::write(&file, "old, with the folder's permissions").unwrap();
        super::super::pair::write_private(&file, b"one").unwrap();
        super::super::pair::write_private(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        let rules = rules(&file);
        assert!(rules.starts_with("D:P") && rules.matches('(').count() == 3 && rules.contains(";;;SY)") && rules.contains(";;;BA)"), "{rules}");
        assert!(create_private(&file).is_err(), "it never opens a file that is there");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
