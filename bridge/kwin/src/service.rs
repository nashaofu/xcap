use super::capture;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{Mutex, oneshot, watch},
    time::timeout,
};
use uuid::Uuid;
use zbus::{Connection, message::Header, names::OwnedUniqueName, zvariant::OwnedFd};

const NAME: &str = "org.nashaofu.XCap.Bridge";
const PATH: &str = "/org/nashaofu/XCap/Bridge";
const CALLBACK_PATH: &str = "/org/nashaofu/XCap/Bridge/KWin";
const CALLBACK: &str = "org.nashaofu.XCap.KWin.Callback";
pub(super) const KWIN: &str = "org.kde.KWin";
const SCRIPTING: &str = "org.kde.kwin.Scripting";
const LIST_TIMEOUT: Duration = Duration::from_millis(500);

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

struct PendingSnapshot {
    owner: OwnedUniqueName,
    token: String,
    reply: oneshot::Sender<String>,
}

struct LoadedScript {
    owner: OwnedUniqueName,
    name: String,
}

type SnapshotResult = Result<String, String>;

#[derive(Default)]
struct WindowOperations {
    listing: Mutex<Option<watch::Receiver<Option<SnapshotResult>>>>,
    capturing: Mutex<()>,
    pending: Arc<Mutex<Option<PendingSnapshot>>>,
    stopping: AtomicBool,
    script_to_unload: Mutex<Option<LoadedScript>>,
}

#[derive(Clone, Default)]
struct Windows(Arc<WindowOperations>);

#[zbus::interface(name = "org.nashaofu.XCap.Bridge1.Windows")]
impl Windows {
    #[zbus(out_args("windows"))]
    async fn list(
        &self,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, BridgeError> {
        let mut receive = {
            let mut listing = self.0.listing.lock().await;
            self.check_running()?;
            if let Some(in_progress) = listing.as_ref() {
                in_progress.clone()
            } else {
                let (reply, receive) = watch::channel(None);
                *listing = Some(receive.clone());
                let windows = self.clone();
                let connection = connection.clone();
                tokio::spawn(async move {
                    let result = windows
                        .snapshot(&connection)
                        .await
                        .map_err(|error| error.to_string());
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

    async fn stop(&self, connection: &Connection) {
        self.0.stopping.store(true, Ordering::Release);
        let listing = self.0.listing.lock().await.clone();
        if let Some(mut listing) = listing {
            let _ = listing.wait_for(Option::is_some).await;
        }
        if let Err(error) = self.unload_script(connection).await {
            eprintln!("Failed to unload the KWin window-list script at shutdown: {error}");
        }
        let _capturing = self.0.capturing.lock().await;
    }

    async fn unload_script(&self, connection: &Connection) -> zbus::Result<()> {
        let mut pending = self.0.script_to_unload.lock().await;
        let Some(script) = pending.as_ref() else {
            return Ok(());
        };
        match connection
            .call_method(
                Some(script.owner.as_str()),
                "/Scripting",
                Some(SCRIPTING),
                "unloadScript",
                &(&script.name,),
            )
            .await
        {
            Ok(reply) => {
                // KWin also returns false when the script is already absent.
                let _: bool = reply.body().deserialize()?;
            }
            Err(zbus::Error::MethodError(name, _, _))
                if matches!(
                    name.as_str(),
                    "org.freedesktop.DBus.Error.NameHasNoOwner"
                        | "org.freedesktop.DBus.Error.ServiceUnknown"
                ) => {}
            Err(error) => return Err(error),
        }
        pending.take();
        Ok(())
    }

    async fn snapshot(
        &self,
        connection: &Connection,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        // Retry cleanup before loading another script so failures cannot accumulate scripts.
        self.unload_script(connection).await?;
        let owner: OwnedUniqueName = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &(KWIN,),
            )
            .await?
            .body()
            .deserialize()?;
        let destination = connection
            .unique_name()
            .ok_or("Bridge has no unique D-Bus name")?;
        let token = Uuid::new_v4().simple().to_string();
        let name = format!("xcap-{token}");
        let args = serde_json::to_string(&(
            destination.as_str(),
            CALLBACK_PATH,
            CALLBACK,
            "Publish",
            &token,
        ))?;
        let script = tempfile::Builder::new().suffix(".js").tempfile()?;
        std::fs::write(
            script.path(),
            format!(
                "{}\ncallDBus(...{}, JSON.stringify(snapshot()));\n",
                include_str!("../windows.js"),
                args,
            ),
        )?;
        let path = script.path().to_str().ok_or("Invalid KWin script path")?;
        *self.0.script_to_unload.lock().await = Some(LoadedScript {
            owner: owner.clone(),
            name: name.clone(),
        });
        let (reply, receive) = oneshot::channel();
        *self.0.pending.lock().await = Some(PendingSnapshot {
            owner: owner.clone(),
            token,
            reply,
        });

        let result = async {
            let id: i32 = connection
                .call_method(
                    Some(owner.as_str()),
                    "/Scripting",
                    Some(SCRIPTING),
                    "loadScript",
                    &(path, &name),
                )
                .await?
                .body()
                .deserialize()?;
            if id < 0 {
                return Err("KWin rejected the window-list script".into());
            }
            connection
                .call_method(
                    Some(owner.as_str()),
                    format!("/Scripting/Script{id}").as_str(),
                    Some("org.kde.kwin.Script"),
                    "run",
                    &(),
                )
                .await?;
            Ok(timeout(LIST_TIMEOUT, receive).await??)
        }
        .await;

        self.0.pending.lock().await.take();
        if let Err(error) = self.unload_script(connection).await {
            eprintln!("Failed to unload the KWin window-list script: {error}");
        }
        result
    }
}

struct Callback(Arc<Mutex<Option<PendingSnapshot>>>);

#[zbus::interface(name = "org.nashaofu.XCap.KWin.Callback")]
impl Callback {
    async fn publish(&self, token: &str, payload: String, #[zbus(header)] header: Header<'_>) {
        let mut pending = self.0.lock().await;
        if pending.as_ref().is_some_and(|request| {
            header
                .sender()
                .is_some_and(|sender| sender.as_str() == request.owner.as_str())
                && token == request.token
        }) && let Some(request) = pending.take()
        {
            let _ = request.reply.send(payload);
        }
    }
}

#[tokio::main]
pub(super) async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let windows = Windows::default();
    let callback = Callback(windows.0.pending.clone());
    let connection = zbus::connection::Builder::session()?
        .method_timeout(LIST_TIMEOUT)
        .serve_at(PATH, Capabilities)?
        .serve_at(PATH, windows.clone())?
        .serve_at(CALLBACK_PATH, callback)?
        .name(NAME)?
        .build()
        .await?;

    tokio::select! {
        _ = terminate.recv() => {},
        _ = interrupt.recv() => {},
    }
    if timeout(Duration::from_secs(9), windows.stop(&connection))
        .await
        .is_err()
    {
        eprintln!("Timed out waiting for KWin bridge requests to finish");
    }
    let _ = timeout(LIST_TIMEOUT, connection.graceful_shutdown()).await;
    Ok(())
}
