//! One passive Linux management socket per numeric comparison, opened before
//! Agent1 replies. A stored bond cannot generate a new-key event by itself.
use catplay_bt::{AF_BLUETOOTH, BTPROTO_HCI, HCI_CHANNEL_CONTROL, MGMT_INDEX_NONE, MgmtEv, PairingRequest, SockAddrHci};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

pub(super) struct Events {
    socket: OwnedFd,
    index: u16,
    peer: [u8; 6],
}

impl Events {
    pub(super) fn open(request: &PairingRequest) -> io::Result<Self> {
        // SAFETY: socket returns a new descriptor, owned here on success.
        let fd = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        let addr = SockAddrHci {
            family: AF_BLUETOOTH as _,
            dev: MGMT_INDEX_NONE,
            channel: HCI_CHANNEL_CONTROL,
        };
        // SAFETY: SockAddrHci has the kernel's C layout and lives through bind.
        if unsafe { libc::bind(socket.as_raw_fd(), (&raw const addr).cast(), size_of::<SockAddrHci>() as _) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Self::new(request, socket)
    }

    pub(super) fn new(request: &PairingRequest, socket: OwnedFd) -> io::Result<Self> {
        let index = request
            .hci
            .strip_prefix("hci")
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid BlueZ adapter"))?;
        let mut peer = request
            .remote_mac
            .parse::<macaddr::MacAddr6>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .into_array();
        peer.reverse(); // Linux bdaddr_t is little-endian.
        Ok(Self { socket, index, peer })
    }

    pub(super) fn completed(&self) -> io::Result<bool> {
        // Only read the header, optional store_hint and address. The key
        // material stays outside userspace when the datagram is truncated.
        let mut prefix = [0u8; 13];
        loop {
            // SAFETY: recv writes at most prefix.len() bytes to this live array.
            let n = unsafe {
                libc::recv(
                    self.socket.as_raw_fd(),
                    prefix.as_mut_ptr().cast(),
                    prefix.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                let error = io::Error::last_os_error();
                match error.kind() {
                    io::ErrorKind::WouldBlock => return Ok(false),
                    io::ErrorKind::Interrupted => continue,
                    _ => return Err(error),
                }
            }
            let [lo, hi, il, ih, _, _, payload @ ..] = &prefix[..n as usize] else {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short Bluetooth management header"));
            };
            if u16::from_le_bytes([*il, *ih]) != self.index {
                continue;
            }
            let event = MgmtEv::from(u16::from_le_bytes([*lo, *hi]));
            let offset = match event {
                MgmtEv::IndexRemoved => return Ok(true),
                MgmtEv::NewLinkKey | MgmtEv::NewLongTermKey => 1,
                MgmtEv::AuthFailed | MgmtEv::ConnectFailed | MgmtEv::DeviceDisconnected | MgmtEv::DeviceUnpaired => 0,
                _ => continue,
            };
            if payload.get(offset..offset + 6) == Some(&self.peer) {
                log::info!("Bluetooth confirmation ended on hci{} ({event:?})", self.index);
                return Ok(true);
            }
        }
    }
}
