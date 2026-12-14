use catplay_system_web::{Config, Server};
use std::{
    net::TcpListener,
    sync::{Arc, atomic::AtomicBool},
};
fn main() {
    if let Err(error) = run() {
        eprintln!("p2l-system-web: fatal: {error:?}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("0.0.0.0:80")?;
    Server::new(Config::default())?.serve(listener, Arc::new(AtomicBool::new(false)))?;
    Ok(())
}
