mod config;
pub mod delivery;
pub mod image;
mod server;
pub mod vips;

use config::Config;
use std::error::Error;
use tokio::net::TcpListener;

fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env()?;
    vips::init()?;
    serve(config)
}

#[tokio::main]
async fn serve(config: Config) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind(config.listen_addr).await?;
    println!(
        r#"{{"severity":"INFO","message":"h2c stub listening on {}"}}"#,
        listener.local_addr()?
    );

    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(async move {
            if server::serve_connection(stream).await.is_err() {
                println!(r#"{{"severity":"WARNING","message":"HTTP connection failed"}}"#);
            }
        });
    }
}
