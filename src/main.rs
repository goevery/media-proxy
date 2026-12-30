mod config;
mod server;

use std::{convert::Infallible, error::Error};

use config::Config;

use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env()?;
    let listener = TcpListener::bind(config.listen_addr).await?;
    println!(
        r#"{{"severity":"INFO","message":"HTTP stub listening on {}"}}"#,
        listener.local_addr()?
    );

    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(async move {
            let handler =
                service_fn(|request| async move { Ok::<_, Infallible>(server::handle(request)) });
            if http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), handler)
                .await
                .is_err()
            {
                println!(r#"{{"severity":"WARNING","message":"HTTP connection failed"}}"#);
            }
        });
    }
}
