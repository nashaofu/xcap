use fs_extra::dir;
use std::time::Instant;
use xcap::Window;

fn normalized(filename: &str) -> String {
    filename.replace(['|', '\\', ':', '/', '"'], "")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let windows = Window::all()?;

    dir::create_all("target/windows", true)?;

    let mut saved = 0;
    for (index, window) in windows.into_iter().enumerate() {
        // The window may disappear or become unavailable after enumeration.
        let capture = (|| -> xcap::XCapResult<_> {
            if matches!(window.is_minimized(), Ok(true)) {
                return Ok(None);
            }
            let title = window.title()?;
            let image = window.capture_image()?;
            Ok(Some((title, image)))
        })();
        match capture {
            Ok(Some((title, image))) => {
                let filename = format!("target/windows/window-{index}-{}.png", normalized(&title));
                image.save(&filename)?;
                println!("Saved {filename}");
                saved += 1;
            }
            Ok(None) => {}
            Err(error) => eprintln!("Skipping window {index}: {error}"),
        }
    }

    if saved == 0 {
        return Err("no window screenshots could be saved".into());
    }
    println!("Saved {saved} window screenshots in {:?}", start.elapsed());
    Ok(())
}
