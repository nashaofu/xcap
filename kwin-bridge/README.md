# XCap bridge protocol v1

A desktop backend owns `org.nashaofu.XCap.Bridge1` on the session D-Bus and
exports the v1 interfaces at `/org/nashaofu/XCap/Bridge1`. The KWin adapter is
the first implementation and is distributed with the XCap source tree.

| D-Bus interface | Method | Input | Output |
| --- | --- | --- | --- |
| `org.nashaofu.XCap.Bridge1` | `GetCapabilities` | None | `as` capability names |
| `org.nashaofu.XCap.Bridge1.Windows` | `List` | None | `s` window snapshot as JSON |
| `org.nashaofu.XCap.Bridge1.Windows` | `Capture` | `s` window handle | `uuush` width, height, stride, format and file descriptor |

The running service exposes these signatures through D-Bus introspection.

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

## KWin backend

Run `./kwin-bridge/install.sh` from the XCap source tree in a Plasma Wayland
session. The installer registers the same executable for the restricted
`org_kde_plasma_window_management` Wayland protocol and the ScreenShot2 D-Bus
interface. It rebuilds KDE's application cache and starts the user service.
Re-run the installer to update the desktop entry when upgrading from a build
that only registered ScreenShot2. Applications on the session D-Bus that can
reach the service can request window metadata and screenshots.

The backend requires window management protocol version 17 or later. KWin
supplies the window list, application IDs, geometry, state and stacking order.
When the logical geometry identifies a single output with the largest positive
overlap, the backend reports that output's name. It returns `null` for an
unknown output, including when the largest overlap is tied. When KWin does
not expose the window management interface to the bridge, `Windows.List`
returns `SnapshotFailed`.

The backend uses the same KWin UUID for enumeration and ScreenShot2 capture.
ScreenShot2 supplies physical pixels, which the backend converts to RGBA8.
