use std::{
    fs, io,
    sync::Arc,
    time::{Duration, Instant},
};

use catplay_bt::{BluezManager, PairedDevice};
use catplay_carplay::{
    carplay_rx::{
        AirPlayReceiverHandleRef, AirPlayReceiverProfile, AirPlayReceiverSink,
        sink::{AirPlayServer, AirPlayServerShared, InviteTarget},
    },
    rtsp_frame::RtspError,
};
use catplay_hap::HomekitStorageRef;
use catplay_iap2_bt::{BluetoothError, BluetoothManager};
use catplay_iap2_usb::{GadgetError, NcmHelper};
use catplay_mfi::MfiDeficeRef;
use catplay_util::{
    AbortOnDropHandle, ArcBox, AsyncShutdown, EventSleeper, Reconcilable, Reconciler, deadline_after, event_select, sleep, spawn,
};
use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use log::{debug, error, info, trace, warn};
use macaddr::MacAddr6;
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    CarPlayServerSession, CarPlaySessionIdentity,
    paging::{Pause, format_recent, invite_target, page_phones, parse_recent},
};

/// CarPlay HeadUnit (Wireless)
pub struct CarPlayWirelessGadget<T: AirPlayReceiverSink> {
    // AirPlay server
    server: Option<AirPlayServer>,
    // Bluetooth manager
    bluetooth: Option<BluetoothManager>,
    /// Phones that have connected, most recent first.
    recent: Vec<MacAddr6>,
    /// Phone the user asked for, and until when it is the only one paged and invited.
    pick: Option<(MacAddr6, Instant)>,
    page_task: Option<AbortOnDropHandle<()>>,
    /// The phone a Bluetooth connection is being made to at this moment.
    calling: watch::Sender<Option<MacAddr6>>,
    /// The paired phones. Only they are invited.
    phones: watch::Sender<Vec<PairedDevice>>,
    /// Keeps `phones` current and does the unpairing. It takes its end of `forget` when it starts.
    phones_task: Option<AbortOnDropHandle<()>>,
    forget: (
        mpsc::UnboundedSender<(MacAddr6, oneshot::Sender<()>)>,
        Option<mpsc::UnboundedReceiver<(MacAddr6, oneshot::Sender<()>)>>,
    ),
    /// The phone unpaired last, and a future that ends once the request to unpair it is answered or dropped.
    /// Until then the phone counts as gone already.
    unpairing: Option<(MacAddr6, Shared<BoxFuture<'static, ()>>)>,
    /// Set when the user disconnected the phone.
    /// No phone is brought in until one is picked or newly paired, or `resume` is called.
    paused: Option<Pause>,
    invite_target: watch::Sender<InviteTarget>,
    name: String,

    hci: String,
    iface: String,
    ssid: String,
    pass: Option<String>,
    channel: Option<u8>,
    wpa: bool,

    // AirPlay shared state
    shared: AirPlayServerShared,

    // Dependencies
    homekit: HomekitStorageRef,
    mfi: Option<MfiDeficeRef>,

    // AirPlay sink
    sink: Arc<dyn Fn() -> T + Send + Sync + 'static>,

    invites_blocked: bool,
    last_mac: Option<MacAddr6>,

    // BT "last-connect" cache file
    bt_last_connect_cache_file: Option<String>,
    bt_last_connect_cache_loaded: bool,

    burst_wakeups: bool,
}

impl<T: AirPlayReceiverSink> CarPlayWirelessGadget<T> {
    pub fn new(
        homekit: HomekitStorageRef,
        mfi: Option<MfiDeficeRef>,
        shared: AirPlayServerShared,
        name: &str,

        hci: &str,
        iface: &str,
        ssid: &str,
        pass: Option<&str>,
        wpa: bool,
        channel: Option<u8>,

        bt_last_connect_cache_file: Option<&str>,
        sink: impl Fn() -> T + Send + Sync + 'static,
    ) -> Reconciler<Self> {
        Reconciler::new(
            Self {
                recent: Vec::new(),
                pick: None,
                page_task: None,
                calling: watch::Sender::default(),
                phones: watch::Sender::default(),
                phones_task: None,
                forget: {
                    let (requests, pending) = mpsc::unbounded_channel();
                    (requests, Some(pending))
                },
                unpairing: None,
                paused: None,
                invite_target: watch::Sender::new(InviteTarget::default()),
                name: name.into(),
                server: None,
                bluetooth: None,

                hci: hci.into(),
                iface: iface.into(),
                ssid: ssid.into(),
                pass: pass.map(|p| p.into()),
                wpa,
                channel,

                homekit,
                mfi,
                shared,
                sink: Arc::new(sink),
                invites_blocked: false,
                last_mac: None,
                bt_last_connect_cache_file: bt_last_connect_cache_file.map(|p| p.into()),
                bt_last_connect_cache_loaded: false,
                burst_wakeups: false,
            },
            Ok(LocalState::Initial),
        )
    }
}

#[derive(thiserror::Error, Clone, PartialEq, Debug)]
pub enum CarPlayWirelessGadgetError {
    #[error("AirPlayServer: {0}")]
    AirPlayServer(ArcBox<io::Error>),
    #[error("Bonjour: {0}")]
    Bonjour(ArcBox<io::Error>),
    #[error("Bluetooth: {0}")]
    Bluetooth(ArcBox<BluetoothError>),

