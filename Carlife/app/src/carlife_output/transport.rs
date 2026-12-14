use super::session::Host;
use crate::{AppResult, config::CarLifeTransport};
use std::{fs::OpenOptions, io, time::Duration};
async fn wait_for_aoa(mut device: impl io::Write) -> io::Result<()> {
    // P2L acc_write_io checks online before count. A zero-byte write queues no USB request.
    let mut waiting = false;
    loop {
        match device.write(&[]) {
            Ok(_) => return Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::ENODEV) => {
                if !waiting {
                    log::info!("CarLife USB waiting for AOA on /dev/usb_accessory: {error}");
                    waiting = true;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

impl Host {
    pub(crate) async fn serve(&self, retry: bool) -> AppResult<()> {
        if retry {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let config = self.link.config();
        match config.carlife_transport {
            CarLifeTransport::Usb => {
                let device = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("/dev/usb_accessory")?;
                wait_for_aoa(&device).await?;
                log::info!("CarLife USB accessory online, starting OpenLife");
                self.run_transport(openlife_usb::Accessory::from_file(device)?)
                    .await
            }
            CarLifeTransport::TcpListen => {
                let listeners = openlife_tcp::Listeners::bind(openlife_tcp::default_addresses(config.carlife_tcp_bind)).await?;
                log::info!("CarLife TCP listening on {} (seven channel ports)", config.carlife_tcp_bind);
                self.run_transport(listeners.accept(Duration::from_secs(5)).await?)
                    .await
            }
        }
    }
}
#[cfg(test)]
#[path = "../../tests/usb_readiness.rs"]
mod tests;
