//! P2L lifecycle using CatPlay's wireless ingress and the system-owned AP/USB gadget.
use crate::{
    AppResult,
    config::Config,
    connection_ui::RenderFrame,
    diagnostics::Diagnostics,
    monitor::{self, Monitor},
    proxy_rpc::car_manager::CarManager,
    proxy_rpc::rx_bridge::Receiver,
    web::{self, WebState},
};
use catplay_bt::BluezManager;
use catplay_carplay::carplay_rx::{AirPlayReceiverSink, sink::AirPlayServerShared};
use catplay_carplay_rx_gadget::CarPlayWirelessGadget;
use catplay_hap::HomekitStorageRef;
use catplay_mfi::MfiDeficeRef;
use catplay_util::{AsyncShutdown, EventReconciler, Reconciler};
use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

pub struct WirelessConfig {
    pub name: String,
    pub hci: String,
    pub iface: String,
    pub ssid: String,
    pub password: String,
    pub channel: u8,
    pub persist_dir: PathBuf,
}

fn pairing_setup_due(active: bool, retry_at: Option<tokio::time::Instant>, now: tokio::time::Instant) -> bool {
    retry_at.map_or(!active, |deadline| now >= deadline)
}

pub fn initialize_logging() -> AppResult<Monitor> {
    let monitor = Monitor::new(Diagnostics::new());
    monitor::install_logger(monitor.clone())?;
    Ok(monitor)
}

pub struct Settings {
    pub config: Config,
    pub path: PathBuf,
}