    #[error("MacAddressChanged: {prev} vs {current}")]
    MacAddressChanged { prev: MacAddr6, current: MacAddr6 },
    #[error("InterfaceGone: {0}")]
    InterfaceGone(GadgetError),
    #[error("Unexpected state")]
    UnexpectedState,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CarPlayWirelessGadgetState {
    Initial,
    WaitingForBluetooth { hci: String },
    StartingBluetoothPower { hci: String, mac: MacAddr6 },
    StartingBluetooth { hci: String, mac: MacAddr6 },
    StartingReconnect { hci: String, mac: MacAddr6 },

    WaitingForInterface { iface: String },
    WaitingForInterfaceRunning { iface: String, mac: MacAddr6 },
    WaitingForStableMulticast { iface: String, mac: MacAddr6 },
    StartingServer { iface: String, mac: MacAddr6 },

    Inviting,
    Receiving,
    Passive,
}

type LocalResult<T> = Result<T, LocalError>;
type LocalStatus = LocalResult<LocalState>;
type LocalError = CarPlayWirelessGadgetError;
type LocalState = CarPlayWirelessGadgetState;

impl<T> From<LocalError> for LocalResult<T> {
    fn from(value: LocalError) -> Self {
        Err(value)
    }
}

impl From<LocalState> for LocalStatus {
    fn from(value: LocalState) -> Self {
        Ok(value)
    }
}

impl<T: AirPlayReceiverSink> CarPlayWirelessGadget<T> {
    const RESTART_DELAY: Duration = Duration::from_millis(1000);
    const PICK_HOLD: Duration = Duration::from_secs(30);

    pub fn set_bt_last_connect_cache_file(&mut self, file: impl Into<String>) {
        self.bt_last_connect_cache_file.replace(file.into());
        self.bt_last_connect_cache_loaded = false;
    }

    fn load_bt_last_connect(&mut self) {
        if self.bt_last_connect_cache_loaded {
            return;
        }

        let Some(file) = self.bt_last_connect_cache_file.as_ref() else {
            return;
        };

        self.bt_last_connect_cache_loaded = true;

        // The file does not exist before the first phone connects
        let Ok(current) = fs::read_to_string(file) else {
            return;
        };

        self.recent = parse_recent(&current);
        // The file is empty once the last phone was forgotten
        if self.recent.is_empty() && !current.trim().is_empty() {
            warn!("No address in Bluetooth last-connect cache file {file}");
        }
    }

