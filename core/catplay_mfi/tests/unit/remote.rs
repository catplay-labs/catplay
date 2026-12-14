use super::*;
use crate::{MfiI2cError, MfiResult, server::MfiDeviceRemoteClient};

struct VersionOnly(u8);

impl MfiDevice for VersionOnly {
    fn protocol_major(&self) -> MfiResult<u8> {
        Ok(self.0)
    }

    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        panic!("unexpected certificate request")
    }

    fn generate_challenge_response(&self, _: &[u8]) -> MfiResult<Vec<u8>> {
        panic!("unexpected challenge request")
    }
}

fn query(server: impl FnOnce(TcpStream) + Send + 'static) -> MfiResult<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = MfiDeviceRemoteClient::new(listener.local_addr().unwrap().to_string())?;
    let worker = thread::spawn(move || server(listener.accept().unwrap().0));
    let result = client.protocol_major();
    worker.join().unwrap();
    result
}

#[test]
fn remote_version_uses_the_servers_hardware_protocol() {
    for version in [2, 3] {
        let actual = query(move |stream| handle_mfi_server_client(stream, Arc::new(VersionOnly(version))));
        assert_eq!(actual.unwrap(), version);
    }
}

#[test]
fn legacy_server_rejection_reaches_the_caller() {
    let result = query(|mut stream| {
        let mut request = [0; 3];
        stream.read_exact(&mut request).unwrap();
        assert_eq!(request, [3, 0, 0]);
        stream.write_all(b"\x01\x00\x0fUnknown command").unwrap();
    });
    assert!(matches!(result, Err(MfiI2cError::Remote(message)) if message == "Unknown command"));
}
