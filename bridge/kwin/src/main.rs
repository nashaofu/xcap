#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
mod capture;
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
mod service;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        service::run()
    }
    #[cfg(not(all(target_os = "linux", not(target_env = "ohos"))))]
    {
        Err("The XCap KWin bridge requires Linux and KDE Plasma".into())
    }
}
