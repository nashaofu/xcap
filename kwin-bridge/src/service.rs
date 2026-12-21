use super::{capture, wayland};

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{Mutex, watch},
    time::timeout,
};
use uuid::Uuid;
use zbus::zvariant::OwnedFd;

const NAME: &str = "org.nashaofu.XCap.Bridge1";
const PATH: &str = "/org/nashaofu/XCap/Bridge1";
pub(super) const KWIN: &str = "org.kde.KWin";
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(9);

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.nashaofu.XCap.Bridge1.Error")]
enum BridgeError {
    Busy(String),
    Stopping(String),
    InvalidTarget(String),
    SnapshotFailed(String),
    CaptureFailed(String),
    #[zbus(error)]
    ZBus(zbus::Error),
}

struct Capabilities;

#[zbus::interface(name = "org.nashaofu.XCap.Bridge1")]
impl Capabilities {
    #[zbus(out_args("capabilities"))]
    fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["windows.list", "windows.capture"]
    }
}

type SnapshotResult = Result<String, String>;

#[derive(Default)]
struct WindowOperations {
    listing: Mutex<Option<watch::Receiver<Option<SnapshotResult>>>>,
    capturing: Mutex<()>,
    stopping: AtomicBool,
}

#[derive(Clone, Default)]
struct Windows(Arc<WindowOperations>);

#[zbus::interface(name = "org.nashaofu.XCap.Bridge1.Windows")]
impl Windows {
    #[zbus(out_args("windows"))]
    async fn list(&self) -> Result<String, BridgeError> {
        let mut receive = {
            let mut listing = self.0.listing.lock().await;
            self.check_running()?;
            if let Some(in_progress) = listing.as_ref() {
                in_progress.clone()
            } else {
                let (reply, receive) = watch::channel(None);
                *listing = Some(receive.clone());
                let windows = self.clone();
                tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(wayland::snapshot)
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result.map_err(|error| error.to_string()));
                    let mut listing = windows.0.listing.lock().await;
                    reply.send_replace(Some(result));
                    listing.take();
                });
                receive
            }
        };
        let result = receive
            .wait_for(Option::is_some)
            .await
            .map_err(|error| BridgeError::SnapshotFailed(error.to_string()))?;
        result
            .as_ref()
            .expect("snapshot result is ready")
            .clone()
            .map_err(BridgeError::SnapshotFailed)
    }

    #[zbus(out_args("width", "height", "stride", "format", "pixels"))]
    async fn capture(&self, handle: &str) -> Result<(u32, u32, u32, String, OwnedFd), BridgeError> {
        let handle = Uuid::parse_str(handle)
            .map_err(|_| BridgeError::InvalidTarget("Invalid window handle".into()))?;
        let _capturing = self
            .0
            .capturing
            .try_lock()
            .map_err(|_| BridgeError::Busy("A screenshot is in progress".into()))?;
        self.check_running()?;
        timeout(Duration::from_secs(8), capture::window(handle))
            .await
            .map_err(|_| BridgeError::CaptureFailed("Window capture timed out".into()))?
            .map_err(|error| BridgeError::CaptureFailed(error.to_string()))
    }
}

impl Windows {
    fn check_running(&self) -> Result<(), BridgeError> {
        if self.0.stopping.load(Ordering::Acquire) {
            return Err(BridgeError::Stopping("Bridge is stopping".into()));
        }
        Ok(())
    }

    async fn stop(&self) {
        self.0.stopping.store(true, Ordering::Release);
        let listing = self.0.listing.lock().await.clone();
        if let Some(mut listing) = listing {
            let _ = listing.wait_for(Option::is_some).await;
        }
        let _capturing = self.0.capturing.lock().await;
    }
}

#[tokio::main]
pub(super) async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let windows = Windows::default();
    let connection = zbus::connection::Builder::session()?
        .serve_at(PATH, Capabilities)?
        .serve_at(PATH, windows.clone())?
        .name(NAME)?
        .build()
        .await?;

    tokio::select! {
        _ = terminate.recv() => {},
        _ = interrupt.recv() => {},
    }
    if timeout(SHUTDOWN_TIMEOUT, windows.stop()).await.is_err() {
        eprintln!("Timed out waiting for KWin bridge requests to finish");
    }
    let _ = timeout(Duration::from_millis(500), connection.graceful_shutdown()).await;
    Ok(())
}
