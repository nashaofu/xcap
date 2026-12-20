# XCap bridge protocol v1

A desktop backend owns `org.nashaofu.XCap.Bridge` on the session D-Bus and
exports the [v1 interfaces](org.nashaofu.XCap.Bridge1.xml) at
`/org/nashaofu/XCap/Bridge`. The KWin adapter is the first implementation and installs as
`xcap-bridge.service`. Its installer is included at `bridge/kwin/install.sh` in
the XCap repository and GitHub release source archives. The crates.io package
includes the client library and protocol files.

## Discovery and compatibility

`org.nashaofu.XCap.Bridge1.GetCapabilities` returns supported operation names.
Clients ignore unknown names and call operations only when advertised.
The v1 capabilities are `windows.list` and `windows.capture`. Advertising an
operation describes the backend's support and grants the caller no permissions.
A client should bind discovery, enumeration and subsequent handle use to the
same unique D-Bus owner. Re-enumerate after a service restart. New capabilities
can add interfaces alongside the existing ones. Incompatible changes require a
new interface version.

The client treats an unowned service as unavailable. Operation errors use the
`org.nashaofu.XCap.Bridge1.Error` prefix. `NotSupported` means the operation is
unavailable, `AccessDenied` means the service denied the caller, `InvalidTarget`
means the handle is invalid or stale, `Busy` signals resource contention, and
`Stopping` signals shutdown. Backends may return operation failures such as
`SnapshotFailed` and `CaptureFailed`. D-Bus transport errors retain their
original meaning.

## Windows

`Windows.List` returns a UTF-8 JSON array. Each object has a nonempty opaque
string `handle` unique within the service owner's lifetime, strings `title`
and `app`, signed 32-bit integers `x`, `y` and `pid`, unsigned 32-bit
integers `width` and `height`, and booleans `active`, `minimized` and
`maximized`. Geometry uses global logical coordinates. A nonpositive PID or
zero size means unknown. Optional `output` names the Wayland output and optional
signed 32-bit `z` gives stacking rank, with higher values in front. Optional
fields may be omitted or null. Clients ignore additional fields. An empty array
is a successful enumeration.

`Windows.Capture` accepts a handle from `Windows.List` on the same owner.
The result describes physical pixel dimensions, a byte stride, a format and
a D-Bus Unix FD. The v1 format `rgba8` is tightly packed RGBA in byte order
with straight alpha and top-to-bottom rows. The stride is width times four.
The FD contains a completed, seekable regular file with exactly stride times
height bytes from offset zero, at most 128 MiB. The file has no in-band header
and stays readable through the recipient's FD after the backend closes its copy.

Authorization policy is set by the backend. The current KWin installer enables
session-wide access to window metadata and screenshots for clients that can
reach the service. The installer registers the bridge executable with KDE
ScreenShot2 permission. KWin scripting callbacks and Qt image formats are
internal to the adapter.
