mod byte_range;
mod config;
mod delivery;
mod gcs;
mod image;
mod presentation;
mod raw;
mod server;
mod signed_url;
mod transformation;
mod vips;

use config::Config;
use google_cloud_auth::credentials::Builder as CredentialsBuilder;
use server::Server;
use std::{
    error::Error,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::net::TcpListener;

const MAX_RAW_STREAMS: usize = 64;
const MAX_ACTIVE_TRANSFORMATIONS: usize = 2;
const MAX_WAITING_TRANSFORMATIONS: usize = 64;
const MAX_TRANSFORMATION_QUEUE_WAIT: Duration = Duration::from_secs(10);

fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env()?;
    vips::init()?;

    // ADC discovery may read local files. Complete it before starting Tokio.
    let credentials = CredentialsBuilder::default()
        .build()
        .map_err(|_| "failed to initialize Google Cloud credentials")?;
    let storage = gcs::Client::new(credentials)?;

    serve(config, storage)
}

#[tokio::main]
async fn serve(config: Config, storage: gcs::Client) -> Result<(), Box<dyn Error>> {
    let raw = raw::Handler::new(MAX_RAW_STREAMS);
    let image = image::Handler::new(
        MAX_ACTIVE_TRANSFORMATIONS,
        MAX_WAITING_TRANSFORMATIONS,
        MAX_TRANSFORMATION_QUEUE_WAIT,
    );
    let server = Arc::new(Server::new(
        config.verifier,
        config.buckets,
        storage,
        raw,
        image,
    ));
    let listener = TcpListener::bind(config.listen_addr).await?;

    println!(
        r#"{{"severity":"INFO","message":"h2c origin listening on {}"}}"#,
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
