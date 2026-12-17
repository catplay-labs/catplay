#[derive(Debug, Default, Clone)]
pub struct AppConfig {
    pub debug: bool,
    pub persist_dir: Option<String>,

    pub mfi: MfiConfig,
    pub bluetooth: BluetoothConfig,

    pub wifi: WifiConfig,
    pub wifi_network: WifiNetwork,

    pub gadget: GadgetConfig,
}

// MFI start

#[derive(Debug, Default, Clone)]
pub struct MfiConfig {
    pub server: Option<MfiConfigServer>,
    pub client: Option<MfiConfigClient>,
    pub i2c: Option<MfiConfigI2C>,
    pub selftest: bool,
}

#[derive(Debug, Default, Clone)]
pub struct MfiConfigServer {
    pub enabled: bool,
    pub bind: String,
}

#[derive(Debug, Default, Clone)]
pub struct MfiConfigClient {
    pub remote: String,
}

#[derive(Debug, Default, Clone)]
pub struct MfiConfigI2C {
    pub bus_offset: u32,
    pub dev_addr: u8,
    pub timeout_ms: u64,
}

// Bluetooth start

#[derive(Debug, Default, Clone)]
pub struct BluetoothConfig {
    pub enabled: bool,
    pub device: String,
    pub name: String,
}

// Wifi start

#[derive(Debug, Default, Clone)]
pub struct WifiConfig {
    pub enabled: bool,
    pub device: String,
}

#[derive(Debug, Default, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub password: String,
    pub wpa: bool,
    pub channel: Option<u8>,
}

// Gadget start

#[derive(Debug, Default, Clone)]
pub struct GadgetConfig {
    pub enabled: bool,
    pub pinned: bool,
    pub udc_car: Option<String>,
    pub udc_extra: Option<String>,
}

use boml::table::{TomlGetError, TomlTable};

struct Section<'a, 'src>(&'static str, &'a TomlTable<'src>);

impl<'a, 'src> Section<'a, 'src> {
    fn field<T>(&self, key: &str, value: Result<T, TomlGetError<'_, '_>>) -> Result<T, String> {
        value.map_err(|err| {
            let reason = match err {
                TomlGetError::InvalidKey => "missing field",
                TomlGetError::TypeMismatch(..) => "wrong type",
            };
            format!("{reason} [{}] {key}", self.0)
        })
    }

    fn section(&self, key: &'static str) -> Result<Self, String> {
        self.field(key, self.1.get_table(key))
            .map(|table| Self(key, table))
    }

    fn boolean(&self, key: &str) -> Result<bool, String> {
        self.field(key, self.1.get_boolean(key))
    }

    fn string(&self, key: &str) -> Result<String, String> {
        self.field(key, self.1.get_string(key)).map(str::to_owned)
    }

    fn integer<T: TryFrom<i64>>(&self, key: &str) -> Result<T, String> {
        let n = self.field(key, self.1.get_integer(key))?;
        T::try_from(n).map_err(|_| format!("out of range [{}] {key}", self.0))
    }

    fn optional<T>(&self, key: &str, read: impl FnOnce(&Self, &str) -> Result<T, String>) -> Result<Option<T>, String> {
        self.1
            .contains_key(key)
            .then(|| read(self, key))
            .transpose()
    }

    fn subsection<T>(&self, key: &'static str, read: impl FnOnce(Self) -> Result<T, String>) -> Result<Option<T>, String> {
        self.1
            .contains_key(key)
            .then(|| read(self.section(key)?))
            .transpose()
    }
}

impl AppConfig {
    pub fn parse(input: &str) -> Result<Self, String> {
        let doc = boml::parse(input).map_err(|err| format!("invalid TOML: {:?}", err.kind))?;
        let root = Section("root", &doc);
        let mfi = root.section("mfi")?;
        let bluetooth = root.section("bluetooth")?;
        let wifi = root.section("wifi")?;
        let network = root.section("wifi_network")?;
        let gadget = root.section("gadget")?;
        Ok(Self {
            debug: root.boolean("debug")?,
            persist_dir: root.optional("persist_dir", Section::string)?,
            mfi: MfiConfig {
                selftest: mfi.boolean("selftest")?,
                server: mfi.subsection("server", |s| {
                    Ok(MfiConfigServer {
                        enabled: s.boolean("enabled")?,
                        bind: s.string("bind")?,
                    })
                })?,
                client: mfi.subsection("client", |s| {
                    Ok(MfiConfigClient {
                        remote: s.string("remote")?,
                    })
                })?,
                i2c: mfi.subsection("i2c", |s| {
                    Ok(MfiConfigI2C {
                        bus_offset: s.integer("bus_offset")?,
                        dev_addr: s.integer("dev_addr")?,
                        timeout_ms: s.integer("timeout_ms")?,
                    })
                })?,
            },
            bluetooth: BluetoothConfig {
                enabled: bluetooth.boolean("enabled")?,
                device: bluetooth.string("device")?,
                name: bluetooth.string("name")?,
            },
            wifi: WifiConfig {
                enabled: wifi.boolean("enabled")?,
                device: wifi.string("device")?,
            },
            wifi_network: WifiNetwork {
                ssid: network.string("ssid")?,
                password: network.string("password")?,
                wpa: network.boolean("wpa")?,
                channel: network.optional("channel", Section::integer)?,
            },
            gadget: GadgetConfig {
                enabled: gadget.boolean("enabled")?,
                pinned: gadget.boolean("pinned")?,
                udc_car: gadget.optional("udc_car", Section::string)?,
                udc_extra: gadget.optional("udc_extra", Section::string)?,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::AppConfig;

    #[test]
    fn decodes_carlinkit_otalib_config() {
        // Keep this sample in sync with carlinkit_otalib's catplay_formatter::format_catplay.
        let input = r#"debug = true
persist_dir = "/persist/"

[mfi]
selftest = false

[mfi.i2c]
bus_offset = 0
dev_addr = 0x10
timeout_ms = 1000

[mfi.server]
enabled = true
bind = "0.0.0.0:9000"

[bluetooth]
enabled = false
device = "hci0"
name = "name"

[wifi]
enabled = false
device = "wlan0"

[wifi_network]
ssid = "ssid"
password = "pass"
wpa = true
channel = 48

[gadget]
enabled = true
pinned = false
udc_car = "udc"
"#;
        let config = AppConfig::parse(input).unwrap();
        assert!(config.debug);
        assert_eq!(config.persist_dir.as_deref(), Some("/persist/"));

        assert!(!config.mfi.selftest);
        assert!(config.mfi.client.is_none());
        let i2c = config.mfi.i2c.unwrap();
        assert_eq!(i2c.bus_offset, 0);
        assert_eq!(i2c.dev_addr, 0x10);
        assert_eq!(i2c.timeout_ms, 1000);
        let server = config.mfi.server.unwrap();
        assert!(server.enabled);
        assert_eq!(server.bind, "0.0.0.0:9000");

        assert!(!config.bluetooth.enabled);
        assert_eq!(config.bluetooth.device, "hci0");
        assert_eq!(config.bluetooth.name, "name");
        assert!(!config.wifi.enabled);
        assert_eq!(config.wifi.device, "wlan0");
        assert_eq!(config.wifi_network.ssid, "ssid");
        assert_eq!(config.wifi_network.password, "pass");
        assert!(config.wifi_network.wpa);
        assert_eq!(config.wifi_network.channel, Some(48));

        assert!(config.gadget.enabled);
        assert!(!config.gadget.pinned);
        assert_eq!(config.gadget.udc_car.as_deref(), Some("udc"));
        assert!(config.gadget.udc_extra.is_none());
    }
}
