import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const interfaceName = 'org.nashaofu.XCap';
const interfaceXml = `
<node>
  <interface name="${interfaceName}">
    <method name="ListV1">
      <arg name="windows" type="a(uuss(iiuu)bbbb)" direction="out"/>
    </method>
    <method name="CaptureV1">
      <arg name="sequence" type="u" direction="in"/>
      <arg name="png" type="ay" direction="out"/>
    </method>
  </interface>
</node>`;

export default class XCap extends Extension {
    enable() {
        this._settings = this.getSettings();
        this._service = Gio.DBusExportedObject.wrapJSObject(interfaceXml, this);
        this._service.export(Gio.DBus.session, '/org/nashaofu/XCap');
    }

    disable() {
        this._service?.unexport();
        this._service = null;
        this._settings = null;
    }

    ListV1() {
        const tracker = Shell.WindowTracker.get_default();
        const windows = global.display.list_all_windows()
            .filter(window => window && !window.is_override_redirect() && !window.is_skip_taskbar());

        return global.display.sort_windows_by_stacking(windows).reverse().map(window => {
            const rect = window.get_frame_rect();
            return [
                window.get_stable_sequence(),
                Math.max(0, window.get_pid()),
                tracker.get_window_app(window)?.get_id() ?? window.get_wm_class() ?? '',
                window.get_title() ?? '',
                [rect.x, rect.y, rect.width, rect.height],
                window.get_client_type() === Meta.WindowClientType.WAYLAND,
                window.minimized,
                window.is_maximized(),
                window.has_focus(),
            ];
        });
    }

    async CaptureV1Async([sequence], invocation) {
        if (!this._settings?.get_boolean('allow-capture')) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                'Window capture is disabled in XCap preferences.');
            return;
        }

        const service = this._service;
        const window = global.display.list_all_windows().find(window =>
            window.get_stable_sequence() === sequence &&
            !window.is_override_redirect() && !window.is_skip_taskbar());
        const actor = window?.get_compositor_private();
        if (!actor || actor.is_destroyed() || window.minimized) {
            invocation.return_dbus_error(`${interfaceName}.WindowUnavailable`,
                'The window has no available frame.');
            return;
        }

        try {
            const texture = actor.paint_to_content(null)?.get_texture();
            if (!texture) {
                invocation.return_dbus_error(`${interfaceName}.WindowUnavailable`,
                    'The window has no available texture.');
                return;
            }

            const stream = Gio.MemoryOutputStream.new_resizable();
            try {
                await Shell.Screenshot.composite_to_stream(
                    texture, 0, 0, -1, -1, 1, null, 0, 0, 1, stream);
            } finally {
                stream.close(null);
            }

            if (this._service !== service || !this._settings?.get_boolean('allow-capture')) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                    'Window capture was disabled.');
                return;
            }
            const png = stream.steal_as_bytes().get_data();
            invocation.return_value(new GLib.Variant('(ay)', [png]));
        } catch (error) {
            invocation.return_dbus_error(`${interfaceName}.Failed`, String(error));
        }
    }
}
