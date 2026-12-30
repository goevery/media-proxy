mod config;
mod delivery;
mod image;
mod raw;
mod server;
mod signed_url;
mod vips;

use config::Config;
use server::Server;
use std::{error::Error, sync::Arc, time::SystemTime};
use tokio::net::TcpListener;

fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env()?;
    vips::init()?;

    serve(config)
}

#[tokio::main]
async fn serve(config: Config) -> Result<(), Box<dyn Error>> {
    let server = Arc::new(Server::new(config.verifier, config.buckets));
    let listener = TcpListener::bind(config.listen_addr).await?;

    println!(
        r#"{{"severity":"INFO","message":"h2c stub listening on {}"}}"#,
        listener.local_addr()?
    );

    loop {
        let (stream, _) = listener.accept().await?;
        let server = Arc::clone(&server);

        tokio::spawn(async move {
            if server
                .serve_connection(stream, SystemTime::now)
                .await
                .is_err()
            {
                println!(r#"{{"severity":"WARNING","message":"HTTP connection failed"}}"#);
            }
        });
    }
}
