use std::{
    marker::PhantomData,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::Duration,
};

use dbus::MethodErr;
use dbus::arg::{RefArg, Variant};
use dbus::nonblock::Proxy;
use dbus_crossroads::Crossroads;
use log::{debug, warn};
use tokio::sync::oneshot;
use tokio::time;

use crate::bluez_parse_path;

type ArcMutexOption<T> = Arc<Mutex<Option<T>>>;
type ArcMutex<T> = Arc<Mutex<T>>;

#[derive(Clone)]
pub struct PairingRequest {
    pub hci: String,
    pub remote_mac: String,
    pub remote_name: Option<String>,
    pub passkey: u32,
    responder: ArcMutexOption<oneshot::Sender<bool>>,
    pending: Arc<AtomicU8>,
}

impl std::fmt::Debug for PairingRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingRequest")
            .field("hci", &self.hci)
            .field("remote_mac", &self.remote_mac)
            .field("resolved", &self.is_resolved())
            .finish_non_exhaustive()
    }
}

impl PairingRequest {
    pub fn new(hci: String, remote_mac: String, remote_name: Option<String>, passkey: u32) -> (Self, oneshot::Receiver<bool>) {
        let (sender, receiver) = oneshot::channel();
        (
            Self {
                hci,
                remote_mac,
                remote_name,
                passkey,
                responder: Arc::new(Mutex::new(Some(sender))),
                pending: Arc::new(AtomicU8::new(Self::TRUST)),
            },
            receiver,
        )
    }

    /// A clone of one BlueZ confirmation owns the same one-shot responder.
    pub fn same_request(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.responder, &other.responder)
    }

    pub fn accept(self) {
        self.resolve(true)
    }

    pub fn reject(self) {
        self.resolve(false)
    }

    // An existing bond can satisfy trust before this confirmation completes.
    // Only callers observing the new pairing opt into a second lifetime.
    const TRUST: u8 = 1;
    const PROMPT: u8 = 2;

    pub fn accept_with_prompt(self) {
        // A concurrent Agent.Cancel must never be undone by acceptance.
        if self
            .pending
            .compare_exchange(Self::TRUST, Self::TRUST | Self::PROMPT, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.accept();
        }
    }

    pub fn dismiss_prompt(&self) {
        self.pending.fetch_and(!Self::PROMPT, Ordering::AcqRel);
    }

    fn trust_completed(&self) {
        self.pending.fetch_and(!Self::TRUST, Ordering::AcqRel);
    }

    pub fn is_finished(&self) -> bool {
        self.pending.load(Ordering::Acquire) == 0
    }

    pub fn finish(&self) {
        self.pending.store(0, Ordering::Release);
    }

    pub fn is_resolved(&self) -> bool {
        let responder = self.responder.lock().unwrap();
        responder.is_none()
    }

    pub fn resolve(self, accept: bool) {
        if !accept {
            self.finish();
        }
        debug!("ResolvePending: {} {} {}", &self.hci, &self.remote_mac, accept);

        let mut responder = self.responder.lock().unwrap();
        let Some(responder): Option<oneshot::Sender<bool>> = responder.take() else {
            return;
        };

        if responder.send(accept).is_err() {
            self.finish();
            warn!("Pairing decision receiver closed for {} on {}", self.remote_mac, self.hci);
        }
    }
}

#[derive(Clone)]
pub struct BluezPinAgentStore {
    pending: ArcMutexOption<PairingRequest>,
}

impl BluezPinAgentStore {
    /// Gets a copy of pending pairing request.
    ///
    /// Next calls will continue to return a copy of the same request, unless it's accepted or cancelled.
    pub fn get_pending(&self) -> Option<PairingRequest> {
        self.pending
            .lock()
            .unwrap()
            .as_ref()
            .cloned()
            .take_if(|p| !p.is_resolved())
    }

    /// Includes an accepted confirmation until BlueZ pairing completes/cancels.
    pub fn get_active(&self) -> Option<PairingRequest> {
        self.pending
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| !p.is_finished())
            .cloned()
    }

    fn store(&self, req: PairingRequest) {
        let mut pending = self.pending.lock().unwrap();
        if let Some(previous) = pending.replace(req) {
            previous.reject();
        }
    }
}

pub struct BluezPinAgent {
    release_callback: ArcMutex<dyn FnMut() + Send + 'static>,
    pending: BluezPinAgentStore,
    released: Arc<AtomicBool>,
}

impl BluezPinAgent {
    fn variant<T: RefArg + 'static>(value: T) -> Variant<Box<dyn RefArg + 'static>> {
        Variant(Box::new(value))
    }

