#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    eprintln!("This example requires Windows.");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "windows")]
fn main() {
    cross_thread_window_operations_while_owner_waits();
}

#[cfg(target_os = "windows")]
use std::{sync::mpsc, thread, time::Duration};

#[cfg(target_os = "windows")]
use scopeguard::guard;
#[cfg(target_os = "windows")]
use windows::{
    Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    },
    core::w,
};
#[cfg(target_os = "windows")]
use xcap::Window;

#[cfg(target_os = "windows")]
fn cross_thread_window_operations_while_owner_waits() {
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            20,
            20,
            320,
            240,
            None,
            None,
            None,
            None,
        )
    }
    .expect("create visible untitled tool window");
    let hwnd = guard(hwnd, |hwnd| {
        // This guard runs on the thread that created the window.
        unsafe { DestroyWindow(hwnd) }.expect("destroy test window");
    });
    #[cfg(not(feature = "wgc"))]
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(*hwnd);
    }

    let id = hwnd.0 as u32;
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let window = Window::all()
            .expect("enumerate windows")
            .into_iter()
            .find(|window| window.id().expect("get window ID") == id)
            .expect("find the current process's untitled tool window");
        assert!(
            window.title().is_err(),
            "title lookup should time out while the owner is waiting"
        );

        #[cfg(not(feature = "wgc"))]
        {
            let expected = (
                window.width().expect("get window width"),
                window.height().expect("get window height"),
            );
            let image = window.capture_image().expect("capture window with GDI");
            assert_eq!(image.dimensions(), expected);
            assert!(image.pixels().all(|pixel| pixel[3] == 255));
        }

        sender
            .send(())
            .expect("report successful window operations");
    });

    // Keep the owner from dispatching messages until the worker finishes.
    match receiver.recv_timeout(Duration::from_secs(5)) {
        Ok(()) => worker.join().expect("window operation worker panicked"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            worker.join().expect("window operation worker panicked");
            panic!("window operation worker exited without reporting completion");
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("window operations blocked while the owner thread was waiting");
        }
    }
}
