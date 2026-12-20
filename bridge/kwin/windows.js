// The bridge supplies the D-Bus destination and request token.
function snapshot() {
    return workspace.windowList()
        .filter(w => w.managed && !w.deleted && (w.normalWindow || w.dialog || w.utility))
        .map(w => {
            const frame = w.frameGeometry;
            return {
                handle: String(w.internalId),
                title: w.caption,
                app: String(w.resourceClass),
                pid: w.pid,
                output: w.output ? w.output.name : "",
                x: Math.round(frame.x),
                y: Math.round(frame.y),
                z: Number.isInteger(w.stackingOrder) && w.stackingOrder >= 0 ? w.stackingOrder : null,
                width: Math.round(frame.width),
                height: Math.round(frame.height),
                active: w.active,
                minimized: w.minimized,
                maximized: w.maximizeMode === 3,
            };
        });
}