pub fn load_settings(wireless: &WirelessConfig) -> AppResult<Settings> {
    let config_path = std::env::var_os("CARLIFE_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| wireless.persist_dir.join("carlife.toml"));
    let config = if config_path.try_exists()? {
        Config::load(&config_path, false)?
    } else {
        let config = Config {
            ssid: wireless.ssid.clone(),
            password: wireless.password.clone(),
            iface: wireless.iface.clone(),
            wifi_channel: wireless.channel,
            persist_dir: wireless.persist_dir.clone(),
            ..Config::default()
        };
        config.save(&config_path, false)?;
        config
    };
    Ok(Settings { config, path: config_path })
}

type PairingResetReply = oneshot::Sender<AppResult<usize>>;

fn pairing_reset_channel() -> (web::ErasePairings, mpsc::Receiver<PairingResetReply>) {
    let (requests, receiver) = mpsc::channel::<PairingResetReply>(4);
    let callback: web::ErasePairings = Arc::new(move || {
        let requests = requests.clone();
        Box::pin(async move {
            let (reply, complete) = oneshot::channel();
            requests
                .send(reply)
                .await
                .map_err(|error| format!("request pairing erase from wireless ingress: {error:?}"))?;
            complete
                .await
                .map_err(|error| format!("await wireless ingress pairing erase: {error:?}"))?
        })
    });
    (callback, receiver)
}

async fn erase_ingress_pairings<T: AirPlayReceiverSink>(
    receiver: &mut Option<Reconciler<CarPlayWirelessGadget<T>>>,
    homekit: &HomekitStorageRef,
    remove_bluetooth_pairings: impl std::future::Future<Output = AppResult<usize>>,
) -> AppResult<usize> {
    // The server awaits all accepted RTSP sessions before returning, so neither
    // pending HomeKit pairing nor the BT reconnect cache can race file deletion.
    receiver.take().shutdown().await;
    let removed = remove_bluetooth_pairings.await?;
    for id in homekit.paired_ids() {
        homekit
            .unpair(&id)
            .map_err(|error| format!("erase in-memory and persisted HomeKit pairing {id}: {error:?}"))?;
    }
    Ok(removed)
}

pub async fn run(
    wireless: WirelessConfig,
    homekit: HomekitStorageRef,
    mfi: MfiDeficeRef,
    renderer: RenderFrame,
    monitor: Monitor,
    settings: Settings,
) -> AppResult<()> {
    let config_path = settings.path;
    let initial = settings.config;
    let diagnostics = monitor.diagnostics().clone();
    diagnostics.set_status("system_ownership", serde_json::json!({"network":"system","bluetooth":"BlueZ hci0","usb_gadget":"system","usb_ready":"real /dev/usb_accessory open then HU_VERSION and VIDEO_INIT/START","application_guardian":false,"physical_hu_playback_confirmed":false}));
    diagnostics.set_status("service", serde_json::json!({"ram_only": initial.persist_dir.starts_with("/tmp"),"physical_hu_playback_confirmed":false,"system_owns_network":true}));
    let desired = initial.clone();
    let config = Arc::new(Config {
        ssid: wireless.ssid.clone(),
        password: wireless.password.clone(),
        iface: wireless.iface.clone(),
        wifi_channel: wireless.channel,
        ..initial
    });
    diagnostics.set_status("configuration", serde_json::json!({"network_requires_system_apply": desired.network_requires_system_apply(&config),"requires_restart":false,"applied_network":{"ssid":config.ssid,"iface":config.iface,"wifi_channel":config.wifi_channel},"network_source":"system-provided c2a Wi-Fi snapshot","live_fields":["telephony_mode","hangup_recovery"]}));
    let link = CarManager::with_renderer((*config).clone(), renderer);
    let shared = AirPlayServerShared::new();
    let mut receiver = CarPlayWirelessGadget::new(
        homekit.clone(),
        Some(mfi.clone()),
        shared.clone(),
        &wireless.name,
        &wireless.hci,
        &config.iface,
        &config.ssid,
        Some(&config.password),
        true,
        Some(config.wifi_channel),
        Some(
            config
                .persist_dir
                .join("catplay_last_connect.txt")
                .to_str()
                .ok_or("BT cache path must be UTF-8")?,
        ),
        {
            let config = config.clone();
            let monitor = monitor.clone();
            let link = link.clone();
            let bt_adapter = wireless.hci.clone();
            move || {
                Receiver::new(monitor.clone(), mfi.clone(), config.clone(), link.control())
                    .with_bt_adapter(bt_adapter.clone())
            }
        },
    );
    receiver.child_mut().set_bluetooth_file_transfer(false);
    let (erase_pairings, mut pairing_resets) = pairing_reset_channel();
    let (shutdown, shutdown_rx) = watch::channel(false);
    let (actions, action_rx) = mpsc::channel(4);
    let state = Arc::new(WebState {
        next_call: link.0.next_call.clone(),
        next_hangup_recovery: link.0.next_hangup_recovery.clone(),
        applied_config: (*config).clone(),
        config: Arc::new(RwLock::new(desired)),
        config_path: config_path.clone(),
        ram_only: false,
        diagnostics,
        erase_pairings,
        hu_sample: {
            let link = link.clone();
            Arc::new(move || link.hu_sample())
        },
        actions,
    });
    let web = web::serve_unix(std::path::Path::new("/run/p2l/carlife-web.sock"), state, shutdown_rx.clone());
    tokio::pin!(web);
    let carlife = link.run(shared, monitor.clone(), action_rx, shutdown_rx.clone());
    tokio::pin!(carlife);
    // Keep ingress reconciliation concurrent with HU protocol dispatch on the same executor.
    let mut ingress_shutdown = shutdown_rx;
    let ingress = async {
        let mut bluez = BluezManager::new();
        let mut retry_agent_at = None;
        let mut receiver = Some(receiver);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result: AppResult<()> = async {
            loop {
                tokio::select! {
                    changed = ingress_shutdown.changed() => {
                        changed?;
                        if *ingress_shutdown.borrow() { return Ok(()); }
                    }
                    Some(reply) = pairing_resets.recv() => {
                        bluez.unregister_pin_agent();
                        link.pairing().sync(None);
                        let result = erase_ingress_pairings(&mut receiver, &homekit, async {
                            BluezManager::new()
                                .remove_paired_devices(&wireless.hci)
                                .await
                                .map_err(|error| format!("erase paired devices on {}: {error:?}", wireless.hci).into())
                        }).await;
                        if let Err(error) = &result {
                            monitor.error("erase wireless ingress pairing state", error);
                        }
                        if let Err(result) = reply.send(result) {
                            log::warn!("deliver wireless pairing erase result to Web requester: receiver closed; result={result:?}");
                        }
                    }
                    _ = tick.tick(), if receiver.is_some() => {
                        let receiver = receiver.as_mut().expect("wireless ingress enabled");
                        receiver.child_mut().set_invites_blocked(!link.carplay_ready());
                        if let Err(error) = receiver.reconcile().await {
                            monitor.error("reconcile official CarPlay wireless ingress", &error);
                        }
                        // C2A owns the PIN agent for the lifetime of the car overlay.
                        let active = bluez.is_pin_agent_active();
                        let car = link.control();
                        if car.is_some() && pairing_setup_due(active, retry_agent_at, tokio::time::Instant::now()) {
                            let result = async {
                                if !active {
                                    bluez.register_pin_agent().await?;
                                }
                                bluez.set_discoverable(&wireless.hci, true).await?;
                                bluez.set_pairable(&wireless.hci, true).await
                            }.await;
                            // Keep the default agent answering while adapter setup retries.
                            retry_agent_at = match result {
                                Ok(()) => None,
                                Err(error) => {
                                    monitor.error("configure BlueZ pairing agent; retry in one second", &error);
                                    Some(tokio::time::Instant::now() + Duration::from_secs(1))
                                }
                            };
                        }
                        // The HU may have disconnected during the BlueZ calls above.
                        if car.is_some_and(|car| car.is_active()) {
                            link.pairing().sync(bluez.get_active_pairing_request());
                        } else {
                            bluez.unregister_pin_agent();
                            retry_agent_at = None;
                            link.pairing().sync(None);
                        }
                    }
                }
            }
        }
        .await;
        receiver.shutdown().await;
        link.pairing().sync(None);
        bluez.unregister_pin_agent();
        result
    };
    tokio::pin!(ingress);
    let mut ingress_done = false;
    let mut carlife_done = false;
    let mut web_done = false;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| format!("listen for application SIGTERM: {error:?}"))?;
    let outcome: AppResult<()> = loop {
        tokio::select! {
            result = &mut carlife => { carlife_done = true; break result; }
            result = &mut web => { web_done = true; break result.and_then(|_| Err("CarLife Web server stopped unexpectedly".into())); }
            result = tokio::signal::ctrl_c() => { break result.map_err(Into::into); }
            signal = terminate.recv() => {
                break signal.ok_or_else(|| "application SIGTERM signal stream closed".into());
            }
            result = &mut ingress => { ingress_done = true; break result.and_then(|_| Err("CarPlay wireless ingress stopped unexpectedly".into())); }
        }
    };
    shutdown.send_replace(true);
    if !ingress_done {
        if let Err(error) = ingress.await {
            monitor.error("stop official CarPlay wireless ingress", &error);
        }
    }
    if !carlife_done {
        if let Err(error) = carlife.await {
            monitor.error("stop CarLife transport", &error);
        }
    }
    if !web_done {
        if let Err(error) = web.await {
            monitor.error("stop CarLife Web server", &error);
        }
    }
    outcome
}

#[cfg(test)]
#[path = "../tests/pairing_reset.rs"]
mod tests;
