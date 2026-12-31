use super::*;
use std::net::SocketAddr;
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{pause, resume, sleep};

struct Origin {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), &'static str>>,
    storage: TcpListener,
}

async fn start() -> Origin {
    let (server, storage) = origin().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, terminate) = oneshot::channel();
    let task = tokio::spawn(server.serve(listener, before_expiry, terminate));

    Origin {
        address,
        stop,
        task,
        storage,
    }
}

async fn expect_exit(task: JoinHandle<Result<(), &'static str>>, seconds: u64) {
    timeout(Duration::from_secs(seconds), task)
        .await
        .expect("shutdown timed out")
        .expect("server task panicked")
        .expect("server exited with an error");
}

async fn streaming(
    origin: &Origin,
) -> (client::SendRequest<String>, TcpStream, Response<Incoming>) {
    let stream = TcpStream::connect(origin.address).await.unwrap();
    let (mut sender, connection) = client::handshake(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);

    let (socket, response) = tokio::join!(
        object(
            &origin.storage,
            "/private-media/photo.jpg",
            8192,
            &[1; 4096]
        ),
        get(&mut sender, raw())
    );
    assert_eq!(response.status(), StatusCode::OK);

    (sender, socket, response)
}

#[tokio::test]
async fn closes_listener_and_drains_an_active_stream_without_waiting_for_keepalive() {
    let origin = start().await;
    let (mut sender, mut socket, response) = streaming(&origin).await;

    pause();
    origin.stop.send(()).unwrap();
    sleep(Duration::from_secs(1)).await;
    resume();
    assert!(!origin.task.is_finished());
    assert!(TcpStream::connect(origin.address).await.is_err());

    socket.write_all(&[2; 4096]).await.unwrap();
    let bytes = response.collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..4096], &[1; 4096]);
    assert_eq!(&bytes[4096..], &[2; 4096]);

    expect_exit(origin.task, 2).await;
    assert!(
        sender
            .send_request(raw().map(|_| String::new()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_stalled_stream_cannot_exhaust_the_cloud_run_shutdown_window() {
    let origin = start().await;
    let (_sender, _socket, _response) = streaming(&origin).await;

    pause();
    let start = Instant::now();
    origin.stop.send(()).unwrap();
    expect_exit(origin.task, 10).await;
    assert!(start.elapsed() >= DRAIN_TIMEOUT);
}

#[tokio::test]
async fn an_incomplete_handshake_does_not_delay_shutdown() {
    let origin = start().await;
    let mut stream = TcpStream::connect(origin.address).await.unwrap();
    // Wait for the server's SETTINGS without sending the client preface.
    timeout(Duration::from_secs(1), stream.read_u8())
        .await
        .unwrap()
        .unwrap();

    origin.stop.send(()).unwrap();
    expect_exit(origin.task, 1).await;
}