    fn sync_bt_last_connect(&mut self) {
        let Some(last_connect) = self
            .bluetooth
            .as_mut()
            .and_then(|bt| bt.take_last_connected())
        else {
            return;
        };
        if self.recent.first() == Some(&last_connect) {
            return;
        }

        self.recent.retain(|mac| *mac != last_connect);
        self.recent.insert(0, last_connect);
        self.write_recent();
    }

    /// The picked phone, while it is still the only one wanted.
    fn held_pick(&self) -> Option<MacAddr6> {
        self.pick
            .filter(|(_, until)| Instant::now() < *until)
            .map(|(mac, _)| mac)
    }

    /// The phone being unpaired, until the request to unpair it is answered or dropped.
    fn forgetting(&self) -> Option<MacAddr6> {
        self.unpairing
            .as_ref()
            .filter(|(_, unpaired)| unpaired.clone().now_or_never().is_none())
            .map(|(peer, _)| *peer)
    }

    fn paired(&self) -> Vec<MacAddr6> {
        self.phones
            .borrow()
            .iter()
            .map(|phone| phone.addr)
            .collect()
    }

    fn sync_invite_target(&mut self) {
        let target = invite_target(self.held_pick(), &self.recent, &self.paired(), self.forgetting());

        self.invite_target.send_if_modified(|current| {
            let changed = *current != target;
            *current = target;
            changed
        });
    }

    /// Switches to the given paired phone: ends the running session and brings that phone in.
    ///
    /// If the phone does not answer within `PICK_HOLD`, the other paired phones are tried again.
    pub fn select_phone(&mut self, peer: MacAddr6) {
        info!("Switching to iPhone peer {peer}");
        self.paused = None;
        self.pick.replace((peer, Instant::now() + Self::PICK_HOLD));
        // Paging restarts with the pick once the state machine comes around
        self.page_task.take();
        self.sync_invite_target();

        if let Some(session) = self.find_active_session() {
            session.close(RtspError::UserClosing);
        }
    }

    /// Ends the running session and leaves the paired phones alone until [Self::select_phone] or [Self::resume] is called.
    ///
    /// A phone that pairs afterwards is brought in as if it was picked.
    pub fn disconnect_phone(&mut self) {
        info!("Disconnecting the iPhone until one is picked");
        self.paused = Some(Pause {
            left_alone: self.paired(),
            forgotten: self.forgetting().into_iter().collect(),
        });
        self.pick.take();
        self.page_task.take();

        if let Some(session) = self.find_active_session() {
            session.close(RtspError::UserClosing);
        }
    }

    /// Lets phones come in again after [Self::disconnect_phone].
    pub fn resume(&mut self) {
        self.paused = None;
    }

    /// The paired phones, kept current for as long as the gadget runs.
    pub fn phones(&self) -> watch::Receiver<Vec<PairedDevice>> {
        self.phones.subscribe()
    }

    /// The phone a Bluetooth connection is being made to at this moment, if any.
    pub fn calling(&self) -> watch::Receiver<Option<MacAddr6>> {
        self.calling.subscribe()
    }

    /// Unpairs a phone, ending its session if it has one. `connected` tells whether the running session belongs to it.
    pub fn forget_phone(&mut self, peer: MacAddr6, connected: bool) {
        info!("Forgetting iPhone peer {peer}");
        self.recent.retain(|mac| *mac != peer);
        self.write_recent();
        if self.held_pick() == Some(peer) {
            self.pick.take();
        }
        if let Some(pause) = self.paused.as_mut() {
            pause.forgotten.push(peer);
        }
        // Stop paging a phone that is about to be unpaired. The state machine starts it again without it
        self.page_task.take();

        let (forgotten, unpaired) = oneshot::channel();
        if self.forget.0.send((peer, forgotten)).is_err() {
            warn!("Failed to unpair iPhone peer {peer}: nothing is following the paired phones");
        }
        // An answer that never comes means the list is being read anew, which ends the wait just as well
        let unpaired = unpaired.map(|_| ()).boxed().shared();
        self.unpairing = Some((peer, unpaired));
        // The phone is still on the network and would be invited right back in
        self.sync_invite_target();

        if connected && let Some(session) = self.find_active_session() {
            session.close(RtspError::UserClosing);
        }
    }

