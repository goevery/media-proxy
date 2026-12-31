mod byte_range;
mod config;
mod delivery;
mod gcs;
mod image;
mod logging;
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
    process::ExitCode,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    net::TcpListener,
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
};

const MAX_RAW_STREAMS: usize = 64;
const MAX_ACTIVE_TRANSFORMATIONS: usize = 2;
const MAX_WAITING_TRANSFORMATIONS: usize = 64;
const MAX_TRANSFORMATION_QUEUE_WAIT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    if let Err(reason) = run() {
        logging::fatal(reason);

        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn run() -> Result<(), &'static str> {
    let config = Config::from_env()?;
    vips::init().map_err(|_| "failed to initialize libvips codecs")?;

    // ADC discovery may read local files. Complete it before starting Tokio.
    let credentials = CredentialsBuilder::default()
        .build()
        .map_err(|_| "failed to initialize Google Cloud credentials")?;
    let storage = gcs::Client::new(credentials)?;
    let log = logging::start()?;

    let runtime = Runtime::new().map_err(|_| "failed to start Tokio runtime")?;
    let result = runtime.block_on(serve(config, storage, log));

    // Runtime::drop would wait indefinitely for uncancellable native image work.
    runtime.shutdown_background();

    result
}

async fn serve(
    config: Config,
    storage: gcs::Client,
    log: logging::Logger,
) -> Result<(), &'static str> {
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
        log.clone(),
    ));

    let mut terminate =
        signal(SignalKind::terminate()).map_err(|_| "failed to register SIGTERM handler")?;
    let listener = TcpListener::bind(config.listen_addr)
        .await
        .map_err(|_| "failed to bind LISTEN_ADDR")?;
    let address = listener
        .local_addr()
        .map_err(|_| "failed to determine listening address")?;
    log.listening(address);

    server
        .serve(listener, SystemTime::now, terminate.recv())
        .await
}