    fn get_remote_name(device: &str) -> Option<String> {
        let conn = dbus::blocking::Connection::new_system().ok()?;
        let proxy = conn.with_proxy("org.bluez", device, Duration::from_millis(800));

        let get_prop = |key: &str| -> Option<String> {
            let value: Result<(dbus::arg::Variant<Box<dyn dbus::arg::RefArg + 'static>>,), dbus::Error> =
                proxy.method_call("org.freedesktop.DBus.Properties", "Get", ("org.bluez.Device1", key.to_string()));
            let (value,) = value.ok()?;
            value.0.as_str().map(ToString::to_string)
        };

        get_prop("Alias").or_else(|| get_prop("Name"))
    }

    fn spawn_trust_after_pairing(device: String, request: PairingRequest) {
        // iOS can reject connections when busy, and without Trusted=true, BlueZ will permanently wipe link keys
        // on such rejected connection
        tokio::spawn(async move {
            if let Err(err) = Self::trust_after_pairing(device.clone(), &request).await {
                warn!("Failed to mark paired device as trusted {device}: {err:?}");
                request.finish();
            } else {
                request.trust_completed();
            }
        });
    }

    async fn trust_after_pairing(device: String, request: &PairingRequest) -> Result<(), dbus::Error> {
        let (resource, conn) = dbus_tokio::connection::new_system_sync()?;
        let resource_task = tokio::spawn(async move {
            let error = resource.await;
            warn!("Pairing state D-Bus connection closed: {error:?}");
        });

        let proxy = Proxy::new("org.bluez", device.clone(), Duration::from_secs(2), conn);

        let paired = Self::wait_for_pairing(&device, request, |key| Self::get_device_bool(&proxy, key)).await;
        let result = if paired {
            proxy
                .method_call(
                    "org.freedesktop.DBus.Properties",
                    "Set",
                    ("org.bluez.Device1", "Trusted".to_string(), Self::variant(true)),
                )
                .await
                .inspect(|()| debug!("Marked paired device as trusted: {device}"))
        } else {
            Ok(())
        };
        resource_task.abort();
        result
    }

    async fn wait_for_pairing<F: Future<Output = Result<bool, dbus::Error>>>(
        device: &str,
        request: &PairingRequest,
        mut read: impl FnMut(&'static str) -> F,
    ) -> bool {
        // The box accepts immediately, so include time for confirmation on the phone.
        let deadline = time::Instant::now() + Duration::from_secs(30);
        loop {
            for key in ["Bonded", "Paired"] {
                if request.is_finished() {
                    return false;
                }
                match time::timeout_at(deadline, read(key)).await {
                    Ok(Ok(true)) => return !request.is_finished(),
                    Ok(Ok(false)) => {}
                    Ok(Err(error)) => warn!("Read BlueZ {key} on {device} before setting Trusted: {error:?}"),
                    Err(error) => {
                        warn!("Timed out reading BlueZ {key} on {device} before setting Trusted: {error:?}");
                        return false;
                    }
                }
            }
            time::sleep_until(deadline.min(time::Instant::now() + Duration::from_millis(250))).await;
            if time::Instant::now() >= deadline {
                warn!("Timed out waiting for BlueZ pairing state before trusting {device}");
                return false;
            }
        }
    }

    async fn get_device_bool(proxy: &Proxy<'_, Arc<dbus::nonblock::SyncConnection>>, key: &str) -> Result<bool, dbus::Error> {
        let (value,): (Variant<Box<dyn RefArg + 'static>>,) = proxy
            .method_call("org.freedesktop.DBus.Properties", "Get", ("org.bluez.Device1", key.to_string()))
            .await?;

        value
            .0
            .as_i64()
            .map(|value| value != 0)
            .ok_or_else(|| dbus::Error::new_failed(&format!("BlueZ {key} was not a boolean")))
    }

    pub fn new(release_callback: impl FnMut() + Send + 'static) -> (Self, BluezPinAgentStore) {
        let pending = Arc::new(Mutex::new(None));
        let agent = BluezPinAgentStore { pending };
        let me = Self {
            release_callback: Arc::new(Mutex::new(release_callback)),
            pending: agent.clone(),
            released: Arc::new(AtomicBool::new(false)),
        };
        (me, agent)
    }

    pub fn is_released(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }

    fn authorize_service(&self, device: &str, uuid: &str) {
        debug!("AuthorizeService {} {}", device, uuid)
    }

    fn request_pin_code(&self, device: &str) -> Result<String, MethodErr> {
        debug!("RequestPinCode for device: {}", device);
        Err(MethodErr::failed("legacy pairing requested"))
    }

    fn request_passkey(&self, device: &str) -> Result<u32, MethodErr> {
        debug!("RequestPasskey for device: {}", device);
        Err(MethodErr::failed("legacy pairing requested"))
    }

    fn display_passkey(&self, device: &str, _passkey: u32) -> Result<(), MethodErr> {
        debug!("DisplayPasskey requested for device {device}");
        Err(MethodErr::failed("legacy pairing requested"))
    }

    fn display_pin_code(&self, device: &str, _pincode: &str) -> Result<(), MethodErr> {
        debug!("DisplayPinCode requested for device {device}");
        Err(MethodErr::failed("legacy pairing requested"))
    }

    fn begin_request_confirmation(&self, device: &str, passkey: u32) -> Result<(PairingRequest, oneshot::Receiver<bool>), MethodErr> {
        debug!("RequestConfirmation for device {device}");
        let remote = bluez_parse_path(device);
        let Some((hci, remote_mac)) = remote else {
            debug!("invalid path: {}", device);
            return Err(MethodErr::failed("unparsable remote"));
        };

        if passkey > 999999 {
            return Err(MethodErr::failed("numeric comparison passkey exceeds six digits"));
        }
        let (req, rx) = PairingRequest::new(hci, remote_mac, Self::get_remote_name(device), passkey);
        self.pending.store(req.clone());

        Ok((req, rx))
    }

    fn request_authorization(&self, device: &str) {
        debug!("RequestAuthorization for device {}", device);
    }

    fn cancel(&self) {
        debug!("Cancel received");
        let Some(req) = self.pending.get_active() else {
            return;
        };
        req.reject();
    }

    fn release(&self) {
        debug!("Release received");
        self.cancel();
        self.released.store(true, Ordering::Release);
        (self.release_callback.lock().unwrap())();
    }
}

pub(crate) fn register_pin_agent_interface(cr: &mut Crossroads, path: &'static str, agent: BluezPinAgent) {
    let iface = cr.register("org.bluez.Agent1", |b| {
        b.method(
            "AuthorizeService",
            ("device", "uuid"),
            (),
            |_, agent: &mut BluezPinAgent, (device, uuid): (dbus::Path<'static>, String)| {
                let device = device.to_string();
                agent.authorize_service(&device, &uuid);
                Ok(())
            },
        );

        b.method(
            "RequestPinCode",
            ("device",),
            ("pin_code",),
            |_, agent: &mut BluezPinAgent, (device,): (dbus::Path<'static>,)| {
                let pin_code = agent.request_pin_code(&device.to_string())?;
                Ok((pin_code,))
            },
        );

        b.method(
            "RequestPasskey",
            ("device",),
            ("passkey",),
            |_, agent: &mut BluezPinAgent, (device,): (dbus::Path<'static>,)| {
                let passkey = agent.request_passkey(&device.to_string())?;
                Ok((passkey,))
            },
        );

        b.method(
            "DisplayPasskey",
            ("device", "passkey"),
            (),
            |_, agent: &mut BluezPinAgent, (device, passkey): (dbus::Path<'static>, u32)| {
                agent.display_passkey(&device.to_string(), passkey)?;
                Ok(())
            },
        );

        b.method(
            "DisplayPinCode",
            ("device", "pin_code"),
            (),
            |_, agent: &mut BluezPinAgent, (device, pin_code): (dbus::Path<'static>, String)| {
                agent.display_pin_code(&device.to_string(), &pin_code)?;
                Ok(())
            },
        );

        b.method_with_cr_async(
            "RequestConfirmation",
            ("device", "passkey"),
            (),
            |mut ctx, cr, (device, passkey): (dbus::Path<'static>, u32)| {
                let device_s = device.to_string();
                let rx = match cr.data_mut::<BluezPinAgent>(ctx.path()) {
                    Some(agent) => agent.begin_request_confirmation(&device_s, passkey),
                    None => Err(MethodErr::no_path(ctx.path())),
                };

                async move {
                    let result = match rx {
                        Ok((request, rx)) => match rx.await {
                            Ok(true) => {
                                BluezPinAgent::spawn_trust_after_pairing(device_s, request);
                                Ok(())
                            }
                            Ok(false) => Err(MethodErr::failed("User rejected")),
                            Err(error) => {
                                warn!("Pairing responder closed for {device_s}: {error:?}");
                                request.finish();
                                Err(MethodErr::failed("agent dropped"))
                            }
                        },
                        Err(err) => Err(err),
                    };

                    ctx.reply(result);
                    PhantomData::<()>
                }
            },
        );

        b.method(
            "RequestAuthorization",
            ("device",),
            (),
            |_, agent: &mut BluezPinAgent, (device,): (dbus::Path<'static>,)| {
                agent.request_authorization(&device.to_string());
                Ok(())
            },
        );

        b.method("Cancel", (), (), |_, agent: &mut BluezPinAgent, _: ()| {
            agent.cancel();
            Ok(())
        });

        b.method("Release", (), (), |_, agent: &mut BluezPinAgent, _: ()| {
            agent.release();
            Ok(())
        });
    });

    cr.insert(path, &[iface], agent);
}

#[cfg(test)]
#[path = "../tests/unit/pairing_request.rs"]
mod tests;
