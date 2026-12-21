use std::{collections::HashMap, fs::File, io::SeekFrom, os::fd::AsFd, time::Duration};

use rustix::fs::{MemfdFlags, memfd_create};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter},
    net::unix::pipe,
};
use uuid::Uuid;
use zbus::zvariant::{Fd, OwnedFd, OwnedValue, Value};

const SCREENSHOT: &str = "org.kde.KWin.ScreenShot2";
const MAX_IMAGE_BYTES: u64 = 128 * 1024 * 1024;

pub async fn window(
    handle: Uuid,
) -> Result<(u32, u32, u32, String, OwnedFd), Box<dyn std::error::Error + Send + Sync>> {
    // Screenshot rendering can take longer than KWin script method calls.
    let capture_connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(5))
        .build()
        .await?;
    let (writer, reader) = pipe::pipe()?;
    let writer = writer.into_blocking_fd()?;
    let mut reader = reader.take(MAX_IMAGE_BYTES + 1);
    let capture = async move {
        let options = HashMap::from([("native-resolution", Value::from(true))]);
        let reply = capture_connection
            .call_method(
                Some(super::service::KWIN),
                "/org/kde/KWin/ScreenShot2",
                Some(SCREENSHOT),
                "CaptureWindow",
                &(
                    handle.braced().to_string(),
                    options,
                    Fd::from(writer.as_fd()),
                ),
            )
            .await?;
        // Drop our write end so that KWin closing its copy produces EOF.
        drop(writer);
        Ok::<HashMap<String, OwnedValue>, Box<dyn std::error::Error + Send + Sync>>(
            reply.body().deserialize()?,
        )
    };
    let read_pixels = async {
        let mut pixels = Vec::new();
        reader.read_to_end(&mut pixels).await?;
        if pixels.len() as u64 > MAX_IMAGE_BYTES {
            return Err("Screenshot exceeds the size limit".into());
        }
        Ok(pixels)
    };
    // Drain the pipe while the D-Bus request is in flight.
    let (metadata, mut raw) = tokio::try_join!(capture, read_pixels)?;

    let field = |key| -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        Ok(u32::try_from(
            metadata.get(key).ok_or("Missing screenshot metadata")?,
        )?)
    };
    let (width, height, source_stride, format) = (
        field("width")?,
        field("height")?,
        field("stride")?,
        field("format")?,
    );
    let stride = width.checked_mul(4).ok_or("Screenshot stride overflow")?;
    if width == 0
        || height == 0
        || stride > source_stride
        || u64::from(source_stride) * u64::from(height) > MAX_IMAGE_BYTES
        || !matches!(format, 4..=6)
    {
        return Err("Invalid screenshot dimensions or pixel format".into());
    }

    if raw.len() as u64 != u64::from(source_stride) * u64::from(height) {
        return Err("Screenshot byte count does not match its dimensions".into());
    }

    let fd = memfd_create("xcap-kwin-screenshot", MemfdFlags::CLOEXEC)?;
    let mut output = BufWriter::new(tokio::fs::File::from_std(File::from(fd)));
    for row in raw.chunks_exact_mut(source_stride as usize) {
        let pixels = &mut row[..stride as usize];
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let [alpha, red, green, blue] = u32::from_ne_bytes(*pixel).to_be_bytes();
            // QImage formats 4, 5 and 6 are RGB32, ARGB32 and premultiplied ARGB32.
            let alpha = if format == 4 { 255 } else { alpha };
            let channel = |value: u8| match (format, alpha) {
                (6, 0) => 0,
                (6, alpha) => ((u16::from(value) * 255 + u16::from(alpha) / 2) / u16::from(alpha))
                    .min(255) as u8,
                _ => value,
            };
            *pixel = [channel(red), channel(green), channel(blue), alpha];
        }
        output.write_all(pixels).await?;
    }
    output.flush().await?;
    output.seek(SeekFrom::Start(0)).await?;
    let fd: std::os::fd::OwnedFd = output.into_inner().into_std().await.into();
    Ok((width, height, stride, "rgba8".into(), fd.into()))
}
