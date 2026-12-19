use std::{error::Error, fs};

#[cfg(feature = "output-carplay")]
use crate::CarPlayOutputManager;
use crate::{AppConfig, HomeKitManager, MfiManager};
// use catplay_iap2_usb_gadget::gadget::GadgetHelper;
#[cfg(feature = "output-carplay")]
use catplay_util::{EventReconciler, EventSleeper};
#[cfg(feature = "output-carplay")]
use tokio::signal;

fn parse_config(path: String) -> Result<AppConfig, String> {
    let config_str: String = fs::read_to_string(path).map_err(|err| format!("Failed to read config file: {}", err))?;
    let config: AppConfig = AppConfig::parse(&config_str).map_err(|err| format!("Failed to parse config file: {}", err))?;
    Ok(config)
}

pub struct Main {
    // usb: Option<UsbInputManager>,
    // usb_out: Option<UsbOutputManager>,
    // bt: Option<BluetoothManager>,
    // wifi: Option<WifiManager>,
    mfi: Option<MfiManager>,
    // airplay: Option<AirPlayManager>,
    homekit: Option<HomeKitManager>,
    // input: Option<CarPlayInputManager>,
    #[cfg(feature = "output-carplay")]
    output: Option<CarPlayOutputManager>,
    #[cfg(feature = "output-carlife")]
    config: AppConfig,
    #[cfg(feature = "output-carlife")]
    monitor: catplay_carlife_app::monitor::Monitor,
    #[cfg(feature = "output-carlife")]
    settings: Option<catplay_carlife_app::Settings>,
}

#[cfg(feature = "output-carplay")]
async fn wait_forever() -> Result<(), Box<dyn Error>> {
    signal::ctrl_c().await.expect("failed to listen for event");
    unsafe {
        libc::close(0);
    }

    Ok(())
}

impl Main {
    pub async fn start() -> Result<Main, Box<dyn Error>> {
        #[cfg(feature = "output-carlife")]
        let monitor = catplay_carlife_app::initialize_logging().map_err(|error| error.to_string())?;
        let mut config = parse_config("./c2a.toml".into()).or(parse_config("/etc/catplay/catplay.conf".into()))?;

        // if let Err(_err) = GadgetHelper::cleanup_once() {
        //     error!("Failed to clean up gadgets, continuing anyway");
        // }

        // GadgetHelper::cleanup_once()?;

        #[cfg(feature = "output-carlife")]
        let settings = {
            let settings = catplay_carlife_app::load_settings(&p2l_wireless_config(&config)?).map_err(|error| error.to_string())?;
            config.persist_dir = Some(
                settings
                    .config
                    .persist_dir
                    .to_str()
                    .ok_or("P2L directory must be UTF-8")?
                    .into(),
            );
            settings
        };
        #[cfg(feature = "output-carlife")]
        {
            let directory = std::path::Path::new(
                config
                    .persist_dir
                    .as_deref()
                    .ok_or("P2L persist_dir is required")?,
            );
            fs::create_dir_all(directory)?;
        }
        let mut mfi = MfiManager::new();
        mfi.start(&config)?;

        let mut homekit = HomeKitManager::default();
        homekit.start(&config, &mfi)?;

        #[cfg(feature = "output-carplay")]
        let output = {
            let mut output = CarPlayOutputManager::new();
            output.start(&config, &mfi, &homekit)?;
            output
        };

        Ok(Main {
            mfi: Some(mfi),
            homekit: Some(homekit),
            // input: Some(input),
            #[cfg(feature = "output-carplay")]
            output: Some(output),
            #[cfg(feature = "output-carlife")]
            config,
            #[cfg(feature = "output-carlife")]
            monitor,
            #[cfg(feature = "output-carlife")]
            settings: Some(settings),
        })
    }

    #[cfg(feature = "output-carplay")]
    pub async fn do_loop(&mut self) -> Result<(), Box<dyn Error>> {
        loop {
            let output = self.output.as_mut().unwrap();
            let _ = output.reconcile().await;
            output.sleep().await;
        }

        #[allow(unreachable_code)]
        wait_forever().await?;
    }
    #[cfg(feature = "output-carlife")]
    pub async fn do_loop(&mut self) -> Result<(), Box<dyn Error>> {
        let config = &self.config;
        let wireless = p2l_wireless_config(config)?;
        let waiting = catplay_carlife_app::connection_ui::UiState::WaitingForConnection
            .with_broadcast_name(&wireless.name)
            .map_err(|error| -> Box<dyn Error> { error })?;
        let renderer = std::sync::Arc::new(move |cache: &std::path::Path, fps, state: catplay_carlife_app::connection_ui::UiState| {
            let state = match state {
                catplay_carlife_app::connection_ui::UiState::WaitingForConnection => waiting.clone(),
                state => state,
            };
            let mut renderer = crate::ui::UiRenderer::new(
                catplay_carlife_app::WIDTH.into(),
                catplay_carlife_app::HEIGHT.into(),
                fps,
                160.0,
                Some(cache.into()),
            )?;
            Ok(renderer.render_and_encode_frame(state, std::time::Duration::ZERO, false)?)
        });
        catplay_carlife_app::run(
            wireless,
            self.homekit
                .as_ref()
                .expect("started HomeKit")
                .homekit_rx
                .clone()
                .expect("HomeKit RX"),
            self.mfi.as_ref().expect("started MFi").get_device(),
            renderer,
            self.monitor.clone(),
            self.settings.take().expect("P2L runs once"),
        )
        .await
        .map_err(|error| error.to_string().into())
    }
}

#[cfg(feature = "output-carlife")]
fn p2l_wireless_config(config: &AppConfig) -> Result<catplay_carlife_app::WirelessConfig, Box<dyn Error>> {
    Ok(catplay_carlife_app::WirelessConfig {
        name: config.bluetooth.name.clone(),
        hci: config.bluetooth.device.clone(),
        iface: config.wifi.device.clone(),
        ssid: config.wifi_network.ssid.clone(),
        password: config.wifi_network.password.clone(),
        channel: config
            .wifi_network
            .channel
            .ok_or("P2L Wi-Fi channel is required")?,
        persist_dir: config
            .persist_dir
            .as_ref()
            .ok_or("P2L persist_dir is required")?
            .into(),
    })
}
