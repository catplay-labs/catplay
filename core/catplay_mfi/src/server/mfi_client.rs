use log::debug;
use std::{
    io::{Read, Write},
    net::ToSocketAddrs,
    sync::Mutex,
};
use std::{net::TcpStream, time::Duration};

use crate::{MfiDevice, MfiI2cError, MfiResult};

fn send_command(stream: &mut TcpStream, cmd: u8, payload: &[u8]) -> MfiResult<Vec<u8>> {
    let len = (payload.len() as u16).to_be_bytes();
    stream.write_all(&[cmd])?;
    stream.write_all(&len)?;
    stream.write_all(payload)?;

    let mut status_buf = [0u8; 1];
    stream.read_exact(&mut status_buf)?;
    let ok = status_buf[0] == 0;

    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf)?;
    let resp_len = u16::from_be_bytes(len_buf) as usize;

    let mut resp = vec![0u8; resp_len];
    stream.read_exact(&mut resp)?;

    if !ok {
        let msg = unsafe { String::from_utf8_unchecked(resp) };
        return Err(MfiI2cError::Remote(msg));
    }

    Ok(resp)
}

pub struct MfiDeviceRemoteClient {
    addr: String,
    certificate: Mutex<Vec<u8>>,
}

impl MfiDeviceRemoteClient {
    pub fn new(addr: String) -> MfiResult<Self> {
        let s = Self {
            addr,
            certificate: Mutex::new(Vec::new()),
        };

        /*debug!("Reading MFI certificate...");
        s.certificate = Some(s.read_certificate()?); */
        Ok(s)
    }
}

impl MfiDevice for MfiDeviceRemoteClient {
    fn protocol_major(&self) -> MfiResult<u8> {
        let socket_addr = self.addr.to_socket_addrs()?.next().ok_or("MFi server address did not resolve")?;
        let mut stream = TcpStream::connect_timeout(&socket_addr, Duration::from_millis(1000))?;
        stream.set_write_timeout(Some(Duration::from_millis(1000)))?;
        stream.set_read_timeout(Some(Duration::from_millis(5000)))?;
        let version = send_command(&mut stream, 0x03, &[])?;
        match version.as_slice() {
            [major @ (2 | 3)] => Ok(*major),
            _ => Err(MfiI2cError::Other(format!("invalid remote MFi protocol response: {version:?}"))),
        }
    }

    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        let mut cached_cert = self.certificate.lock().unwrap();
        if !cached_cert.is_empty() {
            return Ok(cached_cert.clone());
        }

        let socket_addr = self.addr.to_socket_addrs()?.next().unwrap();
        let mut stream = TcpStream::connect_timeout(&socket_addr, Duration::from_millis(1000))?;
        stream.set_write_timeout(Some(Duration::from_millis(1000)))?;
        stream.set_read_timeout(Some(Duration::from_millis(5000)))?;

        debug!("Sending MFI remote command: read certificate");
        let ret = send_command(&mut stream, 0x01, &[])?;
        debug!("Sending MFI remote command: read certificate: OK");

        *cached_cert = ret.clone();
        Ok(ret)
    }

    fn generate_challenge_response(&self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
        debug!("Sending MFI remote command: generate challenge response");
        let socket_addr = self.addr.to_socket_addrs()?.next().unwrap();
        let mut stream = TcpStream::connect_timeout(&socket_addr, Duration::from_millis(1000))?;
        stream.set_write_timeout(Some(Duration::from_millis(1000)))?;
        stream.set_read_timeout(Some(Duration::from_millis(5000)))?;

        let ret = send_command(&mut stream, 0x02, challenge)?;
        debug!("Sending MFI remote command: generate challenge response: OK");
        Ok(ret)
    }
}