    fn write_recent(&self) {
        if let Some(file) = self.bt_last_connect_cache_file.as_ref()
            && let Err(err) = fs::write(file, format_recent(&self.recent))
        {
            warn!("Failed to sync Bluetooth last-connect cache file {file}: {err:?}");
        }
    }

    fn find_active_session(&self) -> Option<AirPlayReceiverHandleRef> {
        if let Some(session) = self.shared.borrow()
            && self.iface == session.iface()
        {
            return Some(session);
        }

        None
    }

    pub fn set_invites_blocked(&mut self, blocked: bool) {
        self.invites_blocked = blocked;
    }

    /// Returns the interface address to restart paging with, when a pick, a forgotten phone or a disconnect
    /// stopped the paging and nothing holds it back.
    fn paging_to_restart(&self) -> Option<MacAddr6> {
        if self.page_task.is_some() || self.paused.is_some() || self.find_active_session().is_some() {
            return None;
        }
        self.last_mac
    }
}

impl<T: AirPlayReceiverSink> AsyncShutdown for CarPlayWirelessGadget<T> {
    async fn shutdown(&mut self) {
        self.server.take().shutdown().await;

        self.bluetooth.take();
        self.page_task.take();
    }
}

impl<T: AirPlayReceiverSink> EventSleeper for CarPlayWirelessGadget<T> {
    async fn sleep(&mut self) -> Option<catplay_util::EventToken> {
        event_select!(deadline_after(if self.burst_wakeups {
            Duration::from_millis(50)
        } else {
            // AirPlay does not provide a callback when a session is released,
            // so we periodically check find_active_session(). This fallback
            // exists primarily to detect that session release.
            Duration::from_millis(500)
        }))
    }
}

impl<T: AirPlayReceiverSink> Reconcilable for CarPlayWirelessGadget<T> {
    type Output = LocalStatus;

    async fn on_update(&mut self, new: LocalStatus) -> LocalStatus {
        match new {
            Ok(ref ok) => info!("Progressing -> {ok:?}"),
            Err(ref err) => error!("Entered error state: {err:?}"),
        };

        if new.is_err() {
            debug!("Cleaning up due to error state");
            if let Some(mut server) = self.server.take() {
                server.shutdown().await;
            }
            self.bluetooth.take();
            self.last_mac.take();
        }

        self.burst_wakeups = match new {
            Err(_) => true,
            Ok(LocalState::Inviting | LocalState::Receiving | LocalState::Passive) => false,
            Ok(_) => true,
        };

        new
    }

    async fn render(&mut self, prev: LocalStatus, update: Instant) -> LocalStatus {
        let Ok(_status) = prev.as_ref() else {
            let err = prev.err().unwrap();

            if update.elapsed() > Self::RESTART_DELAY {
                return LocalState::Initial.into();
            }

            return err.into();
        };

        if let Some(mut forget) = self.forget.1.take() {
            let (hci, phones) = (self.hci.clone(), self.phones.clone());
            self.phones_task = Some(spawn(async move {
                loop {
                    if let Err(err) = BluezManager::new()
                        .follow_paired_devices(&hci, &phones, &mut forget)
                        .await
                    {
                        debug!("Paired phones not available: {err}");
                    }
                    // Leaves time for BlueZ to come up or recover before the next try
                    sleep(Duration::from_secs(1)).await;
                }
            }));
        }

        self.load_bt_last_connect();
        self.sync_bt_last_connect();
        let paired = self.paired();
        if let Some(peer) = self
            .paused
            .as_mut()
            .and_then(|pause| pause.newly_paired(&paired))
        {
            self.select_phone(peer);
        }
        self.sync_invite_target();

        // Healthcheck - AirPlay server
        if let Some(_server) = self.server.as_ref() {
            // TODO - detect accept() failures
        }

        if let Some(last_mac) = self.last_mac {
            let mac = NcmHelper::find_mac_address(&self.iface);
            match mac {
                Ok(v) if v != last_mac => {
                    return Err(LocalError::MacAddressChanged {
                        prev: last_mac,
                        current: v,
                    });
                }
                Err(err) => {
                    return Err(LocalError::InterfaceGone(err));
                }
                _ => {}
            }
        }

        match _status {
            LocalState::Initial => LocalState::WaitingForBluetooth { hci: self.hci.clone() }.into(),
            LocalState::WaitingForBluetooth { hci } => {
                let mac = match BluetoothManager::query_mac(hci).await {
                    Err(err) => {
                        trace!("BlueZ is down: {err:?}");
                        return LocalState::WaitingForBluetooth { hci: hci.into() }.into();
                    }
                    Ok(v) => v,
                };

                debug!("Discovered Bluetooth MAC: {mac}");
                LocalState::StartingBluetooth { hci: hci.clone(), mac }.into()
            }
            LocalState::StartingBluetooth { hci, mac } => {
                let mfi = self.mfi.clone();
                let identity = CarPlaySessionIdentity {
                    display_name: self.name.clone(),
                    ncm_iface: None,
                    bt_mac: Some(*mac),
                    wifi_ssid: Some(self.ssid.clone()),
                    wifi_passphrase: self.pass.clone(),
                    wifi_is_wpa: self.wpa,
                    wifi_channel: self.channel,
                    is_usb_transport: false,
                    has_gps: true,
                    wants_now_playing: false,
                    ..CarPlaySessionIdentity::default()
                };

                let cb = move || CarPlayServerSession::new(mfi.clone(), identity.clone()).0;
                let mut mgr = BluetoothManager::new(false, true, true, hci, cb);
                mgr.start()
                    .await
                    .map_err(|e| LocalError::Bluetooth(e.into()))?;

                self.bluetooth.replace(mgr);

                LocalState::StartingBluetoothPower {
                    hci: hci.into(),
                    mac: *mac,
                }
                .into()
            }
            LocalState::StartingBluetoothPower { hci, mac } => {
                // If possible, our app will be the first to set Powered = true;
                // this isn't strictly necessary, but reduces chances of a race where iOS caches SDP profiles without iAP2

                if let Err(err) = BluetoothManager::start_power(hci, &self.name).await {
                    debug!("Could not power-up Bluetooth: {err:?}");

                    // Repeated Powered = true attempts also automate unglitching process of some Realtek chips
                    return LocalState::StartingBluetoothPower {
                        hci: hci.into(),
                        mac: *mac,
                    }
                    .into();
                }

                LocalState::WaitingForInterface { iface: self.iface.clone() }.into()
            }
            LocalState::WaitingForInterface { iface } => {
                let mac = NcmHelper::find_mac_address(iface);
                match mac {
                    Ok(mac) => {
                        self.last_mac.replace(mac);
                        LocalState::WaitingForInterfaceRunning {
                            iface: iface.to_string(),
                            mac,
                        }
                    }
                    .into(),
                    Err(_) => LocalState::WaitingForInterface { iface: iface.to_string() }.into(),
                }
            }
            LocalState::WaitingForInterfaceRunning { iface, mac } => {
                let stable = NcmHelper::is_iface_running(iface);

                match stable {
                    Ok(true) => LocalState::WaitingForStableMulticast {
                        iface: iface.to_string(),
                        mac: *mac,
                    }
                    .into(),
                    _ => LocalState::WaitingForInterfaceRunning {
                        iface: iface.to_string(),
                        mac: *mac,
                    }
                    .into(),
                }
            }

            LocalState::WaitingForStableMulticast { iface, mac } => {
                let stable = NcmHelper::is_mdns_v6_stable(iface);

                match stable {
                    Ok(_) => LocalState::StartingServer {
                        iface: iface.to_string(),
                        mac: *mac,
                    }
                    .into(),
                    Err(_) => LocalState::WaitingForStableMulticast {
                        iface: iface.to_string(),
                        mac: *mac,
                    }
                    .into(),
                }
            }

            LocalState::StartingServer { iface, mac } => {
                const SERVER_BIND_PORT: u16 = 5000;

                let sink = self.sink.clone();
                let mut server = AirPlayServer::new(
                    SERVER_BIND_PORT,
                    *mac,
                    iface,
                    self.homekit.clone(),
                    self.mfi.clone(),
                    self.shared.clone(),
                    AirPlayReceiverProfile::CarPlay,
                    move || (sink)(),
                );

                self.last_mac.replace(*mac);
                server
                    .bind()
                    .await
                    .map_err(|err| LocalError::AirPlayServer(err.into()))?;
                server
                    .start_advertise()
                    .map_err(|err| LocalError::Bonjour(err.into()))?;
                self.server.replace(server);

                LocalState::StartingReconnect {
                    hci: self.hci.clone(),
                    mac: *mac,
                }
                .into()
            }
            LocalState::StartingReconnect { hci, .. } => {
                if self.page_task.is_none() && self.paused.is_none() {
                    let task = spawn(page_phones(
                        hci.clone(),
                        self.pick,
                        self.recent.clone(),
                        self.unpairing
                            .as_ref()
                            .map(|(_, unpaired)| unpaired.clone()),
                        self.calling.clone(),
                    ));
                    self.page_task.replace(task);
                }
                match self.invites_blocked {
                    true => LocalState::Passive.into(),
                    false => LocalState::Inviting.into(),
                }
            }
            LocalState::Inviting {} => {
                if self.find_active_session().is_some() {
                    return LocalState::Receiving.into();
                }

                if let Some(mac) = self.paging_to_restart() {
                    return LocalState::StartingReconnect {
                        hci: self.hci.clone(),
                        mac,
                    }
                    .into();
                }

                let Some(server) = self.server.as_mut() else {
                    return LocalError::UnexpectedState.into();
                };

                if self.paused.is_some() {
                    server.stop_inviting();
                } else {
                    server.start_inviting(self.invite_target.subscribe());
                }

                match self.invites_blocked {
                    true => LocalState::Passive.into(),
                    false => LocalState::Inviting.into(),
                }
            }
            LocalState::Receiving | LocalState::Passive => {
                let Some(server) = self.server.as_mut() else {
                    return LocalError::UnexpectedState.into();
                };

                if _status == &LocalState::Receiving {
                    self.page_task.take(); // Stop paging now
                }

                server.stop_inviting();

                // The session just ended (e.g. the phone's Wi-Fi went away). The phone dropped its Bluetooth
                // link when the session started, so nothing brings it back unless we page it again.
                if _status == &LocalState::Receiving
                    && self.find_active_session().is_none()
                    && let Some(mac) = self.last_mac
                {
                    match self.paused {
                        Some(_) => info!("Session ended, no iPhone is paged until one is picked"),
                        None => info!("Session ended, paging the paired iPhones"),
                    }
                    return LocalState::StartingReconnect {
                        hci: self.hci.clone(),
                        mac,
                    }
                    .into();
                }

                if let Some(mac) = self.paging_to_restart() {
                    return LocalState::StartingReconnect {
                        hci: self.hci.clone(),
                        mac,
                    }
                    .into();
                }

                match self.find_active_session() {
                    None if self.invites_blocked => LocalState::Passive.into(),
                    None => LocalState::Inviting.into(),
                    Some(_) => LocalState::Receiving.into(),
                }
            }
        }
    }
}
